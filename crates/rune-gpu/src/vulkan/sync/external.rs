//! Per-submit external Vulkan semaphore/fence synchronization (`submit_with_vk_sync`),
//! queue-lock-synchronized `wait_idle`, and `VkSubmitInfo` assembly shared with `submit_shared`.

use core::fmt;

use rune_alloc::SmallVec;

use crate::vulkan::command::VulkanCommandBuffer;
use crate::vulkan::device::VulkanDeviceShared;
use crate::vulkan::swapchain::VulkanSurfaceTexture;
use crate::vulkan::sync::SubmitSignal;
use crate::vulkan::sync::present_plan::{
    CbImageState, PresentSignalMode, batch_ends_in_present, plan_target_sem_ops,
    should_signal_present,
};
use crate::vulkan::vk_ffi as vk;
use crate::vulkan::{VulkanError, check_same_device, lock_unpoison};

use super::{
    DeferredCallbacks, INLINE_SUBMIT_SCRATCH, VulkanQueue, VulkanQueueWait, fail_cbs,
    run_callbacks, submit_shared_with_sync,
};

/// Caller-owned external `VkSemaphore` wait bound strictly to one `submit_with_vk_sync` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VkExternalWait {
    /// Non-zero raw `VkSemaphore` handle belonging to the same logical device.
    pub semaphore_raw: u64,
    /// `None` for a binary semaphore; `Some(v)` for a timeline semaphore (requires timeline
    /// semaphore support on the device).
    pub value: Option<u64>,
    /// Non-zero raw `VkPipelineStageFlags` without `VK_PIPELINE_STAGE_HOST_BIT`.
    pub stage_mask: u32,
}

/// Caller-owned external `VkSemaphore` signal bound strictly to one `submit_with_vk_sync` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VkExternalSignal {
    /// Non-zero raw `VkSemaphore` handle belonging to the same logical device.
    pub semaphore_raw: u64,
    /// `None` for a binary semaphore; `Some(v)` for a timeline semaphore (requires timeline
    /// semaphore support on the device).
    pub value: Option<u64>,
}

/// Error returned by fallible Vulkan queue submission and `Queue::wait_idle`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VkSubmitError {
    /// Rejected strictly before `vkQueueSubmit`; zero external waits, signals, or fences were
    /// consumed.
    PreSubmitRejected(String),
    /// Device was already lost before `vkQueueSubmit` (`submitted = false`) or lost during the
    /// Vulkan queue operation (`submitted = true`).
    DeviceLost { submitted: bool },
    /// `vkQueueSubmit` (or queue idle wait) returned a non-device-lost raw `VkResult`.
    QueueSubmitFailed(i32),
}

impl fmt::Display for VkSubmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PreSubmitRejected(msg) => write!(f, "Vulkan submit rejected before submit: {msg}"),
            Self::DeviceLost { submitted: false } => {
                f.write_str("Vulkan device was already lost before submit")
            }
            Self::DeviceLost { submitted: true } => {
                f.write_str("Vulkan device lost during queue operation")
            }
            Self::QueueSubmitFailed(code) => {
                write!(f, "Vulkan queue operation failed with VkResult {code}")
            }
        }
    }
}

impl std::error::Error for VkSubmitError {}

/// Selects whether a submission drains `PendingWritesSlot::pending_waits` or uses caller-supplied
/// per-submit external synchronization handles without touching `pending_waits`.
#[derive(Clone, Copy)]
pub(super) enum SyncSpec<'a> {
    PendingWaits,
    External {
        waits: &'a [VkExternalWait],
        signals: &'a [VkExternalSignal],
        fence_raw: Option<u64>,
    },
}

/// Internal submission failure distinguishing pre-submit rejection from `vkQueueSubmit` errors
/// while keeping the exact raw `VkResult` for `VkSubmitError::QueueSubmitFailed`.
pub(super) enum SubmitFailure {
    PreSubmit(VulkanError),
    QueueSubmit { raw: vk::Result, mapped: VulkanError },
}

impl SubmitFailure {
    #[inline]
    pub(super) fn into_vulkan_error(self) -> VulkanError {
        match self {
            Self::PreSubmit(err) => err,
            Self::QueueSubmit { mapped, .. } => mapped,
        }
    }

