//! DX12 queue submission, atomic `submit_lock`, allocator pooling driven by
//! `AllocatorTrimState`, submit-time per-subresource barrier reconciliation, and safe teardown.

#![allow(unsafe_code)]

mod cold;
mod drain;
mod pool;
#[cfg(test)]
mod callback_tests;
#[cfg(test)]
pub(crate) mod pool_tests;
#[cfg(test)]
mod preamble_tests;

pub use drain::{DRAIN_MARKER_SLOTS, DrainTracker, Dx12Fence, RemovalFence};
use crate::retire::{CallbackRetireGuard, CallbackRetireTracker};

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_alloc::{SmallBuf, SmallVec};

use crate::win_com::SendCom;
use crate::win_com::d3d12::*;

use self::cold::build_state_preamble;
use self::pool::CommandPool;
use crate::dx12::command::{
    AllocatorTrimState, Dx12CommandBuffer, Dx12EncoderScratch, LazyInitShadow, SubmissionStats,
    build_lazy_init_preamble,
};
use crate::dx12::device::Dx12Device;
use crate::dx12::readback::{MapAsyncCb, PendingMapState, complete_pending_map_state};
use crate::dx12::upload::{Dx12Buffer, Dx12MemoryAllocator, Dx12Texture, UploadRing, UploadSlice};
use crate::dx12::{Dx12Error, borrow_command_list_temporarily};
use crate::error_hub::ErrorHub;
use crate::types;

const INLINE_USER_BUFFERS: usize = 4;
const INLINE_SUBMIT_BUFFERS: usize = 8;
const INLINE_CALLBACKS: usize = 4;
const INLINE_PREAMBLE_BARRIERS: usize = 12;

type SubmittedBuffers = SmallBuf<Dx12CommandBuffer, INLINE_SUBMIT_BUFFERS>;

#[inline]
pub(crate) fn ensure_buffer_submittable(buf: &Dx12Buffer, upcoming_serial: u64) -> Result<(), Dx12Error> {
    if !buf.map_state.is_mapped_or_pending() && !buf.destroyed.load(Ordering::Acquire) { return Ok(()); }
    cold::ensure_buffer_submittable_slow(buf, upcoming_serial, false)
}

#[inline]
fn ensure_staged_buffer_submittable(buf: &Dx12Buffer, upcoming_serial: u64) -> Result<(), Dx12Error> {
    if !buf.map_state.is_mapped_or_pending() && !buf.destroyed.load(Ordering::Acquire) { return Ok(()); }
    cold::ensure_buffer_submittable_slow(buf, upcoming_serial, true)
}

#[inline]
fn mark_buffer_used(buf: &Dx12Buffer, serial: u64) {
    // All readers and writers of `last_used_serial` hold `submit_lock` and `serial` is strictly
    // monotonic, so skipping `fetch_max` once `>= serial` drops repeat `AcqRel` RMWs safely.
    if buf.last_used_serial.load(Ordering::Relaxed) < serial {
        buf.last_used_serial.fetch_max(serial, Ordering::AcqRel);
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

pub(crate) struct ReapedCallbacks<'a> {
    sync: Option<&'a Dx12SyncState>,
    work: SmallBuf<PendingWorkCallback, INLINE_CALLBACKS>,
    maps: SmallBuf<PendingMapCallback, INLINE_CALLBACKS>,
    guard: Option<CallbackRetireGuard<'a>>,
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
        if self.open.is_none() { self.open_cold(alloc_context, list_context)?; }
        let open = self.open.as_mut().expect("preamble opened above");
        Ok((open.list.as_wrapper(), open.scratch.as_mut()))
    }

    #[inline]
    pub(crate) fn add_commands(&mut self, count: u32) {
        if let Some(open) = self.open.as_mut() {
            open.commands = open.commands.saturating_add(count);
        }
    }
}

impl Dx12SyncState {
    #[cfg(all(test, not(feature = "test-gpu-noop")))]
    pub(crate) fn last_exec_list_count_for_test(&self) -> usize {
        self.last_exec_list_count.load(Ordering::Acquire)
    }

    pub(crate) fn register_trim_hooks(sync: &Arc<Self>, allocator: &Arc<Dx12MemoryAllocator>) {
        pool::register_global_hooks(sync, allocator);
    }

    /// Reaps completed submissions without running callbacks, then drops idle command handles,
    /// excess recycled upload slabs, and empty 4 MiB placed heaps outside mutexes.
    pub(crate) fn trim_unused(&self) { self.trim_idle_inner(false, false); }

    /// Global trim/rest hook pass: drops the final warm upload slab on `rest` and arms a one-shot
    /// post-poll trim so resources dropped right after the hook are reclaimed on the next empty poll.
    pub(super) fn trim_idle(&self, rest: bool) { self.trim_idle_inner(rest, true); }

