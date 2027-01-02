//! Batched direct Vulkan queue writes (`VulkanQueue::write_buffer` and `VulkanQueue::write_texture`).
//!
//! Consecutive non-swapchain writes up to `UPLOAD_SLAB_SIZE` (2 MiB) record into a single lazily opened
//! `VulkanCommandEncoder` and are prepended ahead of the next `VulkanQueue::submit` batch in the
//! same `vkQueueSubmit` call, sharing encoder creation, pending-init skipping, external semaphore
//! waits, and submission-ordered layout fixups.
//!
//! # Cycle-free ownership & lock ordering
//! [`VulkanDeviceShared`] holds only a [`PendingWritesSlot`] (`Weak<PendingWrites>` plus lock-free
//! metadata and raw `VulkanQueueWait` entries), while [`VulkanQueue`] owns `Arc<PendingWrites>`,
//! preventing any `Arc<VulkanDeviceShared>` reference cycle.
//! - `active_surfaces` is a strict leaf lock released before locking a surface-frame slot, which
//!   in turn is acquired strictly outside `submit_lock`.
//! - `PendingWritesSlot::weak` is a strict leaf lock never nested with `submit_lock`; callers
//!   always drop `Arc<PendingWrites>` outside `weak`.
//! - `PendingWrites::state`, `remapped`, and `pending_waits` are strict leaf locks acquired under
//!   `submit_lock` or standalone for brief updates; none drop GPU handles or acquire `submit_lock`.

#![forbid(unsafe_code)]

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use crate::types::{BufferUsages, COPY_BUFFER_ALIGNMENT, Extent3d, Origin3d, TextureAspect, TextureUsages};
use crate::vulkan::buffer::upload_ring::validate_upload_slice_request;
use crate::vulkan::buffer::{UploadRef, UploadSliceGuard, VulkanBuffer};
use crate::vulkan::command::{VulkanCommandBuffer, VulkanCommandEncoder};
use crate::vulkan::copy_check::{CopyTextureMeta, build_buf_img_copy_checked};
use crate::vulkan::device::{TextureMemoryKind, VulkanDeviceShared, VulkanTexture};
use crate::vulkan::vk_ffi as vk;
use crate::vulkan::{VulkanError, check_same_device, lock_unpoison, validate_buffer_span};

use super::{RetainedObject, VulkanQueue};
use super::submit::{DeferredCallbacks, VulkanQueueWait, run_callbacks, submit_shared};
use super::write_plan::{
    OomRetryAction, PendingQueueCore, PendingSlotCore, SerialRemapTable, WaitTargetDecision,
    classify_wait_serial, is_recoverable_submit_error, plan_pending_write, prepend_vec,
    should_retry_alloc_oom,
};

pub(super) type WorkDoneCallback = Box<dyn FnOnce() + Send + Sync + 'static>;
pub(super) type PendingSlot = PendingSlotCore<VulkanCommandEncoder, VulkanCommandBuffer>;
type PendingQueue = PendingQueueCore<VulkanCommandEncoder, VulkanCommandBuffer, WorkDoneCallback>;

impl PendingSlot {
    fn shared(&self) -> &Arc<VulkanDeviceShared> {
        match self {
            Self::Recording { encoder, .. } => &encoder.shared,
            Self::Finished { cb, .. } => &cb.shared,
        }
    }
}

/// Device-owned weak anchor, pending external semaphore waits, and lock-free metadata for the
/// active [`PendingWrites`] instance (zero `Arc<VulkanDeviceShared>` cycle).
#[derive(Default)]
pub(crate) struct PendingWritesSlot {
    /// Reserved serial (`>= 1`) of the current pending batch, or `0` when empty. Kept non-zero
    /// across submission under `submit_lock` until `commit_submit` (and any remap) completes.
    pending_serial: AtomicU64,
    has_remapped: AtomicBool,
    has_waits: AtomicBool,
    weak: Mutex<Weak<PendingWrites>>,
    remapped: Mutex<SerialRemapTable>,
    pending_waits: Mutex<Vec<VulkanQueueWait>>,
}

