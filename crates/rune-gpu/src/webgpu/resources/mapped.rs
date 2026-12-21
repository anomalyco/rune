//! Mapped WebGPU buffer views, dirty-range tracking, and a bounded per-thread scratch pool.
//!
//! Fresh `mappedAtCreation` sessions are guaranteed zero-initialized by WebGPU and start with
//! `js_written = false`, so their first mutable view skips the initial JS-to-WASM `copy_to` and
//! rents a pre-zeroed `Vec<u8>` from the bounded scratch pool. `mapAsync` sessions
//! (`MapMode::Write` remaps and `MapMode::Read`) start with `js_written = true` and read back the
//! buffer's current JS `ArrayBuffer` contents via `copy_to` so untouched bytes remain intact for
//! `DerefMut` or disjoint `slice` writes, while still reusing pooled `Vec<u8>` storage. Dropping a
//! mutable view copies only the tracked `[start, end)` dirty span back to JS, re-zeroes only the
//! bytes that may be non-zero (the full view when populated via JS readback, otherwise the dirty
//! span), and returns eligible buffers to the pool.

#![forbid(unsafe_code)]

/// Maximum aggregate `Vec::capacity()` retained in the per-thread mapped-view scratch pool.
const MAX_MAP_SCRATCH_TOTAL_BYTES: usize = 8 * 1024 * 1024;
/// Maximum single-buffer `Vec::capacity()` eligible for pooling (one-off huge uploads are dropped).
const MAX_MAP_SCRATCH_BUFFER_BYTES: usize = 4 * 1024 * 1024;
/// Maximum number of buffers kept in the pool so tiny uploads cannot accumulate unbounded slots.
const MAX_MAP_SCRATCH_ENTRIES: usize = 16;

const _: () = assert!(MAX_MAP_SCRATCH_BUFFER_BYTES <= MAX_MAP_SCRATCH_TOTAL_BYTES);

/// Half-open dirty byte span `[start, end)` within a mutable mapped buffer view.
///
/// Uses `start = usize::MAX, end = 0` for the empty span so non-empty widening merges via
/// `min`/`max` without extra branches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirtyRange {
    start: usize,
    end: usize,
}

impl DirtyRange {
    const EMPTY: Self = Self { start: usize::MAX, end: 0 };

    #[inline]
    fn mark(&mut self, start: usize, end: usize) {
        if start < end {
            self.start = self.start.min(start);
            self.end = self.end.max(end);
        }
    }

    #[inline]
    fn mark_all(&mut self, len: usize) {
        self.mark(0, len);
    }

    #[inline]
    fn mark_subslice(&mut self, base_addr: usize, sub: &[u8]) {
        if !sub.is_empty() {
            let start = sub.as_ptr().addr() - base_addr;
            self.mark(start, start + sub.len());
        }
    }

    #[inline]
    fn clamped_range(self, len: usize) -> Option<(usize, usize)> {
        let end = self.end.min(len);
        if self.start < end { Some((self.start, end)) } else { None }
    }
}

/// Initial `js_written` state for a new `MappedSession`.
///
/// Only `mappedAtCreation` mappings are guaranteed zero-initialized by WebGPU; `mapAsync`
/// (`MapMode::Write` remaps and `MapMode::Read`) retain existing buffer contents and start with
/// `js_written = true`.
#[inline]
const fn initial_js_written(mapped_at_creation: bool) -> bool {
    !mapped_at_creation
}

/// Whether acquiring a mapped view must populate its host `Vec<u8>` via JS `copy_to`.
///
/// Immutable read views always read from JS; mutable views skip readback only while
/// `js_written` is `false` (a fresh `mappedAtCreation` session prior to its first flush).
#[inline]
const fn needs_map_readback(want_mut: bool, js_written: bool) -> bool {
    !want_mut || js_written
}

/// Byte span that must be re-zeroed before storing a recycled mutable-view scratch buffer.
///
/// Buffers filled from JS may hold non-zero bytes outside `dirty`, so they are zeroed completely.
/// Freshly rented buffers stay zero outside `dirty`, so only `dirty` needs clearing.
#[inline]
const fn zero_span_for_recycle(
    len: usize,
    read_from_js: bool,
    dirty: Option<(usize, usize)>,
) -> Option<(usize, usize)> {
    if read_from_js {
        if len == 0 { None } else { Some((0, len)) }
    } else {
        dirty
    }
}