    /// Runs a deferred trim once the queue is genuinely empty; zero locks or RMWs when unarmed.
    #[inline]
    pub(crate) fn finish_pending_trim(&self) {
        if self.cmd_pool.has_pending_trim() { self.finish_pending_trim_slow(); }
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
        if !self.has_pending_callbacks() { return false; }
        let has_map = self.map_callbacks.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c.submission <= max_serial);
        has_map || self.work_callbacks.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c.submission <= max_serial)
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

    pub(crate) fn alloc_buffer_write(
        &self, buffer: &Dx12Buffer, offset: u64, size: u64,
    ) -> Result<UploadSlice, Dx12Error> {
        let wrong_dev = || Dx12Error::InvalidArgument("write_buffer buffer belongs to a different device".into());
        let sync = buffer.upgrade_sync().map_err(|_| wrong_dev())?;
        if !Arc::ptr_eq(&sync, &self.sync) { return Err(wrong_dev()); }
        if !buffer.usage().contains(types::BufferUsages::COPY_DST) {
            return Err(Dx12Error::InvalidArgument("write_buffer destination lacks COPY_DST".into()));
        }
        if !offset.is_multiple_of(types::COPY_BUFFER_ALIGNMENT)
            || !size.is_multiple_of(types::COPY_BUFFER_ALIGNMENT)
        {
            return Err(Dx12Error::InvalidArgument("write_buffer offset and size must be 4-byte aligned".into()));
        }
        let upcoming = self.sync.fence.last_submitted().saturating_add(1);
        ensure_buffer_submittable(buffer, upcoming)?;
        if buffer.heap_type == D3D12_HEAP_TYPE_UPLOAD
            && !buffer.map_leases.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
        {
            return Err(Dx12Error::InvalidArgument("cannot write_buffer while mapped range views are active".into()));
        }
        self.sync.upload_ring.alloc_upload_slice(&self.sync.device, size, types::COPY_BUFFER_ALIGNMENT)
    }

    pub(crate) fn commit_buffer_write(
        &self, buffer: &Dx12Buffer, offset: u64, slice: UploadSlice,
    ) -> Result<(), Dx12Error> {
        self.sync.upload_ring.commit_buffer_write_slice(&self.sync.device, &self.sync, buffer, offset, slice)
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
    #[inline]
    pub fn submit(&self, command_buffers: impl IntoIterator<Item = Dx12CommandBuffer>) -> Result<types::SubmissionIndex, Dx12Error> {
        let user_buffers: SmallBuf<Option<Dx12CommandBuffer>, INLINE_USER_BUFFERS> =
            command_buffers.into_iter().map(Some).collect();
        self.submit_buffers(user_buffers)
    }

    #[inline(never)]
    fn submit_buffers(&self, mut user_buffers: SmallBuf<Option<Dx12CommandBuffer>, INLINE_USER_BUFFERS>) -> Result<types::SubmissionIndex, Dx12Error> {
        // Declared before `submit_guard` so command buffers and captured user callbacks drop
        // strictly outside `submit_lock` on early `Err` (lock order: `submit_lock` -> `surface.inner`).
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
                    ensure_staged_buffer_submittable(buf, upcoming_serial)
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
                            cold::flush_zero_buffer_preamble(&self.sync, &zero, &needs_init, &mut preamble, &mut lazy_shadow)?;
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
            self.sync.cmd_pool.cancel_pending_trim(serial);
            for cb in &submitted_buffers {
                cb.scratch.retained.commit_query_writes();
                for buf in &cb.scratch.retained.buffers {
                    mark_buffer_used(buf, serial);
                }
                for bg in &cb.scratch.retained.bind_groups {
                    for (buf, _) in bg.buffers_to_bind.iter() {
                        mark_buffer_used(buf, serial);
                    }
                }
            }
            self.sync
                .upload_ring
                .seal_submitted_and_active(&mut submitted_buffers, serial);
            // SAFETY: signals `self.sync.fence` after all executed command lists complete on the GPU.
            if let Err(err) = unsafe { self.sync.queue.Signal(&self.sync.fence.raw, serial) } {
                return Err(cold::handle_submit_signal_error(&self.sync, &err, &mut submitted_buffers));
            }
            if submitted_buffers.iter().any(|cb| !cb.scratch.pending_maps.is_empty() || !cb.scratch.pending_work_done.is_empty()) {
                cold::register_submitted_callbacks(&self.sync, &mut submitted_buffers, serial);
            }
            if !submitted_buffers.is_empty() {
                self.sync.in_flight.lock().unwrap_or_else(|e| e.into_inner())
                    .push_back(InFlightSubmission { serial, buffers: std::mem::take(&mut submitted_buffers) });
            }
            self.sync.published_serial.fetch_max(serial, Ordering::AcqRel);
            Ok(types::SubmissionIndex::new(serial))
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
