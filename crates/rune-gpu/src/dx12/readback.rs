//! Explicit `BufferMapState` state machine, generation-tagged map completions, and zero-remap
//! persistent readback/upload buffer mapping with RAII range-exclusivity guards.

#![allow(unsafe_code)]

use std::ops::{Deref, DerefMut, Range};
use std::ptr::NonNull;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use super::Dx12Error;
use super::sync::PendingMapCallback;
use super::upload::{Dx12Buffer, UploadSlice};
use crate::types;

/// Tracks active CPU range views (`readers` and exclusive `writers`) on a mapped `Dx12Buffer`.
#[derive(Default)]
pub(crate) struct ActiveMapLeases {
    readers: Vec<Range<u64>>,
    writers: Vec<Range<u64>>,
}

impl ActiveMapLeases {
    fn overlaps(a: &Range<u64>, b: &Range<u64>) -> bool {
        a.start < b.end && b.start < a.end
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.readers.is_empty() && self.writers.is_empty()
    }

    fn acquire_read(&mut self, range: Range<u64>) -> bool {
        if self.writers.iter().any(|w| Self::overlaps(w, &range)) {
            return false;
        }
        self.readers.push(range);
        true
    }

    fn acquire_write(&mut self, range: Range<u64>) -> bool {
        if self.readers.iter().any(|r| Self::overlaps(r, &range))
            || self.writers.iter().any(|w| Self::overlaps(w, &range))
        {
            return false;
        }
        self.writers.push(range);
        true
    }

    fn release_read(&mut self, range: &Range<u64>) {
        if let Some(pos) = self.readers.iter().position(|r| r == range) {
            self.readers.swap_remove(pos);
        }
    }

    fn release_write(&mut self, range: &Range<u64>) {
        if let Some(pos) = self.writers.iter().position(|w| w == range) {
            self.writers.swap_remove(pos);
        }
    }
}

/// Explicit state machine governing CPU access to a host-visible `Dx12Buffer`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BufferMapState {
    /// Buffer is owned by the GPU (or idle) and not currently mapped to the CPU.
    Unmapped,
    /// `map_async` / `map_buffer_on_submit` was requested; awaiting GPU serial completion.
    PendingMap {
        mode: types::MapMode,
        range: Range<u64>,
        submission: u64,
        generation: u64,
    },
    /// Buffer is readable/writable on the CPU via `get_mapped_range` / `get_mapped_range_mut`.
    Mapped {
        mode: types::MapMode,
        range: Range<u64>,
    },
    /// Buffer was explicitly destroyed; future map requests fail cleanly.
    Destroyed,
}

/// Events driving [`BufferMapState`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BufferMapEvent {
    RequestMap {
        mode: types::MapMode,
        range: Range<u64>,
        submission: u64,
        generation: u64,
    },
    GpuComplete {
        generation: u64,
    },
    Unmap,
    Destroy,
    DeviceLost {
        generation: u64,
    },
}

/// Side effect produced by [`BufferMapState::step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BufferMapEffect {
    AwaitSubmission { submission: u64, generation: u64 },
    CompleteOk,
    CompleteErr,
    /// Callback belonged to a superseded/cancelled map generation and must be ignored.
    IgnoreStale,
    None,
}

impl BufferMapState {
    /// Pure transition function enforcing legal buffer-mapping states and generation matching.
    pub fn step(&mut self, event: BufferMapEvent) -> BufferMapEffect {
        match (self.clone(), event) {
            (
                Self::Unmapped,
                BufferMapEvent::RequestMap {
                    mode,
                    range,
                    submission,
                    generation,
                },
            ) => {
                if submission == 0 {
                    *self = Self::Mapped { mode, range };
                    BufferMapEffect::CompleteOk
                } else {
                    *self = Self::PendingMap {
                        mode,
                        range,
                        submission,
                        generation,
                    };
                    BufferMapEffect::AwaitSubmission {
                        submission,
                        generation,
                    }
                }
            }
            (_, BufferMapEvent::RequestMap { .. }) => BufferMapEffect::CompleteErr,
            (
                Self::PendingMap {
                    mode,
                    range,
                    generation: expected,
                    ..
                },
                BufferMapEvent::GpuComplete { generation },
            ) => {
                if generation != expected {
                    return BufferMapEffect::IgnoreStale;
                }
                *self = Self::Mapped { mode, range };
                BufferMapEffect::CompleteOk
            }
            (_, BufferMapEvent::GpuComplete { .. }) => BufferMapEffect::IgnoreStale,
            (Self::PendingMap { .. }, BufferMapEvent::Unmap) => {
                *self = Self::Unmapped;
                BufferMapEffect::CompleteErr
            }
            (Self::Mapped { .. }, BufferMapEvent::Unmap) => {
                *self = Self::Unmapped;
                BufferMapEffect::None
            }
            (Self::Unmapped | Self::Destroyed, BufferMapEvent::Unmap) => BufferMapEffect::None,
            (
                Self::PendingMap {
                    generation: expected, ..
                },
                BufferMapEvent::DeviceLost { generation },
            ) => {
                if generation != expected {
                    return BufferMapEffect::IgnoreStale;
                }
                *self = Self::Unmapped;
                BufferMapEffect::CompleteErr
            }
            (_, BufferMapEvent::DeviceLost { .. }) => BufferMapEffect::IgnoreStale,
            (Self::PendingMap { .. }, BufferMapEvent::Destroy) => {
                *self = Self::Destroyed;
                BufferMapEffect::CompleteErr
            }
            (_, BufferMapEvent::Destroy) => {
                *self = Self::Destroyed;
                BufferMapEffect::None
            }
        }
    }
}

