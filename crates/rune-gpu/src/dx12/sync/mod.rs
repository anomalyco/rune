//! DX12 queue submission, atomic `submit_lock`, allocator pooling driven by
//! `AllocatorTrimState`, submit-time per-subresource barrier reconciliation, and safe teardown.

#![allow(unsafe_code)]

mod drain;
mod pool;
#[cfg(test)]
mod callback_tests;
#[cfg(test)]
mod pool_tests;
#[cfg(test)]
mod preamble_tests;

pub use drain::{DRAIN_MARKER_SLOTS, DrainTracker, Dx12Fence, RemovalFence};
use crate::retire::{CallbackRetireGuard, CallbackRetireTracker};

use std::collections::VecDeque;
use std::iter::Peekable;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_alloc::{SmallBuf, SmallBufIntoIter, SmallVec};

use crate::win_com::SendCom;
use crate::win_com::d3d12::*;

use self::pool::CommandPool;
use crate::dx12::command::{
    AllocatorTrimState, Dx12CommandBuffer, Dx12EncoderScratch, LazyInitShadow, SubmissionStats,
    build_lazy_init_preamble,
};
use crate::dx12::device::Dx12Device;
use crate::dx12::readback::{
    BufferMapState, MapAsyncCb, PendingMapState, complete_pending_map_state,
};
use crate::dx12::upload::{Dx12Buffer, Dx12Texture, UploadRing, UploadSlice, init_zero_buffer_if_needed};
use crate::dx12::{Dx12Error, borrow_command_list_temporarily, borrow_interface_temporarily};
use crate::error_hub::ErrorHub;
use crate::types;

const INLINE_USER_BUFFERS: usize = 4;
const INLINE_SUBMIT_BUFFERS: usize = 8;
const INLINE_CALLBACKS: usize = 4;
const INLINE_PREAMBLE_BARRIERS: usize = 12;

type SubmittedBuffers = SmallBuf<Dx12CommandBuffer, INLINE_SUBMIT_BUFFERS>;

pub(crate) fn ensure_buffer_submittable(
    buf: &Dx12Buffer,
    upcoming_serial: u64,
) -> Result<(), Dx12Error> {
    if !buf.map_state.is_mapped_or_pending() {
        return Ok(());
    }
    match *buf.map_state.lock().unwrap_or_else(|e| e.into_inner()) {
        BufferMapState::Mapped { .. } => Err(Dx12Error::InvalidArgument(
            "cannot submit command buffer referencing a mapped buffer".into(),
        )),
        BufferMapState::PendingMap { submission, .. } if submission < upcoming_serial => {
            Err(Dx12Error::InvalidArgument(
                "cannot submit command buffer referencing a buffer with an in-flight map_async"
                    .into(),
            ))
        }
        BufferMapState::PendingMap { .. }
        | BufferMapState::Unmapped
        | BufferMapState::Destroyed => Ok(()),
    }
}

pub(crate) struct PendingWorkCallback {
    pub submission: u64,
    pub callback: Box<dyn FnOnce() + Send>,
}

pub(crate) enum PendingMapKind {
    Buffer {
        slot: Arc<PendingMapState>,
        generation: u64,
    },
    Failed(MapAsyncCb),
    #[cfg(test)]
    Callback(MapAsyncCb),
}

pub(crate) struct PendingMapCallback {
    pub submission: u64,
    pub kind: PendingMapKind,
}

impl PendingMapCallback {
    fn invoke(self, res: Result<(), types::BufferAsyncError>) {
        match self.kind {
            PendingMapKind::Buffer { slot, generation } => {
                complete_pending_map_state(&slot, generation, res.is_ok());
            }
            PendingMapKind::Failed(cb) => cb(Err(types::BufferAsyncError)),
            #[cfg(test)]
            PendingMapKind::Callback(cb) => cb(res),
        }
    }
}

fn sort_by_submission<T, const N: usize>(buf: &mut SmallBuf<T, N>, key: fn(&T) -> u64) {
    if buf.len() < 2 {
        return;
    }
    if buf.len() <= N && !buf.spilled() {
        let mut out: SmallBuf<T, N> = SmallBuf::new();
        while !buf.is_empty() {
            let mut min_idx = 0;
            let mut min_key = key(&buf[0]);
            for i in 1..buf.len() {
                let k = key(&buf[i]);
                if k < min_key {
                    min_key = k;
                    min_idx = i;
                }
            }
            out.push(buf.remove(min_idx));
        }
        *buf = out;
        return;
    }
    rune_core::sort::sort_by_u64_key_stable(buf.make_mut_slice(), key);
}

/// Re-queues any un-invoked callbacks back into `sync` if a user callback unwinds mid-batch,
/// preventing deferred map completions (and the staging buffers they own) from being stranded.
/// On normal completion both queues are empty and `Drop` acquires zero callback mutexes.
struct PendingDrainGuard<'a> {
    sync: Option<&'a Dx12SyncState>,
    maps: Peekable<SmallBufIntoIter<PendingMapCallback, INLINE_CALLBACKS>>,
    work: Peekable<SmallBufIntoIter<PendingWorkCallback, INLINE_CALLBACKS>>,
    guard: Option<CallbackRetireGuard<'a>>,
}

impl Drop for PendingDrainGuard<'_> {
    fn drop(&mut self) {
        if let Some(sync) = self.sync {
            if self.maps.peek().is_some() {
                let mut mq = sync.map_callbacks.lock().unwrap_or_else(|e| e.into_inner());
                let before = mq.len();
                mq.extend(&mut self.maps);
                sync.pending_callbacks.fetch_add(mq.len() - before, Ordering::Release);
            }
            if self.work.peek().is_some() {
                let mut wq = sync.work_callbacks.lock().unwrap_or_else(|e| e.into_inner());
                let before = wq.len();
                wq.extend(&mut self.work);
                sync.pending_callbacks.fetch_add(wq.len() - before, Ordering::Release);
            }
        }
        drop(self.guard.take());
    }
}

pub(crate) struct ReapedCallbacks<'a> {
    sync: Option<&'a Dx12SyncState>,
    work: SmallBuf<PendingWorkCallback, INLINE_CALLBACKS>,
    maps: SmallBuf<PendingMapCallback, INLINE_CALLBACKS>,
    guard: Option<CallbackRetireGuard<'a>>,
}

