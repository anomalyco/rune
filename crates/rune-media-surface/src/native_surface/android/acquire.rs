//! Android Vulkan `VK_KHR_external_semaphore_fd` (`SYNC_FD`) GPU wait, off-UI-thread `poll(2)`
//! deferral, and post-submission resource cleanup helpers.

use crate::native_surface::pipeline::completion::{OnRead, ReadWorker};
use crate::native_surface::release;
use crate::native_surface::vk_sync_fd;
use rune_gpu::vk;
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::Duration;

pub(crate) use vk_sync_fd::WaitSemGuard;
pub(super) use vk_sync_fd::{destroy_semaphores, make_wait_step, stage_wait_semaphores};

use super::ndk::OwnedAhb;
use super::ycbcr_blit::BlitInFlight;

/// Per-frame temporary resources held until the GPU copy/blit submission completes.
pub(super) struct InFlightFrame {
    // Field order matters: Vulkan blit descriptor/source handles destroy/drop first, then
    // `src_lease` (keeping the cached blit source slot occupied), then `target` (retaining the
    // pooled `rune_gpu::Texture` and its blit `VkFramebuffer`/`VkImageView`/`VkImage` drop callback),
    // then `lease` (keeping the 3-slot pool entry occupied), then `ahb` releases its NDK refcount
    // (`AHardwareBuffer_release`), and finally `release` notifies the producer once.
    pub(super) blit: Option<BlitInFlight>,
    pub(super) src_lease: Option<Arc<()>>,
    pub(super) target: Option<rune_gpu::Texture>,
    pub(super) lease: Option<Arc<()>>,
    pub(super) ahb: Option<Arc<OwnedAhb>>,
    pub(super) release: Option<Arc<release::ReleaseGuard>>,
}

impl InFlightFrame {
    /// Retires every owned resource in strict dependency order once GPU work finishes (or when
    /// tearing down unsubmitted work).
    pub(super) fn retire(mut self, device: Option<&rune_gpu::Device>) {
        if let Some(blit) = self.blit.take()
            && let Some(dev) = device
        {
            blit.destroy(dev);
        }
        drop(self.src_lease.take());
        drop(self.target.take());
        drop(self.lease.take());
        drop(self.ahb.take());
        drop(self.release.take());
    }
}

/// Imports a dup'd Android `sync_file` fd into a temporary binary `VkSemaphore`.
pub(super) fn import_sync_file_semaphore(
    device: &rune_gpu::Device,
    fd: OwnedFd,
) -> Result<vk::Semaphore, String> {
    vk_sync_fd::import_sync_file_semaphore(
        device,
        fd,
        "AHardwareBuffer import needs wgpu's Vulkan backend",
    )
}

/// Retires temporary wait semaphores, imported AHB Vulkan resources, retained copy/blit targets
/// and pool leases, NDK AHB refcounts, and producer `on_release` guards once `submission`
/// completes on the GPU.
pub(super) fn finish_batch(
    reads: &ReadWorker<(rune_gpu::SubmissionIndex, OnRead)>,
    device: &rune_gpu::Device,
    timeout: Duration,
    submission: rune_gpu::SubmissionIndex,
    wait_sems: Vec<vk::Semaphore>,
    in_flight: Vec<InFlightFrame>,
) {
    if wait_sems.is_empty() && in_flight.is_empty() {
        return;
    }
    let has_vk = !wait_sems.is_empty() || in_flight.iter().any(|f| f.blit.is_some());
    let dev = has_vk.then(|| device.clone());
    let cleanup: OnRead = Box::new(move |result| {
        if result.is_err() {
            // The GPU wait timed out or the device was lost, so the submission may still be
            // executing. Skip destroying `wait_sems` and leak each `InFlightFrame` rather than
            // destroying active Vulkan targets/sources, recycling in-use pool slots, or firing
            // `on_release` while the GPU could still read or write them.
            for frame in in_flight {
                std::mem::forget(frame);
            }
            return;
        }
        if let Some(dev) = &dev {
            destroy_semaphores(dev, wait_sems);
        }
        for frame in in_flight {
            frame.retire(dev.as_ref());
        }
    });
    if let Err((submission, f)) = reads.send((submission, cleanup)) {
        let res = if rune_gpu::health::poll(
            device,
            rune_gpu::PollType::Wait { submission_index: Some(submission), timeout: Some(timeout) },
        )
        .is_ok()
        {
            Ok(())
        } else {
            Err("wait for the AHardwareBuffer copy: read thread stopped".into())
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(res))).ok();
    }
}