impl PendingWritesSlot {
    #[inline] #[must_use]
    pub(crate) fn has_pending(&self) -> bool { self.pending_serial.load(Ordering::Acquire) != 0 }
    #[inline] #[must_use]
    pub(super) fn pending_serial(&self) -> u64 { self.pending_serial.load(Ordering::Acquire) }
    #[inline]
    pub(super) fn set_pending_serial(&self, serial: u64) {
        self.pending_serial.store(serial, Ordering::Release);
    }

    #[inline]
    pub(super) fn clear_pending_serial(&self, expected: u64) {
        if expected != 0 {
            self.pending_serial
                .compare_exchange(expected, 0, Ordering::Release, Ordering::Relaxed)
                .ok();
        }
    }

    pub(super) fn attach(&self) -> Arc<PendingWrites> {
        let mut guard = lock_unpoison(&self.weak);
        if let Some(existing) = guard.upgrade() {
            return existing;
        }
        let fresh = Arc::new(PendingWrites { state: Mutex::new(PendingQueue::default()) });
        *guard = Arc::downgrade(&fresh);
        fresh
    }

    pub(super) fn upgrade(&self) -> Option<Arc<PendingWrites>> {
        lock_unpoison(&self.weak).upgrade()
    }

    pub(super) fn is_unique(&self, pw: &Arc<PendingWrites>) -> bool {
        let _guard = lock_unpoison(&self.weak);
        if Arc::strong_count(pw) == 1 {
            fence(Ordering::Acquire);
            true
        } else {
            false
        }
    }

    pub(super) fn push_wait(&self, wait: VulkanQueueWait) {
        let mut guard = lock_unpoison(&self.pending_waits);
        guard.push(wait);
        self.has_waits.store(true, Ordering::Release);
    }

    pub(super) fn take_waits(&self) -> Vec<VulkanQueueWait> {
        if !self.has_waits.load(Ordering::Acquire) {
            return Vec::new();
        }
        let mut guard = lock_unpoison(&self.pending_waits);
        self.has_waits.store(false, Ordering::Release);
        core::mem::take(&mut *guard)
    }

    pub(super) fn restore_waits_front(&self, waits: Vec<VulkanQueueWait>) {
        if waits.is_empty() {
            return;
        }
        let mut guard = lock_unpoison(&self.pending_waits);
        prepend_vec(&mut guard, waits);
        self.has_waits.store(true, Ordering::Release);
    }

    pub(super) fn record_remap(&self, reserved: u64, actual: u64, completed: u64) {
        if actual <= reserved {
            return;
        }
        let mut table = lock_unpoison(&self.remapped);
        table.record(reserved, actual, completed);
        self.has_remapped.store(!table.is_empty(), Ordering::Release);
    }

    #[must_use]
    pub(super) fn resolve_remapped(&self, req: u64, completed: u64) -> u64 {
        if !self.has_remapped.load(Ordering::Acquire) {
            return req;
        }
        let mut table = lock_unpoison(&self.remapped);
        let resolved = table.resolve(req, completed);
        self.has_remapped.store(!table.is_empty(), Ordering::Release);
        resolved
    }
}

/// Panic-safe guard clearing `PendingWritesSlot::pending_serial` when an in-flight flush finishes,
/// fails without restoring, or unwinds.
pub(super) struct ClearPendingSerialGuard<'a> {
    slot: &'a PendingWritesSlot,
    expected: u64,
}

impl<'a> ClearPendingSerialGuard<'a> {
    #[inline] pub(super) const fn disarmed(slot: &'a PendingWritesSlot) -> Self { Self { slot, expected: 0 } }
    #[inline] pub(super) const fn arm(&mut self, expected: u64) { self.expected = expected; }
    #[inline] pub(super) const fn disarm(&mut self) { self.expected = 0; }
}

impl Drop for ClearPendingSerialGuard<'_> {
    fn drop(&mut self) { self.slot.clear_pending_serial(self.expected); }
}

/// Queue-owned container for the pending direct-write command buffer batch and deferred callbacks.
pub(super) struct PendingWrites {
    state: Mutex<PendingQueue>,
}

impl PendingWrites {
    fn needs_pre_flush(&self, write_bytes: u64, immediate_target: bool) -> bool {
        let state = lock_unpoison(&self.state);
        PendingSlot::plan_append(state.slot.as_ref(), write_bytes, immediate_target).flush_before
    }

