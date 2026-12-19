//! Batched direct Vulkan queue writes (`VulkanQueue::write_buffer` and `VulkanQueue::write_texture`).
//!
//! Consecutive writes up to [`UPLOAD_SLAB_SIZE`] record into a single lazily opened
//! `VulkanCommandEncoder` and are prepended ahead of the next `VulkanQueue::submit` batch in the
//! same `vkQueueSubmit` call, sharing encoder creation, pending-init skipping, and
//! submission-ordered layout fixups.
//!
//! # Cycle-free ownership
//! [`VulkanDeviceShared`] holds only a [`PendingWritesSlot`] (`Weak<PendingWrites>` plus lock-free
//! wait metadata), while [`VulkanQueue`] owns the strong `Arc<PendingWrites>`, preventing any
//! `Arc<VulkanDeviceShared>` reference cycle.
//!
//! # Lock ordering
//! - `PendingWritesSlot::weak` is a strict leaf lock never nested with `submit_lock`; callers
//!   always drop `Arc<PendingWrites>` outside `weak`.
//! - `PendingWrites::state` and `PendingWritesSlot::remapped` are strict leaf locks acquired
//!   under `submit_lock` or standalone for brief peeks; neither drops GPU handles or acquires
//!   `submit_lock`.

#![forbid(unsafe_code)]

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use crate::types::{Extent3d, Origin3d, TextureAspect, TextureUsages};
use crate::vulkan::buffer::upload_ring::{UPLOAD_SLAB_SIZE, validate_upload_slice_request};
use crate::vulkan::buffer::{UploadRef, UploadSliceGuard, VulkanBuffer};
use crate::vulkan::command::{VulkanCommandBuffer, VulkanCommandEncoder};
use crate::vulkan::copy_check::{CopyTextureMeta, build_buf_img_copy_checked};
use crate::vulkan::device::{TextureMemoryKind, VulkanDeviceShared, VulkanTexture};
use crate::vulkan::{VulkanError, check_same_device, lock_unpoison, validate_buffer_span};

use super::submit::{run_callbacks, submit_shared};
use super::write_plan::{
    OomRetryAction, PendingSlotCore, SerialRemapTable, WaitTargetDecision, classify_wait_serial,
    should_restore_after_pre_submit_error, should_retry_alloc_oom,
};

pub(super) type PendingSlot = PendingSlotCore<VulkanCommandEncoder, VulkanCommandBuffer>;

impl PendingSlot {
    fn shared(&self) -> &Arc<VulkanDeviceShared> {
        match self {
            Self::Recording { encoder, .. } => &encoder.shared,
            Self::Finished { cb, .. } => &cb.shared,
        }
    }
}

/// Device-owned weak anchor and lock-free metadata for the active [`PendingWrites`] instance.
#[derive(Default)]
pub(crate) struct PendingWritesSlot {
    /// Reserved serial (`>= 1`) of the current pending batch, or `0` when empty. Kept non-zero
    /// across submission under `submit_lock` until `commit_submit` (and any remap) completes.
    pending_serial: AtomicU64,
    has_remapped: AtomicBool,
    weak: Mutex<Weak<PendingWrites>>,
    remapped: Mutex<SerialRemapTable>,
}

impl PendingWritesSlot {
    #[inline]
    #[must_use]
    pub(crate) fn has_pending(&self) -> bool {
        self.pending_serial.load(Ordering::Acquire) != 0
    }

    #[inline]
    #[must_use]
    pub(super) fn pending_serial(&self) -> u64 {
        self.pending_serial.load(Ordering::Acquire)
    }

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
        let fresh = Arc::new(PendingWrites::new());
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
    #[inline]
    pub(super) const fn disarmed(slot: &'a PendingWritesSlot) -> Self {
        Self { slot, expected: 0 }
    }

    #[inline]
    pub(super) const fn arm(&mut self, expected: u64) {
        self.expected = expected;
    }

    #[inline]
    pub(super) const fn disarm(&mut self) {
        self.expected = 0;
    }
}

impl Drop for ClearPendingSerialGuard<'_> {
    fn drop(&mut self) {
        self.slot.clear_pending_serial(self.expected);
    }
}

/// Queue-owned container for the pending direct-write command buffer batch.
pub(super) struct PendingWrites {
    state: Mutex<Option<PendingSlot>>,
}

impl PendingWrites {
    fn new() -> Self {
        Self {
            state: Mutex::new(None),
        }
    }