impl ReapedCallbacks<'_> {
    /// Drops the retirement guard and `sync` back-reference while preserving the sorted callbacks;
    /// only valid under exclusive `&mut Dx12SyncState` ownership in `Drop`.
    fn into_untracked(self) -> ReapedCallbacks<'static> {
        ReapedCallbacks { sync: None, work: self.work, maps: self.maps, guard: None }
    }

    /// Runs callbacks in ascending submission order (map callbacks before work-done callbacks per
    /// submission), advancing the retirement tracker as each earlier submission drains. If a
    /// callback unwinds while `sync` is live, remaining callbacks are re-queued on drop.
    pub(crate) fn run(self) {
        let mut drain = PendingDrainGuard {
            sync: self.sync,
            maps: self.maps.into_iter().peekable(),
            work: self.work.into_iter().peekable(),
            guard: self.guard,
        };
        loop {
            let next = match (
                drain.maps.peek().map(|c| c.submission),
                drain.work.peek().map(|c| c.submission),
            ) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) | (None, Some(a)) => a,
                (None, None) => break,
            };
            if let Some(guard) = drain.guard.as_ref() {
                guard.advance_min_serial(next);
            }
            while drain.maps.peek().is_some_and(|c| c.submission == next) {
                if let Some(cb) = drain.maps.next() {
                    cb.invoke(Ok(()));
                }
            }
            while drain.work.peek().is_some_and(|c| c.submission == next) {
                if let Some(cb) = drain.work.next() {
                    (cb.callback)();
                }
            }
        }
        drop(drain);
    }
}

enum InlineWorkDone<'a, F> {
    Run(F, CallbackRetireGuard<'a>),
    Queued,
}

#[derive(Default)]
pub(crate) struct SubmitScratch {
    lazy_shadow: LazyInitShadow,
}

struct InFlightSubmission {
    serial: u64,
    buffers: SubmittedBuffers,
}

/// Shared synchronization state owned jointly by [`Dx12Device`] and [`Dx12Queue`].
pub struct Dx12SyncState {
    pub device: ID3D12Device,
    pub queue: ID3D12CommandQueue,
    pub fence: Dx12Fence,
    idle_fence: Dx12Fence,
    pub removal_fence: RemovalFence,
    pub drain: DrainTracker,
    pub upload_ring: Arc<UploadRing>,
    pub removed: Arc<AtomicBool>,
    pub(crate) error_hub: Arc<ErrorHub>,
    pub(crate) submit_lock: Mutex<SubmitScratch>,
    reap_lock: Mutex<()>,
    pub(crate) cmd_pool: CommandPool,
    in_flight: Mutex<VecDeque<InFlightSubmission>>,
    work_callbacks: Mutex<Vec<PendingWorkCallback>>,
    map_callbacks: Mutex<Vec<PendingMapCallback>>,
    /// Exact count of queued entries across `work_callbacks` and `map_callbacks` so
    /// `try_drain_completed_callbacks` skips all mutexes when no callbacks are pending.
    pending_callbacks: AtomicUsize,
    /// Highest fence serial whose staged map and work-done callbacks have both been registered
    /// under `submit_lock`. Normal draining caps callback dispatch here so concurrent submits or
    /// polls cannot fire a serial's work-done callback before its staged map callbacks exist.
    published_serial: AtomicU64,
    callback_retires: CallbackRetireTracker,
    #[cfg(all(test, not(feature = "test-gpu-noop")))]
    last_exec_list_count: AtomicUsize,
}

struct OpenPreamble {
    allocator: SendCom<ID3D12CommandAllocator>,
    trim_state: AllocatorTrimState,
    list: SendCom<ID3D12GraphicsCommandList>,
    scratch: Box<Dx12EncoderScratch>,
    commands: u32,
}

/// Lazily opened direct-queue preamble command list shared across contiguous submit-time stages
/// (`flush_staged_copies`, `build_lazy_init_preamble`, and `build_state_preamble`) ahead of the
/// next non-empty user command buffer.
///
/// Dropping an un-finished preamble returns its abandoned open list, backing allocator, and
/// cleared scratch buffer to [`CommandPool`].
pub(crate) struct PendingPreamble<'a> {
    sync: &'a Dx12SyncState,
    open: Option<OpenPreamble>,
}

impl<'a> PendingPreamble<'a> {
    #[inline]
    pub(crate) fn new(sync: &'a Dx12SyncState) -> Self {
        Self { sync, open: None }
    }

    /// Returns the open `(list, scratch)` pair, acquiring one command allocator/list pair and
    /// scratch buffer from [`CommandPool`] on first use.
    #[inline]
    pub(crate) fn get_or_open(
        &mut self,
        alloc_context: &'static str,
        list_context: &'static str,
    ) -> Result<(&ID3D12GraphicsCommandList, &mut Dx12EncoderScratch), Dx12Error> {
        if self.open.is_none() {
            let (allocator, trim_state, list) =
                self.sync.acquire_command_pair(alloc_context, list_context)?;
            let scratch = self.sync.cmd_pool.acquire_scratch();
            self.open = Some(OpenPreamble { allocator, trim_state, list, scratch, commands: 0 });
        }
        let open = self.open.as_mut().expect("preamble opened above");
        Ok((open.list.as_wrapper(), open.scratch.as_mut()))
    }

    #[inline]
    pub(crate) fn add_commands(&mut self, count: u32) {
        if let Some(open) = self.open.as_mut() {
            open.commands = open.commands.saturating_add(count);
        }
    }

    /// Records a WARP drain marker (when active), closes the open list once, and returns the
    /// finished command buffer, or `Ok(None)` when no stage opened a preamble.
    fn finish(&mut self) -> Result<Option<Dx12CommandBuffer>, Dx12Error> {
        let Some(OpenPreamble { allocator, trim_state, list, scratch, commands }) = self.open.take()
        else {
            return Ok(None);
        };
        let drain_marker = self.sync.drain.record(&list);
        // SAFETY: closing the exclusively owned open preamble command list prior to execution.
        if let Err(e) = unsafe { list.Close() } {
            drop(list);
            self.sync.release_allocator(allocator, trim_state, SubmissionStats::default());
            self.sync.cmd_pool.release_scratch(scratch);
            return Err(Dx12Error::from_win("Close(preamble)", &e));
        }
        Ok(Some(Dx12CommandBuffer {
            allocator: Some(allocator),
            trim_state: Some(trim_state),
            stats: SubmissionStats { lists: 1, commands },
            list: Some(list),
            drain_marker,
            scratch,
        }))
    }

    /// Closes and appends the open preamble into `submitted`, recording its index in `upload_idx`
    /// the first time a batch carrying staged uploads is flushed.
    fn finish_into(
        &mut self,
        submitted: &mut SubmittedBuffers,
        has_staged: bool,
        upload_idx: &mut Option<usize>,
    ) -> Result<(), Dx12Error> {
        if let Some(cb) = self.finish()? {
            if has_staged && upload_idx.is_none() {
                *upload_idx = Some(submitted.len());
            }
            submitted.push(cb);
        }
        Ok(())
    }
}

impl Drop for PendingPreamble<'_> {
    fn drop(&mut self) {
        if let Some(OpenPreamble { allocator, trim_state, list, scratch, .. }) = self.open.take() {
            self.sync.release_abandoned_open(list, allocator, trim_state);
            self.sync.cmd_pool.release_scratch(scratch);
        }
    }
}

