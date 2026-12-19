//! Pure, GPU-free planning and state transitions for batched direct Vulkan queue writes.
//!
//! Kept separate from [`super::pending_writes`] so batch-cap decisions, OOM retry actions,
//! rollback-slot transitions, deferred work-done callbacks, wait-serial classification, and
//! displaced-serial remapping can be verified without a Vulkan device or `unsafe`.

#![forbid(unsafe_code)]

use rune_alloc::SmallBuf;

use crate::vulkan::VulkanError;
use crate::vulkan::buffer::upload_ring::UPLOAD_SLAB_SIZE;

/// Maximum payload bytes buffered in one pending direct-write batch before flushing (`4 MiB`,
/// matching two standard `UploadRing` slabs inside its 3-slab idle budget).
pub(super) const MAX_PENDING_WRITE_BYTES: u64 = 2 * UPLOAD_SLAB_SIZE;
/// Maximum number of `write_buffer` / `write_texture` operations buffered in one pending batch.
pub(super) const MAX_PENDING_WRITE_OPS: u32 = 256;
const INLINE_REMAPPED_SERIALS: usize = 4;

/// Decision describing how a new direct write interacts with the active pending batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PendingWritePlan {
    pub(super) flush_before: bool,
    pub(super) submit_immediately: bool,
}

/// Computes whether the active batch must flush before recording `write_bytes` and whether the new
/// write must submit immediately instead of staying buffered.
#[inline]
#[must_use]
pub(super) const fn plan_pending_write(
    pending_bytes: u64,
    pending_ops: u32,
    has_stashed_finished: bool,
    write_bytes: u64,
    immediate_target: bool,
) -> PendingWritePlan {
    let has_recording = pending_ops > 0;
    if write_bytes > UPLOAD_SLAB_SIZE {
        return PendingWritePlan {
            flush_before: has_recording || has_stashed_finished,
            submit_immediately: true,
        };
    }
    let exceeds_bytes =
        has_recording && pending_bytes.saturating_add(write_bytes) > MAX_PENDING_WRITE_BYTES;
    PendingWritePlan {
        flush_before: has_stashed_finished
            || exceeds_bytes
            || pending_ops >= MAX_PENDING_WRITE_OPS,
        submit_immediately: immediate_target,
    }
}

/// Active pending-write batch: either accepting writes in a recording encoder or already finished
/// and stashed back after a recoverable pre-submit or `vkQueueSubmit` failure.
pub(super) enum PendingSlotCore<E, C> {
    Recording {
        encoder: E,
        reserved_serial: u64,
        bytes: u64,
        ops: u32,
    },
    Finished {
        cb: C,
        reserved_serial: u64,
    },
}

impl<E, C> PendingSlotCore<E, C> {
    #[inline]
    #[must_use]
    pub(super) const fn reserved_serial(&self) -> u64 {
        match *self {
            Self::Recording {
                reserved_serial, ..
            }
            | Self::Finished {
                reserved_serial, ..
            } => reserved_serial,
        }
    }

    #[inline]
    #[must_use]
    pub(super) fn plan_append(
        slot: Option<&Self>,
        write_bytes: u64,
        immediate_target: bool,
    ) -> PendingWritePlan {
        match slot {
            None => plan_pending_write(0, 0, false, write_bytes, immediate_target),
            Some(Self::Recording { bytes, ops, .. }) => {
                plan_pending_write(*bytes, *ops, false, write_bytes, immediate_target)
            }
            Some(Self::Finished { .. }) => {
                plan_pending_write(0, 0, true, write_bytes, immediate_target)
            }
        }
    }

    /// Moves a recording encoder into `enc_out` (so it drops strictly outside `submit_lock` on
    /// error) and finishes it into a command buffer, or returns an already-finished stashed buffer.
    pub(super) fn finish_into_cb<F>(
        self,
        enc_out: &mut Option<E>,
        finish: F,
    ) -> Result<(C, u64), VulkanError>
    where
        F: FnOnce(&mut E) -> Result<C, VulkanError>,
    {
        match self {
            Self::Recording {
                encoder,
                reserved_serial,
                ..
            } => Ok((finish(enc_out.insert(encoder))?, reserved_serial)),
            Self::Finished {
                cb,
                reserved_serial,
            } => Ok((cb, reserved_serial)),
        }
    }
}

/// Queue state pairing an optional active/stashed batch with deferred `on_submitted_work_done`
/// callbacks waiting for that batch to actually be submitted (non-empty only when `slot.is_some()`).
pub(super) struct PendingQueueCore<E, C, Cb> {
    pub(super) slot: Option<PendingSlotCore<E, C>>,
    pub(super) work_done: Vec<Cb>,
}

impl<E, C, Cb> Default for PendingQueueCore<E, C, Cb> {
    fn default() -> Self {
        Self {
            slot: None,
            work_done: Vec::new(),
        }
    }
}