/// Releases a single view lease and, if the buffer was destroyed while views were still live and
/// no leases remain, drops any deferred `creation_staging` slice strictly outside all locks.
fn release_view_lease(owner: &Dx12Buffer, range: &Range<u64>, is_write: bool) {
    let became_empty = {
        let mut leases = owner.map_leases.lock().unwrap_or_else(|e| e.into_inner());
        if is_write {
            leases.release_write(range);
        } else {
            leases.release_read(range);
        }
        leases.is_empty()
    };
    if !became_empty {
        return;
    }
    // Preserve global lock order (`map_state -> map_leases -> creation_staging`) and re-check
    // `map_leases.is_empty()` under `map_state` so a concurrent remap + destroy cannot drop a
    // staging slice still pinned by a newer view.
    let staged = {
        let st = owner.map_state.lock().unwrap_or_else(|e| e.into_inner());
        if *st == BufferMapState::Destroyed {
            let leases = owner.map_leases.lock().unwrap_or_else(|e| e.into_inner());
            leases
                .is_empty()
                .then(|| owner.creation_staging.lock().unwrap_or_else(|e| e.into_inner()).take())
                .flatten()
        } else {
            None
        }
    };
    drop(staged);
}

/// RAII read-only view into a persistently mapped `Dx12Buffer`.
/// Releases its reader range lease on `Drop` and prevents `unmap()` while live.
pub struct Dx12BufferView<'a> {
    owner: &'a Dx12Buffer,
    ptr: NonNull<u8>,
    len: usize,
    range: Range<u64>,
}

/// Owned RAII read-only view into a persistently mapped `Dx12Buffer` (zero lifetime parameter).
pub struct Dx12OwnedBufferView {
    owner: Dx12Buffer,
    ptr: NonNull<u8>,
    len: usize,
    range: Range<u64>,
}
// SAFETY: `owner` pins the persistently mapped buffer and `owner.map_leases` enforces read-only access.
unsafe impl Send for Dx12OwnedBufferView {}
impl Deref for Dx12OwnedBufferView {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: `self.ptr` is live and exclusively read-leased for `self.len` bytes.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}
impl Drop for Dx12OwnedBufferView {
    fn drop(&mut self) {
        release_view_lease(&self.owner, &self.range, false);
    }
}

/// Owned RAII exclusive mutable view into a persistently mapped `Dx12Buffer` (zero lifetime parameter).
pub struct Dx12OwnedBufferViewMut {
    owner: Dx12Buffer,
    ptr: NonNull<u8>,
    len: usize,
    range: Range<u64>,
}
// SAFETY: `owner` pins the persistently mapped buffer and `owner.map_leases` enforces exclusive write access.
unsafe impl Send for Dx12OwnedBufferViewMut {}
impl Deref for Dx12OwnedBufferViewMut {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: `self.ptr` is exclusively leased against all overlapping readers/writers.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}
impl DerefMut for Dx12OwnedBufferViewMut {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: `self.ptr` is exclusively leased and `unmap()` is blocked while live.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}
impl Drop for Dx12OwnedBufferViewMut {
    fn drop(&mut self) {
        release_view_lease(&self.owner, &self.range, true);
    }
}

