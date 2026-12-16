//! Direct Vulkan swapchain (`Arc<SwapchainGeneration>`), `VK_KHR_incremental_present`,
//! one-shot acquire timeouts, Android `VK_SUBOPTIMAL_KHR` pass-through, frame-bound semaphore
//! pairing, discard semaphore consumption, and device-lost-safe RAII teardown (P0-6, P0-7, P1-3, P1-10).

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use core::time::Duration;
use std::sync::{Arc, Mutex};

use super::vk_ffi as vk;

use super::{VulkanError, check_same_device, lock_unpoison};
use super::device::VulkanDeviceShared;
use super::surface::VulkanSurfaceHandle;
use super::sync::{RetainedObject, VulkanQueue};
use crate::types::{Extent3d, SurfaceConfiguration, SurfaceStatus, TextureFormat};

#[path = "swapchain_policy.rs"]
mod policy;

pub use self::policy::{
    PresentRects, PresentRectsMode, clamp_present_rect, select_pre_transform, select_present_mode,
};
pub(crate) use self::policy::{compute_swapchain_extent, resolve_swapchain_view_formats};
use self::policy::{normalize_suboptimal, select_composite_alpha, surface_color_space_to_vk};

pub(crate) struct BinarySemSlot {
    pub(crate) raw: vk::Semaphore,
    pub(crate) previously_used_serial: u64,
}

/// Cycle-free raw handles detached when a `SwapchainGeneration` retires (P0-6, P1-4).
///
/// `surface_handle` is held last and explicitly dropped only after `vkDestroySwapchainKHR` so
/// `vkDestroySurfaceKHR` can never outrace concurrent swapchain destruction.
pub struct SwapchainRetired {
    pub(crate) raw: vk::SwapchainKHR,
    pub(crate) views: Vec<vk::ImageView>,
    pub(crate) semaphores: Vec<vk::Semaphore>,
    pub(crate) surface_handle: Arc<VulkanSurfaceHandle>,
}

impl SwapchainRetired {
    #[inline]
    pub(crate) fn surface_raw(&self) -> vk::SurfaceKHR {
        self.surface_handle.raw
    }

    pub(crate) fn destroy(self, shared: &VulkanDeviceShared) {
        let Self { raw, views, semaphores, surface_handle } = self;
        for view in views {
            // SAFETY: all submissions referencing this swapchain generation have completed.
            unsafe { shared.raw.destroy_image_view(view) };
        }
        for sem in semaphores {
            // SAFETY: all submissions referencing this swapchain generation have completed.
            unsafe { shared.raw.destroy_semaphore(sem) };
        }
        if raw != vk::SwapchainKHR::null() {
            // SAFETY: all acquired textures and submissions referencing `raw` have finished, and
            // `surface_handle` keeps the parent `VkSurfaceKHR` alive across this call.
            unsafe { shared.raw.destroy_swapchain(raw) };
        }
        drop(surface_handle);
    }
}

/// Immutable swapchain generation kept alive via `Arc` by every acquired texture (P0-6).
pub(crate) struct SwapchainGeneration {
    pub(crate) device: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::SwapchainKHR,
    pub(crate) format: TextureFormat,
    pub(crate) extent: vk::Extent2D,
    pub(crate) images: Vec<vk::Image>,
    pub(crate) views: Vec<vk::ImageView>,
    pub(crate) acquire_semaphores: Vec<Mutex<BinarySemSlot>>,
    pub(crate) present_semaphores: Vec<Mutex<BinarySemSlot>>,
    pub(crate) image_layouts: Mutex<Vec<vk::ImageLayout>>,
    pub(crate) last_used_serial: AtomicU64,
    pub(crate) has_presented: AtomicBool,
    pub(crate) defer_retire: AtomicBool,
    pub(crate) surface_handle: Arc<VulkanSurfaceHandle>,
}

impl SwapchainGeneration {
    pub(crate) fn mark_used(&self, serial: u64) {
        self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
    }

    pub(crate) fn image_layout(&self, index: u32) -> vk::ImageLayout {
        lock_unpoison(&self.image_layouts)
            .get(index as usize)
            .copied()
            .unwrap_or(vk::ImageLayout::UNDEFINED)
    }