    #[inline]
    pub(super) fn into_external_error(self) -> VkSubmitError {
        match self {
            Self::PreSubmit(VulkanError::DeviceLost) => {
                VkSubmitError::DeviceLost { submitted: false }
            }
            Self::PreSubmit(err) => VkSubmitError::PreSubmitRejected(err.to_string()),
            Self::QueueSubmit { raw, mapped } => {
                if raw == vk::Result::ERROR_DEVICE_LOST || matches!(mapped, VulkanError::DeviceLost)
                {
                    VkSubmitError::DeviceLost { submitted: true }
                } else {
                    VkSubmitError::QueueSubmitFailed(raw.as_raw())
                }
            }
        }
    }
}

/// Validates caller-supplied external sync arguments strictly before `vkQueueSubmit`.
pub(crate) fn validate_external_sync(
    waits: &[VkExternalWait],
    signals: &[VkExternalSignal],
    fence_raw: Option<u64>,
    uses_timeline: bool,
) -> Result<(), VkSubmitError> {
    let host_bit = vk::PipelineStageFlags::HOST.as_raw();
    for w in waits {
        if w.semaphore_raw == 0 {
            return Err(VkSubmitError::PreSubmitRejected(
                "external wait semaphore handle must be non-zero".to_owned(),
            ));
        }
        if w.stage_mask == 0 {
            return Err(VkSubmitError::PreSubmitRejected(
                "external wait stage_mask must be non-zero".to_owned(),
            ));
        }
        if (w.stage_mask & host_bit) != 0 {
            return Err(VkSubmitError::PreSubmitRejected(
                "external wait stage_mask must not include VK_PIPELINE_STAGE_HOST_BIT".to_owned(),
            ));
        }
        if w.value.is_some() && !uses_timeline {
            return Err(VkSubmitError::PreSubmitRejected(
                "external timeline wait semaphore requires timeline semaphore support".to_owned(),
            ));
        }
    }
    for s in signals {
        if s.semaphore_raw == 0 {
            return Err(VkSubmitError::PreSubmitRejected(
                "external signal semaphore handle must be non-zero".to_owned(),
            ));
        }
        if s.value.is_some() && !uses_timeline {
            return Err(VkSubmitError::PreSubmitRejected(
                "external timeline signal semaphore requires timeline semaphore support"
                    .to_owned(),
            ));
        }
    }
    if let Some(fence) = fence_raw {
        if fence == 0 {
            return Err(VkSubmitError::PreSubmitRejected(
                "external fence handle must be non-zero".to_owned(),
            ));
        }
        if !uses_timeline {
            return Err(VkSubmitError::PreSubmitRejected(
                "external fence requires timeline semaphore support (fence slot is occupied by Rune's completion fence)"
                    .to_owned(),
            ));
        }
    }
    Ok(())
}

fn cb_image_state(cb: &VulkanCommandBuffer, image: vk::Image) -> CbImageState {
    if cb.uses.has_raw_vk_cmd() {
        return CbImageState::Other;
    }
    if let Some(tr) = cb
        .uses
        .image_transitions
        .iter()
        .find(|tr| tr.mip == 0 && tr.layer == 0 && tr.texture.raw() == image)
    {
        return if tr.final_state.layout == vk::ImageLayout::PRESENT_SRC_KHR {
            CbImageState::PresentReady
        } else {
            CbImageState::Other
        };
    }
    if cb.uses.touched_images.contains(&image) {
        CbImageState::Other
    } else {
        CbImageState::Untouched
    }
}

/// Resolves per-target present-semaphore signaling for `surface_targets` in submission order.
pub(super) fn plan_surface_signals(
    pending_cb: Option<&VulkanCommandBuffer>,
    command_buffers: &[VulkanCommandBuffer],
    surface_targets: &[&mut VulkanSurfaceTexture],
    mode: PresentSignalMode,
) -> SmallVec<bool, INLINE_SUBMIT_SCRATCH> {
    let mut out = SmallVec::with_capacity(surface_targets.len());
    for target in surface_targets {
        let ends_in_present = mode == PresentSignalMode::WhenReady && {
            let img = target.raw_image();
            batch_ends_in_present(
                pending_cb
                    .into_iter()
                    .chain(command_buffers.iter())
                    .map(|cb| cb_image_state(cb, img)),
            )
        };
        out.push(should_signal_present(mode, ends_in_present));
    }
    out
}

