//! Explicit `BufferMapState` state machine, generation-tagged map completions, and zero-remap
//! persistent readback/upload buffer mapping with RAII range-exclusivity guards.

#![allow(unsafe_code)]

use std::ops::{Deref, DerefMut, Range};
use std::ptr::NonNull;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use super::Dx12Error;
use super::sync::{Dx12SyncState, PendingMapCallback};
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

/// RAII read-only view into a persistently mapped `Dx12Buffer`.
/// Releases its reader range lease on `Drop` and prevents `unmap()` while live.
pub struct Dx12BufferView<'a> {
    _owner: &'a Dx12Buffer,
    ptr: NonNull<u8>,
    len: usize,
    range: Range<u64>,
    leases: Arc<Mutex<ActiveMapLeases>>,
}

/// Owned RAII read-only view into a persistently mapped `Dx12Buffer` (zero lifetime parameter).
pub struct Dx12OwnedBufferView {
    _owner: Dx12Buffer,
    ptr: NonNull<u8>,
    len: usize,
    range: Range<u64>,
    leases: Arc<Mutex<ActiveMapLeases>>,
}
// SAFETY: `_owner` pins the persistently mapped buffer and `leases` enforces read-only access.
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
        self.leases.lock().unwrap_or_else(|e| e.into_inner()).release_read(&self.range);
    }
}

/// Owned RAII exclusive mutable view into a persistently mapped `Dx12Buffer` (zero lifetime parameter).
pub struct Dx12OwnedBufferViewMut {
    _owner: Dx12Buffer,
    ptr: NonNull<u8>,
    len: usize,
    range: Range<u64>,
    leases: Arc<Mutex<ActiveMapLeases>>,
}
// SAFETY: `_owner` pins the persistently mapped buffer and `leases` enforces exclusive write access.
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
        self.leases.lock().unwrap_or_else(|e| e.into_inner()).release_write(&self.range);
    }
}

impl Deref for Dx12BufferView<'_> {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        // SAFETY: `self.ptr` points into `_owner`'s persistently mapped host-visible buffer,
        // `self.range` is exclusively leased against writers, and `unmap()` is blocked while live.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for Dx12BufferView<'_> {
    fn drop(&mut self) {
        self.leases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .release_read(&self.range);
    }
}

/// RAII exclusive mutable view into a persistently mapped `Dx12Buffer`.
/// Releases its writer range lease on `Drop` and prevents `unmap()` while live.
pub struct Dx12BufferViewMut<'a> {
    _owner: &'a Dx12Buffer,
    ptr: NonNull<u8>,
    len: usize,
    range: Range<u64>,
    leases: Arc<Mutex<ActiveMapLeases>>,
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
        self.leases
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .release_write(&self.range);
    }
}

/// Backwards-compatible aliases matching the initial M2-D exports.
pub type Dx12MappedRange<'a> = Dx12BufferView<'a>;
pub type Dx12MappedRangeMut<'a> = Dx12BufferViewMut<'a>;

type MapAsyncCb = Box<dyn FnOnce(Result<(), types::BufferAsyncError>) + Send>;
type PendingMapSlot = Arc<Mutex<Option<(u64, MapAsyncCb)>>>;

fn take_pending_map_cb(slot: &PendingMapSlot, expected_gen: u64) -> Option<MapAsyncCb> {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().is_some_and(|(stored_gen, _)| *stored_gen == expected_gen) {
        guard.take().map(|(_, cb)| cb)
    } else {
        None
    }
}