impl Dx12SyncState {
    pub fn new(
        device: ID3D12Device,
        queue: ID3D12CommandQueue,
        vendor_id: u32,
        is_software: bool,
        upload_ring: Arc<UploadRing>,
        removed: Arc<AtomicBool>,
    ) -> Result<Self, Dx12Error> {
        let fence = Dx12Fence::new(&device, Arc::clone(&removed))?;
        let idle_fence = Dx12Fence::new(&device, Arc::clone(&removed))?;
        let removal_fence = RemovalFence::new(&device, Arc::clone(&removed))?;
        let drain = DrainTracker::new(&device, is_software, Arc::clone(&removed));
        let cmd_pool = CommandPool::new(vendor_id, Arc::clone(&removed));
        Ok(Self {
            device,
            queue,
            fence,
            idle_fence,
            removal_fence,
            drain,
            upload_ring,
            removed,
            error_hub: ErrorHub::new(),
            submit_lock: Mutex::new(SubmitScratch::default()),
            reap_lock: Mutex::new(()),
            cmd_pool,
            in_flight: Mutex::new(VecDeque::new()),
            work_callbacks: Mutex::new(Vec::new()),
            map_callbacks: Mutex::new(Vec::new()),
            pending_callbacks: AtomicUsize::new(0),
            published_serial: AtomicU64::new(0),
            callback_retires: CallbackRetireTracker::default(),
            #[cfg(all(test, not(feature = "test-gpu-noop")))]
            last_exec_list_count: AtomicUsize::new(0),
        })
    }

    #[cfg(all(test, not(feature = "test-gpu-noop")))]
    pub(crate) fn last_exec_list_count_for_test(&self) -> usize {
        self.last_exec_list_count.load(Ordering::Acquire)
    }

    pub(crate) fn register_trim_hooks(sync: &Arc<Self>) {
        pool::register_global_hooks(sync);
    }

    /// Drops idle pooled command handles and excess recycled upload slabs outside mutexes.
    pub(crate) fn trim_unused(&self) {
        self.cmd_pool.trim();
        self.upload_ring.trim();
    }

    pub(crate) fn acquire_allocator(
        &self,
        vendor_id: u32,
    ) -> Result<(SendCom<ID3D12CommandAllocator>, AllocatorTrimState), Dx12Error> {
        self.cmd_pool
            .acquire_allocator(&self.device, vendor_id, "CreateCommandAllocator")
    }

    pub(crate) fn acquire_command_list(
        &self,
        allocator: &ID3D12CommandAllocator,
    ) -> Result<SendCom<ID3D12GraphicsCommandList>, Dx12Error> {
        self.cmd_pool
            .acquire_command_list(&self.device, allocator, "CreateCommandList")
    }

    pub(crate) fn acquire_command_pair(
        &self,
        alloc_context: &'static str,
        list_context: &'static str,
    ) -> Result<
        (
            SendCom<ID3D12CommandAllocator>,
            AllocatorTrimState,
            SendCom<ID3D12GraphicsCommandList>,
        ),
        Dx12Error,
    > {
        self.cmd_pool
            .acquire_pair(&self.device, alloc_context, list_context)
    }

    pub(crate) fn release_allocator(
        &self,
        allocator: SendCom<ID3D12CommandAllocator>,
        trim_state: AllocatorTrimState,
        stats: SubmissionStats,
    ) {
        self.cmd_pool
            .release_allocator(&self.device, allocator, trim_state, stats);
    }

    pub(crate) fn release_abandoned_open(
        &self,
        list: SendCom<ID3D12GraphicsCommandList>,
        allocator: SendCom<ID3D12CommandAllocator>,
        trim_state: AllocatorTrimState,
    ) {
        self.cmd_pool
            .release_abandoned_open(&self.device, list, allocator, trim_state);
    }

    #[inline]
    pub(crate) fn has_pending_callbacks(&self) -> bool {
        self.pending_callbacks.load(Ordering::Acquire) > 0
    }

