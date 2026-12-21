//! Outlined cold DX12 synchronization paths: device-removed cleanup, queue-idle and poll waits,
//! teardown and unwind rollback, submit-time barrier preambles, and staged callback registration.

use std::collections::VecDeque;
use std::iter::Peekable;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

use rune_alloc::{SmallBuf, SmallBufIntoIter, SmallVec};

use crate::dx12::command::{Dx12CommandBuffer, LazyInitShadow, SubmissionStats};
use crate::dx12::readback::BufferMapState;
use crate::dx12::upload::{Dx12Buffer, UploadRing, init_zero_buffer_if_needed};
use crate::dx12::{Dx12Error, borrow_interface_temporarily};
use crate::error_hub::ErrorHub;
use crate::retire::{CallbackRetireGuard, CallbackRetireTracker};
use crate::types;
use crate::win_com::HResult;
use crate::win_com::d3d12::{
    D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
    D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
    D3D12_RESOURCE_STATES, D3D12_RESOURCE_TRANSITION_BARRIER, ID3D12CommandQueue, ID3D12Device,
    ID3D12Resource,
};

use super::pool::{CommandPool, TRIM_PENDING_NONE, TRIM_PENDING_REST, TRIM_PENDING_SOFT};
use super::{
    DrainTracker, Dx12Fence, Dx12SyncState, INLINE_CALLBACKS, INLINE_PREAMBLE_BARRIERS,
    InFlightSubmission, InlineWorkDone, OpenPreamble, PendingMapCallback, PendingMapKind,
    PendingPreamble, PendingWorkCallback, ReapedCallbacks, RemovalFence, SubmitScratch,
    SubmittedBuffers,
};

/// Rejects submitting mapped, in-flight-mapping, or destroyed buffers (preventing CPU/GPU races
/// when a caller calls `destroy()` while retaining a live mapped range view). Already-queued
/// `upload_ring` destinations pass `allow_destroyed_unleased = true` so a buffer destroyed with no
/// live views after `write_buffer`/`unmap` still drains instead of permanently wedging `submit`.
#[cold] #[inline(never)]
pub(super) fn ensure_buffer_submittable_slow(
    buf: &Dx12Buffer,
    upcoming_serial: u64,
    allow_destroyed_unleased: bool,
) -> Result<(), Dx12Error> {
    if !allow_destroyed_unleased && buf.destroyed.load(Ordering::Acquire) {
        return Err(Dx12Error::InvalidArgument(
            "cannot submit command buffer referencing a destroyed buffer".into(),
        ));
    }
    let state = buf.map_state.lock().unwrap_or_else(|e| e.into_inner());
    match &*state {
        BufferMapState::Mapped { .. } => Err(Dx12Error::InvalidArgument(
            "cannot submit command buffer referencing a mapped buffer".into(),
        )),
        BufferMapState::PendingMap { submission, .. } if *submission < upcoming_serial => {
            Err(Dx12Error::InvalidArgument(
                "cannot submit command buffer referencing a buffer with an in-flight map_async"
                    .into(),
            ))
        }
        BufferMapState::Destroyed => {
            if allow_destroyed_unleased
                && buf.map_leases.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
            {
                Ok(())
            } else {
                Err(Dx12Error::InvalidArgument(
                    "cannot submit command buffer referencing a destroyed buffer".into(),
                ))
            }
        }
        BufferMapState::PendingMap { .. } | BufferMapState::Unmapped => Ok(()),
    }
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

impl ReapedCallbacks<'_> {
    /// Drops the retirement guard and `sync` back-reference while preserving the sorted callbacks;
    /// only valid under exclusive `&mut Dx12SyncState` ownership in `Drop`.
    fn into_untracked(self) -> ReapedCallbacks<'static> {
        ReapedCallbacks { sync: None, work: self.work, maps: self.maps, guard: None }
    }

    /// Runs callbacks in ascending submission order (map callbacks before work-done callbacks per
    /// submission), advancing the retirement tracker as each earlier submission drains. If a
    /// callback unwinds while `sync` is live, remaining callbacks are re-queued on drop.
    #[inline(never)]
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