impl Deref for Dx12BufferView<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: `self.ptr` points into `owner`'s persistently mapped host-visible buffer,
        // `self.range` is exclusively leased against writers, and `unmap()` is blocked while live.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for Dx12BufferView<'_> {
    fn drop(&mut self) {
        release_view_lease(self.owner, &self.range, false);
    }
}

/// RAII exclusive mutable view into a persistently mapped `Dx12Buffer`.
/// Releases its writer range lease on `Drop` and prevents `unmap()` while live.
pub struct Dx12BufferViewMut<'a> {
    owner: &'a Dx12Buffer,
    ptr: NonNull<u8>,
    len: usize,
    range: Range<u64>,
}

impl Deref for Dx12BufferViewMut<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: `self.ptr` is exclusively leased against all overlapping readers/writers.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl DerefMut for Dx12BufferViewMut<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        // SAFETY: `self.ptr` is exclusively leased against all overlapping readers/writers and
        // `unmap()` is blocked until `self` drops.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for Dx12BufferViewMut<'_> {
    fn drop(&mut self) {
        release_view_lease(self.owner, &self.range, true);
    }
}

/// Backwards-compatible aliases matching the initial M2-D exports.
pub type Dx12MappedRange<'a> = Dx12BufferView<'a>;
pub type Dx12MappedRangeMut<'a> = Dx12BufferViewMut<'a>;

type MapAsyncCb = Box<dyn FnOnce(Result<(), types::BufferAsyncError>) + Send>;
type PendingMapCb = Mutex<Option<(u64, MapAsyncCb)>>;
#[cfg(test)]
type PendingMapSlot = Arc<PendingMapCb>;

struct PendingMapState {
    state: Mutex<BufferMapState>,
    pending_cb: PendingMapCb,
}

enum BufferMapSlotRepr {
    Inline(Mutex<BufferMapState>),
    Shared(Arc<PendingMapState>),
}

/// Stores a buffer's [`BufferMapState`] inline for `DEFAULT` buffers (which cannot schedule
/// `map_async`) and inside a decoupled `Arc` for host-visible (`UPLOAD`/`READBACK`) buffers so
/// queued [`PendingMapCallback`] entries never retain `ID3D12Resource` or placed heap allocations.
pub(crate) struct BufferMapSlot(BufferMapSlotRepr);

impl BufferMapSlot {
    pub(crate) fn new(initial: BufferMapState, host_visible: bool) -> Self {
        if host_visible {
            Self(BufferMapSlotRepr::Shared(Arc::new(PendingMapState {
                state: Mutex::new(initial),
                pending_cb: Mutex::new(None),
            })))
        } else {
            Self(BufferMapSlotRepr::Inline(Mutex::new(initial)))
        }
    }

    #[inline]
    pub(crate) fn lock(&self) -> std::sync::LockResult<std::sync::MutexGuard<'_, BufferMapState>> {
        match &self.0 {
            BufferMapSlotRepr::Inline(m) => m.lock(),
            BufferMapSlotRepr::Shared(s) => s.state.lock(),
        }
    }

    #[inline]
    fn as_shared(&self) -> Option<&Arc<PendingMapState>> {
        match &self.0 {
            BufferMapSlotRepr::Inline(_) => None,
            BufferMapSlotRepr::Shared(s) => Some(s),
        }
    }

    fn cancel(&self, st: &mut BufferMapState, event: BufferMapEvent) -> Option<MapAsyncCb> {
        match &self.0 {
            BufferMapSlotRepr::Inline(_) => {
                let _ = st.step(event);
                None
            }
            BufferMapSlotRepr::Shared(s) => cancel_pending_map(st, &s.pending_cb, event),
        }
    }

    #[cfg(test)]
    pub(crate) fn is_shared(&self) -> bool {
        matches!(self.0, BufferMapSlotRepr::Shared(_))
    }
}

fn take_pending_map_cb(slot: &PendingMapCb, expected_gen: u64) -> Option<MapAsyncCb> {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().is_some_and(|(stored_gen, _)| *stored_gen == expected_gen) {
        guard.take().map(|(_, cb)| cb)
    } else {
        None
    }
}

fn cancel_pending_map(
    st: &mut BufferMapState,
    pending_map_cb: &PendingMapCb,
    event: BufferMapEvent,
) -> Option<MapAsyncCb> {
    let eff = st.step(event);
    (eff == BufferMapEffect::CompleteErr)
        .then(|| pending_map_cb.lock().unwrap_or_else(|e| e.into_inner()).take())
        .flatten()
        .map(|(_, cb)| cb)
}