fn cancel_pending_map(
    st: &mut BufferMapState,
    pending_map_cb: &PendingMapSlot,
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
    pending_map_cb: &PendingMapSlot,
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
        let immediate = {
            let _submit_guard = self.sync.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
            let submission = self
                .sync
                .fence
                .last_submitted()
                .max(self.last_used_serial.load(Ordering::Acquire));
            self.schedule_map_deferred(mode, range, submission, callback)
        };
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
        let immediate = {
            let _submit_guard = self.sync.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
            let next_submission = self.sync.fence.last_submitted().saturating_add(1);
            self.schedule_map_deferred(mode, range, next_submission, callback)
        };
        if let Some(cb) = immediate {
            cb();
        }
    }

    /// Schedules a buffer map without invoking any immediate callback under caller locks;
    /// caller must hold `self.sync.submit_lock` and run any returned callback strictly outside it.
    pub(crate) fn schedule_map_deferred(
        &self,
        mode: types::MapMode,
        range: Range<u64>,
        submission: u64,
        callback: impl FnOnce(Result<(), types::BufferAsyncError>) + Send + 'static,
    ) -> Option<Box<dyn FnOnce() + Send>> {
        if self.mapped_ptr.is_none() || range.start > range.end || range.end > self.size() {
            return Some(Box::new(move || callback(Err(types::BufferAsyncError))));
        }
        let valid_usage = match mode {
            types::MapMode::Read => self.usage.contains(types::BufferUsages::MAP_READ),
            types::MapMode::Write => self.usage.contains(types::BufferUsages::MAP_WRITE),
        };
        if !valid_usage {
            return Some(Box::new(move || callback(Err(types::BufferAsyncError))));
        }
        let already_done = match self.sync.fence.reached(&self.sync.device) {
            None => return Some(Box::new(move || callback(Err(types::BufferAsyncError)))),
            Some(done) => done >= submission,
        };
        let generation = self.map_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let effective_sub = if already_done { 0 } else { submission };
        let mut awaiting = None;
        let mut stale_cb = None;
        let immediate: Option<Box<dyn FnOnce() + Send>> = {
            let mut st = self.map_state.lock().unwrap_or_else(|e| e.into_inner());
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
                    stale_cb = self
                        .pending_map_cb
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
            let map_state = Arc::clone(&self.map_state);
            let pending_map_cb = Arc::clone(&self.pending_map_cb);
            let sync: Arc<Dx12SyncState> = Arc::clone(&self.sync);
            sync.map_callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(PendingMapCallback {
                    submission: sub,
                    callback: Box::new(move |res| {
                        complete_pending_map(&map_state, &pending_map_cb, expected_gen, res.is_ok());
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
        Ok(Dx12BufferView { _owner: self, ptr, len, range, leases: Arc::clone(&self.map_leases) })
    }

    /// Acquires an RAII exclusive mutable view over `range`, rejecting overlap with any live view.
    pub fn get_mapped_range_mut(
        &self,
        range: Range<u64>,
    ) -> Result<Dx12BufferViewMut<'_>, types::MapRangeError> {
        let (ptr, len, range) = self.acquire_write_mapping(range)?;
        Ok(Dx12BufferViewMut { _owner: self, ptr, len, range, leases: Arc::clone(&self.map_leases) })
    }

    /// Transitions the buffer back to [`BufferMapState::Unmapped`], rejecting the call if any
    /// [`Dx12BufferView`] or [`Dx12BufferViewMut`] guard is still alive, and enqueues any
    /// `DEFAULT`-heap `mapped_at_creation` staging slice for GPU copy on the next submit.
    pub fn unmap(&self) -> Result<(), Dx12Error> {
        let (cancelled, dropped_staged) = {
            let _submit_guard = self.sync.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut st = self.map_state.lock().unwrap_or_else(|e| e.into_inner());
            let leases = self.map_leases.lock().unwrap_or_else(|e| e.into_inner());
            if !leases.is_empty() {
                return Err(Dx12Error::InvalidArgument(
                    "cannot unmap buffer while mapped range views are still alive".into(),
                ));
            }
            let cancelled = cancel_pending_map(&mut st, &self.pending_map_cb, BufferMapEvent::Unmap);
            let staged = self
                .creation_staging
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            let dropped_staged = if let Some(slice) = staged {
                if *st == BufferMapState::Destroyed {
                    Some(slice)
                } else {
                    let copy_len = slice.upload_ref.size;
                    self.sync.upload_ring.enqueue_staged_buffer_slice(slice, self.clone(), 0, copy_len);
                    None
                }
            } else {
                None
            };
            (cancelled, dropped_staged)
        };
        drop(dropped_staged);
        if let Some(cb) = cancelled {
            cb(Err(types::BufferAsyncError));
        }
        Ok(())
    }

    /// Transitions the buffer to [`BufferMapState::Destroyed`], drops any unqueued
    /// `mapped_at_creation` staging slice without enqueueing it to the upload ring (once no mapped
    /// range views are live), and immediately cancels any pending map callback outside all locks.
    pub(crate) fn destroy_buffer(&self) {
        let (cancelled, staged) = {
            let _submit_guard = self.sync.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut st = self.map_state.lock().unwrap_or_else(|e| e.into_inner());
            let leases = self.map_leases.lock().unwrap_or_else(|e| e.into_inner());
            let staged = leases
                .is_empty()
                .then(|| self.creation_staging.lock().unwrap_or_else(|e| e.into_inner()).take())
                .flatten();
            let cancelled =
                cancel_pending_map(&mut st, &self.pending_map_cb, BufferMapEvent::Destroy);
            (cancelled, staged)
        };
        drop(staged);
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
        Ok(Dx12OwnedBufferView {
            _owner: self.clone(),
            ptr,
            len,
            range,
            leases: Arc::clone(&self.map_leases),
        })
    }

    /// Owned counterpart of [`Self::get_mapped_range_mut`] with no lifetime parameter.
    pub fn get_mapped_range_mut_owned(
        &self,
        range: Range<u64>,
    ) -> Result<Dx12OwnedBufferViewMut, types::MapRangeError> {
        let (ptr, len, range) = self.acquire_write_mapping(range)?;
        Ok(Dx12OwnedBufferViewMut {
            _owner: self.clone(),
            ptr,
            len,
            range,
            leases: Arc::clone(&self.map_leases),
        })
    }

    /// Returns the current [`BufferMapState`].
    pub fn map_state(&self) -> BufferMapState {
        self.map_state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_map_state_machine_enforces_generation_matching() {
        let mut st = BufferMapState::Unmapped;
        assert_eq!(
            st.step(BufferMapEvent::RequestMap {
                mode: types::MapMode::Read,
                range: 0..64,
                submission: 3,
                generation: 1,
            }),
            BufferMapEffect::AwaitSubmission {
                submission: 3,
                generation: 1,
            }
        );
        // Cancel first map, then start a second map (generation 2).
        assert_eq!(st.step(BufferMapEvent::Unmap), BufferMapEffect::CompleteErr);
        assert_eq!(
            st.step(BufferMapEvent::RequestMap {
                mode: types::MapMode::Read,
                range: 0..64,
                submission: 4,
                generation: 2,
            }),
            BufferMapEffect::AwaitSubmission {
                submission: 4,
                generation: 2,
            }
        );
        // Stale generation-1 completion MUST be ignored and leave generation-2 pending!
        assert_eq!(
            st.step(BufferMapEvent::GpuComplete { generation: 1 }),
            BufferMapEffect::IgnoreStale
        );
        assert!(matches!(st, BufferMapState::PendingMap { generation: 2, .. }));
        // Matching generation-2 completion transitions to Mapped.
        assert_eq!(
            st.step(BufferMapEvent::GpuComplete { generation: 2 }),
            BufferMapEffect::CompleteOk
        );
        assert!(matches!(st, BufferMapState::Mapped { .. }));
    }

    #[test]
    fn unmap_and_destroy_immediately_cancel_pending_map_and_block_remapping() {
        let map_state = Mutex::new(BufferMapState::Unmapped);
        let pending_cb: PendingMapSlot = Arc::new(Mutex::new(None));
        let results = Arc::new(Mutex::new(Vec::<(u64, bool)>::new()));
        let make_cb = |tag: u64, log: &Arc<Mutex<Vec<(u64, bool)>>>| -> MapAsyncCb {
            let log = Arc::clone(log);
            Box::new(move |res| log.lock().unwrap().push((tag, res.is_ok())))
        };

        {
            let mut st = map_state.lock().unwrap();
            assert_eq!(
                st.step(BufferMapEvent::RequestMap {
                    mode: types::MapMode::Read,
                    range: 0..64,
                    submission: 1,
                    generation: 1,
                }),
                BufferMapEffect::AwaitSubmission { submission: 1, generation: 1 }
            );
            *pending_cb.lock().unwrap() = Some((1, make_cb(1, &results)));
        }
        let cancelled1 = {
            let mut st = map_state.lock().unwrap();
            cancel_pending_map(&mut st, &pending_cb, BufferMapEvent::Unmap)
        };
        assert_eq!(*map_state.lock().unwrap(), BufferMapState::Unmapped);
        cancelled1.expect("unmap must return pending callback")(Err(types::BufferAsyncError));
        assert_eq!(*results.lock().unwrap(), vec![(1, false)]);

        {
            let mut st = map_state.lock().unwrap();
            assert_eq!(
                st.step(BufferMapEvent::RequestMap {
                    mode: types::MapMode::Write,
                    range: 0..64,
                    submission: 2,
                    generation: 2,
                }),
                BufferMapEffect::AwaitSubmission { submission: 2, generation: 2 }
            );
            *pending_cb.lock().unwrap() = Some((2, make_cb(2, &results)));
        }
        complete_pending_map(&map_state, &pending_cb, 1, true);
        assert!(matches!(*map_state.lock().unwrap(), BufferMapState::PendingMap { generation: 2, .. }));
        assert_eq!(*results.lock().unwrap(), vec![(1, false)]);

        let cancelled2 = {
            let mut st = map_state.lock().unwrap();
            cancel_pending_map(&mut st, &pending_cb, BufferMapEvent::Destroy)
        };
        assert_eq!(*map_state.lock().unwrap(), BufferMapState::Destroyed);
        cancelled2.expect("destroy must return pending callback")(Err(types::BufferAsyncError));
        assert_eq!(*results.lock().unwrap(), vec![(1, false), (2, false)]);

        complete_pending_map(&map_state, &pending_cb, 2, true);
        assert_eq!(*map_state.lock().unwrap(), BufferMapState::Destroyed);
        assert_eq!(*results.lock().unwrap(), vec![(1, false), (2, false)]);

        let mut st = map_state.lock().unwrap();
        assert_eq!(
            st.step(BufferMapEvent::RequestMap {
                mode: types::MapMode::Read,
                range: 0..64,
                submission: 3,
                generation: 3,
            }),
            BufferMapEffect::CompleteErr
        );
        assert_eq!(*st, BufferMapState::Destroyed);
        assert!(cancel_pending_map(&mut st, &pending_cb, BufferMapEvent::Unmap).is_none());
        assert_eq!(*st, BufferMapState::Destroyed);
    }
}