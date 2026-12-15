//! Shared Vulkan `VK_KHR_external_semaphore_fd` (`SYNC_FD`) wait-semaphore helpers, `poll(2)`
//! deferral, and barrier enum-to-`ash::vk` conversions used by `linux` and `android`.

#![allow(unsafe_code)]

use crate::native_surface::dmabuf_barrier::{AccessMask, BarrierSpec, ImageLayout, PipelineStage};
use crate::native_surface::fence::{WaitStep, poll_sync_fd};
use ash::vk;
use std::os::fd::{AsRawFd, OwnedFd};

fn vk_layout(layout: ImageLayout) -> vk::ImageLayout {
    match layout {
        ImageLayout::General => vk::ImageLayout::GENERAL,
        ImageLayout::TransferSrcOptimal => vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        ImageLayout::ShaderReadOnlyOptimal => vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    }
}

fn vk_stage(stage: PipelineStage) -> vk::PipelineStageFlags {
    match stage {
        PipelineStage::TopOfPipe => vk::PipelineStageFlags::TOP_OF_PIPE,
        PipelineStage::Transfer => vk::PipelineStageFlags::TRANSFER,
        PipelineStage::FragmentShader => vk::PipelineStageFlags::FRAGMENT_SHADER,
        PipelineStage::BottomOfPipe => vk::PipelineStageFlags::BOTTOM_OF_PIPE,
        PipelineStage::AllCommands => vk::PipelineStageFlags::ALL_COMMANDS,
    }
}

fn vk_access(access: AccessMask) -> vk::AccessFlags {
    match access {
        AccessMask::None => vk::AccessFlags::empty(),
        AccessMask::TransferRead => vk::AccessFlags::TRANSFER_READ,
        AccessMask::ShaderRead => vk::AccessFlags::SHADER_READ,
        AccessMask::MemoryWrite => vk::AccessFlags::MEMORY_WRITE,
        AccessMask::MemoryReadWrite => vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
    }
}

/// Records `spec` for `(image, aspect_mask)` entries into `cmd`.
pub(crate) fn encode_barrier_into(
    raw: &ash::Device,
    cmd: vk::CommandBuffer,
    spec: BarrierSpec,
    images: &[(vk::Image, vk::ImageAspectFlags)],
) {
    if images.is_empty() {
        return;
    }
    let barriers: Vec<vk::ImageMemoryBarrier<'_>> = images
        .iter()
        .map(|&(image, aspect_mask)| {
            vk::ImageMemoryBarrier::default()
                .src_access_mask(vk_access(spec.src_access))
                .dst_access_mask(vk_access(spec.dst_access))
                .old_layout(vk_layout(spec.old_layout))
                .new_layout(vk_layout(spec.new_layout))
                .src_queue_family_index(spec.src_queue_family)
                .dst_queue_family_index(spec.dst_queue_family)
                .image(image)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                })
        })
        .collect();
    let mem_barrier = spec.memory_barrier.map(|m| {
        vk::MemoryBarrier::default()
            .src_access_mask(vk_access(m.src_access))
            .dst_access_mask(vk_access(m.dst_access))
    });
    let mem_barriers: &[vk::MemoryBarrier<'_>] = mem_barrier.as_slice();
    // SAFETY: `cmd` is recording on `raw`, and every entry in `barriers` is a live single-mip,
    // single-layer 2D `VkImage` on `raw` with a valid aspect mask.
    unsafe {
        raw.cmd_pipeline_barrier(
            cmd,
            vk_stage(spec.src_stage),
            vk_stage(spec.dst_stage),
            vk::DependencyFlags::empty(),
            mem_barriers,
            &[],
            &barriers,
        );
    }
}

/// Records an acquire or release queue-family ownership barrier for `(image, aspect_mask)` entries
/// into a fresh `rune_gpu::CommandBuffer`.
pub(crate) fn encode_barrier_cb(
    device: &rune_gpu::Device,
    label: &str,
    spec: BarrierSpec,
    images: &[(vk::Image, vk::ImageAspectFlags)],
) -> Option<rune_gpu::CommandBuffer> {
    if images.is_empty() {
        return None;
    }
    let mut encoder =
        device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor { label: Some(label) });
    // SAFETY: `encoder` is fresh and unlocked; every entry in `images` is a live single-mip,
    // single-layer `VkImage` belonging to `device` with a spec-valid aspect mask.
    let recorded = unsafe {
        encoder.with_raw_vk_cmd(|raw_dev, cmd| {
            encode_barrier_into(raw_dev, cmd, spec, images);
        })
    }
    .is_some();
    recorded.then(|| encoder.finish())
}

/// Destroys staged binary `VkSemaphore`s when dropped after the waiting direct-sample submission
/// completes on the GPU.
pub(crate) struct WaitSemGuard {
    device: rune_gpu::Device,
    semaphores: Vec<vk::Semaphore>,
}

impl WaitSemGuard {
    pub(crate) fn new(device: rune_gpu::Device, semaphores: Vec<vk::Semaphore>) -> Self {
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
/// transfers to Vulkan strictly on `Ok(())`; on `Err`, `fd` stays an `OwnedFd` and closes cleanly
/// here.
pub(crate) fn import_sync_file_semaphore(
    device: &rune_gpu::Device,
    fd: OwnedFd,
    missing_vulkan_err: &str,
) -> Result<vk::Semaphore, String> {
    let instance = device
        .try_raw_vk_instance()
        .ok_or_else(|| missing_vulkan_err.to_string())?;
    let raw_device = device
        .try_raw_vk_device()
        .ok_or_else(|| missing_vulkan_err.to_string())?;
    // SAFETY: creates a plain binary `VkSemaphore` with default flags on `raw_device`.
    let semaphore =
        unsafe { raw_device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None) }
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
            std::mem::forget(fd);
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
pub(crate) fn stage_wait_semaphores(queue: &rune_gpu::Queue, semaphores: &[vk::Semaphore]) {
    if semaphores.is_empty() {
        return;
    }
    for &sem in semaphores {
        queue.add_vk_wait_semaphore(sem, None, vk::PipelineStageFlags::ALL_COMMANDS);
    }
}

/// Destroys temporary binary `VkSemaphore`s once their waiting GPU submission has completed (or
/// when discarding unsubmitted semaphores on error / `Importer::drop`).
pub(crate) fn destroy_semaphores(device: &rune_gpu::Device, semaphores: Vec<vk::Semaphore>) {
    if semaphores.is_empty() {
        return;
    }
    if let Some(raw_device) = device.try_raw_vk_device() {
        for sem in semaphores {
            // SAFETY: caller guarantees `sem` was either never submitted or its submission finished.
            unsafe { raw_device.destroy_semaphore(sem, None) };
        }
    }
}

/// Builds an off-UI-thread `poll(2)` waiting step over a dup'd `sync_file` descriptor.
pub(crate) fn make_wait_step(fd: OwnedFd) -> WaitStep {
    Box::new(move |timeout_ms| {
        let clamped = i32::try_from(timeout_ms).unwrap_or(i32::MAX);
        poll_sync_fd(fd.as_raw_fd(), clamped)
    })
}