    pub(crate) fn set_image_layout(&self, index: u32, layout: vk::ImageLayout) {
        if let Some(slot) = lock_unpoison(&self.image_layouts).get_mut(index as usize) {
            *slot = layout;
        }
    }
}

impl Drop for SwapchainGeneration {
    fn drop(&mut self) {
        let mut sems = Vec::with_capacity(self.acquire_semaphores.len() + self.present_semaphores.len());
        for slot in &self.acquire_semaphores {
            let s = lock_unpoison(slot).raw;
            if s != vk::Semaphore::null() { sems.push(s); }
        }
        for slot in &self.present_semaphores {
            let s = lock_unpoison(slot).raw;
            if s != vk::Semaphore::null() { sems.push(s); }
        }
        let retired = SwapchainRetired {
            raw: core::mem::replace(&mut self.raw, vk::SwapchainKHR::null()),
            views: core::mem::take(&mut self.views),
            semaphores: sems,
            surface_handle: Arc::clone(&self.surface_handle),
        };
        if self.defer_retire.load(Ordering::Acquire) {
            self.device.sync.defer_retire(&self.device, RetainedObject::SwapchainGen(retired));
        } else {
            let used = self.last_used_serial.load(Ordering::Acquire);
            self.device.sync.retire_at(&self.device, used, RetainedObject::SwapchainGen(retired));
        }
    }
}

/// RAII cleanup guard destroying partially built swapchain handles on `?` early returns (P1-10).
struct SwapchainBuildGuard<'a> {
    device: &'a VulkanDeviceShared,
    raw: vk::SwapchainKHR,
    views: Vec<vk::ImageView>,
    semaphores: Vec<vk::Semaphore>,
}

impl Drop for SwapchainBuildGuard<'_> {
    fn drop(&mut self) {
        for v in self.views.drain(..) {
            // SAFETY: error-path teardown of freshly created views.
            unsafe { self.device.raw.destroy_image_view(v) };
        }
        for s in self.semaphores.drain(..) {
            // SAFETY: error-path teardown of freshly created semaphores.
            unsafe { self.device.raw.destroy_semaphore(s) };
        }
        if self.raw != vk::SwapchainKHR::null() {
            // SAFETY: error-path teardown of freshly created swapchain.
            unsafe { self.device.raw.destroy_swapchain(self.raw) };
        }
    }
}

/// Result of `VulkanSurface::acquire_next_texture`.
pub enum AcquireOutcome {
    Acquired(VulkanSurfaceTexture),
    Status(SurfaceStatus),
}

/// An acquired swapchain image retaining `Arc<SwapchainGeneration>` across reconfigures (P0-6)
/// and tracking acquire/present semaphore lifecycle (P0-7, P1-3).
pub struct VulkanSurfaceTexture {
    pub(crate) generation: Arc<SwapchainGeneration>,
    pub(crate) index: u32,
    pub(crate) acquire_sem_idx: usize,
    pub(crate) suboptimal: bool,
    pub(crate) acquire_consumed: bool,
    pub(crate) present_signaled: bool,
    pub(crate) presented: bool,
}

