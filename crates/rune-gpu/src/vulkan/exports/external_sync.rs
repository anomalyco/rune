//! Fallible per-submit external Vulkan synchronization, `Queue::wait_idle`, and
//! `Queue::submitted_batch_count` on `vulkan::exports::Queue`.

use rune_alloc::SmallBuf;

use crate::types::SubmissionIndex;
use crate::vulkan::command::VulkanCommandBuffer;
use crate::vulkan::swapchain::VulkanSurfaceTexture;
use crate::vulkan::sync::VulkanQueue;

pub use crate::vulkan::sync::{VkExternalSignal, VkExternalWait, VkSubmitError};

pub use crate::vulkan::external_barrier::{ExternalBarrierOp, ExternalQueueFamily};

use core::sync::atomic::Ordering;
use crate::vulkan::lock_unpoison;
use super::command::{CommandBuffer, CommandEncoder};
use super::resources::{Texture, report_vk_error};
use super::surface::{Queue, peek_matching_active_surfaces};

impl Queue {
    /// Atomically submits `command_buffers` (an empty iterator is valid for sync-only batches) with
    /// caller-owned external waits, signals, and an optional external `VkFence` bound strictly to
    /// this `vkQueueSubmit` under Rune's internal submission and queue locks.
    ///
    /// Never reads or mutates waits staged via [`Self::add_vk_wait_semaphore`].
    ///
    /// # Safety
    /// All raw Vulkan handles in `waits`, `signals`, and `fence_raw` must belong to this queue's
    /// logical device, obey Vulkan wait/signal/fence usage and ordering rules, and outlive GPU
    /// execution of the submitted batch.
    pub unsafe fn submit_with_vk_sync<I>(
        &self,
        command_buffers: I,
        waits: &[VkExternalWait],
        signals: &[VkExternalSignal],
        fence_raw: Option<u64>,
    ) -> Result<SubmissionIndex, VkSubmitError>
    where
        I: IntoIterator<Item = CommandBuffer>,
    {
        let iter = command_buffers.into_iter();
        let mut cbs = Vec::with_capacity(iter.size_hint().0);
        let mut saw_invalid = false;
        for cb in iter {
            match cb.raw {
                Some(raw) => cbs.push(raw),
                None => saw_invalid = true,
            }
        }
        if saw_invalid {
            VulkanQueue::reject_command_buffers(cbs);
            return Err(VkSubmitError::PreSubmitRejected(
                "command buffer is invalid or already consumed".to_owned(),
            ));
        }
        self.submit_with_vk_sync_vec(cbs, waits, signals, fence_raw)
    }

    #[inline(never)]
    fn submit_with_vk_sync_vec(
        &self,
        cbs: Vec<VulkanCommandBuffer>,
        waits: &[VkExternalWait],
        signals: &[VkExternalSignal],
        fence_raw: Option<u64>,
    ) -> Result<SubmissionIndex, VkSubmitError> {
        if let Err(err) = self.0.validate_external_sync(waits, signals, fence_raw) {
            VulkanQueue::reject_command_buffers(cbs);
            return Err(err);
        }
        let has_external_sync = !waits.is_empty() || !signals.is_empty() || fence_raw.is_some();
        let has_stale = cbs.iter().any(crate::vulkan::sync::has_stale_swapchain_ref);
        let matched_slots = if has_stale {
            SmallBuf::new()
        } else {
            peek_matching_active_surfaces(&self.0.shared.active_surfaces, &cbs)
        };
        if !matched_slots.is_empty() && has_external_sync {
            VulkanQueue::reject_command_buffers(cbs);
            return Err(VkSubmitError::PreSubmitRejected(
                "external Vulkan sync cannot be combined with command buffers touching active swapchain surfaces"
                    .to_owned(),
            ));
        }
        let (res, callbacks) = if matched_slots.is_empty() {
            self.0
                .submit_with_external_sync(cbs, &mut [], waits, signals, fence_raw)
        } else {
            let mut guards: SmallBuf<_, 2> = matched_slots
                .iter()
                .map(|s| s.lock().unwrap_or_else(|e| e.into_inner()))
                .collect();
            let submitted = {
                let mut it = guards.iter_mut().filter_map(|g| g.as_mut());
                if let Some(a) = it.next() {
                    let (mut one, mut two, mut many);
                    let ts: &mut [&mut VulkanSurfaceTexture] = match it.next() {
                        None => {
                            one = [a];
                            &mut one
                        }
                        Some(b) => match it.next() {
                            None => {
                                two = [a, b];
                                &mut two
                            }
                            Some(c) => {
                                many = vec![a, b, c];
                                many.extend(it);
                                &mut many
                            }
                        },
                    };
                    let out =
                        self.0
                            .submit_with_external_sync(cbs, ts, waits, signals, fence_raw);
                    if out.0.is_err() {
                        for t in ts {
                            t.submit_failed = true;
                        }
                    }
                    Ok(out)
                } else {
                    Err(cbs)
                }
            };
            drop(guards);
            match submitted {
                Ok(out) => out,
                Err(cbs) => {
                    self.0
                        .submit_with_external_sync(cbs, &mut [], waits, signals, fence_raw)
                }
            }
        };
        for cb in callbacks {
            cb();
        }
        res.map(SubmissionIndex::new)
    }

    /// Waits for Rune's graphics queue to become idle under Rune's internal queue lock.
    pub fn wait_idle(&self) -> Result<(), VkSubmitError> {
        self.0.wait_idle()
    }

    /// Monotonic count of successful `vkQueueSubmit` batches executed on this queue.
    #[must_use]
    pub fn submitted_batch_count(&self) -> u64 {
        self.0.shared.sync.last_submitted_serial()
    }
}

impl CommandEncoder {
    /// Records an external/foreign queue-family ownership transfer and layout barrier for `texture`
    /// (mip 0, layer 0, color aspect), keeping Rune's Vulkan layout tracker and texture lifetime
    /// retention synchronized.
    ///
    /// # Safety
    /// `texture` must be a live single-mip, single-layer color [`Texture`] on this device (and
    /// external when [`ExternalQueueFamily::Foreign`] or [`ExternalQueueFamily::External`] is
    /// requested), and `op` must match actual queue-family ownership and valid Vulkan
    /// layout/stage/access masks.
    pub unsafe fn record_external_image_barrier(
        &mut self,
        texture: &Texture,
        op: ExternalBarrierOp,
    ) {
        let Some(raw) = texture.raw_vulkan() else {
            return;
        };
        let slot = self.slot();
        if slot.active_pass.load(Ordering::Acquire) {
            self.hub.report_validation(
                "CommandEncoder::record_external_image_barrier: cannot record commands while a pass is active",
            );
            return;
        }
        let mut guard = lock_unpoison(&slot.enc);
        let Some(enc) = guard.as_mut() else {
            return;
        };
        // SAFETY: caller upholds texture ownership and Vulkan layout/stage/access invariants.
        if let Err(err) = unsafe { enc.record_external_image_barrier(raw, op) } {
            report_vk_error(&self.hub, &err);
        }
    }
}