    fn take_for_submit(&self) -> (Option<PendingSlot>, Vec<WorkDoneCallback>) {
        lock_unpoison(&self.state).take_all()
    }

    fn restore_finished(
        &self,
        cb: VulkanCommandBuffer,
        reserved_serial: u64,
        work_done: Vec<WorkDoneCallback>,
    ) {
        lock_unpoison(&self.state).restore_finished(cb, reserved_serial, work_done);
    }

    /// Removes and drops any buffered batch strictly outside `submit_lock` and returns its
    /// deferred `on_submitted_work_done` callbacks for the caller to run outside locks.
    pub(super) fn discard(&self, shared: &VulkanDeviceShared) -> Vec<WorkDoneCallback> {
        let (dropped, done) = {
            let _submit = lock_unpoison(&shared.submit_lock);
            take_discard_locked(shared, self)
        };
        drop(dropped);
        done
    }

    fn discard_and_run(&self, shared: &VulkanDeviceShared) {
        run_work_done(self.discard(shared));
    }

    /// Discards any buffered batch and retires its deferred callbacks against the last submitted
    /// serial (or runs them immediately when the device is already lost/destroyed) so callbacks
    /// never fire while earlier GPU submissions remain outstanding.
    fn discard_and_retire(&self, shared: &Arc<VulkanDeviceShared>) {
        retire_work_done(shared, self.discard(shared));
    }
}

impl Drop for PendingWrites {
    fn drop(&mut self) {
        let (slot, work_done) = self.state.get_mut().unwrap_or_else(|e| e.into_inner()).take_all();
        if let Some(slot) = slot {
            let shared = Arc::clone(slot.shared());
            drop_or_flush_slot(&shared, slot, work_done);
        } else {
            run_work_done(work_done);
        }
    }
}

#[inline]
pub(super) fn is_device_lost(shared: &VulkanDeviceShared) -> bool {
    shared.is_lost() || shared.error_hub.is_destroyed_or_lost()
}

fn run_work_done(callbacks: Vec<WorkDoneCallback>) {
    for cb in callbacks {
        cb();
    }
}

fn retire_work_done(shared: &Arc<VulkanDeviceShared>, callbacks: Vec<WorkDoneCallback>) {
    if callbacks.is_empty() {
        return;
    }
    if is_device_lost(shared) {
        run_work_done(callbacks);
        return;
    }
    let serial = shared.sync.last_submitted_serial();
    for cb in callbacks {
        shared.sync.retire_at(shared, serial, RetainedObject::Callback(cb));
    }
}

pub(super) fn extend_callbacks(out: &mut DeferredCallbacks, done: Vec<WorkDoneCallback>) {
    for cb in done {
        out.push(cb);
    }
}

fn drop_or_flush_slot(
    shared: &Arc<VulkanDeviceShared>,
    slot: PendingSlot,
    work_done: Vec<WorkDoneCallback>,
) {
    if is_device_lost(shared) {
        shared.pending_writes.clear_pending_serial(slot.reserved_serial());
        drop(slot);
        run_work_done(work_done);
        return;
    }
    let mut temp = PendingWrites {
        state: Mutex::new(PendingQueueCore { slot: Some(slot), work_done }),
    };
    flush_pending_writes(shared, &temp).ok();
    let (rem_slot, rem_done) = temp.state.get_mut().unwrap_or_else(|e| e.into_inner()).take_all();
    if let Some(rem) = rem_slot {
        shared.pending_writes.clear_pending_serial(rem.reserved_serial());
        drop(rem);
    }
    retire_work_done(shared, rem_done);
}

/// Flushes buffered writes when the last `VulkanQueue` clone drops (discarding on error or loss).
pub(super) fn drop_queue_pending(
    shared: &Arc<VulkanDeviceShared>,
    slot: &mut Option<Arc<PendingWrites>>,
) {
    let Some(pw) = slot.take() else { return };
    if shared.pending_writes.has_pending()
        && shared.pending_writes.is_unique(&pw)
        && flush_pending_writes(shared, &pw).is_err()
    {
        pw.discard_and_retire(shared);
    }
    drop(pw);
}