impl VulkanSurfaceTexture {
    #[must_use] pub fn raw_image(&self) -> vk::Image { self.generation.images[self.index as usize] }
    #[must_use] pub fn raw_view(&self) -> vk::ImageView { self.generation.views[self.index as usize] }
    #[must_use] pub const fn image_index(&self) -> u32 { self.index }
    #[must_use] pub fn format(&self) -> TextureFormat { self.generation.format }
    #[must_use] pub fn extent(&self) -> Extent3d {
        Extent3d { width: self.generation.extent.width, height: self.generation.extent.height, depth_or_array_layers: 1 }
    }
    #[must_use] pub const fn is_suboptimal(&self) -> bool { self.suboptimal }

    #[must_use]
    pub fn acquire_semaphore(&self) -> vk::Semaphore {
        lock_unpoison(&self.generation.acquire_semaphores[self.acquire_sem_idx]).raw
    }

    #[must_use]
    pub fn present_semaphore(&self) -> vk::Semaphore {
        lock_unpoison(&self.generation.present_semaphores[self.index as usize]).raw
    }

    pub(crate) fn record_layout_barrier(&self, raw: &vk::Device, cmd: vk::CommandBuffer, new: vk::ImageLayout) -> bool {
        let old = self.generation.image_layout(self.index);
        let src = super::state_for_layout(old);
        let dst = super::state_for_layout(new);
        if old == new && !src.has_write_access() { return false; }
        let barrier = vk::ImageMemoryBarrier {
            src_access_mask: src.access,
            dst_access_mask: dst.access,
            old_layout: old,
            new_layout: new,
            src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
            image: self.raw_image(),
            subresource_range: vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            },
            ..Default::default()
        };
        // SAFETY: `self.raw_image()` is kept alive by `self.generation` and `cmd` is recording.
        unsafe { raw.cmd_pipeline_barrier(cmd, src.stage, dst.stage, vk::DependencyFlags::empty(), &[], &[], &[barrier]) };
        self.generation.set_image_layout(self.index, new);
        true
    }

    pub(crate) fn record_submit_consumption(&mut self, serial: u64, signal_present: bool) {
        if !self.acquire_consumed {
            lock_unpoison(&self.generation.acquire_semaphores[self.acquire_sem_idx])
                .previously_used_serial = serial;
            self.acquire_consumed = true;
        }
        self.generation.mark_used(serial);
        if signal_present {
            self.present_signaled = true;
        }
    }

    /// Consumes any unsubmitted binary acquire semaphore and/or signaled unpresented binary
    /// present semaphore via a single empty `vkQueueSubmit` waiting at `TOP_OF_PIPE`, stamping
    /// `previously_used_serial` on every drained slot (P0-7, `VUID-00067`).
    pub(crate) fn consume_pending_semaphores(&mut self) {
        let want_acquire = !self.acquire_consumed;
        let want_present = self.present_signaled && !self.presented;
        if (!want_acquire && !want_present) || self.generation.device.is_lost() {
            self.acquire_consumed = true;
            self.present_signaled = false;
            return;
        }
        let acq_sem = want_acquire.then(|| self.acquire_semaphore()).filter(|s| !s.is_null());
        let pres_sem = want_present
            .then(|| self.present_semaphore())
            .filter(|s| !s.is_null() && Some(*s) != acq_sem);
        let mut wait_sems = Vec::with_capacity(usize::from(acq_sem.is_some()) + usize::from(pres_sem.is_some()));
        let mut wait_stages = Vec::with_capacity(wait_sems.capacity());
        let mut wait_vals = Vec::with_capacity(wait_sems.capacity());
        for sem in acq_sem.into_iter().chain(pres_sem) {
            wait_sems.push(sem);
            wait_stages.push(vk::PipelineStageFlags::TOP_OF_PIPE);
            wait_vals.push(0u64);
        }
        if wait_sems.is_empty() {
            self.acquire_consumed = true;
            self.present_signaled = false;
            return;
        }
        let dev = &self.generation.device;
        let mut hardware_lost = false;
        {
            let _sub = lock_unpoison(&dev.submit_lock);
            if let Ok((serial, signal)) = dev.sync.prepare_submit(&dev.raw) {
                let (mut sig_sems, mut sig_vals) = (Vec::new(), Vec::new());
                let fence = match &signal {
                    super::sync::SubmitSignal::Timeline { semaphore, value } => {
                        sig_sems.push(*semaphore);
                        sig_vals.push(*value);
                        vk::Fence::null()
                    }
                    super::sync::SubmitSignal::Fence { slot, .. } => slot.raw,
                };
                let mut tl = vk::TimelineSemaphoreSubmitInfo {
                    wait_semaphore_value_count: wait_vals.len() as u32,
                    p_wait_semaphore_values: wait_vals.as_ptr(),
                    signal_semaphore_value_count: sig_vals.len() as u32,
                    p_signal_semaphore_values: sig_vals.as_ptr(),
                    ..Default::default()
                };
                let mut info = vk::SubmitInfo {
                    wait_semaphore_count: wait_sems.len() as u32,
                    p_wait_semaphores: wait_sems.as_ptr(),
                    p_wait_dst_stage_mask: wait_stages.as_ptr(),
                    signal_semaphore_count: sig_sems.len() as u32,
                    p_signal_semaphores: sig_sems.as_ptr(),
                    ..Default::default()
                };
                if matches!(signal, super::sync::SubmitSignal::Timeline { .. }) {
                    // SAFETY: `info`, `tl`, and wait/signal slices stay live across `vkQueueSubmit`.
                    unsafe { vk::push_next(&mut info, &mut tl) };
                }
                let res = {
                    let _q = lock_unpoison(&dev.queue_lock);
                    // SAFETY: minimal empty submit consuming signaled acquire/present semaphores.
                    unsafe { dev.raw.queue_submit(dev.graphics_queue, &[info], fence) }
                };
                match res {
                    Ok(()) => {
                        dev.sync.commit_submit(signal, Vec::new());
                        if acq_sem.is_some() {
                            lock_unpoison(&self.generation.acquire_semaphores[self.acquire_sem_idx])
                                .previously_used_serial = serial;
                        }
                        if pres_sem.is_some() {
                            lock_unpoison(&self.generation.present_semaphores[self.index as usize])
                                .previously_used_serial = serial;
                        }
                        self.generation.mark_used(serial);
                    }
                    Err(err) => {
                        dev.sync.rollback_submit(signal);
                        if err == vk::Result::ERROR_DEVICE_LOST {
                            dev.mark_hardware_lost_locked();
                            hardware_lost = true;
                        }
                    }
                }
            }
        }
        if hardware_lost {
            dev.notify_hardware_lost();
        }
        self.acquire_consumed = true;
        self.present_signaled = false;
    }
}