/// Assembles `VkSubmitInfo` (plus `VkTimelineSemaphoreSubmitInfo` when any wait, signal, or Rune
/// completion signal uses a timeline semaphore) and invokes `vkQueueSubmit` under `queue_lock`.
///
/// Returns the drained `staged_waits` (always empty for [`SyncSpec::External`], which never reads
/// or mutates `PendingWritesSlot::pending_waits`) alongside the raw `vkQueueSubmit` result.
pub(super) fn execute_queue_submit(
    shared: &VulkanDeviceShared,
    raw_cbs: &[vk::CommandBuffer],
    surface_targets: &[&mut VulkanSurfaceTexture],
    target_signals: &[bool],
    signal: &SubmitSignal,
    sync_spec: SyncSpec<'_>,
) -> (Vec<VulkanQueueWait>, vk::VkResult<()>) {
    debug_assert_eq!(surface_targets.len(), target_signals.len());
    let (staged_waits, ext_waits, ext_signals, ext_fence) = match sync_spec {
        SyncSpec::PendingWaits => (shared.pending_writes.take_waits(), &[][..], &[][..], None),
        SyncSpec::External { waits, signals, fence_raw } => (Vec::new(), waits, signals, fence_raw),
    };

    let wait_cap = staged_waits.len() + ext_waits.len() + surface_targets.len().saturating_mul(2);
    let mut wait_sems: SmallVec<vk::Semaphore, INLINE_SUBMIT_SCRATCH> =
        SmallVec::with_capacity(wait_cap);
    let mut wait_stages: SmallVec<vk::PipelineStageFlags, INLINE_SUBMIT_SCRATCH> =
        SmallVec::with_capacity(wait_cap);
    let mut wait_vals: SmallVec<u64, INLINE_SUBMIT_SCRATCH> = SmallVec::with_capacity(wait_cap);
    let mut has_timeline = matches!(signal, SubmitSignal::Timeline { .. });

    for w in &staged_waits {
        wait_sems.push(w.semaphore);
        wait_stages.push(w.stage_mask);
        wait_vals.push(w.value.unwrap_or(0));
        has_timeline |= w.value.is_some();
    }
    for w in ext_waits {
        wait_sems.push(vk::Semaphore::from_raw(w.semaphore_raw));
        wait_stages.push(vk::PipelineStageFlags::from_raw(w.stage_mask));
        wait_vals.push(w.value.unwrap_or(0));
        has_timeline |= w.value.is_some();
    }

    let present_sig_count = target_signals.iter().filter(|&&s| s).count();
    let sig_cap = ext_signals.len() + present_sig_count + 1;
    let mut sig_sems: SmallVec<vk::Semaphore, INLINE_SUBMIT_SCRATCH> =
        SmallVec::with_capacity(sig_cap);
    let mut sig_vals: SmallVec<u64, INLINE_SUBMIT_SCRATCH> = SmallVec::with_capacity(sig_cap);

    for s in ext_signals {
        sig_sems.push(vk::Semaphore::from_raw(s.semaphore_raw));
        sig_vals.push(s.value.unwrap_or(0));
        has_timeline |= s.value.is_some();
    }
    for (target, &sig_present) in surface_targets.iter().zip(target_signals.iter()) {
        let ops = plan_target_sem_ops(
            target.acquire_consumed,
            target.present_signaled,
            target.presented,
            sig_present,
        );
        if ops.wait_acquire {
            wait_sems.push(target.acquire_semaphore());
            wait_stages.push(vk::PipelineStageFlags::ALL_COMMANDS);
            wait_vals.push(0);
        }
        if ops.wait_present || ops.signal_present {
            let present_sem = target.present_semaphore();
            if ops.wait_present {
                wait_sems.push(present_sem);
                wait_stages.push(vk::PipelineStageFlags::TOP_OF_PIPE);
                wait_vals.push(0);
            }
            if ops.signal_present {
                sig_sems.push(present_sem);
                sig_vals.push(0);
            }
        }
    }

    let fence = match signal {
        SubmitSignal::Timeline { semaphore, value } => {
            sig_sems.push(*semaphore);
            sig_vals.push(*value);
            ext_fence.map_or_else(vk::Fence::null, vk::Fence::from_raw)
        }
        SubmitSignal::Fence { slot, .. } => {
            debug_assert!(ext_fence.is_none(), "validated before submit");
            slot.raw
        }
    };

    let mut tl_info = vk::TimelineSemaphoreSubmitInfo {
        wait_semaphore_value_count: wait_vals.len() as u32,
        p_wait_semaphore_values: wait_vals.as_ptr(),
        signal_semaphore_value_count: sig_vals.len() as u32,
        p_signal_semaphore_values: sig_vals.as_ptr(),
        ..Default::default()
    };
    let mut submit_info = vk::SubmitInfo {
        wait_semaphore_count: wait_sems.len() as u32,
        p_wait_semaphores: wait_sems.as_ptr(),
        p_wait_dst_stage_mask: wait_stages.as_ptr(),
        command_buffer_count: raw_cbs.len() as u32,
        p_command_buffers: raw_cbs.as_ptr(),
        signal_semaphore_count: sig_sems.len() as u32,
        p_signal_semaphores: sig_sems.as_ptr(),
        ..Default::default()
    };
    if has_timeline {
        // SAFETY: `submit_info` and `tl_info` have Vulkan headers and stay live across `vkQueueSubmit`.
        unsafe { vk::push_next(&mut submit_info, &mut tl_info) };
    }

    let submit_res = {
        let _q_guard = lock_unpoison(&shared.queue_lock);
        // SAFETY: serialized by `queue_lock`; internal handles are verified on this device and
        // caller upholds validity/lifetime of any `SyncSpec::External` handles.
        unsafe { shared.raw.queue_submit(shared.graphics_queue, &[submit_info], fence) }
    };
    (staged_waits, submit_res)
}