/// Extracts and finishes any pending batch (plus its deferred callbacks) while `submit_lock` is
/// held, placing a recording encoder in `pending_enc` so it drops outside `submit_lock` on error.
pub(super) fn take_and_finish_pending(
    shared: &VulkanDeviceShared,
    pending_writes: &PendingWrites,
    pending_enc: &mut Option<VulkanCommandEncoder>,
    pending_cb: &mut Option<VulkanCommandBuffer>,
    pending_work_done: &mut Vec<WorkDoneCallback>,
    pending_guard: &mut ClearPendingSerialGuard<'_>,
) -> Result<u64, VulkanError> {
    if !shared.pending_writes.has_pending() {
        return Ok(0);
    }
    let (Some(slot), done) = pending_writes.take_for_submit() else { return Ok(0) };
    *pending_work_done = done;
    let reserved = slot.reserved_serial();
    pending_guard.arm(reserved);
    let (cb, _) = slot.finish_into_cb(pending_enc, VulkanCommandEncoder::finish_in_place)?;
    *pending_cb = Some(cb);
    Ok(reserved)
}

/// Restores `pending_cb` and its deferred `work_done` callbacks on a recoverable pre-submit or
/// `vkQueueSubmit` error; on device loss/destroy leaves `pending_work_done` for the caller to run.
pub(super) fn restore_pending_on_err(
    shared: &VulkanDeviceShared,
    pending_writes: &PendingWrites,
    pending_cb: &mut Option<VulkanCommandBuffer>,
    pending_work_done: &mut Vec<WorkDoneCallback>,
    pending_guard: &mut ClearPendingSerialGuard<'_>,
    reserved: u64,
    err: &VulkanError,
) {
    if is_recoverable_submit_error(is_device_lost(shared), err) {
        if let Some(cb) = pending_cb.take() {
            pending_writes.restore_finished(cb, reserved, core::mem::take(pending_work_done));
            pending_guard.disarm();
        }
    }
}

/// Takes any pending batch and its deferred callbacks under an already-held `submit_lock`; the
/// caller MUST drop the slot and run the callbacks strictly outside `submit_lock`.
pub(super) fn take_discard_locked(
    shared: &VulkanDeviceShared,
    pending_writes: &PendingWrites,
) -> (Option<PendingSlot>, Vec<WorkDoneCallback>) {
    let (taken, done) = pending_writes.take_for_submit();
    if let Some(ref slot) = taken {
        shared.pending_writes.clear_pending_serial(slot.reserved_serial());
    }
    (taken, done)
}

/// Flushes buffered direct writes (forwarding any staged external semaphore waits).
pub(super) fn flush_pending_writes(
    shared: &Arc<VulkanDeviceShared>,
    pw: &PendingWrites,
) -> Result<Option<u64>, VulkanError> {
    if !shared.pending_writes.has_pending() {
        return Ok(None);
    }
    let (res, callbacks) = submit_shared(shared, pw, &mut [], &mut [], super::PresentSignalMode::Never, true);
    run_callbacks(callbacks);
    res
}

/// Flushes buffered direct writes reachable from `shared` without waiting on the GPU (no-op when empty).
pub(crate) fn flush_pending_writes_shared(
    shared: &Arc<VulkanDeviceShared>,
) -> Result<Option<u64>, VulkanError> {
    if !shared.pending_writes.has_pending() {
        return Ok(None);
    }
    let Some(pw) = shared.pending_writes.upgrade() else {
        // The last `VulkanQueue` clone is flushing its final batch inside `PendingWrites::drop`.
        let _submit = lock_unpoison(&shared.submit_lock);
        return Ok(None);
    };
    let res = flush_pending_writes(shared, &pw);
    if res.is_err() && shared.pending_writes.is_unique(&pw) {
        pw.discard_and_retire(shared);
    }
    res
}

fn flush_or_yield_if_pending(
    shared: &Arc<VulkanDeviceShared>,
    expect_serial: Option<u64>,
) -> Result<(), VulkanError> {
    if flush_pending_writes_shared(shared)?.is_none() {
        let cur = shared.pending_writes.pending_serial();
        if expect_serial.map_or(cur != 0, |req| cur == req) {
            std::thread::yield_now();
        }
    }
    Ok(())
}

/// Discards buffered direct writes reachable from `shared` and runs their deferred callbacks.
pub(crate) fn discard_pending_writes_shared(shared: &VulkanDeviceShared) {
    if shared.pending_writes.has_pending() {
        if let Some(pw) = shared.pending_writes.upgrade() {
            pw.discard_and_run(shared);
        }
    }
}