impl Drop for VulkanSurfaceTexture {
    fn drop(&mut self) {
        self.consume_pending_semaphores();
    }
}

/// Active Vulkan swapchain owned by `VulkanSurface`.
pub struct VulkanSwapchain {
    generation: Arc<SwapchainGeneration>,
    next_acquire_index: usize,
    next_acquire_timeout: Option<Duration>,
    present_rects: PresentRects,
}

impl VulkanSwapchain {
    pub(crate) fn create(
        device: &Arc<VulkanDeviceShared>,
        surface_handle: &Arc<VulkanSurfaceHandle>,
        config: &SurfaceConfiguration,
        old: Option<&VulkanSwapchain>,
    ) -> Result<Option<Self>, VulkanError> {
        let surface = surface_handle.raw;
        if !device.instance.raw.has_surface() {
            return Err(VulkanError::Unsupported("VK_KHR_surface"));
        }
        let supports_mutable = device.has_image_format_list
            && device.enabled_extensions.contains(&vk::KHR_SWAPCHAIN_MUTABLE_FORMAT_NAME);
        let vk_view_formats =
            resolve_swapchain_view_formats(config.format, &config.view_formats, supports_mutable)?;
        // SAFETY: `device.physical_device` and `surface` belong to `device.instance`.
        let caps = unsafe { device.instance.raw.get_physical_device_surface_capabilities(device.physical_device, surface) }
            .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfaceCapabilitiesKHR", e))?;
        let Some(extent) = compute_swapchain_extent(config.width, config.height, &caps)? else {
            return Ok(None);
        };
        // SAFETY: `device.physical_device` and `surface` belong to `device.instance`.
        let modes = unsafe { device.instance.raw.get_physical_device_surface_present_modes(device.physical_device, surface) }
            .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfacePresentModesKHR", e))?;

        let vk_format = super::texture_format_to_vk(config.format);
        let desired = config.desired_maximum_frame_latency.saturating_add(1).max(caps.min_image_count);
        let min_image_count = if caps.max_image_count > 0 { desired.min(caps.max_image_count) } else { desired };

        let mut image_usage = super::texture_usage_to_vk(config.usage, config.format) & caps.supported_usage_flags;
        if image_usage.is_empty() { image_usage = vk::ImageUsageFlags::COLOR_ATTACHMENT; }

        let old_handle = old
            .filter(|o| Arc::ptr_eq(&o.generation.device, device))
            .map_or(vk::SwapchainKHR::null(), |o| o.generation.raw);

        let flags = if vk_view_formats.is_some() {
            vk::SwapchainCreateFlagsKHR::MUTABLE_FORMAT
        } else {
            vk::SwapchainCreateFlagsKHR::empty()
        };
        let mut create_info = vk::SwapchainCreateInfoKHR {
            flags,
            surface,
            min_image_count,
            image_format: vk_format,
            image_color_space: surface_color_space_to_vk(config.color_space),
            image_extent: extent,
            image_array_layers: 1,
            image_usage,
            image_sharing_mode: vk::SharingMode::EXCLUSIVE,
            pre_transform: select_pre_transform(caps.supported_transforms, caps.current_transform),
            composite_alpha: select_composite_alpha(config.alpha_mode, caps.supported_composite_alpha),
            present_mode: select_present_mode(config.present_mode, &modes),
            clipped: vk::TRUE,
            old_swapchain: old_handle,
            ..Default::default()
        };
        let mut format_list = vk::ImageFormatListCreateInfo::default();
        if let Some(formats) = &vk_view_formats {
            format_list.view_format_count = formats.len() as u32;
            format_list.p_view_formats = formats.as_ptr();
            // SAFETY: `create_info`, `format_list`, and `vk_view_formats` stay live across `vkCreateSwapchainKHR`.
            unsafe { vk::push_next(&mut create_info, &mut format_list) };
        }

        // SAFETY: `create_info` and any chained `format_list` reference live handles/slices on `device`.
        let raw = unsafe { device.raw.create_swapchain(&create_info) }
            .map_err(|e| VulkanError::from_vk("vkCreateSwapchainKHR", e))?;
        let mut guard = SwapchainBuildGuard { device, raw, views: Vec::new(), semaphores: Vec::new() };

        // SAFETY: `guard.raw` is a newly created live `VkSwapchainKHR`.
        let images = unsafe { device.raw.get_swapchain_images(guard.raw) }
            .map_err(|e| VulkanError::from_vk("vkGetSwapchainImagesKHR", e))?;

        for &image in &images {
            let view_info = vk::ImageViewCreateInfo {
                image,
                view_type: vk::ImageViewType::TYPE_2D,
                format: vk_format,
                subresource_range: vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                },
                ..Default::default()
            };
            // SAFETY: `image` is a live swapchain image with `vk_format`.
            let view = unsafe { device.raw.create_image_view(&view_info) }
                .map_err(|e| VulkanError::from_vk("vkCreateImageView(swapchain)", e))?;
            guard.views.push(view);
        }