    fn has_pending_callbacks_le(&self, max_serial: u64) -> bool {
        if !self.has_pending_callbacks() {
            return false;
        }
        let has_map = self
            .map_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|c| c.submission <= max_serial);
        has_map
            || self
                .work_callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|c| c.submission <= max_serial)
    }

    /// Coherently checks under `reap_lock` whether any active callback batch or queued map/work
    /// callback covers `<= max_serial`. Checks `callback_retires` BEFORE the queues so a
    /// concurrent `PendingDrainGuard::drop` (which re-queues before releasing its retire guard)
    /// cannot slip between the two observations.
    pub(crate) fn has_pending_or_active_callbacks_le(&self, max_serial: u64) -> bool {
        let _reap_guard = self.reap_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.callback_retires.has_active_le(max_serial)
            || self.has_pending_callbacks_le(max_serial)
    }

    #[inline]
    pub(crate) fn published_serial(&self) -> u64 {
        self.published_serial.load(Ordering::Acquire)
    }

    /// Claims the single-dispatcher slot to run `callback` inline only when no callback batch is
    /// active on any thread and no map or work-done callback with `<= target` is queued; otherwise
    /// queues `callback` at `target` while still holding `reap_lock`.
    fn try_take_inline_work_done<F: FnOnce() + Send + 'static>(
        &self,
        target: u64,
        callback: F,
    ) -> InlineWorkDone<'_, F> {
        // Hold `reap_lock` so a concurrent `reap_completed_inner` cannot sit between popping a
        // callback and calling `callback_retires.begin()`. Check `callback_retires` BEFORE the
        // queues so a concurrent `PendingDrainGuard::drop` cannot slip between the two checks.
        let _reap_guard = self.reap_lock.lock().unwrap_or_else(|e| e.into_inner());
        let active = self.callback_retires.has_any_active();
        let has_map = !active
            && self.has_pending_callbacks()
            && self
                .map_callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .any(|c| c.submission <= target);
        if !active && !has_map {
            let mut wq = self.work_callbacks.lock().unwrap_or_else(|e| e.into_inner());
            if !wq.iter().any(|c| c.submission <= target) {
                let guard = self.callback_retires.begin(target);
                return InlineWorkDone::Run(callback, guard);
            }
            wq.push(PendingWorkCallback { submission: target, callback: Box::new(callback) });
            self.pending_callbacks.fetch_add(1, Ordering::Release);
            return InlineWorkDone::Queued;
        }
        // Enqueue while still holding `_reap_guard` (lock order: `reap_lock` -> `work_callbacks`)
        // so a finishing dispatcher cannot complete its check under `reap_lock` in the gap.
        self.push_work_callback(PendingWorkCallback {
            submission: target,
            callback: Box::new(callback),
        });
        drop(_reap_guard);
        InlineWorkDone::Queued
    }

    pub(crate) fn push_work_callback(&self, cb: PendingWorkCallback) {
        let mut q = self.work_callbacks.lock().unwrap_or_else(|e| e.into_inner());
        q.push(cb);
        self.pending_callbacks.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn push_map_callback(&self, cb: PendingMapCallback) {
        let mut q = self.map_callbacks.lock().unwrap_or_else(|e| e.into_inner());
        q.push(cb);
        self.pending_callbacks.fetch_add(1, Ordering::Release);
    }

    /// Reaps completed submissions and dispatches ready map and work-done callbacks strictly
    /// outside internal locks whenever at least one callback is pending. Returns `true` when it
    /// polled the fence and reaped (covering command buffers and upload slabs as well), or
    /// `false` without locking `reap_lock` or either callback queue when empty or removed.
    pub(crate) fn try_drain_completed_callbacks(&self) -> bool {
        if !self.has_pending_callbacks() || self.removed.load(Ordering::Acquire) {
            return false;
        }
        let Some(done) = self.fence.reached(&self.device) else {
            return false;
        };
        self.reap_and_run_published_callbacks(done);
        true
    }

    /// Opportunistically recycles completed command buffers and upload slabs when either idle pool
    /// is empty, without invoking user work-done or map callbacks. Must be called outside
    /// `submit_lock` and `reap_lock`.
    pub(crate) fn try_reap_idle_buffers(&self) {
        if self.removed.load(Ordering::Acquire) {
            self.cmd_pool.trim();
            return;
        }
        if !self.cmd_pool.needs_reap() {
            return;
        }
        let Some(front_serial) = self
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .front()
            .map(|s| s.serial)
        else {
            return;
        };
        if let Some(done) = self.fence.reached(&self.device)
            && done >= front_serial
        {
            let reap_guard = self.reap_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.reap_completed_buffers_locked(&reap_guard, done);
        }
    }

    fn reap_completed_buffers_locked(
        &self,
        _reap_guard: &std::sync::MutexGuard<'_, ()>,
        completed: u64,
    ) {
        let mut retired_buffers: SmallBuf<SubmittedBuffers, 4> = SmallBuf::new();
        {
            let mut q = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            while q.front().is_some_and(|s| s.serial <= completed) {
                if let Some(sub) = q.pop_front() {
                    retired_buffers.push(sub.buffers);
                }
            }
        }
        if self.removed.load(Ordering::Acquire) {
            self.cmd_pool.trim();
        }
        for batch in retired_buffers {
            for mut cb in batch {
                // Recycle closed command list & drop retained GPU dependencies before resetting
                // the allocator and before releasing `reap_lock` so concurrent `configure` sees
                // dropped backbuffer refs.
                if let Some(list) = cb.list.take() {
                    self.cmd_pool.release_command_list(list);
                }
                self.cmd_pool.release_scratch(cb.scratch);
                if let (Some(alloc), Some(trim)) = (cb.allocator.take(), cb.trim_state.take()) {
                    self.cmd_pool.release_allocator(&self.device, alloc, trim, cb.stats);
                }
            }
        }
        self.upload_ring.retire_up_to(completed);
    }

    fn reap_completed_inner(
        &self,
        buffer_completed: u64,
        callback_completed: u64,
    ) -> ReapedCallbacks<'_> {
        // Lock order: never acquire `submit_lock` or run user callbacks while holding `reap_lock`.
        let reap_guard = self.reap_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.reap_completed_buffers_locked(&reap_guard, buffer_completed);
        // Single-dispatcher serialization: at most one thread executes callbacks at a time,
        // preventing cross-thread callback deadlocks and stopping a recursive submit/drain inside
        // map 1 from executing a newly queued work callback ahead of map 2 in the same batch.
        if !self.has_pending_callbacks() || self.callback_retires.has_any_active() {
            return ReapedCallbacks {
                sync: None,
                work: SmallBuf::new(),
                maps: SmallBuf::new(),
                guard: None,
            };
        }

        let mut work: SmallBuf<PendingWorkCallback, INLINE_CALLBACKS> = SmallBuf::new();
        {
            let mut cbs = self.work_callbacks.lock().unwrap_or_else(|e| e.into_inner());
            let mut i = 0;
            while i < cbs.len() {
                if cbs[i].submission <= callback_completed { work.push(cbs.swap_remove(i)); } else { i += 1; }
            }
            if !work.is_empty() {
                self.pending_callbacks.fetch_sub(work.len(), Ordering::AcqRel);
            }
        }
        let mut maps: SmallBuf<PendingMapCallback, INLINE_CALLBACKS> = SmallBuf::new();
        if self.has_pending_callbacks() {
            let mut cbs = self.map_callbacks.lock().unwrap_or_else(|e| e.into_inner());
            let mut i = 0;
            while i < cbs.len() {
                if cbs[i].submission <= callback_completed { maps.push(cbs.swap_remove(i)); } else { i += 1; }
            }
            if !maps.is_empty() {
                self.pending_callbacks.fetch_sub(maps.len(), Ordering::AcqRel);
            }
        }
        sort_by_submission(&mut maps, |c| c.submission);
        sort_by_submission(&mut work, |c| c.submission);
        let min_serial = maps.first().map(|c| c.submission).into_iter().chain(work.first().map(|c| c.submission)).min();
        let guard = min_serial.map(|s| self.callback_retires.begin(s));
        ReapedCallbacks { sync: Some(self), work, maps, guard }
    }

    /// Reaps completed submissions, recycles lists and allocators via `CommandPool`, retires
    /// upload slabs, and returns callbacks ready to run strictly OUTSIDE all internal locks.
    pub(crate) fn reap_completed(&self, completed: u64) -> ReapedCallbacks<'_> {
        self.reap_completed_inner(completed, completed)
    }

    pub(crate) fn fail_pending_maps_on_loss(&self) -> Vec<PendingMapCallback> {
        self.cmd_pool.trim();
        let mut cbs = self.map_callbacks.lock().unwrap_or_else(|e| e.into_inner());
        if !cbs.is_empty() {
            self.pending_callbacks.fetch_sub(cbs.len(), Ordering::AcqRel);
        }
        std::mem::take(&mut *cbs)
    }

    /// Reaps completed submissions through `completed` and runs their callbacks outside `reap_lock`
    /// (unbounded by `published_serial`, for teardown, device-loss, and unproven-drain paths).
    pub(crate) fn reap_and_run_callbacks(&self, completed: u64) {
        self.reap_completed(completed).run();
    }

    fn reap_and_run_published_once(&self, completed: u64) -> (u64, bool) {
        let published = self.published_serial();
        let reaped = self.reap_completed_inner(completed, completed.min(published));
        let ran_any = !reaped.maps.is_empty() || !reaped.work.is_empty();
        if ran_any {
            reaped.run();
        }
        (published, ran_any)
    }

    /// Reaps completed buffers through `completed` and runs ready callbacks through
    /// `completed.min(published_serial)` outside `reap_lock`, performing a bounded follow-up drain
    /// so callbacks queued reentrantly during a batch run right after its retire guard drops.
    pub(crate) fn reap_and_run_published_callbacks(&self, completed: u64) -> u64 {
        let (mut published, mut ran_any) = self.reap_and_run_published_once(completed);
        let mut done = completed;
        for _ in 0..7 {
            if !ran_any || self.removed.load(Ordering::Acquire) || !self.has_pending_callbacks() {
                break;
            }
            let Some(now_done) = self.fence.reached(&self.device) else {
                break;
            };
            done = done.max(now_done);
            (published, ran_any) = self.reap_and_run_published_once(done);
        }
        published
    }

    /// Drives `Dx12Device::poll`'s callback drain and optional `PollType::Wait` loop. Returns
    /// `Ok(None)` on device removal (after failing pending map callbacks), `Ok(Some((completed,
    /// published)))` once done, or `Err(Timeout)` if `deadline` expires.
    pub(crate) fn drain_for_poll(
        &self,
        mut completed: u64,
        wait_target: Option<u64>,
        deadline: Option<rune_core::time::Instant>,
    ) -> Result<Option<(u64, u64)>, types::PollError> {
        loop {
            if self.removed.load(Ordering::Acquire) {
                self.fail_and_run_pending_maps_on_loss();
                return Ok(None);
            }
            let published = self.reap_and_run_published_callbacks(completed);
            let Some(target) = wait_target else {
                return Ok(Some((completed, published)));
            };
            if target == 0 || self.callback_retires.has_active_on_current_thread() {
                return Ok(Some((completed, published)));
            }
            // If callbacks `<= target` are pending while an active batch at any serial (even
            // `> target`) holds the single-dispatcher slot, wait for that batch (`u64::MAX`).
            let cb_cap_now = completed.min(published).min(target);
            let wait_serial = if self.has_pending_callbacks_le(cb_cap_now)
                && self.callback_retires.has_any_active()
            {
                u64::MAX
            } else {
                target
            };
            if !self.callback_retires.wait(wait_serial, deadline) {
                return Err(types::PollError::Timeout);
            }
            let Some(now_done) = self.fence.reached(&self.device) else {
                self.fail_and_run_pending_maps_on_loss();
                return Ok(None);
            };
            completed = completed.max(now_done);
            let cb_cap = completed.min(self.published_serial()).min(target);
            if !self.has_pending_or_active_callbacks_le(cb_cap) {
                return Ok(Some((completed, published)));
            }
            if deadline.is_some_and(|end| rune_core::time::now() >= end) {
                return Err(types::PollError::Timeout);
            }
        }
    }

    /// Drains and fails all pending buffer-map callbacks on device loss outside internal locks.
    pub(crate) fn fail_and_run_pending_maps_on_loss(&self) {
        for cb in self.fail_pending_maps_on_loss() {
            cb.invoke(Err(types::BufferAsyncError));
        }
    }

    /// Signals a fresh value on the dedicated `idle_fence` and blocks until the GPU reaches it,
    /// fencing queue-ordered work outside `Dx12Queue::submit` (such as `Present1`) without
    /// advancing `self.fence` serials reserved for `map_buffer_on_submit`.
    ///
    /// Returns the highest `self.fence` submission serial queued before the idle signal.
    pub(crate) fn wait_for_queue_idle(&self) -> Result<u64, Dx12Error> {
        let (submitted, idle_serial) = {
            let submit_guard = self.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
            if self.removal_fence.is_removed(&self.device) {
                return Err(Dx12Error::DeviceLost("wait_for_queue_idle on removed device".into()));
            }
            let submitted = self.fence.last_submitted();
            let idle_serial = self.idle_fence.next_serial();
            // SAFETY: `self.queue` and `self.idle_fence.raw` are live COM objects; `submit_lock`
            // orders `Signal` after prior submits and keeps `idle_fence` strictly monotonic.
            if let Err(err) = unsafe { self.queue.Signal(&self.idle_fence.raw, idle_serial) } {
                let e = Dx12Error::from_win("ID3D12CommandQueue::Signal(idle)", &err);
                let lost = e.is_device_lost();
                if lost {
                    self.removed.store(true, Ordering::Release);
                }
                drop(submit_guard);
                if lost {
                    self.drain.drain_on_removed();
                }
                return Err(e);
            }
            (submitted, idle_serial)
        };
        let _ = self.idle_fence.wait(&self.device, idle_serial, None)?;
        Ok(submitted)
    }

    fn drain_removed_and_reap(&self) {
        self.removed.store(true, Ordering::Release);
        self.cmd_pool.trim();
        self.upload_ring.release_zero_buffer();
        self.drain.drain_on_removed();
        self.reap_and_run_callbacks(self.fence.completed());
        self.fail_and_run_pending_maps_on_loss();
    }

    /// Waits for queue idle, reaps completed submissions, and dispatches ready callbacks strictly
    /// outside internal locks. Returns `Ok(())` when completion is proven or the device is lost;
    /// on a non-device-loss failure where GPU completion is unproven, reaps strictly through the
    /// hardware-proven completed serial and invokes `on_unproven` BEFORE running any user callback
    /// so callers can leak potentially live resources before a panic can unwind and drop them.
    pub(crate) fn drain_idle_and_reap(&self, on_unproven: impl FnOnce()) -> Result<(), Dx12Error> {
        match self.wait_for_queue_idle() {
            Ok(_) => match self.fence.reached(&self.device) {
                Some(done) => {
                    self.reap_and_run_published_callbacks(done);
                    Ok(())
                }
                None => {
                    self.drain_removed_and_reap();
                    Ok(())
                }
            },
            Err(err) if err.is_device_lost() => {
                self.drain_removed_and_reap();
                Ok(())
            }
            Err(err) => {
                let done = self.fence.reached(&self.device).unwrap_or_else(|| self.fence.completed());
                let reaped = self.reap_completed(done);
                if self.removed.load(Ordering::Acquire) {
                    self.drain.drain_on_removed();
                    reaped.run();
                    self.fail_and_run_pending_maps_on_loss();
                    return Ok(());
                }
                on_unproven();
                reaped.run();
                Err(err)
            }
        }
    }

}