/// Flushes buffered direct writes before `vkQueuePresentKHR` (must run outside `op_lock`).
pub(crate) fn flush_pending_writes_for_present(
    dev: &Arc<VulkanDeviceShared>,
    queue_dev: &Arc<VulkanDeviceShared>,
) {
    if dev.pending_writes.has_pending() && !dev.is_lost() && Arc::ptr_eq(dev, queue_dev) {
        flush_pending_writes_shared(dev).ok();
    }
}

/// Flushes any pending direct writes and returns `submit_lock` while no new writes are buffered.
pub(crate) fn lock_submit_after_pending_flush(
    shared: &Arc<VulkanDeviceShared>,
) -> Result<MutexGuard<'_, ()>, VulkanError> {
    loop {
        if !shared.pending_writes.has_pending() {
            let guard = lock_unpoison(&shared.submit_lock);
            if !shared.pending_writes.has_pending() {
                return Ok(guard);
            }
            drop(guard);
        }
        flush_or_yield_if_pending(shared, None)?;
    }
}

/// Flushes any buffered writes before registering `callback`; if flushing fails and a batch stays
/// stashed for retry, defers `callback` inside `PendingWrites` until that batch actually submits.
pub(super) fn on_submitted_work_done(
    shared: &Arc<VulkanDeviceShared>,
    pw: &PendingWrites,
    callback: impl FnOnce() + Send + Sync + 'static,
) {
    let cb: WorkDoneCallback = Box::new(callback);
    if !shared.pending_writes.has_pending() {
        let serial = shared.sync.last_submitted_serial();
        shared.sync.retire_at(shared, serial, RetainedObject::Callback(cb));
        return;
    }
    match lock_submit_after_pending_flush(shared) {
        Ok(submit_guard) => {
            let serial = shared.sync.last_submitted_serial();
            drop(submit_guard);
            shared.sync.retire_at(shared, serial, RetainedObject::Callback(cb));
        }
        Err(_) => {
            let retire = {
                let _submit = lock_unpoison(&shared.submit_lock);
                let deferred = if is_device_lost(shared) {
                    Err(cb)
                } else {
                    lock_unpoison(&pw.state).defer_work_done_if_active(cb)
                };
                deferred.err().map(|cb| (shared.sync.last_submitted_serial(), cb))
            };
            if let Some((serial, cb)) = retire {
                shared.sync.retire_at(shared, serial, RetainedObject::Callback(cb));
            }
        }
    }
}

#[inline]
fn read_wait_snapshot(shared: &VulkanDeviceShared, req: u64) -> (u64, u64, u64) {
    // Read in reverse of `submit_shared`'s release order (`remap` -> `last_submitted` ->
    // `pending_serial = 0`) so observing a cleared `pending_serial` sees both prior updates.
    let pending = shared.pending_writes.pending_serial();
    let remapped = shared
        .pending_writes
        .resolve_remapped(req, shared.sync.last_completed_serial());
    let last = shared.sync.last_submitted_serial();
    (pending, remapped, last)
}

/// Flushes buffered writes when required by `PollType::Wait` and returns the concrete serial to
/// wait on (remapping any reserved serial displaced by an internal `submit_empty_drain`).
pub(crate) fn resolve_wait_target(
    shared: &Arc<VulkanDeviceShared>,
    submission_index: Option<u64>,
) -> Result<u64, VulkanError> {
    let Some(req) = submission_index else {
        if shared.pending_writes.has_pending() {
            let _submit = lock_submit_after_pending_flush(shared)?;
            return Ok(shared.sync.last_submitted_serial());
        }
        return Ok(shared.sync.last_submitted_serial());
    };
    loop {
        let (pending, remapped, last) = read_wait_snapshot(shared, req);
        match classify_wait_serial(req, last, pending, remapped) {
            WaitTargetDecision::Ready(target) => return Ok(target),
            WaitTargetDecision::FlushAndRetry => flush_or_yield_if_pending(shared, Some(req))?,
            WaitTargetDecision::SyncSubmitLock => {
                {
                    let _submit = lock_unpoison(&shared.submit_lock);
                    let (pending_now, remapped_now, last_now) = read_wait_snapshot(shared, req);
                    if pending_now == 0 || req != pending_now {
                        if remapped_now <= last_now {
                            return Ok(remapped_now);
                        }
                        return Err(VulkanError::WrongSubmissionIndex { requested: req, last: last_now });
                    }
                }
                flush_or_yield_if_pending(shared, Some(req))?;
            }
            WaitTargetDecision::Invalid { last } => {
                return Err(VulkanError::WrongSubmissionIndex { requested: req, last });
            }
        }
    }
}