/// Bounded FIFO pool of pre-zeroed `Vec<u8>` scratch buffers (`buf[..buf.len()]` is always zero).
struct MapScratchPool {
    entries: Vec<Vec<u8>>,
    total_bytes: usize,
}

impl MapScratchPool {
    const fn new() -> Self {
        Self { entries: Vec::new(), total_bytes: 0 }
    }

    fn take(&mut self, len: usize) -> Vec<u8> {
        if len == 0 || len > MAX_MAP_SCRATCH_BUFFER_BYTES {
            return vec![0u8; len];
        }
        let max_cap = len.saturating_mul(2);
        let mut best: Option<(usize, usize, bool)> = None;
        for (idx, buf) in self.entries.iter().enumerate() {
            let cap = buf.capacity();
            if cap < len || cap > max_cap {
                continue;
            }
            let exact_len = buf.len() == len;
            let better = match best {
                None => true,
                Some((_, best_cap, best_exact)) => {
                    (exact_len && !best_exact) || (exact_len == best_exact && cap < best_cap)
                }
            };
            if better {
                best = Some((idx, cap, exact_len));
                if exact_len && cap == len {
                    break;
                }
            }
        }
        let Some((idx, _, _)) = best else {
            return vec![0u8; len];
        };
        let mut buf = self.entries.remove(idx);
        self.total_bytes = self.total_bytes.saturating_sub(buf.capacity());
        buf.resize(len, 0);
        buf
    }