/// Reconciles a command buffer's recorded local subresource states against committed shared
/// resource states, appending one batched transition `ResourceBarrier` to `preamble` when any
/// resource needs reconciliation and advancing shared resource states to the command buffer's
/// final states.
fn build_state_preamble(
    cb: &Dx12CommandBuffer,
    preamble: &mut PendingPreamble<'_>,
    lazy_shadow: &mut LazyInitShadow,
) -> Result<(), Dx12Error> {
    let mut transitions: SmallBuf<
        (&ID3D12Resource, u32, D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES),
        INLINE_PREAMBLE_BARRIERS,
    > = SmallBuf::new();
    let mut retained_tex: SmallVec<usize, INLINE_PREAMBLE_BARRIERS> = SmallVec::new();
    let mut retained_buf: SmallVec<usize, INLINE_PREAMBLE_BARRIERS> = SmallVec::new();

    for (rec_idx, rec) in cb.scratch.initial_tex_states.iter().enumerate() {
        let mut shared = rec
            .texture
            .subresource_states
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        debug_assert_eq!(shared.len(), rec.subs.len());
        let mut any_needed = false;
        let mut saved = false;
        for (sub_idx, opt_pair) in rec.subs.iter().enumerate() {
            let Some((first_needed, final_state)) = *opt_pair else { continue };
            let Some(&cur) = shared.get(sub_idx) else { continue };
            if cur != first_needed {
                transitions.push((&rec.texture.resource, sub_idx as u32, cur, first_needed));
                any_needed = true;
            }
            if cur != final_state {
                if !saved {
                    lazy_shadow.save_tex_state_snapshot(&rec.texture, &shared);
                    saved = true;
                }
                shared[sub_idx] = final_state;
            }
        }
        drop(shared);
        if any_needed {
            retained_tex.push(rec_idx);
        }
    }

    for (rec_idx, rec) in cb.scratch.initial_buf_states.iter().enumerate() {
        let (any_needed, cur) = {
            let mut shared = rec.buffer.state.lock().unwrap_or_else(|e| e.into_inner());
            let cur = *shared;
            if cur != rec.final_state {
                lazy_shadow.save_buf_state_snapshot(&rec.buffer, cur);
                *shared = rec.final_state;
            }
            (cur != rec.first_needed, cur)
        };
        if any_needed {
            transitions.push((
                &rec.buffer.resource,
                D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                cur,
                rec.first_needed,
            ));
            retained_buf.push(rec_idx);
        }
    }

    if transitions.is_empty() {
        return Ok(());
    }
    let cmd_count = transitions.len() as u32;
    let (list, scratch) = preamble.get_or_open(
        "CreateCommandAllocator(preamble)",
        "CreateCommandList(preamble)",
    )?;
    for &idx in retained_tex.as_slice() {
        scratch.retained.textures.push(cb.scratch.initial_tex_states[idx].texture.clone());
    }
    for &idx in retained_buf.as_slice() {
        scratch.retained.buffers.push(cb.scratch.initial_buf_states[idx].buffer.clone());
    }
    scratch.raw_barriers.clear();
    scratch.raw_barriers.reserve(transitions.len());
    for &(res, sub, before, after) in transitions.iter() {
        scratch.raw_barriers.push(D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: `res` borrows from `cb.scratch` and `scratch.retained` keeps it live
                    // through `ResourceBarrier`; `raw_barriers` is cleared immediately after.
                    pResource: unsafe { borrow_interface_temporarily(res) },
                    Subresource: sub,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        });
    }
    // SAFETY: valid preamble transition barrier batch on open list; all borrowed resources stay
    // live in `cb.scratch` and `scratch.retained` through the synchronous call.
    unsafe { list.ResourceBarrier(&scratch.raw_barriers) };
    scratch.raw_barriers.clear();
    preamble.add_commands(cmd_count);
    Ok(())
}