    fn needs_pre_flush(&self, write_bytes: u64, immediate_target: bool) -> bool {
        let state = lock_unpoison(&self.state);
        PendingSlot::plan_append(state.as_ref(), write_bytes, immediate_target).flush_before
    }

    fn take_for_submit(&self) -> Option<PendingSlot> {
        lock_unpoison(&self.state).take()
    }

    fn restore_finished(&self, cb: VulkanCommandBuffer, reserved_serial: u64) {
        let mut state = lock_unpoison(&self.state);
        debug_assert!(
            state.is_none(),
            "pending batch slot must be empty while submit_lock is held"
        );
        *state = Some(PendingSlotCore::Finished {
            cb,
            reserved_serial,
        });
    }

    /// Removes and drops any buffered batch strictly outside `submit_lock` and `self.state`.
    pub(super) fn discard(&self, shared: &VulkanDeviceShared) {
        let dropped = {
            let _submit = lock_unpoison(&shared.submit_lock);
            take_discard_locked(shared, self)
        };
        drop(dropped);
    }
}

impl Drop for PendingWrites {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = state.take() {
            let shared = Arc::clone(slot.shared());
            drop_or_flush_slot(&shared, slot);
        }
    }
}

#[inline]
fn is_device_lost(shared: &VulkanDeviceShared) -> bool {
    shared.is_lost() || shared.error_hub.is_destroyed_or_lost()
}

fn drop_or_flush_slot(shared: &Arc<VulkanDeviceShared>, slot: PendingSlot) {
    if is_device_lost(shared) {
        shared.pending_writes.clear_pending_serial(slot.reserved_serial());
        drop(slot);
        return;
    }
    let mut temp = PendingWrites {
        state: Mutex::new(Some(slot)),
    };
    flush_pending_writes(shared, &temp).ok();
    if let Some(rem) = temp.state.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
        shared.pending_writes.clear_pending_serial(rem.reserved_serial());
        drop(rem);
    }
}

/// Flushes buffered writes when the last `VulkanQueue` clone drops (discarding on error or loss).
pub(super) fn drop_queue_pending(
    shared: &Arc<VulkanDeviceShared>,
    slot: &mut Option<Arc<PendingWrites>>,
) {
    let Some(pw) = slot.take() else {
        return;
    };
    if shared.pending_writes.has_pending()
        && shared.pending_writes.is_unique(&pw)
        && flush_pending_writes(shared, &pw).is_err()
    {
        pw.discard(shared);
    }
    drop(pw);
}

/// Extracts and finishes any pending batch while `submit_lock` is held, placing a recording encoder
/// into `pending_enc` so it drops strictly outside `submit_lock` even on failure or unwind.
pub(super) fn take_and_finish_pending(
    shared: &VulkanDeviceShared,
    pending_writes: &PendingWrites,
    pending_enc: &mut Option<VulkanCommandEncoder>,
    pending_cb: &mut Option<VulkanCommandBuffer>,
    pending_guard: &mut ClearPendingSerialGuard<'_>,
) -> Result<u64, VulkanError> {
    if !shared.pending_writes.has_pending() {
        return Ok(0);
    }
    let Some(slot) = pending_writes.take_for_submit() else {
        return Ok(0);
    };
    let reserved = slot.reserved_serial();
    pending_guard.arm(reserved);
    let (cb, _) = slot.finish_into_cb(pending_enc, VulkanCommandEncoder::finish_in_place)?;
    *pending_cb = Some(cb);
    Ok(reserved)
}

/// Restores `pending_cb` into `pending_writes` on a recoverable pre-submit error so accepted direct
/// writes survive a rejected user submission.
pub(super) fn restore_pending_on_err(
    shared: &VulkanDeviceShared,
    pending_writes: &PendingWrites,
    pending_cb: &mut Option<VulkanCommandBuffer>,
    pending_guard: &mut ClearPendingSerialGuard<'_>,
    reserved: u64,
    err: &VulkanError,
) {
    let is_lost = is_device_lost(shared) || matches!(err, VulkanError::DeviceLost);
    if should_restore_after_pre_submit_error(is_lost) {
        if let Some(cb) = pending_cb.take() {
            pending_writes.restore_finished(cb, reserved);
            pending_guard.disarm();
        }
    }
}