impl PendingPreamble<'_> {
    #[cold] #[inline(never)]
    pub(super) fn open_cold(&mut self, alloc_context: &'static str, list_context: &'static str) -> Result<(), Dx12Error> {
        let (allocator, trim_state, list) = self.sync.acquire_command_pair(alloc_context, list_context)?;
        let scratch = self.sync.cmd_pool.acquire_scratch();
        self.open = Some(OpenPreamble { allocator, trim_state, list, scratch, commands: 0 });
        Ok(())
    }

    /// Records a WARP drain marker (when active), closes the open list once, and returns the
    /// finished command buffer, or `Ok(None)` when no stage opened a preamble.
    #[inline(never)]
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
            allocator: Some(allocator), trim_state: Some(trim_state),
            stats: SubmissionStats { lists: 1, commands }, list: Some(list), drain_marker, scratch,
        }))
    }

    /// Closes and appends the open preamble into `submitted`, recording its index in `upload_idx`
    /// the first time a batch carrying staged uploads is flushed.
    pub(super) fn finish_into(&mut self, submitted: &mut SubmittedBuffers, has_staged: bool, upload_idx: &mut Option<usize>) -> Result<(), Dx12Error> {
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
    #[cold] #[inline(never)]
    pub fn new(
        device: ID3D12Device, queue: ID3D12CommandQueue, vendor_id: u32, is_software: bool,
        upload_ring: Arc<UploadRing>, removed: Arc<AtomicBool>,
    ) -> Result<Self, Dx12Error> {
        let fence = Dx12Fence::new(&device, Arc::clone(&removed))?;
        let idle_fence = Dx12Fence::new(&device, Arc::clone(&removed))?;
        let removal_fence = RemovalFence::new(&device, Arc::clone(&removed))?;
        let drain = DrainTracker::new(&device, is_software, Arc::clone(&removed));
        let cmd_pool = CommandPool::new(vendor_id, Arc::clone(&removed));
        Ok(Self {
            device, queue, fence, idle_fence, removal_fence, drain, upload_ring, removed,
            error_hub: ErrorHub::new(), submit_lock: Mutex::new(SubmitScratch::default()),
            reap_lock: Mutex::new(()), cmd_pool, in_flight: Mutex::new(VecDeque::new()),
            work_callbacks: Mutex::new(Vec::new()), map_callbacks: Mutex::new(Vec::new()),
            pending_callbacks: AtomicUsize::new(0), published_serial: AtomicU64::new(0),
            callback_retires: CallbackRetireTracker::default(),
            #[cfg(all(test, not(feature = "test-gpu-noop")))]
            last_exec_list_count: AtomicUsize::new(0),
        })
    }

    /// Claims the single-dispatcher slot to run `callback` inline only when no callback batch is
    /// active on any thread and no map or work-done callback with `<= target` is queued; otherwise
    /// queues `callback` at `target` while still holding `reap_lock`.
    #[inline(never)]
    pub(super) fn try_take_inline_work_done<F: FnOnce() + Send + 'static>(&self, target: u64, callback: F) -> InlineWorkDone<'_, F> {
        // Hold `reap_lock` so a concurrent `reap_completed_inner` cannot sit between popping a
        // callback and calling `callback_retires.begin()`. Check `callback_retires` BEFORE the
        // queues so a concurrent `PendingDrainGuard::drop` cannot slip between the two checks.
        let _reap_guard = self.reap_lock.lock().unwrap_or_else(|e| e.into_inner());
        let active = self.callback_retires.has_any_active();
        let has_map = !active && self.has_pending_callbacks()
            && self.map_callbacks.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|c| c.submission <= target);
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
        self.push_work_callback(PendingWorkCallback { submission: target, callback: Box::new(callback) });
        drop(_reap_guard);
        InlineWorkDone::Queued
    }

    #[cold] #[inline(never)]
    pub(crate) fn fail_pending_maps_on_loss(&self) -> Vec<PendingMapCallback> {
        self.cmd_pool.trim();
        let mut cbs = self.map_callbacks.lock().unwrap_or_else(|e| e.into_inner());
        if !cbs.is_empty() {
            self.pending_callbacks.fetch_sub(cbs.len(), Ordering::AcqRel);
        }
        std::mem::take(&mut *cbs)
    }

    /// Drives `Dx12Device::poll`'s callback drain and optional `PollType::Wait` loop. Returns
    /// `Ok(None)` on device removal (after failing pending map callbacks), `Ok(Some((completed,
    /// published)))` once done, or `Err(Timeout)` if `deadline` expires.
    #[inline(never)]
    pub(crate) fn drain_for_poll(&self, mut completed: u64, wait_target: Option<u64>, deadline: Option<rune_core::time::Instant>) -> Result<Option<(u64, u64)>, types::PollError> {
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
            let wait_serial = if self.has_pending_callbacks_le(cb_cap_now) && self.callback_retires.has_any_active() { u64::MAX } else { target };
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
    #[cold] #[inline(never)]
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
    #[cold] #[inline(never)]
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
        let _reached = self.idle_fence.wait(&self.device, idle_serial, None)?;
        Ok(submitted)
    }

    #[cold] #[inline(never)]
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
    #[cold] #[inline(never)]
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

    fn try_lock_reap(&self) -> Option<MutexGuard<'_, ()>> {
        match self.reap_lock.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(err)) => Some(err.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    fn peek_in_flight_serial(&self) -> Option<u64> {
        let mut q = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        if q.is_empty() && q.capacity() > 8 {
            q.shrink_to_fit();
        }
        q.front().map(|s| s.serial)
    }

    fn reap_for_trim_locked(
        &self,
        reap_guard: &MutexGuard<'_, ()>,
        front: Option<u64>,
        done: u64,
    ) -> bool {
        if front.is_some_and(|s| done >= s) {
            self.reap_completed_buffers_locked(reap_guard, done);
        } else {
            self.upload_ring.retire_up_to(done);
        }
        self.peek_in_flight_serial().is_some() || self.upload_ring.has_in_flight()
    }

    #[cold] #[inline(never)]
    fn trim_idle_pools(&self, rest: bool) {
        self.cmd_pool.trim();
        if rest {
            self.upload_ring.trim_to(0);
        } else {
            self.upload_ring.trim();
        }
        self.cmd_pool.trim_allocator();
    }

    #[cold] #[inline(never)]
    pub(super) fn trim_idle_inner(&self, rest: bool, arm_always: bool) {
        let mut still_pending = false;
        if !self.removed.load(Ordering::Acquire) {
            let front = self.peek_in_flight_serial();
            if (front.is_some() || self.upload_ring.has_in_flight())
                && let Some(done) = self.fence.reached(&self.device)
            {
                let reap_guard = self.reap_lock.lock().unwrap_or_else(|e| e.into_inner());
                still_pending = self.reap_for_trim_locked(&reap_guard, front, done);
            }
        }
        self.trim_idle_pools(rest);
        let published = self.published_serial();
        let last_submitted = self.fence.last_submitted();
        if !self.removed.load(Ordering::Acquire)
            && (arm_always || still_pending || published < last_submitted)
        {
            let mode = if rest { TRIM_PENDING_REST } else { TRIM_PENDING_SOFT };
            self.cmd_pool.arm_pending_trim(mode, last_submitted);
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn finish_pending_trim_slow(&self) {
        let Some(done) = self.fence.reached(&self.device) else {
            return;
        };
        let published = self.published_serial();
        let last_submitted = self.fence.last_submitted();
        if published < last_submitted || last_submitted > done {
            return;
        }
        let Some(reap_guard) = self.try_lock_reap() else {
            return;
        };
        let front = self.peek_in_flight_serial();
        if (front.is_some() || self.upload_ring.has_in_flight())
            && self.reap_for_trim_locked(&reap_guard, front, done)
        {
            return;
        }
        let published = self.published_serial();
        let last_submitted = self.fence.last_submitted();
        let mode = self.cmd_pool.take_pending_trim(done, last_submitted, published);
        drop(reap_guard);
        if mode != TRIM_PENDING_NONE {
            self.trim_idle_pools(mode >= TRIM_PENDING_REST);
        }
    }
}

/// Reconciles a command buffer's recorded local subresource states against committed shared
/// resource states, appending one batched transition `ResourceBarrier` to `preamble` when any
/// resource needs reconciliation and advancing shared resource states to the command buffer's
/// final states.
#[inline(never)]
pub(super) fn build_state_preamble(cb: &Dx12CommandBuffer, preamble: &mut PendingPreamble<'_>, lazy_shadow: &mut LazyInitShadow) -> Result<(), Dx12Error> {
    let mut transitions: SmallBuf<
        (&ID3D12Resource, u32, D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES),
        INLINE_PREAMBLE_BARRIERS,
    > = SmallBuf::new();
    let mut retained_tex: SmallVec<usize, INLINE_PREAMBLE_BARRIERS> = SmallVec::new();
    let mut retained_buf: SmallVec<usize, INLINE_PREAMBLE_BARRIERS> = SmallVec::new();

    for (rec_idx, rec) in cb.scratch.initial_tex_states.iter().enumerate() {
        let mut shared = rec.texture.subresource_states.lock().unwrap_or_else(|e| e.into_inner());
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
            transitions.push((&rec.buffer.resource, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, cur, rec.first_needed));
            retained_buf.push(rec_idx);
        }
    }

    if transitions.is_empty() {
        return Ok(());
    }
    let cmd_count = transitions.len() as u32;
    let (list, scratch) = preamble.get_or_open("CreateCommandAllocator(preamble)", "CreateCommandList(preamble)")?;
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
                    let mut remaining = std::mem::take(&mut *self.in_flight.lock().unwrap_or_else(|e| e.into_inner()));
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
                        let mut cbs = self.work_callbacks.lock().unwrap_or_else(|e| e.into_inner());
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

#[cold] #[inline(never)]
pub(super) fn flush_zero_buffer_preamble(
    sync: &Dx12SyncState, zero: &ID3D12Resource, needs_init: &Arc<AtomicBool>,
    preamble: &mut PendingPreamble<'_>, lazy_shadow: &mut LazyInitShadow,
) -> Result<(), Dx12Error> {
    let (list, scratch) = preamble.get_or_open(
        "CreateCommandAllocator(zero_init_preamble)", "CreateCommandList(zero_init_preamble)",
    )?;
    let cmds = init_zero_buffer_if_needed(
        &sync.device, &sync.upload_ring, list, zero, needs_init, lazy_shadow, &mut scratch.retained,
    )?;
    preamble.add_commands(cmds);
    Ok(())
}

#[cold] #[inline(never)]
pub(super) fn handle_submit_signal_error(
    sync: &Dx12SyncState, err: &HResult, submitted_buffers: &mut SubmittedBuffers,
) -> Dx12Error {
    let e = Dx12Error::from_win("ID3D12CommandQueue::Signal", err);
    if e.is_device_lost() { sync.removed.store(true, Ordering::Release); }
    // Pin executed command buffers until device-loss drain / Drop teardown!
    if !submitted_buffers.is_empty() {
        sync.in_flight.lock().unwrap_or_else(|e| e.into_inner()).push_back(InFlightSubmission {
            serial: u64::MAX, buffers: std::mem::take(submitted_buffers),
        });
    }
    e
}

#[cold] #[inline(never)]
pub(super) fn register_submitted_callbacks(sync: &Dx12SyncState, submitted_buffers: &mut SubmittedBuffers, serial: u64) {
    // P1-8: bind encoder-staged map & work-done callbacks to this exact submission serial.
    for cb in submitted_buffers.iter_mut() {
        if cb.scratch.pending_maps.is_empty() { continue; }
        for m in cb.scratch.pending_maps.drain(..) {
            // Pass `defer_ready = true` so even already-completed valid maps stay in
            // `PendingMap` until the end-of-submit drain (preserving `Err(BufferAsyncError)`
            // if the device is lost before drain, and keeping map-before-work ordering).
            // Any returned callback is strictly an early `Err(BufferAsyncError)`.
            if let Some((map_cb, _res)) = m.buffer.schedule_map_deferred_boxed(m.mode, m.range, serial, true, m.callback) {
                debug_assert!(_res.is_err());
                sync.push_map_callback(PendingMapCallback { submission: 0, kind: PendingMapKind::Failed(map_cb) });
            }
        }
    }
    let (mut work_lock, mut added_work) = (None, 0usize);
    for cb in submitted_buffers.iter_mut() {
        if cb.scratch.pending_work_done.is_empty() { continue; }
        let wq = work_lock.get_or_insert_with(|| sync.work_callbacks.lock().unwrap_or_else(|e| e.into_inner()));
        added_work += cb.scratch.pending_work_done.len();
        for work_cb in cb.scratch.pending_work_done.drain(..) {
            wq.push(PendingWorkCallback { submission: serial, callback: work_cb });
        }
    }
    if added_work > 0 { sync.pending_callbacks.fetch_add(added_work, Ordering::Release); }
    drop(work_lock);
}