impl VulkanQueue {
    /// Fails deferred map callbacks on rejected command buffers outside any lock.
    pub(crate) fn reject_command_buffers(mut cbs: Vec<VulkanCommandBuffer>) {
        if cbs.is_empty() {
            return;
        }
        let callbacks = fail_cbs(&mut cbs);
        drop(cbs);
        run_callbacks(callbacks);
    }

    /// Validates external sync parameters against this queue's timeline-semaphore capability.
    pub(crate) fn validate_external_sync(
        &self,
        waits: &[VkExternalWait],
        signals: &[VkExternalSignal],
        fence_raw: Option<u64>,
    ) -> Result<(), VkSubmitError> {
        validate_external_sync(waits, signals, fence_raw, self.shared.sync.uses_timeline_semaphore())
    }

    /// Submits `cbs` with caller-owned external sync handles without reading or mutating
    /// `PendingWritesSlot::pending_waits`. Returns deferred callbacks so callers holding
    /// surface-slot locks can release them first.
    pub(crate) fn submit_with_external_sync(
        &self,
        mut cbs: Vec<VulkanCommandBuffer>,
        targets: &mut [&mut VulkanSurfaceTexture],
        waits: &[VkExternalWait],
        signals: &[VkExternalSignal],
        fence_raw: Option<u64>,
    ) -> (Result<u64, VkSubmitError>, DeferredCallbacks) {
        if let Err(err) = self.validate_external_sync(waits, signals, fence_raw) {
            return (Err(err), fail_cbs(&mut cbs));
        }
        for t in targets.iter() {
            if let Err(err) = check_same_device(&self.shared, &t.generation.device) {
                return (
                    Err(VkSubmitError::PreSubmitRejected(err.to_string())),
                    fail_cbs(&mut cbs),
                );
            }
        }
        let (res, callbacks) = submit_shared_with_sync(
            &self.shared,
            self.pending(),
            &mut cbs,
            targets,
            PresentSignalMode::Never,
            false,
            SyncSpec::External { waits, signals, fence_raw },
        );
        drop(cbs);
        let mapped = match res {
            Ok(opt) => Ok(opt.unwrap_or_else(|| self.shared.sync.last_submitted_serial())),
            Err(failure) => Err(failure.into_external_error()),
        };
        (mapped, callbacks)
    }