        let sem_count = images.len().max(2);
        let mut acquire_semaphores = Vec::with_capacity(sem_count);
        for _ in 0..sem_count {
            // SAFETY: creates a binary acquire semaphore on `device.raw`.
            let s = unsafe { device.raw.create_semaphore(&vk::SemaphoreCreateInfo::default()) }
                .map_err(|e| VulkanError::from_vk("vkCreateSemaphore(acquire)", e))?;
            guard.semaphores.push(s);
            acquire_semaphores.push(Mutex::new(BinarySemSlot { raw: s, previously_used_serial: 0 }));
        }
        let mut present_semaphores = Vec::with_capacity(images.len());
        for _ in 0..images.len() {
            // SAFETY: creates a binary present semaphore on `device.raw`.
            let s = unsafe { device.raw.create_semaphore(&vk::SemaphoreCreateInfo::default()) }
                .map_err(|e| VulkanError::from_vk("vkCreateSemaphore(present)", e))?;
            guard.semaphores.push(s);
            present_semaphores.push(Mutex::new(BinarySemSlot { raw: s, previously_used_serial: 0 }));
        }

        let final_raw = core::mem::replace(&mut guard.raw, vk::SwapchainKHR::null());
        let final_views = core::mem::take(&mut guard.views);
        guard.semaphores.clear();
        drop(guard);