/// Takes any pending batch under an already-held `submit_lock` and clears its reserved serial;
/// the caller MUST drop the returned `Option<PendingSlot>` strictly outside `submit_lock`.
pub(super) fn take_discard_locked(
    shared: &VulkanDeviceShared,
    pending_writes: &PendingWrites,
) -> Option<PendingSlot> {
    let taken = pending_writes.take_for_submit()?;
    shared.pending_writes.clear_pending_serial(taken.reserved_serial());
    Some(taken)
}

fn flush_pending_writes(
    shared: &Arc<VulkanDeviceShared>,
    pw: &PendingWrites,
) -> Result<Option<u64>, VulkanError> {
    if !shared.pending_writes.has_pending() {
        return Ok(None);
    }
    let (res, callbacks) = submit_shared(shared, pw, None, &mut [], &mut [], false, true);
    run_callbacks(callbacks);
    res
}

fn flush_pending_writes_shared(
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
        pw.discard(shared);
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

/// Discards buffered direct writes reachable from `shared` (used on `Device::destroy` and loss).
pub(crate) fn discard_pending_writes_shared(shared: &VulkanDeviceShared) {
    if shared.pending_writes.has_pending() {
        if let Some(pw) = shared.pending_writes.upgrade() {
            pw.discard(shared);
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
                        return Err(VulkanError::WrongSubmissionIndex {
                            requested: req,
                            last: last_now,
                        });
                    }
                }
                flush_or_yield_if_pending(shared, Some(req))?;
            }
            WaitTargetDecision::Invalid { last } => {
                return Err(VulkanError::WrongSubmissionIndex {
                    requested: req,
                    last,
                });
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
    let err = match shared
        .upload_ring
        .alloc_slice(&shared.raw, &shared.allocator, size, align)
    {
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
        OomRetryAction::FlushAndWait => flush_pending_writes(shared, pw)?
            .or(pre_flushed)
            .or_else(|| {
                let last = shared.sync.last_submitted_serial();
                (last > shared.sync.last_completed_serial()).then_some(last)
            }),
        OomRetryAction::WaitSerial(serial) => Some(serial),
    };
    if let Some(serial) = wait_serial.filter(|&s| s > 0) {
        let _ = shared.sync.wait_for_serial_fence_only(shared, serial, None)?;
    }
    shared
        .upload_ring
        .alloc_slice(&shared.raw, &shared.allocator, size, align)
}

enum StageStep {
    Staged {
        reserved: u64,
        submit_immediately: bool,
    },
    FlushThenRetry,
    Err(VulkanError),
}

fn stage_locked(
    shared: &Arc<VulkanDeviceShared>,
    pw: &PendingWrites,
    uref: &UploadRef,
    size: u64,
    immediate_target: bool,
    discarded: &mut Option<PendingSlot>,
    check_mapped: &mut impl FnMut() -> Option<VulkanError>,
    record: &mut impl FnMut(&mut VulkanCommandEncoder, &UploadRef) -> Result<(), VulkanError>,
) -> StageStep {
    if is_device_lost(shared) {
        *discarded = take_discard_locked(shared, pw);
        return StageStep::Err(VulkanError::DeviceLost);
    }
    if let Some(err) = check_mapped() {
        return StageStep::Err(err);
    }
    let mut state = lock_unpoison(&pw.state);
    let plan = PendingSlot::plan_append(state.as_ref(), size, immediate_target);
    if plan.flush_before {
        return StageStep::FlushThenRetry;
    }
    let created = state.is_none();
    if created {
        let encoder = match VulkanCommandEncoder::new(shared) {
            Ok(enc) => enc,
            Err(err) => return StageStep::Err(err),
        };
        let reserved = shared.sync.last_submitted_serial().saturating_add(1);
        *state = Some(PendingSlotCore::Recording {
            encoder,
            reserved_serial: reserved,
            bytes: 0,
            ops: 0,
        });
        shared.pending_writes.set_pending_serial(reserved);
    }
    let Some(PendingSlotCore::Recording {
        encoder,
        reserved_serial,
        bytes,
        ops,
    }) = state.as_mut()
    else {
        unreachable!("FlushThenRetry returned for Finished slot");
    };
    match record(encoder, uref) {
        Ok(()) => {
            *bytes = bytes.saturating_add(size);
            *ops = ops.saturating_add(1);
            StageStep::Staged {
                reserved: *reserved_serial,
                submit_immediately: plan.submit_immediately,
            }
        }
        Err(err) => {
            if created && *ops == 0 {
                let reserved = *reserved_serial;
                *discarded = state.take();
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
    immediate_target: bool,
    mut check_mapped_locked: impl FnMut() -> Option<VulkanError>,
    mut record: impl FnMut(&mut VulkanCommandEncoder, &UploadRef) -> Result<(), VulkanError>,
) -> Result<u64, VulkanError> {
    let size = data.len() as u64;
    let pre_flushed = if shared.pending_writes.has_pending()
        && pw.needs_pre_flush(size, immediate_target)
    {
        flush_pending_writes(shared, pw)?
    } else {
        None
    };
    let (uref, mut slice) = alloc_upload_with_flush(shared, pw, size, align, pre_flushed)?;
    slice.copy_from_slice(data);
    slice.flush()?;

    // Oversized single writes bypass the pending batch so large transient slabs never sit staged
    // and behavior matches submitting them directly.
    if size > UPLOAD_SLAB_SIZE {
        let mut enc = VulkanCommandEncoder::new(shared)?;
        record(&mut enc, &uref)?;
        drop(uref);
        let mut cbs = [enc.finish()?];
        let (res, callbacks) = submit_shared(shared, pw, None, &mut cbs, &mut [], false, false);
        drop(cbs);
        run_callbacks(callbacks);
        return res.map(|opt| opt.unwrap_or_else(|| shared.sync.last_submitted_serial()));
    }

    loop {
        let mut discarded = None;
        let step = {
            let _submit = lock_unpoison(&shared.submit_lock);
            stage_locked(
                shared,
                pw,
                &uref,
                size,
                immediate_target,
                &mut discarded,
                &mut check_mapped_locked,
                &mut record,
            )
        };
        drop(discarded);
        match step {
            StageStep::Staged {
                reserved,
                submit_immediately,
            } => {
                drop(uref);
                return if submit_immediately {
                    Ok(flush_pending_writes(shared, pw)?.unwrap_or(reserved))
                } else {
                    Ok(reserved)
                };
            }
            StageStep::FlushThenRetry => {
                let _ = flush_pending_writes(shared, pw)?;
            }
            StageStep::Err(err) => {
                drop(uref);
                return Err(err);
            }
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
    if data.is_empty() {
        return Ok(shared.sync.last_submitted_serial());
    }
    if is_device_lost(shared) {
        pw.discard(shared);
        return Err(VulkanError::DeviceLost);
    }
    validate_buffer_span(buffer.size(), offset, data.len() as u64)?;
    if buffer.inner.is_mapped_or_pending() {
        return Err(VulkanError::BufferMapped);
    }
    record_pending_write(
        shared,
        pw,
        data,
        4,
        false,
        || {
            buffer
                .inner
                .is_mapped_or_pending()
                .then_some(VulkanError::BufferMapped)
        },
        |enc, uref| enc.copy_upload_to_buffer(uref, buffer, offset, uref.size),
    )
}

pub(super) fn write_texture(
    shared: &Arc<VulkanDeviceShared>,
    pw: &PendingWrites,
    dst: &VulkanTexture,
    mip_level: u32,
    origin: Origin3d,
    data: &[u8],
    bytes_per_row: u32,
    rows_per_image: u32,
    extent: Extent3d,
) -> Result<u64, VulkanError> {
    check_same_device(shared, &dst.inner.shared)?;
    if data.is_empty() {
        return Ok(shared.sync.last_submitted_serial());
    }
    if is_device_lost(shared) {
        pw.discard(shared);
        return Err(VulkanError::DeviceLost);
    }
    if !dst.usage().contains(TextureUsages::COPY_DST) {
        return Err(VulkanError::InvalidArgument(
            "copy_upload_to_texture destination lacks COPY_DST",
        ));
    }
    let meta = CopyTextureMeta::from_texture(dst);
    let region = build_buf_img_copy_checked(
        data.len() as u64,
        0,
        bytes_per_row,
        rows_per_image,
        meta,
        mip_level,
        origin,
        extent,
        TextureAspect::All,
    )?;
    if region.is_none() {
        return Ok(shared.sync.last_submitted_serial());
    }
    // Flush swapchain-targeted writes immediately so `SurfaceTexture::present` sees updated
    // `committed_layout` before emitting its present layout transition.
    let immediate = matches!(dst.inner.memory, TextureMemoryKind::Swapchain);
    record_pending_write(
        shared,
        pw,
        data,
        16,
        immediate,
        || None,
        |enc, uref| {
            enc.copy_upload_to_texture(
                uref,
                bytes_per_row,
                rows_per_image,
                dst,
                mip_level,
                origin,
                extent,
            )
        },
    )
}
