//! Linux Vulkan `VK_KHR_external_semaphore_fd` (`SYNC_FD`) GPU wait and `poll(2)` deferral helpers.

#![allow(unsafe_code)]

use crate::native_surface::fence::{WaitStep, poll_sync_fd};
use ash::vk;
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd};
use wgpu::hal::api::Vulkan;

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

/// Imports a dup'd `sync_file` fd into a temporary binary `VkSemaphore`.
///
/// Per the Vulkan `VK_KHR_external_semaphore_fd` spec for `SYNC_FD`, ownership of the descriptor
/// transfers to Vulkan strictly on `Ok(())`; on `Err`, `fd` is dropped/closed cleanly here.
pub(super) fn import_sync_file_semaphore(
    device: &wgpu::Device,
    fd: OwnedFd,
) -> Result<vk::Semaphore, String> {
    // SAFETY: borrows the raw Vulkan device only to create and import a binary `VkSemaphore`.
    let hal = unsafe { device.as_hal::<Vulkan>() }
        .ok_or_else(|| "dmabufs need wgpu's Vulkan backend".to_string())?;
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
    // `OwnedFd` checked above; `VK_KHR_external_semaphore_fd` is verified enabled by the caller.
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

/// Destroys temporary binary `VkSemaphore`s once their waiting GPU submission has completed (or
/// when discarding unsubmitted semaphores on `Importer::drop`).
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

/// Builds an off-UI-thread `poll(2)` waiting step over a dup'd `sync_file` descriptor.
pub(super) fn make_wait_step(fd: OwnedFd) -> WaitStep {
    Box::new(move |timeout_ms| {
        let clamped = i32::try_from(timeout_ms).unwrap_or(i32::MAX);
        poll_sync_fd(fd.as_raw_fd(), clamped)
    })
}
/// Wraps producer `on_read` callbacks together with GPU-side `VkSemaphore` cleanup once
/// `submission` completes, or falls back to a bounded wait if the read thread stopped.
pub(super) fn finish_wait_semaphores(
    reads: &crate::native_surface::pipeline::completion::ReadWorker<(
        wgpu::SubmissionIndex,
        crate::native_surface::pipeline::completion::OnRead,
    )>,
    device: &wgpu::Device,
    timeout: std::time::Duration,
    submission: wgpu::SubmissionIndex,
    wait_sems: Vec<vk::Semaphore>,
    callbacks: Vec<crate::native_surface::pipeline::completion::OnRead>,
) {
    use crate::native_surface::pipeline::completion::OnRead;
    if wait_sems.is_empty() && callbacks.is_empty() {
        return;
    }
    let dev_present = !wait_sems.is_empty();
    let dev = dev_present.then(|| device.clone());
    let on_read: OnRead = Box::new(move |result| {
        if let Some(dev) = &dev
            && result.is_ok()
        {
            destroy_semaphores(dev, wait_sems);
        }
        for f in callbacks {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(result.clone()))).ok();
        }
    });
    let has_sems = dev_present;
    if let Err((submission, f)) = reads.send((submission, on_read)) {
        let res = if has_sems
            && device
                .poll(wgpu::PollType::Wait { submission_index: Some(submission), timeout: Some(timeout) })
                .is_ok()
        {
            Ok(())
        } else {
            Err("wait for the dmabuf copy: the dmabuf read thread stopped".into())
        };
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(res))).ok();
    }
}