fn alloc_upload_with_flush<'a>(
    shared: &'a Arc<VulkanDeviceShared>,
    pw: &PendingWrites,
    size: u64,
    align: u64,
    pre_flushed: Option<u64>,
) -> Result<(UploadRef, UploadSliceGuard<'a>), VulkanError> {
    let _ = validate_upload_slice_request(size, align)?;
    let err = match shared.upload_ring.alloc_slice(&shared.raw, &shared.allocator, size, align) {
        Ok(pair) => return Ok(pair),
        Err(err) => err,
    };
    let Some(action) = should_retry_alloc_oom(
        &err,
        shared.pending_writes.has_pending(),
        pre_flushed,
        shared.sync.last_submitted_serial(),
        shared.sync.last_completed_serial(),
    ) else {
        return Err(err);
    };
    let wait_serial = match action {
        OomRetryAction::FlushAndWait => flush_pending_writes(shared, pw)?.or(pre_flushed).or_else(|| {
            let last = shared.sync.last_submitted_serial();
            (last > shared.sync.last_completed_serial()).then_some(last)
        }),
        OomRetryAction::WaitSerial(serial) => Some(serial),
    };
    if let Some(serial) = wait_serial.filter(|&s| s > 0) {
        let _ = shared.sync.wait_for_serial_fence_only(shared, serial, None)?;
    }
    shared.upload_ring.alloc_slice(&shared.raw, &shared.allocator, size, align)
}

fn submit_one_for_image(
    shared: &Arc<VulkanDeviceShared>,
    pw: &PendingWrites,
    cb: VulkanCommandBuffer,
    swapchain_image: Option<(vk::Image, Option<&AtomicBool>)>,
) -> Result<u64, VulkanError> {
    const STALE_SWAPCHAIN: &str = "write_texture target swapchain frame is no longer active";
    let mut cbs = [cb];
    let (res, callbacks) = if let Some((img, frame_live)) = swapchain_image {
        let Some(slot) = lock_unpoison(&shared.active_surfaces).get(&img).cloned() else {
            drop(cbs);
            return Err(VulkanError::InvalidArgument(STALE_SWAPCHAIN));
        };
        let mut guard = lock_unpoison(&slot);
        if frame_live.is_some_and(|live| !live.load(Ordering::Acquire)) {
            drop(guard);
            drop(cbs);
            return Err(VulkanError::InvalidArgument(STALE_SWAPCHAIN));
        }
        let Some(st) = guard.as_mut() else {
            drop(guard);
            drop(cbs);
            return Err(VulkanError::InvalidArgument(STALE_SWAPCHAIN));
        };
        if let Err(err) = check_same_device(shared, &st.generation.device) {
            drop(guard);
            drop(cbs);
            return Err(err);
        }
        let out = submit_shared(shared, pw, &mut cbs, &mut [st], super::PresentSignalMode::Never, false);
        if out.0.is_err() {
            st.submit_failed = true;
        }
        drop(guard);
        out
    } else {
        submit_shared(shared, pw, &mut cbs, &mut [], super::PresentSignalMode::Never, false)
    };
    drop(cbs);
    run_callbacks(callbacks);
    res.map(|opt| opt.unwrap_or_else(|| shared.sync.last_submitted_serial()))
}

enum StageStep {
    Staged(u64),
    FlushThenRetry,
    Err(VulkanError),
}