fn complete_pending_map(
    map_state: &Mutex<BufferMapState>,
    pending_map_cb: &PendingMapCb,
    expected_gen: u64,
    ok: bool,
) {
    let ev = if ok {
        BufferMapEvent::GpuComplete { generation: expected_gen }
    } else {
        BufferMapEvent::DeviceLost { generation: expected_gen }
    };
    let (eff, cb) = {
        let mut st = map_state.lock().unwrap_or_else(|e| e.into_inner());
        let eff = st.step(ev);
        let cb = take_pending_map_cb(pending_map_cb, expected_gen);
        (eff, cb)
    };
    if let Some(callback) = cb {
        match eff {
            BufferMapEffect::CompleteOk => callback(Ok(())),
            BufferMapEffect::CompleteErr | BufferMapEffect::IgnoreStale => {
                callback(Err(types::BufferAsyncError));
            }
            BufferMapEffect::AwaitSubmission { .. } | BufferMapEffect::None => {}
        }
    }
}

impl Dx12Buffer {
    /// Requests asynchronous CPU mapping of `range` on this host-visible buffer (zero `Map` FFI).
    pub fn map_async(
        &self,
        mode: types::MapMode,
        range: Range<u64>,
        callback: impl FnOnce(Result<(), types::BufferAsyncError>) + Send + 'static,
    ) {
        let Ok(sync) = self.upgrade_sync() else {
            callback(Err(types::BufferAsyncError));
            return;
        };
        let immediate = {
            let _submit_guard = sync.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
            let submission = sync
                .fence
                .last_submitted()
                .max(self.last_used_serial.load(Ordering::Acquire));
            self.schedule_map_deferred(mode, range, submission, false, callback)
        };
        drop(sync);
        if let Some(cb) = immediate {
            cb();
        }
    }

    /// Schedules CPU mapping tied to the NEXT queue submission serial (`last_submitted + 1`).
    pub fn map_buffer_on_submit(
        &self,
        mode: types::MapMode,
        range: Range<u64>,
        callback: impl FnOnce(Result<(), types::BufferAsyncError>) + Send + 'static,
    ) {
        let Ok(sync) = self.upgrade_sync() else {
            callback(Err(types::BufferAsyncError));
            return;
        };
        let immediate = {
            let _submit_guard = sync.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
            let next_submission = sync.fence.last_submitted().saturating_add(1);
            self.schedule_map_deferred(mode, range, next_submission, false, callback)
        };
        drop(sync);
        if let Some(cb) = immediate {
            cb();
        }
    }

    /// Schedules a buffer map without invoking any immediate callback under caller locks;
    /// caller must hold the upgraded `Dx12SyncState::submit_lock` and run any returned callback
    /// strictly outside it.
    pub(crate) fn schedule_map_deferred(
        &self,
        mode: types::MapMode,
        range: Range<u64>,
        submission: u64,
        defer_ready: bool,
        callback: impl FnOnce(Result<(), types::BufferAsyncError>) + Send + 'static,
    ) -> Option<Box<dyn FnOnce() + Send>> {
        if self.mapped_ptr.is_none() || range.start > range.end || range.end > self.size() {
            return Some(Box::new(move || callback(Err(types::BufferAsyncError))));
        }
        let Some(map_slot) = self.map_state.as_shared() else {
            return Some(Box::new(move || callback(Err(types::BufferAsyncError))));
        };
        let valid_usage = match mode {
            types::MapMode::Read => self.usage.contains(types::BufferUsages::MAP_READ),
            types::MapMode::Write => self.usage.contains(types::BufferUsages::MAP_WRITE),
        };
        if !valid_usage {
            return Some(Box::new(move || callback(Err(types::BufferAsyncError))));
        }
        let Ok(sync) = self.upgrade_sync() else {
            return Some(Box::new(move || callback(Err(types::BufferAsyncError))));
        };
        let already_done = match sync.fence.reached(&sync.device) {
            None => return Some(Box::new(move || callback(Err(types::BufferAsyncError)))),
            Some(done) => done >= submission,
        };
        let generation = self.map_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let effective_sub = if already_done && !defer_ready { 0 } else { submission };
        let mut awaiting = None;
        let mut stale_cb = None;
        let immediate: Option<Box<dyn FnOnce() + Send>> = {
            let mut st = map_slot.state.lock().unwrap_or_else(|e| e.into_inner());
            match st.step(BufferMapEvent::RequestMap {
                mode,
                range,
                submission: effective_sub,
                generation,
            }) {
                BufferMapEffect::CompleteOk => Some(Box::new(move || callback(Ok(())))),
                BufferMapEffect::CompleteErr => {
                    Some(Box::new(move || callback(Err(types::BufferAsyncError))))
                }
                BufferMapEffect::AwaitSubmission {
                    submission: sub,
                    generation: expected_gen,
                } => {
                    stale_cb = map_slot
                        .pending_cb
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .replace((expected_gen, Box::new(callback)));
                    awaiting = Some((sub, expected_gen));
                    None
                }
                BufferMapEffect::IgnoreStale | BufferMapEffect::None => None,
            }
        };
        drop(stale_cb);
        if let Some((sub, expected_gen)) = awaiting {
            let map_slot = Arc::clone(map_slot);
            sync.push_map_callback(PendingMapCallback {
                submission: sub,
                callback: Box::new(move |res| {
                    complete_pending_map(
                        &map_slot.state,
                        &map_slot.pending_cb,
                        expected_gen,
                        res.is_ok(),
                    );
                    drop(map_slot);
                }),
            });
        }
        immediate
    }