impl Drop for Dx12SyncState {
    fn drop(&mut self) {
        if self.removed.load(Ordering::Acquire) {
            self.drain_removed_and_reap();
            return;
        }
        match self.wait_for_queue_idle() {
            Ok(_) => {
                self.reap_and_run_callbacks(self.fence.last_submitted());
                // Fail any `map_buffer_on_submit` callbacks queued for `> last_submitted` that
                // never received a subsequent submission before teardown.
                self.fail_and_run_pending_maps_on_loss();
            }
            Err(err) => {
                // Reap strictly through the hardware-proven completed serial, never `last_submitted`.
                let done = self.fence.reached(&self.device).unwrap_or_else(|| self.fence.completed());
                let reaped = self.reap_completed(done).into_untracked();
                if err.is_device_lost() || self.removed.load(Ordering::Acquire) {
                    self.removed.store(true, Ordering::Release);
                    self.drain.drain_on_removed();
                    reaped.run();
                    self.fail_and_run_pending_maps_on_loss();
                } else {
                    // GPU completion is unproven: leak the WARP drain-marker buffer and detach and
                    // forget remaining submissions BEFORE dropping or invoking any user callback so
                    // unwinding cannot unmap or release potentially live GPU resources.
                    self.drain.leak_marker();
                    let mut remaining = std::mem::take(
                        &mut *self.in_flight.lock().unwrap_or_else(|e| e.into_inner()),
                    );
                    let (mut staged_work, mut staged_maps) = (Vec::new(), Vec::new());
                    for sub in &mut remaining {
                        for cb in &mut sub.buffers {
                            staged_work.append(&mut cb.scratch.pending_work_done);
                            staged_maps.append(&mut cb.scratch.pending_maps);
                        }
                    }
                    std::mem::forget(remaining);
                    drop((staged_work, staged_maps));
                    let work: Vec<_> = {
                        let mut cbs = self
                            .work_callbacks
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if !cbs.is_empty() {
                            self.pending_callbacks.fetch_sub(cbs.len(), Ordering::AcqRel);
                        }
                        cbs.drain(..).collect()
                    };
                    drop(work);
                    reaped.run();
                    self.fail_and_run_pending_maps_on_loss();
                }
            }
        }
    }
}

/// Concrete zero-vtable DX12 command queue.
#[derive(Clone)]
pub struct Dx12Queue {
    pub(crate) sync: Arc<Dx12SyncState>,
}

impl Dx12Queue {
    /// Returns `true` when this queue belongs to `device`.
    #[inline]
    pub fn belongs_to(&self, device: &Dx12Device) -> bool {
        Arc::ptr_eq(&self.sync, &device.sync)
    }

    #[inline]
    pub fn raw_queue(&self) -> &ID3D12CommandQueue {
        &self.sync.queue
    }

    #[inline]
    pub(crate) fn error_hub(&self) -> &ErrorHub { &self.sync.error_hub }

    pub fn queue_wait_fence(&self, fence: &ID3D12Fence, value: u64) -> Result<(), Dx12Error> {
        if self.sync.removal_fence.is_removed(&self.sync.device) {
            return Err(Dx12Error::DeviceLost("queue_wait_fence on removed device".into()));
        }
        // SAFETY: `self.sync.queue` and `fence` are live COM objects on compatible devices.
        unsafe { self.sync.queue.Wait(fence, value) }
            .map_err(|e| Dx12Error::from_win("ID3D12CommandQueue::Wait", &e))
    }

    pub fn wait_d3d12_fence(&self, fence: &ID3D12Fence, value: u64) -> Result<(), Dx12Error> {
        self.queue_wait_fence(fence, value)
    }

    pub fn signal_d3d12_fence(&self, fence: &ID3D12Fence, value: u64) -> Result<(), Dx12Error> {
        self.queue_signal_fence(fence, value)
    }