fn stage_locked(
    shared: &Arc<VulkanDeviceShared>,
    pw: &PendingWrites,
    uref: &UploadRef,
    size: u64,
    discarded: &mut Option<PendingSlot>,
    discarded_done: &mut Vec<WorkDoneCallback>,
    check_mapped: &mut impl FnMut() -> Option<VulkanError>,
    record: &mut impl FnMut(&mut VulkanCommandEncoder, &UploadRef) -> Result<(), VulkanError>,
) -> StageStep {
    if is_device_lost(shared) {
        let (slot, done) = take_discard_locked(shared, pw);
        *discarded = slot;
        *discarded_done = done;
        return StageStep::Err(VulkanError::DeviceLost);
    }
    if let Some(err) = check_mapped() {
        return StageStep::Err(err);
    }
    let mut state = lock_unpoison(&pw.state);
    if PendingSlot::plan_append(state.slot.as_ref(), size, false).flush_before {
        return StageStep::FlushThenRetry;
    }
    let created = state.slot.is_none();
    if created {
        let encoder = match VulkanCommandEncoder::new(shared) {
            Ok(enc) => enc,
            Err(err) => return StageStep::Err(err),
        };
        let reserved = shared.sync.last_submitted_serial().saturating_add(1);
        state.slot = Some(PendingSlotCore::Recording { encoder, reserved_serial: reserved, bytes: 0, ops: 0 });
        shared.pending_writes.set_pending_serial(reserved);
    }
    let Some(PendingSlotCore::Recording { encoder, reserved_serial, bytes, ops }) = state.slot.as_mut()
    else {
        unreachable!("FlushThenRetry returned for Finished slot");
    };
    match record(encoder, uref) {
        Ok(()) => {
            *bytes = bytes.saturating_add(size);
            *ops = ops.saturating_add(1);
            StageStep::Staged(*reserved_serial)
        }
        Err(err) => {
            if created && *ops == 0 {
                let reserved = *reserved_serial;
                *discarded = state.slot.take();
                shared.pending_writes.clear_pending_serial(reserved);
            }
            StageStep::Err(err)
        }
    }
}

fn record_pending_write(
    shared: &Arc<VulkanDeviceShared>,
    pw: &PendingWrites,
    data: &[u8],
    align: u64,
    swapchain_image: Option<(vk::Image, Option<&AtomicBool>)>,
    check_mapped_locked: impl FnMut() -> Option<VulkanError>,
    record: impl FnMut(&mut VulkanCommandEncoder, &UploadRef) -> Result<(), VulkanError>,
) -> Result<u64, VulkanError> {
    let size = data.len() as u64;
    let immediate_target = swapchain_image.is_some();
    let pre_flushed = if shared.pending_writes.has_pending() && pw.needs_pre_flush(size, immediate_target) {
        flush_pending_writes(shared, pw)?
    } else { None };
    let (uref, mut slice) = alloc_upload_with_flush(shared, pw, size, align, pre_flushed)?;
    slice.copy_from_slice(data);
    slice.flush()?;
    commit_pending_upload(shared, pw, uref, swapchain_image, check_mapped_locked, record)
}
fn commit_pending_upload(
    shared: &Arc<VulkanDeviceShared>, pw: &PendingWrites, uref: UploadRef,
    swapchain_image: Option<(vk::Image, Option<&AtomicBool>)>,
    mut check_mapped_locked: impl FnMut() -> Option<VulkanError>,
    mut record: impl FnMut(&mut VulkanCommandEncoder, &UploadRef) -> Result<(), VulkanError>,
) -> Result<u64, VulkanError> {
    let (size, immediate_target) = (uref.size, swapchain_image.is_some());
    // Oversized and swapchain-targeted writes bypass staging and submit directly.
    if plan_pending_write(0, 0, false, size, immediate_target).submit_immediately {
        let mut enc = VulkanCommandEncoder::new(shared)?;
        record(&mut enc, &uref)?;
        drop(uref);
        return submit_one_for_image(shared, pw, enc.finish()?, swapchain_image);
    }
    loop {
        let mut discarded = None;
        let mut discarded_done = Vec::new();
        let step = {
            let _submit = lock_unpoison(&shared.submit_lock);
            stage_locked(
                shared, pw, &uref, size, &mut discarded, &mut discarded_done,
                &mut check_mapped_locked, &mut record,
            )
        };
        drop(discarded);
        run_work_done(discarded_done);
        match step {
            StageStep::Staged(reserved) => { drop(uref); return Ok(reserved); }
            StageStep::FlushThenRetry => { let _ = flush_pending_writes(shared, pw)?; }
            StageStep::Err(err) => { drop(uref); return Err(err); }
        }
    }
}