    fn resolve_mapped_base_ptr(&self) -> Result<NonNull<u8>, types::MapRangeError> {
        if let Some(ptr) = self.mapped_ptr {
            return Ok(ptr);
        }
        self.creation_staging
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(UploadSlice::as_non_null)
            .ok_or_else(|| types::MapRangeError("buffer is not host-visible".into()))
    }

    /// Acquires an RAII read-only view over `range`, rejecting any overlap with live mutable views.
    fn acquire_read_mapping(
        &self,
        range: Range<u64>,
    ) -> Result<(NonNull<u8>, usize, Range<u64>), types::MapRangeError> {
        let st = self.map_state.lock().unwrap_or_else(|e| e.into_inner());
        let BufferMapState::Mapped { range: mapped, .. } = &*st else {
            return Err(types::MapRangeError("buffer is not currently mapped".into()));
        };
        if range.start < mapped.start || range.end > mapped.end || range.start > range.end {
            return Err(types::MapRangeError("requested range outside mapped region".into()));
        }
        let mut leases = self.map_leases.lock().unwrap_or_else(|e| e.into_inner());
        let base_ptr = self.resolve_mapped_base_ptr()?;
        if !leases.acquire_read(range.clone()) {
            return Err(types::MapRangeError(
                "requested read range overlaps an active mutable mapped view".into(),
            ));
        }
        let len = (range.end - range.start) as usize;
        // SAFETY: `range.start <= range.end <= self.size()` within persistently mapped `base_ptr`
        // or `creation_staging` (pinned while `leases` is non-empty).
        let ptr = unsafe { NonNull::new_unchecked(base_ptr.as_ptr().add(range.start as usize)) };
        Ok((ptr, len, range))
    }

    fn acquire_write_mapping(
        &self,
        range: Range<u64>,
    ) -> Result<(NonNull<u8>, usize, Range<u64>), types::MapRangeError> {
        let st = self.map_state.lock().unwrap_or_else(|e| e.into_inner());
        let BufferMapState::Mapped { mode, range: mapped } = &*st else {
            return Err(types::MapRangeError("buffer is not currently mapped".into()));
        };
        if *mode != types::MapMode::Write {
            return Err(types::MapRangeError("buffer is mapped read-only".into()));
        }
        if range.start < mapped.start || range.end > mapped.end || range.start > range.end {
            return Err(types::MapRangeError("requested range outside mapped region".into()));
        }
        let mut leases = self.map_leases.lock().unwrap_or_else(|e| e.into_inner());
        let base_ptr = self.resolve_mapped_base_ptr()?;
        if !leases.acquire_write(range.clone()) {
            return Err(types::MapRangeError(
                "requested mutable range overlaps an active mapped view".into(),
            ));
        }
        let len = (range.end - range.start) as usize;
        // SAFETY: `range.start <= range.end <= self.size()` within persistently mapped `base_ptr`
        // or `creation_staging` (pinned while `leases` is non-empty).
        let ptr = unsafe { NonNull::new_unchecked(base_ptr.as_ptr().add(range.start as usize)) };
        Ok((ptr, len, range))
    }