    /// Returns nanoseconds per GPU timestamp tick via `ID3D12CommandQueue::GetTimestampFrequency`.
    #[must_use]
    pub fn get_timestamp_period(&self) -> f32 {
        // SAFETY: `GetTimestampFrequency` is a read-only query on a live direct command queue.
        match unsafe { self.sync.queue.GetTimestampFrequency() } {
            Ok(freq) if freq > 0 => (1_000_000_000.0_f64 / freq as f64) as f32,
            _ => 1.0,
        }
    }

    pub fn queue_signal_fence(&self, fence: &ID3D12Fence, value: u64) -> Result<(), Dx12Error> {
        if self.sync.removal_fence.is_removed(&self.sync.device) {
            return Err(Dx12Error::DeviceLost("queue_signal_fence on removed device".into()));
        }
        // SAFETY: `self.sync.queue` and `fence` are live COM objects on compatible devices.
        unsafe { self.sync.queue.Signal(fence, value) }
            .map_err(|e| Dx12Error::from_win("ID3D12CommandQueue::Signal", &e))
    }

    pub fn alloc_upload_slice(&self, size: u64, align: u64) -> Result<UploadSlice, Dx12Error> {
        self.sync.upload_ring.alloc_upload_slice(&self.sync.device, size, align)
    }

    pub fn write_buffer(&self, buffer: &Dx12Buffer, offset: u64, data: &[u8]) -> Result<(), Dx12Error> {
        if data.is_empty() {
            return Ok(());
        }
        self.sync
            .upload_ring
            .stage_buffer_write(&self.sync.device, buffer, offset, data)
    }

    pub fn write_texture(
        &self, dst: &Dx12Texture, mip_level: u32, origin: types::Origin3d,
        data: &[u8], layout: types::TexelCopyBufferLayout, size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        self.write_texture_aspect(dst, mip_level, origin, types::TextureAspect::All, data, layout, size)
    }

    pub fn write_texture_aspect(
        &self, dst: &Dx12Texture, mip_level: u32, origin: types::Origin3d,
        aspect: types::TextureAspect, data: &[u8], layout: types::TexelCopyBufferLayout,
        size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        self.sync.upload_ring.stage_texture_write(
            &self.sync.device, dst, mip_level, origin, aspect, data, layout, size,
        )
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + Send + 'static) {
        let target = self.sync.fence.last_submitted();
        if target <= self.sync.published_serial()
            && let Some(done) = self.sync.fence.reached(&self.sync.device)
            && done >= target
        {
            if self.sync.has_pending_callbacks() {
                self.sync.try_drain_completed_callbacks();
            }
            match self.sync.try_take_inline_work_done(target, callback) {
                InlineWorkDone::Run(inline_cb, retire_guard) => {
                    inline_cb();
                    drop(retire_guard);
                    self.sync.try_drain_completed_callbacks();
                }
                InlineWorkDone::Queued => {
                    // Always re-check after queuing: if the prior dispatcher is still active,
                    // `reap_completed_inner` returns without running (and its `has_any_active()`
                    // check synchronizes-with `CallbackRetireGuard::drop` so the dispatcher sees
                    // `pending_callbacks >= 1`); if it already exited, we drain it here.
                    self.sync.try_drain_completed_callbacks();
                }
            }
            return;
        }
        self.sync.push_work_callback(PendingWorkCallback {
            submission: target,
            callback: Box::new(callback),
        });
    }