pub(super) fn write_buffer(
    shared: &Arc<VulkanDeviceShared>,
    pw: &PendingWrites,
    buffer: &VulkanBuffer,
    offset: u64,
    data: &[u8],
) -> Result<u64, VulkanError> {
    check_same_device(shared, &buffer.inner.shared)?;
    if is_device_lost(shared) { pw.discard_and_run(shared); return Err(VulkanError::DeviceLost); }
    if !buffer.usage().contains(BufferUsages::COPY_DST) {
        return Err(VulkanError::InvalidArgument("write_buffer destination lacks COPY_DST"));
    }
    if !offset.is_multiple_of(COPY_BUFFER_ALIGNMENT) || !(data.len() as u64).is_multiple_of(COPY_BUFFER_ALIGNMENT) {
        return Err(VulkanError::InvalidArgument("write_buffer offset and size must be 4-byte aligned"));
    }
    validate_buffer_span(buffer.size(), offset, data.len() as u64)?;
    if buffer.inner.is_mapped_or_pending() { return Err(VulkanError::BufferMapped); }
    if data.is_empty() { return Ok(shared.sync.last_submitted_serial()); }
    record_pending_write(
        shared, pw, data, 4, None,
        || buffer.inner.is_mapped_or_pending().then_some(VulkanError::BufferMapped),
        |enc, uref| enc.copy_upload_to_buffer(uref, buffer, offset, uref.size),
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn write_texture(
    shared: &Arc<VulkanDeviceShared>, pw: &PendingWrites, dst: &VulkanTexture,
    mip_level: u32, origin: Origin3d, aspect: TextureAspect, data: &[u8],
    bytes_per_row: u32, rows_per_image: u32, extent: Extent3d,
) -> Result<u64, VulkanError> {
    check_same_device(shared, &dst.inner.shared)?;
    if is_device_lost(shared) { pw.discard_and_run(shared); return Err(VulkanError::DeviceLost); }
    if !dst.usage().contains(TextureUsages::COPY_DST) {
        return Err(VulkanError::InvalidArgument("copy_upload_to_texture destination lacks COPY_DST"));
    }
    let meta = CopyTextureMeta::from_texture(dst);
    let region = build_buf_img_copy_checked(
        data.len() as u64, 0, bytes_per_row, rows_per_image, meta,
        mip_level, origin, extent, aspect,
    )?;
    let frame_live = dst.inner.swapchain_frame.as_ref().map(|(_, live)| live.as_ref());
    if frame_live.is_some_and(|live| !live.load(Ordering::Acquire)) {
        return Err(VulkanError::InvalidArgument("write_texture target swapchain frame is no longer active"));
    }
    if region.is_none() || data.is_empty() { return Ok(shared.sync.last_submitted_serial()); }
    let swapchain_image = matches!(dst.inner.memory, TextureMemoryKind::Swapchain).then(|| (dst.raw(), frame_live));
    record_pending_write(shared, pw, data, 16, swapchain_image, || None, |enc, uref| {
        enc.copy_upload_to_texture(uref, bytes_per_row, rows_per_image, dst, mip_level, origin, extent, aspect)
    })
}

impl VulkanQueue {
    pub(crate) fn alloc_buffer_write(&self, size: u64) -> Result<(UploadRef, UploadSliceGuard<'_>), VulkanError> {
        let pw = self.shared.pending_writes.upgrade().ok_or(VulkanError::DeviceLost)?;
        alloc_upload_with_flush(&self.shared, &pw, size, 4, None)
    }
    pub(crate) fn commit_buffer_write(
        &self, buf: &VulkanBuffer, offset: u64, uref: UploadRef, slice: UploadSliceGuard<'_>,
    ) -> Result<u64, VulkanError> {
        let pw = self.shared.pending_writes.upgrade().ok_or(VulkanError::DeviceLost)?;
        slice.flush()?;
        let mapped = || if buf.inner.is_mapped_or_pending() { Some(VulkanError::BufferMapped) } else { None };
        commit_pending_upload(&self.shared, &pw, uref, None, mapped, |enc, u| enc.copy_upload_to_buffer(u, buf, offset, u.size))
    }
}