    pub fn get_mapped_range(
        &self,
        range: Range<u64>,
    ) -> Result<Dx12BufferView<'_>, types::MapRangeError> {
        let (ptr, len, range) = self.acquire_read_mapping(range)?;
        Ok(Dx12BufferView { owner: self, ptr, len, range })
    }

    /// Acquires an RAII exclusive mutable view over `range`, rejecting overlap with any live view.
    pub fn get_mapped_range_mut(
        &self,
        range: Range<u64>,
    ) -> Result<Dx12BufferViewMut<'_>, types::MapRangeError> {
        let (ptr, len, range) = self.acquire_write_mapping(range)?;
        Ok(Dx12BufferViewMut { owner: self, ptr, len, range })
    }

    /// Transitions the buffer back to [`BufferMapState::Unmapped`], rejecting the call if any
    /// [`Dx12BufferView`] or [`Dx12BufferViewMut`] guard is still alive, and enqueues any
    /// `DEFAULT`-heap `mapped_at_creation` staging slice for GPU copy on the next submit.
    pub fn unmap(&self) -> Result<(), Dx12Error> {
        let sync = self.upgrade_sync().ok();
        let (cancelled, dropped_staged) = {
            let _submit_guard =
                sync.as_ref().map(|s| s.submit_lock.lock().unwrap_or_else(|e| e.into_inner()));
            let mut st = self.map_state.lock().unwrap_or_else(|e| e.into_inner());
            let leases = self.map_leases.lock().unwrap_or_else(|e| e.into_inner());
            if !leases.is_empty() {
                return Err(Dx12Error::InvalidArgument(
                    "cannot unmap buffer while mapped range views are still alive".into(),
                ));
            }
            let cancelled = self.map_state.cancel(&mut st, BufferMapEvent::Unmap);
            let staged = self
                .creation_staging
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            let dropped_staged = if let Some(slice) = staged {
                if *st == BufferMapState::Destroyed {
                    Some(slice)
                } else if let Some(s) = sync.as_ref() {
                    let copy_len = slice.upload_ref.size;
                    s.upload_ring.enqueue_staged_buffer_slice(slice, self.clone(), 0, copy_len);
                    None
                } else {
                    Some(slice)
                }
            } else {
                None
            };
            (cancelled, dropped_staged)
        };
        drop(dropped_staged);
        drop(sync);
        if let Some(cb) = cancelled {
            cb(Err(types::BufferAsyncError));
        }
        Ok(())
    }

    /// Transitions the buffer to [`BufferMapState::Destroyed`], drops any unqueued
    /// `mapped_at_creation` staging slice without enqueueing it to the upload ring (once no mapped
    /// range views are live), and immediately cancels any pending map callback outside all locks.
    pub(crate) fn destroy_buffer(&self) {
        let sync = self.upgrade_sync().ok();
        let (cancelled, staged) = {
            let _submit_guard =
                sync.as_ref().map(|s| s.submit_lock.lock().unwrap_or_else(|e| e.into_inner()));
            let mut st = self.map_state.lock().unwrap_or_else(|e| e.into_inner());
            let leases = self.map_leases.lock().unwrap_or_else(|e| e.into_inner());
            let staged = leases
                .is_empty()
                .then(|| self.creation_staging.lock().unwrap_or_else(|e| e.into_inner()).take())
                .flatten();
            let cancelled = self.map_state.cancel(&mut st, BufferMapEvent::Destroy);
            (cancelled, staged)
        };
        drop(staged);
        drop(sync);
        if let Some(cb) = cancelled {
            cb(Err(types::BufferAsyncError));
        }
    }

    /// Owned counterpart of [`Self::get_mapped_range`] with no lifetime parameter.
    pub fn get_mapped_range_owned(
        &self,
        range: Range<u64>,
    ) -> Result<Dx12OwnedBufferView, types::MapRangeError> {
        let (ptr, len, range) = self.acquire_read_mapping(range)?;
        Ok(Dx12OwnedBufferView { owner: self.clone(), ptr, len, range })
    }

    /// Owned counterpart of [`Self::get_mapped_range_mut`] with no lifetime parameter.
    pub fn get_mapped_range_mut_owned(
        &self,
        range: Range<u64>,
    ) -> Result<Dx12OwnedBufferViewMut, types::MapRangeError> {
        let (ptr, len, range) = self.acquire_write_mapping(range)?;
        Ok(Dx12OwnedBufferViewMut { owner: self.clone(), ptr, len, range })
    }

    /// Returns the current [`BufferMapState`].
    pub fn map_state(&self) -> BufferMapState {
        self.map_state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[cfg(test)]
#[path = "readback_tests.rs"]
mod tests;