    /// Waits for Rune's graphics queue to become idle under `queue_lock`, falling back to
    /// `vkDeviceWaitIdle` on non-device-loss errors (matching `wait_graphics_queue_idle`).
    pub(crate) fn wait_idle(&self) -> Result<(), VkSubmitError> {
        let shared = &self.shared;
        if shared.is_hardware_lost() {
            return Err(VkSubmitError::DeviceLost { submitted: false });
        }
        let queue_res = {
            let _guard = lock_unpoison(&shared.queue_lock);
            // SAFETY: serialized via `queue_lock`; waits for queued presents and submissions.
            unsafe { shared.raw.queue_wait_idle(shared.graphics_queue) }
        };
        match queue_res {
            Ok(()) => Ok(()),
            Err(vk::Result::ERROR_DEVICE_LOST) => {
                shared.mark_lost();
                Err(VkSubmitError::DeviceLost { submitted: true })
            }
            Err(_) => {
                let dev_res = {
                    let _guard = lock_unpoison(&shared.queue_lock);
                    // SAFETY: serialized via `queue_lock`; fallback wait after non-loss queue error.
                    unsafe { shared.raw.device_wait_idle() }
                };
                match dev_res {
                    Ok(()) => Ok(()),
                    Err(vk::Result::ERROR_DEVICE_LOST) => {
                        shared.mark_lost();
                        Err(VkSubmitError::DeviceLost { submitted: true })
                    }
                    Err(err) => Err(VkSubmitError::QueueSubmitFailed(err.as_raw())),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_external_sync_preconditions() {
        let all_cmds = vk::PipelineStageFlags::ALL_COMMANDS.as_raw();
        let host = vk::PipelineStageFlags::HOST.as_raw();

        assert_eq!(validate_external_sync(&[], &[], None, false), Ok(()));
        assert_eq!(
            validate_external_sync(
                &[VkExternalWait { semaphore_raw: 1, value: Some(5), stage_mask: all_cmds }],
                &[VkExternalSignal { semaphore_raw: 2, value: Some(6) }],
                Some(3),
                true,
            ),
            Ok(())
        );
        assert!(matches!(
            validate_external_sync(
                &[VkExternalWait { semaphore_raw: 0, value: None, stage_mask: all_cmds }],
                &[],
                None,
                true,
            ),
            Err(VkSubmitError::PreSubmitRejected(_))
        ));
        assert!(matches!(
            validate_external_sync(
                &[VkExternalWait { semaphore_raw: 1, value: None, stage_mask: 0 }],
                &[],
                None,
                true,
            ),
            Err(VkSubmitError::PreSubmitRejected(_))
        ));
        assert!(matches!(
            validate_external_sync(
                &[VkExternalWait { semaphore_raw: 1, value: None, stage_mask: host }],
                &[],
                None,
                true,
            ),
            Err(VkSubmitError::PreSubmitRejected(_))
        ));
        assert!(matches!(
            validate_external_sync(
                &[VkExternalWait { semaphore_raw: 1, value: Some(1), stage_mask: all_cmds }],
                &[],
                None,
                false,
            ),
            Err(VkSubmitError::PreSubmitRejected(_))
        ));
        assert!(matches!(
            validate_external_sync(
                &[],
                &[VkExternalSignal { semaphore_raw: 0, value: None }],
                None,
                true,
            ),
            Err(VkSubmitError::PreSubmitRejected(_))
        ));
        assert!(matches!(
            validate_external_sync(
                &[],
                &[VkExternalSignal { semaphore_raw: 2, value: Some(1) }],
                None,
                false,
            ),
            Err(VkSubmitError::PreSubmitRejected(_))
        ));
        assert!(matches!(
            validate_external_sync(&[], &[], Some(0), true),
            Err(VkSubmitError::PreSubmitRejected(_))
        ));
        assert!(matches!(
            validate_external_sync(&[], &[], Some(3), false),
            Err(VkSubmitError::PreSubmitRejected(_))
        ));
    }
}