        let image_layouts = Mutex::new(vec![vk::ImageLayout::UNDEFINED; images.len()]);
        Ok(Some(Self {
            generation: Arc::new(SwapchainGeneration {
                device: Arc::clone(device),
                raw: final_raw,
                format: config.format,
                extent,
                images,
                views: final_views,
                acquire_semaphores,
                present_semaphores,
                image_layouts,
                last_used_serial: AtomicU64::new(0),
                has_presented: AtomicBool::new(false),
                defer_retire: AtomicBool::new(false),
                surface_handle: Arc::clone(surface_handle),
            }),
            next_acquire_index: 0,
            next_acquire_timeout: None,
            present_rects: PresentRects::new(device.has_incremental_present, extent),
        }))
    }

    pub(crate) fn device(&self) -> &Arc<VulkanDeviceShared> { &self.generation.device }
    pub(crate) fn has_presented(&self) -> bool { self.generation.has_presented.load(Ordering::Acquire) }
    pub(crate) fn defer_retirement(&self) { self.generation.defer_retire.store(true, Ordering::Release); }
    pub fn set_present_rects(&mut self, rects: &[[i32; 4]]) { self.present_rects.set(rects); }
    #[must_use] pub const fn presents_rects(&self) -> bool { self.present_rects.supported() }
    pub fn set_next_acquire_timeout(&mut self, timeout: Option<Duration>) { self.next_acquire_timeout = timeout; }

    pub fn acquire(&mut self, timeout: Option<Duration>) -> Result<AcquireOutcome, VulkanError> {
        self.present_rects.on_acquire();
        if self.generation.device.is_lost() {
            return Ok(AcquireOutcome::Status(SurfaceStatus::Lost));
        }
        let effective = match (timeout, self.next_acquire_timeout.take()) {
            (Some(t), Some(cap)) => Some(t.min(cap)),
            (None, Some(cap)) => Some(cap),
            (t, None) => t,
        };
        let timeout_ns = effective
            .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
            .unwrap_or(u64::MAX);

        let sem_idx = self.next_acquire_index;
        let (acq_sem, prev_serial) = {
            let slot = lock_unpoison(&self.generation.acquire_semaphores[sem_idx]);
            (slot.raw, slot.previously_used_serial)
        };
        // P0-7: if waiting for the previous submit using `acq_sem` times out, bail immediately so
        // `vkAcquireNextImageKHR` never re-signals an in-flight binary semaphore.
        if prev_serial > 0 && !self.generation.device.sync.wait_for_serial_fence_only(
            &self.generation.device, prev_serial, effective,
        )? {
            return Ok(AcquireOutcome::Status(SurfaceStatus::Timeout));
        }

        // SAFETY: `self.generation.raw` and `acq_sem` are live and idle on `self.generation.device`.
        let result = unsafe {
            self.generation.device.raw.acquire_next_image(
                self.generation.raw, timeout_ns, acq_sem, vk::Fence::null(),
            )
        };
        let (index, raw_suboptimal) = match result {
            Ok(pair) => pair,
            Err(vk::Result::TIMEOUT) => return Ok(AcquireOutcome::Status(SurfaceStatus::Timeout)),
            Err(vk::Result::NOT_READY) if timeout_ns == 0 => return Ok(AcquireOutcome::Status(SurfaceStatus::Timeout)),
            Err(vk::Result::NOT_READY | vk::Result::ERROR_OUT_OF_DATE_KHR) => return Ok(AcquireOutcome::Status(SurfaceStatus::Outdated)),
            Err(vk::Result::ERROR_SURFACE_LOST_KHR) => return Ok(AcquireOutcome::Status(SurfaceStatus::Lost)),
            Err(vk::Result::ERROR_DEVICE_LOST) => {
                self.generation.device.mark_lost();
                return Ok(AcquireOutcome::Status(SurfaceStatus::Lost));
            }
            Err(err) => return Err(VulkanError::from_vk("vkAcquireNextImageKHR", err)),
        };

        self.next_acquire_index = (sem_idx + 1) % self.generation.acquire_semaphores.len();
        self.generation.set_image_layout(index, vk::ImageLayout::UNDEFINED);
        let mut texture = VulkanSurfaceTexture {
            generation: Arc::clone(&self.generation),
            index,
            acquire_sem_idx: sem_idx,
            suboptimal: normalize_suboptimal(raw_suboptimal),
            acquire_consumed: false,
            present_signaled: false,
            presented: false,
        };
        let present_prev = lock_unpoison(&self.generation.present_semaphores[index as usize])
            .previously_used_serial;
        if present_prev > 0 && !self.generation.device.sync.wait_for_serial_fence_only(
            &self.generation.device, present_prev, effective,
        )? {
            texture.consume_pending_semaphores();
            return Ok(AcquireOutcome::Status(SurfaceStatus::Timeout));
        }
        Ok(AcquireOutcome::Acquired(texture))
    }

    pub fn discard(&mut self, mut texture: VulkanSurfaceTexture) {
        self.present_rects.on_discard();
        texture.consume_pending_semaphores();
    }

    pub fn present(&mut self, queue: &VulkanQueue, mut texture: VulkanSurfaceTexture) -> Result<SurfaceStatus, VulkanError> {
        if let Err(err) = check_same_device(&self.generation.device, &queue.shared) {
            texture.consume_pending_semaphores();
            return Err(err);
        }
        if !Arc::ptr_eq(&texture.generation, &self.generation) {
            texture.consume_pending_semaphores();
            return Err(VulkanError::InvalidArgument("surface texture belongs to stale swapchain generation"));
        }
        if !texture.present_signaled {
            texture.consume_pending_semaphores();
            return Err(VulkanError::InvalidArgument("surface texture was not submitted via submit_for_surface before present"));
        }
        if self.generation.device.is_lost() {
            texture.presented = true;
            texture.consume_pending_semaphores();
            return Ok(SurfaceStatus::Lost);
        }
        let wait_sems = [texture.present_semaphore()];
        let swapchains = [self.generation.raw];
        let indices = [texture.index];
        let mut info = vk::PresentInfoKHR {
            wait_semaphore_count: wait_sems.len() as u32,
            p_wait_semaphores: wait_sems.as_ptr(),
            swapchain_count: swapchains.len() as u32,
            p_swapchains: swapchains.as_ptr(),
            p_image_indices: indices.as_ptr(),
            ..Default::default()
        };

        let rects = self.present_rects.take_for_present();
        let region;
        let mut regions;
        if !rects.is_empty() {
            region = [vk::PresentRegionKHR {
                rectangle_count: rects.len() as u32,
                p_rectangles: rects.as_ptr(),
            }];
            regions = vk::PresentRegionsKHR {
                swapchain_count: region.len() as u32,
                p_regions: region.as_ptr(),
                ..Default::default()
            };
            // SAFETY: `info` and `regions` have Vulkan headers and outlive `vkQueuePresentKHR`.
            unsafe { vk::push_next(&mut info, &mut regions) };
        }

        let present_result = {
            let _lock = lock_unpoison(&queue.shared.queue_lock);
            // SAFETY: serialized by `queue_lock`; `info`, `regions`, `region`, and `rects` outlive the call.
            unsafe { self.generation.device.raw.queue_present(queue.shared.graphics_queue, &info) }
        };
        self.generation.has_presented.store(true, Ordering::Release);
        texture.presented = true;
        self.present_rects.on_present_result(present_result.is_ok());

        match present_result {
            Ok(raw_suboptimal) => {
                if normalize_suboptimal(raw_suboptimal) { Ok(SurfaceStatus::Suboptimal) } else { Ok(SurfaceStatus::Good) }
            }
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Ok(SurfaceStatus::Outdated),
            Err(vk::Result::ERROR_SURFACE_LOST_KHR) => Ok(SurfaceStatus::Lost),
            Err(vk::Result::ERROR_DEVICE_LOST) => {
                self.generation.device.mark_lost();
                Ok(SurfaceStatus::Lost)
            }
            Err(err) => Err(VulkanError::from_vk("vkQueuePresentKHR", err)),
        }
    }
}

#[cfg(test)]
#[path = "swapchain_tests.rs"]
mod tests;