    fn recycle(&mut self, mut buf: Vec<u8>, dirty: Option<(usize, usize)>) {
        let cap = buf.capacity();
        if cap == 0 || cap > MAX_MAP_SCRATCH_BUFFER_BYTES {
            return;
        }
        while self.entries.len() >= MAX_MAP_SCRATCH_ENTRIES
            || self.total_bytes.saturating_add(cap) > MAX_MAP_SCRATCH_TOTAL_BYTES
        {
            if self.entries.is_empty() {
                return;
            }
            let evicted = self.entries.remove(0);
            self.total_bytes = self.total_bytes.saturating_sub(evicted.capacity());
        }
        if let Some((start, end)) = dirty {
            let end = end.min(buf.len());
            if start < end {
                buf[start..end].fill(0);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(cap);
        self.entries.push(buf);
    }

    fn clear(&mut self) -> Vec<Vec<u8>> {
        self.total_bytes = 0;
        core::mem::take(&mut self.entries)
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod wasm {
    use core::cell::{Cell, RefCell};
    use core::num::NonZeroU64;
    use core::ops::{Bound, Deref, DerefMut, RangeBounds};
    use core::slice::SliceIndex;
    use std::rc::Rc;

    use js_sys::{ArrayBuffer, Uint8Array};
    use rune_core::web_promise::{JsFuture, spawn_local};

    use crate::types::{BufferAddress, BufferAsyncError, BufferSize, MapMode, MapRangeError};

    use super::super::super::bindings::js_error_message;
    use super::super::super::{WriteOnly, validate_mapped_subrange};
    use super::super::{BufferInner, WebGpuBuffer};
    use super::{
        DirtyRange, MAX_MAP_SCRATCH_BUFFER_BYTES, MapScratchPool, initial_js_written,
        needs_map_readback, zero_span_for_recycle,
    };

    const MAP_READ_BIT: u32 = 1;
    const MAP_WRITE_BIT: u32 = 2;

    rune_core::tls::thread_local! {
        static MAP_SCRATCH_POOL: RefCell<MapScratchPool> = const { RefCell::new(MapScratchPool::new()) };
        static MAP_SCRATCH_REST_REGISTERED: Cell<bool> = const { Cell::new(false) };
    }

    fn take_map_scratch(len: usize) -> Vec<u8> {
        if len == 0 {
            return Vec::new();
        }
        MAP_SCRATCH_POOL
            .try_with(|pool| {
                pool.try_borrow_mut()
                    .ok()
                    .map_or_else(|| vec![0u8; len], |mut guard| guard.take(len))
            })
            .unwrap_or_else(|_| vec![0u8; len])
    }

    fn recycle_map_scratch(buf: Vec<u8>, dirty: Option<(usize, usize)>) {
        let cap = buf.capacity();
        if cap == 0 || cap > MAX_MAP_SCRATCH_BUFFER_BYTES {
            return;
        }
        let stored = MAP_SCRATCH_POOL
            .try_with(|pool| {
                if let Ok(mut guard) = pool.try_borrow_mut() {
                    guard.recycle(buf, dirty);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if stored {
            let need_register = MAP_SCRATCH_REST_REGISTERED
                .try_with(|flag| !flag.replace(true))
                .unwrap_or(false);
            if need_register {
                rune_core::rest_hooks::register_thread_rest_hook(clear_map_scratch_pool);
            }
        }
    }

    pub(crate) fn clear_map_scratch_pool() {
        MAP_SCRATCH_POOL
            .try_with(|pool| {
                let drained = match pool.try_borrow_mut() {
                    Ok(mut guard) => guard.clear(),
                    Err(_) => Vec::new(),
                };
                drop(drained);
            })
            .ok();
    }

    pub(crate) struct MappedSession {
        offset: BufferAddress,
        size: BufferAddress,
        writable: bool,
        js_written: bool,
        backing: Option<ArrayBuffer>,
    }

    impl MappedSession {
        #[inline]
        pub(crate) const fn new(
            offset: BufferAddress,
            size: BufferAddress,
            writable: bool,
            mapped_at_creation: bool,
        ) -> Self {
            Self {
                offset,
                size,
                writable,
                js_written: initial_js_written(mapped_at_creation),
                backing: None,
            }
        }
    }

    #[derive(Default)]
    pub(crate) struct MapTracking {
        pub(crate) session: Option<MappedSession>,
        pub(crate) active_views: u32,
        pub(crate) active_ranges: Vec<(BufferAddress, BufferAddress, bool)>,
    }

    impl BufferInner {
        fn acquire_view(
            &self,
            req_start: BufferAddress,
            req_len: BufferAddress,
            want_mut: bool,
        ) -> Result<(Uint8Array, bool), MapRangeError> {
            if self.destroyed.get() {
                return Err(MapRangeError("buffer has been destroyed".into()));
            }
            let req_end = req_start
                .checked_add(req_len)
                .ok_or_else(|| MapRangeError("mapped range overflow".into()))?;
            let mut tracking = self.map.borrow_mut();
            let (map_start, map_end, writable, js_written, has_backing) = {
                let Some(session) = tracking.session.as_ref() else {
                    return Err(MapRangeError(
                        "tried to call get_mapped_range(_mut) on an unmapped buffer".into(),
                    ));
                };
                (
                    session.offset,
                    session.offset.saturating_add(session.size),
                    session.writable,
                    session.js_written,
                    session.backing.is_some(),
                )
            };
            validate_mapped_subrange(
                map_start,
                map_end,
                writable,
                req_start,
                req_end,
                want_mut,
                &tracking.active_ranges,
            )?;
            if !has_backing {
                let ab = self
                    .raw
                    .get_mapped_range_with_offset_and_size(
                        map_start as f64,
                        (map_end - map_start) as f64,
                    )
                    .map_err(|err| MapRangeError(js_error_message(&err)))?;
                if let Some(session) = tracking.session.as_mut() {
                    session.backing = Some(ab);
                }
            }
            let ab = tracking
                .session
                .as_ref()
                .and_then(|s| s.backing.as_ref())
                .ok_or_else(|| MapRangeError("missing mapped ArrayBuffer backing".into()))?;
            let rel_offset = u32::try_from(req_start - map_start)
                .map_err(|_| MapRangeError("mapped offset exceeds u32".into()))?;
            let byte_len = u32::try_from(req_len)
                .map_err(|_| MapRangeError("mapped length exceeds u32".into()))?;
            let view = Uint8Array::new_with_byte_offset_and_length(ab, rel_offset, byte_len);
            tracking.active_views = tracking.active_views.saturating_add(1);
            tracking.active_ranges.push((req_start, req_end, want_mut));
            Ok((view, needs_map_readback(want_mut, js_written)))
        }

        fn release_view(&self, range: (BufferAddress, BufferAddress), is_mut: bool, flushed: bool) {
            let mut tracking = self.map.borrow_mut();
            if flushed && let Some(session) = tracking.session.as_mut() {
                session.js_written = true;
            }
            tracking.active_views = tracking.active_views.saturating_sub(1);
            if let Some(pos) = tracking
                .active_ranges
                .iter()
                .position(|&(s, e, m)| s == range.0 && e == range.1 && m == is_mut)
            {
                tracking.active_ranges.swap_remove(pos);
            }
        }

        fn can_flush_mut(&self) -> bool {
            !self.destroyed.get() && self.map.borrow().session.as_ref().is_some_and(|s| s.writable)
        }
    }

    impl WebGpuBuffer {
        /// Copies `contents` directly into a freshly `mapped_at_creation` buffer's JS backing range
        /// without allocating an intermediate scratch `Vec<u8>`. Any trailing alignment padding
        /// stays zero-initialized as guaranteed by WebGPU `mappedAtCreation`.
        pub(crate) fn write_mapped_at_creation(&self, contents: &[u8]) -> Result<(), MapRangeError> {
            if contents.is_empty() {
                return Ok(());
            }
            let len = contents.len() as BufferAddress;
            let target = self.inner.acquire_view(0, len, true)?.0;
            target.copy_from(contents);
            self.inner.release_view((0, len), true, true);
            Ok(())
        }
    }

    pub(crate) fn clamp_buffer_range(
        bounds: impl RangeBounds<BufferAddress>,
        len: BufferAddress,
    ) -> (BufferAddress, BufferAddress) {
        let start = match bounds.start_bound() {
            Bound::Included(&b) => b,
            Bound::Excluded(&b) => b.saturating_add(1),
            Bound::Unbounded => 0,
        };
        let end = match bounds.end_bound() {
            Bound::Included(&b) => b.saturating_add(1),
            Bound::Excluded(&b) => b,
            Bound::Unbounded => len,
        };
        let s = start.min(len);
        let e = end.clamp(s, len);
        (s, e - s)
    }

    /// Borrowed byte subrange of a [`WebGpuBuffer`].
    #[derive(Clone, Copy, Debug)]
    pub struct WebGpuBufferSlice<'a> {
        buffer: &'a WebGpuBuffer,
        offset: BufferAddress,
        size: BufferAddress,
    }

    impl<'a> WebGpuBufferSlice<'a> {
        #[inline]
        pub(crate) const fn new(
            buffer: &'a WebGpuBuffer,
            offset: BufferAddress,
            size: BufferAddress,
        ) -> Self {
            Self { buffer, offset, size }
        }

        #[inline] #[must_use] pub fn buffer(&self) -> &'a WebGpuBuffer { self.buffer }
        #[inline] #[must_use] pub fn offset(&self) -> BufferAddress { self.offset }
        #[inline] #[must_use] pub fn size(&self) -> BufferSize {
            NonZeroU64::new(self.size).expect("BufferSlice size must be non-zero")
        }
        #[inline] #[must_use] pub fn byte_len(&self) -> BufferAddress { self.size }

        pub fn map_async(
            &self,
            mode: MapMode,
            callback: impl FnOnce(Result<(), BufferAsyncError>) + 'static,
        ) {
            let mode_bits = match mode { MapMode::Read => MAP_READ_BIT, MapMode::Write => MAP_WRITE_BIT };
            let promise = self.buffer.raw().map_async(mode_bits, self.offset as f64, self.size as f64);
            let inner = Rc::clone(&self.buffer.inner);
            let (offset, size, writable) = (self.offset, self.size, mode == MapMode::Write);
            spawn_local(async move {
                let outcome = match JsFuture::from(promise).await {
                    Ok(_) => {
                        if !inner.destroyed.get() {
                            inner.map.borrow_mut().session =
                                Some(MappedSession::new(offset, size, writable, false));
                        }
                        Ok(())
                    }
                    Err(_) => Err(BufferAsyncError),
                };
                callback(outcome);
            });
        }

        pub fn get_mapped_range(&self) -> Result<WebGpuBufferView, MapRangeError> {
            let u8_view = self.buffer.inner.acquire_view(self.offset, self.size, false)?.0;
            let len = u8_view.length() as usize;
            let mut data = vec![0u8; len];
            if len > 0 {
                u8_view.copy_to(&mut data);
            }
            Ok(WebGpuBufferView {
                buffer: self.buffer.clone(),
                range: (self.offset, self.offset.saturating_add(self.size)),
                data,
            })
        }

        pub fn get_mapped_range_mut(&self) -> Result<WebGpuBufferViewMut, MapRangeError> {
            let (u8_view, needs_readback) =
                self.buffer.inner.acquire_view(self.offset, self.size, true)?;
            let len = u8_view.length() as usize;
            let mut data = take_map_scratch(len);
            let read_from_js = needs_readback && len > 0;
            if read_from_js {
                u8_view.copy_to(&mut data);
            }
            Ok(WebGpuBufferViewMut {
                buffer: self.buffer.clone(),
                range: (self.offset, self.offset.saturating_add(self.size)),
                target: u8_view,
                data,
                dirty: DirtyRange::EMPTY,
                read_from_js,
            })
        }
    }

    /// Owned immutable host view over a mapped browser `GPUBuffer` range.
    #[derive(Debug)]
    pub struct WebGpuBufferView {
        buffer: WebGpuBuffer,
        range: (BufferAddress, BufferAddress),
        data: Vec<u8>,
    }

    impl Deref for WebGpuBufferView {
        type Target = [u8];
        #[inline] fn deref(&self) -> &[u8] { &self.data }
    }

    impl Drop for WebGpuBufferView {
        fn drop(&mut self) { self.buffer.inner.release_view(self.range, false, false); }
    }

    /// Owned mutable host view over a mapped browser `GPUBuffer` range; writes its dirty span back
    /// to JS on [`Drop`].
    #[derive(Debug)]
    pub struct WebGpuBufferViewMut {
        buffer: WebGpuBuffer,
        range: (BufferAddress, BufferAddress),
        target: Uint8Array,
        data: Vec<u8>,
        dirty: DirtyRange,
        read_from_js: bool,
    }

    impl WebGpuBufferViewMut {
        #[inline]
        pub fn slice<I: SliceIndex<[u8], Output = [u8]>>(&mut self, bounds: I) -> WriteOnly<'_, [u8]> {
            let base = self.data.as_ptr().addr();
            let sub = &mut self.data[bounds];
            self.dirty.mark_subslice(base, sub);
            WriteOnly::new(sub)
        }

        #[inline]
        pub fn copy_from_slice(&mut self, src: &[u8]) {
            self.data.copy_from_slice(src);
            self.dirty.mark_all(self.data.len());
        }
    }

    impl Deref for WebGpuBufferViewMut {
        type Target = [u8];
        #[inline] fn deref(&self) -> &[u8] { &self.data }
    }

    impl DerefMut for WebGpuBufferViewMut {
        #[inline]
        fn deref_mut(&mut self) -> &mut [u8] {
            self.dirty.mark_all(self.data.len());
            &mut self.data
        }
    }

    impl Drop for WebGpuBufferViewMut {
        fn drop(&mut self) {
            let data = core::mem::take(&mut self.data);
            let dirty = self.dirty.clamped_range(data.len());
            let mut flushed = false;
            if let Some((start, end)) = dirty
                && self.buffer.inner.can_flush_mut()
            {
                if start == 0 && end == data.len() {
                    self.target.copy_from(&data);
                    flushed = true;
                } else if let (Ok(begin), Ok(finish)) = (u32::try_from(start), u32::try_from(end)) {
                    self.target.subarray(begin, finish).copy_from(&data[start..end]);
                    flushed = true;
                }
            }
            self.buffer.inner.release_view(self.range, true, flushed);
            let zero_span = zero_span_for_recycle(data.len(), self.read_from_js, dirty);
            recycle_map_scratch(data, zero_span);
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) use wasm::{MapTracking, MappedSession, clear_map_scratch_pool};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) use wasm::clamp_buffer_range;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use wasm::{WebGpuBufferSlice, WebGpuBufferView, WebGpuBufferViewMut};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_range_tracks_empty_disjoint_subslice_and_full_spans() {
        let mut dirty = DirtyRange::EMPTY;
        assert_eq!(dirty.clamped_range(64), None);

        dirty.mark(8, 8);
        dirty.mark(12, 4);
        dirty.mark_all(0);
        assert_eq!(dirty.clamped_range(64), None);

        let buf = [0u8; 64];
        let base = buf.as_ptr().addr();
        dirty.mark_subslice(base, &buf[16..16]);
        assert_eq!(dirty.clamped_range(64), None);

        dirty.mark_subslice(base, &buf[24..32]);
        assert_eq!(dirty.clamped_range(64), Some((24, 32)));

        dirty.mark_subslice(base, &buf[48..=51]);
        assert_eq!(dirty.clamped_range(64), Some((24, 52)));

        dirty.mark(4, 10);
        assert_eq!(dirty.clamped_range(64), Some((4, 52)));
        assert_eq!(dirty.clamped_range(20), Some((4, 20)));
        assert_eq!(dirty.clamped_range(4), None);

        dirty.mark_all(64);
        assert_eq!(dirty.clamped_range(64), Some((0, 64)));
    }

    #[test]
    fn readback_and_recycle_zero_span_preserve_prior_writes_and_zero_invariant() {
        // mappedAtCreation: skips readback before first flush, reads back after first flush.
        assert!(!initial_js_written(true));
        assert!(!needs_map_readback(true, initial_js_written(true)));
        assert!(needs_map_readback(true, true));

        // MapMode::Write remap and MapMode::Read: always read back existing contents.
        assert!(initial_js_written(false));
        assert!(needs_map_readback(true, initial_js_written(false)));
        assert!(needs_map_readback(false, initial_js_written(false)));
        assert!(needs_map_readback(false, false));

        assert_eq!(zero_span_for_recycle(128, false, None), None);
        assert_eq!(zero_span_for_recycle(128, false, Some((8, 24))), Some((8, 24)));
        assert_eq!(zero_span_for_recycle(128, true, None), Some((0, 128)));
        assert_eq!(zero_span_for_recycle(128, true, Some((8, 24))), Some((0, 128)));
        assert_eq!(zero_span_for_recycle(0, true, None), None);

        // Simulate MapMode::Write remap over [1, 2, 3, 4] followed by DerefMut write of byte 0:
        // readback preserves [2, 3, 4], and recycle re-zeroes all 4 bytes for the next init map.
        let mut pool = MapScratchPool::new();
        let mut js_buf = [1u8, 2, 3, 4];
        let mut host = pool.take(js_buf.len());
        let read_from_js = needs_map_readback(true, initial_js_written(false));
        assert!(read_from_js);
        host.copy_from_slice(&js_buf);
        let mut dirty = DirtyRange::EMPTY;
        dirty.mark_all(host.len());
        host[0] = 9;
        let span = dirty.clamped_range(host.len());
        assert_eq!(span, Some((0, 4)));
        js_buf.copy_from_slice(&host);
        assert_eq!(js_buf, [9, 2, 3, 4]);
        pool.recycle(host, zero_span_for_recycle(4, read_from_js, span));

        // Simulate disjoint slice writes on a remapped buffer (gap bytes must stay intact).
        let mut host2 = pool.take(js_buf.len());
        host2.copy_from_slice(&js_buf);
        let base = host2.as_ptr().addr();
        let mut dirty2 = DirtyRange::EMPTY;
        dirty2.mark_subslice(base, &host2[0..1]);
        host2[0] = 5;
        dirty2.mark_subslice(base, &host2[3..4]);
        host2[3] = 7;
        let span2 = dirty2.clamped_range(host2.len());
        assert_eq!(span2, Some((0, 4)));
        js_buf.copy_from_slice(&host2);
        assert_eq!(js_buf, [5, 2, 3, 7]);
        pool.recycle(host2, zero_span_for_recycle(4, true, span2));

        // Next mappedAtCreation map reuses the pooled buffer and observes all zeros.
        let fresh = pool.take(4);
        assert_eq!(fresh, [0, 0, 0, 0]);
    }

    #[test]
    fn scratch_pool_reuses_best_fit_zeroes_dirty_span_and_avoids_oversized_hijack() {
        let mut pool = MapScratchPool::new();
        assert!(pool.take(0).is_empty());

        let mut big = pool.take(256);
        assert_eq!(big.len(), 256);
        assert!(big.iter().all(|&b| b == 0));
        big[10..20].fill(0xCD);
        let big_ptr = big.as_ptr();
        pool.recycle(big, Some((10, 20)));
        assert_eq!(pool.entries.len(), 1);
        assert_eq!(pool.total_bytes, 256);

        // Tiny request (>2x smaller than 256) must not hijack and truncate the 256-byte buffer.
        let tiny = pool.take(16);
        assert_ne!(tiny.as_ptr(), big_ptr);
        assert_eq!(pool.entries.len(), 1);

        // Exact-size request reuses the pooled buffer with the dirty span re-zeroed.
        let reused = pool.take(256);
        assert_eq!(reused.as_ptr(), big_ptr);
        assert!(reused.iter().all(|&b| b == 0));
        assert_eq!(pool.total_bytes, 0);

        // Within 2x ratio: recycle 256, rent 160, recycle, rent 240 -> still zeroed.
        pool.recycle(reused, None);
        let mut mid = pool.take(160);
        assert_eq!(mid.as_ptr(), big_ptr);
        mid[0] = 0x55;
        pool.recycle(mid, Some((0, 1)));
        let grown = pool.take(240);
        assert_eq!(grown.as_ptr(), big_ptr);
        assert_eq!(grown.len(), 240);
        assert!(grown.iter().all(|&b| b == 0));

        pool.recycle(tiny, None);
        pool.recycle(grown, None);
        let drained = pool.clear();
        assert_eq!(drained.len(), 2);
        assert_eq!(pool.entries.len(), 0);
        assert_eq!(pool.entries.capacity(), 0);
        assert_eq!(pool.total_bytes, 0);
    }

    #[test]
    fn scratch_pool_enforces_buffer_total_and_entry_caps() {
        let mut pool = MapScratchPool::new();

        pool.recycle(Vec::new(), None);
        assert_eq!(pool.entries.len(), 0);

        let a = Vec::with_capacity(MAX_MAP_SCRATCH_BUFFER_BYTES);
        let b = Vec::with_capacity(MAX_MAP_SCRATCH_BUFFER_BYTES);
        let (a_ptr, b_ptr) = (a.as_ptr(), b.as_ptr());
        pool.recycle(a, None);
        pool.recycle(b, None);
        assert_eq!(pool.entries.len(), 2);
        assert_eq!(pool.total_bytes, MAX_MAP_SCRATCH_TOTAL_BYTES);

        // Single buffer above MAX_MAP_SCRATCH_BUFFER_BYTES is dropped without evicting residents.
        pool.recycle(Vec::with_capacity(MAX_MAP_SCRATCH_BUFFER_BYTES + 1), None);
        assert_eq!(pool.entries.len(), 2);
        assert_eq!(pool.entries[0].as_ptr(), a_ptr);
        assert_eq!(pool.entries[1].as_ptr(), b_ptr);

        // Third max-sized buffer evicts the oldest entry (a) while keeping total_bytes capped.
        let c = Vec::with_capacity(MAX_MAP_SCRATCH_BUFFER_BYTES);
        let c_ptr = c.as_ptr();
        pool.recycle(c, None);
        assert_eq!(pool.entries.len(), 2);
        assert_eq!(pool.total_bytes, MAX_MAP_SCRATCH_TOTAL_BYTES);
        assert_eq!(pool.entries[0].as_ptr(), b_ptr);
        assert_eq!(pool.entries[1].as_ptr(), c_ptr);

        drop(pool.clear());
        for i in 0..(MAX_MAP_SCRATCH_ENTRIES + 4) {
            pool.recycle(vec![0u8; 32 + i], None);
        }
        assert_eq!(pool.entries.len(), MAX_MAP_SCRATCH_ENTRIES);
        assert_eq!(pool.entries[0].len(), 36);
        assert_eq!(
            pool.total_bytes,
            pool.entries.iter().map(Vec::capacity).sum::<usize>()
        );
    }
}