    /// Atomically flushes staged uploads, reconciles per-subresource barrier preambles, executes
    /// each command list strictly once, signals the fence, registers retained resources, and then
    /// drains already-completed callbacks strictly outside internal locks.
    pub fn submit(
        &self,
        command_buffers: impl IntoIterator<Item = Dx12CommandBuffer>,
    ) -> Result<types::SubmissionIndex, Dx12Error> {
        // Declared before `submit_guard` so command buffers and captured user callbacks drop
        // strictly outside `submit_lock` on early `Err` (lock order: `submit_lock` -> `surface.inner`).
        let mut user_buffers: SmallBuf<Option<Dx12CommandBuffer>, INLINE_USER_BUFFERS> =
            command_buffers.into_iter().map(Some).collect();
        let mut submitted_buffers: SubmittedBuffers = SmallBuf::with_capacity(user_buffers.len());
        self.sync.try_reap_idle_buffers();
        let result = (|| -> Result<types::SubmissionIndex, Dx12Error> {
            let mut submit_guard = self.sync.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
            if self.sync.removal_fence.is_removed(&self.sync.device) {
                return Err(Dx12Error::DeviceLost("submit on removed device".into()));
            }
            let upcoming_serial = self.sync.fence.last_submitted().saturating_add(1);
            for cb in user_buffers.iter().flatten() {
                for buf in &cb.scratch.retained.buffers {
                    ensure_buffer_submittable(buf, upcoming_serial)?;
                }
                for bg in &cb.scratch.retained.bind_groups {
                    for (buf, _) in bg.buffers_to_bind.iter() {
                        ensure_buffer_submittable(buf, upcoming_serial)?;
                    }
                }
            }
            let mut lazy_shadow = submit_guard.lazy_shadow.begin();
            let mut staged_uploads = None;
            let mut upload_buf_idx = None;
            // Declared after `lazy_shadow` and `staged_uploads` so an early `Err` closes and
            // returns any abandoned open preamble while `submit_lock`, rollback state, and staged
            // upload slices are still live.
            let mut preamble = PendingPreamble::new(&self.sync);
            if self.sync.upload_ring.has_staged() {
                self.sync.upload_ring.try_for_each_staged_buffer_destination(|buf| {
                    ensure_buffer_submittable(buf, upcoming_serial)
                })?;
                staged_uploads = self.sync.upload_ring.flush_staged_copies(
                    &self.sync,
                    &mut preamble,
                    &mut lazy_shadow,
                )?;
            }
            for slot in &mut user_buffers {
                let Some(cb) = slot.as_ref() else { continue };
                let has_list = cb.list.is_some();
                if has_list {
                    build_lazy_init_preamble(&self.sync, cb, &mut preamble, &mut lazy_shadow)?;
                    if let Some((zero, needs_init)) =
                        self.sync.upload_ring.uninit_zero_buffer(&lazy_shadow)
                    {
                        if cb.scratch.retained.raw_resources.contains(&zero) {
                            let (list, scratch) = preamble.get_or_open(
                                "CreateCommandAllocator(zero_init_preamble)",
                                "CreateCommandList(zero_init_preamble)",
                            )?;
                            let cmds = init_zero_buffer_if_needed(
                                &self.sync.device,
                                &self.sync.upload_ring,
                                list,
                                &zero,
                                &needs_init,
                                &mut lazy_shadow,
                                &mut scratch.retained,
                            )?;
                            preamble.add_commands(cmds);
                        }
                    }
                }
                build_state_preamble(cb, &mut preamble, &mut lazy_shadow)?;
                if has_list {
                    preamble.finish_into(
                        &mut submitted_buffers,
                        staged_uploads.is_some(),
                        &mut upload_buf_idx,
                    )?;
                }
                if let Some(cb) = slot.take() { submitted_buffers.push(cb); }
            }
            preamble.finish_into(
                &mut submitted_buffers,
                staged_uploads.is_some(),
                &mut upload_buf_idx,
            )?;
            drop(preamble);

            let mut all_markers: SmallVec<(u32, u32), INLINE_SUBMIT_BUFFERS> = SmallVec::new();
            let mut exec_lists: SmallBuf<
                ManuallyDrop<Option<ID3D12CommandList>>,
                INLINE_SUBMIT_BUFFERS,
            > = SmallBuf::new();
            for cb in &submitted_buffers {
                if let Some(m) = cb.drain_marker {
                    all_markers.push(m);
                }
                if let Some(ref list) = cb.list {
                    // SAFETY: `list` remains owned by `submitted_buffers` through
                    // `ExecuteCommandLists` and `ManuallyDrop` suppresses `Release`.
                    exec_lists.push(unsafe { borrow_command_list_temporarily(list) });
                }
            }
            #[cfg(all(test, not(feature = "test-gpu-noop")))]
            let exec_list_count = exec_lists.len();
            if !exec_lists.is_empty() {
                if !self.sync.drain.track_submitted(&all_markers) {
                    return Err(Dx12Error::DeviceLost(
                        "device removed before ExecuteCommandLists".into(),
                    ));
                }
                exec_lists.with_slice(|raw| {
                    const {
                        assert!(
                            core::mem::size_of::<ManuallyDrop<Option<ID3D12CommandList>>>()
                                == core::mem::size_of::<Option<ID3D12CommandList>>()
                        );
                        assert!(
                            core::mem::align_of::<ManuallyDrop<Option<ID3D12CommandList>>>()
                                == core::mem::align_of::<Option<ID3D12CommandList>>()
                        );
                    }
                    // SAFETY: `ManuallyDrop<T>` is `#[repr(transparent)]` over `T`;
                    // `ExecuteCommandLists` reads the COM slice synchronously without taking
                    // ownership, and every list remains owned by `submitted_buffers` through GPU
                    // completion.
                    unsafe {
                        let lists = core::slice::from_raw_parts(
                            raw.as_ptr().cast::<Option<ID3D12CommandList>>(),
                            raw.len(),
                        );
                        self.sync.queue.ExecuteCommandLists(lists);
                    }
                });
            }

            #[cfg(all(test, not(feature = "test-gpu-noop")))]
            self.sync.last_exec_list_count.store(exec_list_count, Ordering::Release);
            if let Some(flag) = lazy_shadow.commit() {
                self.sync.upload_ring.clear_zero_buffer_uninit_if_matches(&flag);
            }
            if let Some(guard) = staged_uploads.take() {
                let up = upload_buf_idx
                    .and_then(|idx| submitted_buffers.get_mut(idx))
                    .expect("staged upload guard matches a flushed preamble buffer");
                guard.commit(&mut up.scratch.retained);
            }

            let serial = self.sync.fence.next_serial();
            for cb in &submitted_buffers {
                cb.scratch.retained.commit_query_writes();
                for buf in &cb.scratch.retained.buffers {
                    buf.last_used_serial.fetch_max(serial, Ordering::AcqRel);
                }
                for bg in &cb.scratch.retained.bind_groups {
                    for (buf, _) in bg.buffers_to_bind.iter() {
                        buf.last_used_serial.fetch_max(serial, Ordering::AcqRel);
                    }
                }
            }
            self.sync
                .upload_ring
                .seal_submitted_and_active(&mut submitted_buffers, serial);
            // SAFETY: signals `self.sync.fence` after all executed command lists complete on the GPU.
            if let Err(err) = unsafe { self.sync.queue.Signal(&self.sync.fence.raw, serial) } {
                let e = Dx12Error::from_win("ID3D12CommandQueue::Signal", &err);
                if e.is_device_lost() {
                    self.sync.removed.store(true, Ordering::Release);
                }
                // Pin executed command buffers until device-loss drain / Drop teardown!
                if !submitted_buffers.is_empty() {
                    self.sync
                        .in_flight
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_back(InFlightSubmission { serial: u64::MAX, buffers: std::mem::take(&mut submitted_buffers) });
                }
                Err(e)
            } else {
                // P1-8: bind encoder-staged map & work-done callbacks to this exact submission serial.
                for cb in &mut submitted_buffers {
                    if cb.scratch.pending_maps.is_empty() {
                        continue;
                    }
                    for m in cb.scratch.pending_maps.drain(..) {
                        // Pass `defer_ready = true` so even already-completed valid maps stay in
                        // `PendingMap` until the end-of-submit drain (preserving `Err(BufferAsyncError)`
                        // if the device is lost before drain, and keeping map-before-work ordering).
                        // Any returned callback is strictly an early `Err(BufferAsyncError)`.
                        if let Some((map_cb, _res)) = m.buffer.schedule_map_deferred_boxed(
                            m.mode, m.range, serial, true, m.callback,
                        ) {
                            debug_assert!(_res.is_err());
                            self.sync.push_map_callback(PendingMapCallback {
                                submission: 0,
                                kind: PendingMapKind::Failed(map_cb),
                            });
                        }
                    }
                }
                let mut work_lock = None;
                let mut added_work = 0usize;
                for cb in &mut submitted_buffers {
                    if cb.scratch.pending_work_done.is_empty() {
                        continue;
                    }
                    let wq = work_lock.get_or_insert_with(|| {
                        self.sync.work_callbacks.lock().unwrap_or_else(|e| e.into_inner())
                    });
                    added_work += cb.scratch.pending_work_done.len();
                    for work_cb in cb.scratch.pending_work_done.drain(..) {
                        wq.push(PendingWorkCallback { submission: serial, callback: work_cb });
                    }
                }
                if added_work > 0 {
                    self.sync.pending_callbacks.fetch_add(added_work, Ordering::Release);
                }
                drop(work_lock);
                if !submitted_buffers.is_empty() {
                    self.sync
                        .in_flight
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_back(InFlightSubmission { serial, buffers: std::mem::take(&mut submitted_buffers) });
                }
                self.sync.published_serial.fetch_max(serial, Ordering::AcqRel);
                Ok(types::SubmissionIndex::new(serial))
            }
        })();
        drop(submitted_buffers);
        drop(user_buffers);
        // P1-3: drain completed callbacks strictly outside `submit_lock` AFTER submitting (including
        // 0-buffer and early-`Err` exits) so this submission is already queued ahead of any
        // callback-triggered submission, matching Metal's end-of-submit `drain_callbacks()`.
        if !self.sync.try_drain_completed_callbacks()
            && self.sync.removed.load(Ordering::Acquire)
            && !matches!(&result, Err(err) if err.is_device_lost())
        {
            self.sync.fail_and_run_pending_maps_on_loss();
        }
        result
    }
}