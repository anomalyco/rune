//! Android Vulkan `VK_KHR_external_semaphore_fd` (`SYNC_FD`) GPU wait, off-UI-thread `poll(2)`
//! deferral, and post-submission resource cleanup helpers.

#![allow(unsafe_code)]

use crate::native_surface::fence::{WaitStep, poll_sync_fd};
use crate::native_surface::pipeline::completion::{OnRead, ReadWorker};
use crate::native_surface::release;
use ash::vk;
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd};
use std::sync::Arc;
use std::time::Duration;
use wgpu::hal::api::Vulkan;

use super::ndk::OwnedAhb;
use super::ycbcr_blit::BlitInFlight;

/// Per-frame temporary resources held until the GPU copy/blit submission completes.
pub(super) struct InFlightFrame {
    // Field order matters: Vulkan blit descriptor/source handles destroy/drop first, then
    // `src_lease` (keeping the cached blit source slot occupied), then `target` (retaining the
    // pooled `wgpu::Texture` and its blit `VkFramebuffer`/`VkImageView`/`VkImage` drop callback),
    // then `lease` (keeping the 3-slot pool entry occupied), then `ahb` releases its NDK refcount
    // (`AHardwareBuffer_release`), and finally `release` notifies the producer once.
    pub(super) blit: Option<BlitInFlight>,
    pub(super) src_lease: Option<Arc<()>>,
    pub(super) target: Option<wgpu::Texture>,
    pub(super) lease: Option<Arc<()>>,
    pub(super) ahb: Option<Arc<OwnedAhb>>,
    pub(super) release: Option<Arc<release::ReleaseGuard>>,
}

impl InFlightFrame {
    /// Retires every owned resource in strict dependency order once GPU work finishes (or when
    /// tearing down unsubmitted work).
    pub(super) fn retire(mut self, device: Option<&wgpu::Device>) {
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

/// Destroys staged binary `VkSemaphore`s when dropped after the waiting direct-sample submission
/// completes on the GPU.
pub(crate) struct WaitSemGuard {
    device: wgpu::Device,
    semaphores: Vec<vk::Semaphore>,
}

impl WaitSemGuard {
    pub(super) fn new(device: wgpu::Device, semaphores: Vec<vk::Semaphore>) -> Self {
        Self { device, semaphores }
    }
}

impl Drop for WaitSemGuard {
    fn drop(&mut self) {
        let sems = std::mem::take(&mut self.semaphores);
        destroy_semaphores(&self.device, sems);
    }
}

/// Imports a dup'd Android `sync_file` fd into a temporary binary `VkSemaphore`.
///
/// Per `VK_KHR_external_semaphore_fd` (`SYNC_FD`), fd ownership transfers to Vulkan strictly on
/// `Ok(())`; on `Err`, `fd` stays an `OwnedFd` and closes cleanly here.
pub(super) fn import_sync_file_semaphore(
    device: &wgpu::Device,
    fd: OwnedFd,
) -> Result<vk::Semaphore, String> {
    // SAFETY: borrows the raw Vulkan device only to create and import a binary `VkSemaphore`.
    let hal = unsafe { device.as_hal::<Vulkan>() }
        .ok_or_else(|| "AHardwareBuffer import needs wgpu's Vulkan backend".to_string())?;
    let instance = hal.shared_instance().raw_instance();
    let raw_device = hal.raw_device();
    // SAFETY: creates a plain binary `VkSemaphore` with default flags on `raw_device`.
    let semaphore = unsafe { raw_device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None) }
        .map_err(|e| format!("create sync_file wait semaphore: {e}"))?;
    let ext = ash::khr::external_semaphore_fd::Device::new(instance, raw_device);
    let raw_fd = fd.as_raw_fd();
    let info = vk::ImportSemaphoreFdInfoKHR::default()
        .semaphore(semaphore)
        .flags(vk::SemaphoreImportFlags::TEMPORARY)
        .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
        .fd(raw_fd);
    // SAFETY: `semaphore` is a fresh binary semaphore on `raw_device` and `raw_fd` is a live
    // `OwnedFd`; `VK_KHR_external_semaphore_fd` is verified enabled by the caller.
    match unsafe { ext.import_semaphore_fd(&info) } {
        Ok(()) => {
            // Vulkan now owns `raw_fd`; release `OwnedFd` without closing it.
            let transferred = fd.into_raw_fd();
            drop(transferred);
            Ok(semaphore)
        }
        Err(e) => {
            drop(fd);
            // SAFETY: `semaphore` was never submitted to any queue.
            unsafe { raw_device.destroy_semaphore(semaphore, None) };
            Err(format!("import sync_file fence semaphore: {e}"))
        }
    }
}

/// Stages temporary binary `VkSemaphore` waits on `queue` immediately before `queue.submit`.
pub(super) fn stage_wait_semaphores(queue: &wgpu::Queue, semaphores: &[vk::Semaphore]) {
    if semaphores.is_empty() {
        return;
    }
    // SAFETY: borrows the raw Vulkan queue only to stage wait semaphores for the next submit.
    if let Some(hal) = unsafe { queue.as_hal::<Vulkan>() } {
        for &sem in semaphores {
            hal.add_wait_semaphore(sem, None, vk::PipelineStageFlags::ALL_COMMANDS);
        }
    }
}

/// Destroys temporary binary `VkSemaphore`s once their waiting submission has completed (or when
/// discarding unsubmitted semaphores on error / `Importer::drop`).
pub(super) fn destroy_semaphores(device: &wgpu::Device, semaphores: Vec<vk::Semaphore>) {
    if semaphores.is_empty() {
        return;
    }
    // SAFETY: borrows the raw Vulkan device while `device` is kept alive by the caller.
    if let Some(hal) = unsafe { device.as_hal::<Vulkan>() } {
        let raw_device = hal.raw_device();
        for sem in semaphores {
            // SAFETY: caller guarantees `sem` was either never submitted or its submission finished.
            unsafe { raw_device.destroy_semaphore(sem, None) };
        }
    }
}

/// Builds an off-UI-thread `poll(2)` waiting step over a dup'd Android `sync_file` descriptor.
pub(super) fn make_wait_step(fd: OwnedFd) -> WaitStep {
    Box::new(move |timeout_ms| {
        let clamped = i32::try_from(timeout_ms).unwrap_or(i32::MAX);
        poll_sync_fd(fd.as_raw_fd(), clamped)
    })
}

/// Retires temporary wait semaphores, imported AHB Vulkan resources, retained copy/blit targets
/// and pool leases, NDK AHB refcounts, and producer `on_release` guards once `submission`
/// completes on the GPU.
pub(super) fn finish_batch(
    reads: &ReadWorker<(wgpu::SubmissionIndex, OnRead)>,
    device: &wgpu::Device,
    timeout: Duration,
    submission: wgpu::SubmissionIndex,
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
            wgpu::PollType::Wait { submission_index: Some(submission), timeout: Some(timeout) },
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