impl<E, C, Cb> PendingQueueCore<E, C, Cb> {
    pub(super) fn take_all(&mut self) -> (Option<PendingSlotCore<E, C>>, Vec<Cb>) {
        (self.slot.take(), core::mem::take(&mut self.work_done))
    }

    pub(super) fn restore_finished(&mut self, cb: C, reserved_serial: u64, work_done: Vec<Cb>) {
        debug_assert!(
            self.slot.is_none(),
            "pending batch slot must be empty while submit_lock is held"
        );
        self.slot = Some(PendingSlotCore::Finished {
            cb,
            reserved_serial,
        });
        prepend_vec(&mut self.work_done, work_done);
    }

    pub(super) fn defer_work_done_if_active(&mut self, callback: Cb) -> Result<(), Cb> {
        if self.slot.is_some() {
            self.work_done.push(callback);
            Ok(())
        } else {
            Err(callback)
        }
    }
}

/// Prepends `prior` ahead of any items already pushed into `queue`, preserving FIFO order.
pub(super) fn prepend_vec<T>(queue: &mut Vec<T>, mut prior: Vec<T>) {
    if prior.is_empty() {
        return;
    }
    if !queue.is_empty() {
        prior.append(queue);
    }
    *queue = prior;
}

/// Recovery step chosen after `UploadRing::alloc_slice` fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OomRetryAction {
    FlushAndWait,
    WaitSerial(u64),
}

/// Returns the flush/wait action to reclaim staging memory after an `OutOfMemory` allocation error,
/// or `None` when the error is unrelated or no pending/in-flight work exists to reclaim.
#[inline]
#[must_use]
pub(super) const fn should_retry_alloc_oom(
    err: &VulkanError,
    has_pending: bool,
    pre_flushed: Option<u64>,
    last_submitted: u64,
    last_completed: u64,
) -> Option<OomRetryAction> {
    if !matches!(err, VulkanError::OutOfMemory) {
        return None;
    }
    if has_pending {
        return Some(OomRetryAction::FlushAndWait);
    }
    match pre_flushed {
        Some(serial) if serial > 0 => return Some(OomRetryAction::WaitSerial(serial)),
        _ => {}
    }
    if last_submitted > last_completed {
        return Some(OomRetryAction::WaitSerial(last_submitted));
    }
    None
}

/// Returns `true` when a failed submission leaves an unsubmitted finished pending-write command
/// buffer safe to stash back for retry (neither device-lost nor destroyed).
#[inline]
#[must_use]
pub(super) const fn is_recoverable_submit_error(is_lost: bool, err: &VulkanError) -> bool {
    !is_lost && !matches!(err, VulkanError::DeviceLost)
}

/// Wait-target classification for `VulkanDevice::poll(PollType::Wait { submission_index: Some })`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WaitTargetDecision {
    Ready(u64),
    FlushAndRetry,
    SyncSubmitLock,
    Invalid { last: u64 },
}

#[inline]
#[must_use]
pub(super) const fn classify_wait_serial(
    req: u64,
    last_submitted: u64,
    pending_serial: u64,
    remapped: u64,
) -> WaitTargetDecision {
    if pending_serial != 0 && req == pending_serial {
        return WaitTargetDecision::FlushAndRetry;
    }
    if remapped <= last_submitted {
        return WaitTargetDecision::Ready(remapped);
    }
    if pending_serial == 0 {
        return WaitTargetDecision::SyncSubmitLock;
    }
    WaitTargetDecision::Invalid {
        last: last_submitted,
    }
}

/// Maps `reserved_serial -> actual_serial` when an internal `submit_empty_drain` advances the
/// device submission serial between staging a direct write and flushing it.
#[derive(Default)]
pub(super) struct SerialRemapTable {
    entries: SmallBuf<(u64, u64), INLINE_REMAPPED_SERIALS>,
}

impl SerialRemapTable {
    #[inline]
    #[must_use]
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    #[must_use]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    fn prune(&mut self, completed: u64) {
        if completed > 0 && !self.entries.is_empty() {
            self.entries.retain(|&(_, actual)| actual > completed);
        }
    }

    pub(super) fn record(&mut self, reserved: u64, actual: u64, completed: u64) {
        self.prune(completed);
        if actual <= reserved || actual <= completed {
            return;
        }
        for entry in self.entries.iter_mut() {
            if entry.0 == reserved {
                entry.1 = entry.1.max(actual);
                return;
            }
        }
        self.entries.push((reserved, actual));
    }

    #[must_use]
    pub(super) fn resolve(&mut self, req: u64, completed: u64) -> u64 {
        self.prune(completed);
        self.entries
            .iter()
            .find_map(|&(reserved, actual)| (reserved == req).then_some(actual))
            .unwrap_or(req)
    }
}
