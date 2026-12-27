//! Direct Vulkan swapchain (`Arc<SwapchainGeneration>`), `VK_KHR_incremental_present`,
//! one-shot acquire timeouts, Android `VK_SUBOPTIMAL_KHR` pass-through, frame-bound semaphore
//! pairing, discard semaphore consumption, and device-lost-safe RAII teardown (P0-6, P0-7, P1-3, P1-10).

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use core::time::Duration;
use std::sync::{Arc, Mutex, MutexGuard};

use super::vk_ffi as vk;

use super::{VulkanError, check_same_device, lock_unpoison};
use super::device::VulkanDeviceShared;
use super::display_timing::{self, PresentTimingState};
use super::surface::VulkanSurfaceHandle;
use super::sync::{RetainedObject, VulkanQueue, submit_empty_drain};
use crate::types::{Extent3d, PastPresentationTiming, SurfaceConfiguration, SurfaceStatus, TextureFormat};

#[path = "swapchain_policy.rs"]
mod policy;

pub use self::policy::{
    PresentRects, PresentRectsMode, clamp_present_rect, compute_swapchain_extent_for,
    select_pre_transform, select_present_mode,
};
pub(crate) use self::policy::{ActiveSwapchainConfig, acquire_requires_recreate, compute_swapchain_extent, present_requires_recreate, resolve_swapchain_view_formats, uses_pass_through_color_space, vk_color_space_to_flags};
use self::policy::{
    acquired_image_layout, mark_presented_image, normalize_suboptimal,
    plan_swapchain_create_with_pass_through, take_presented_image,
};

pub(crate) struct BinarySemSlot {
    pub(crate) raw: vk::Semaphore,
    pub(crate) previously_used_serial: u64,
    pub(crate) poisoned: bool,
}

impl BinarySemSlot {
    pub(crate) const fn new(raw: vk::Semaphore) -> Self {
        Self { raw, previously_used_serial: 0, poisoned: false }
    }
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
    pub(crate) presented_images_mask: AtomicU32,
    pub(crate) allows_preserving: bool,
    pub(crate) needs_recreate: AtomicBool,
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
    pub(crate) image_preserved: bool,
    pub(crate) submit_failed: bool,
    pub(crate) acquire_consumed: bool,
    pub(crate) present_signaled: bool,
    pub(crate) presented: bool,
}

impl VulkanSurfaceTexture {
    #[must_use] pub fn raw_image(&self) -> vk::Image { self.generation.images[self.index as usize] }
    #[must_use] pub fn raw_view(&self) -> vk::ImageView { self.generation.views[self.index as usize] }
    #[must_use] pub const fn image_index(&self) -> u32 { self.index }
    #[must_use] pub const fn image_preserved(&self) -> bool { self.image_preserved }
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

    fn poison_pending_semaphores(&self, acq: bool, pres: bool, defer_retire: bool) {
        if acq {
            lock_unpoison(&self.generation.acquire_semaphores[self.acquire_sem_idx]).poisoned = true;
        }
        if pres {
            lock_unpoison(&self.generation.present_semaphores[self.index as usize]).poisoned = true;
        }
        self.generation.needs_recreate.store(true, Ordering::Release);
        if defer_retire {
            self.generation.defer_retire.store(true, Ordering::Release);
        }
    }

    /// Consumes any unsubmitted binary acquire semaphore and/or signaled unpresented binary
    /// present semaphore via a single empty `vkQueueSubmit` waiting at `TOP_OF_PIPE`, stamping
    /// `previously_used_serial` and clearing pending flags only after submission succeeds
    /// (P0-7, `VUID-00067`). On failure or device loss, keeps flags pending, poisons the affected
    /// slots, and marks the generation as needing recreation.
    pub(crate) fn consume_pending_semaphores(&mut self) {
        self.consume_pending_semaphores_with(submit_empty_drain);
    }

    fn consume_pending_semaphores_with(
        &mut self,
        submit: impl FnOnce(&VulkanDeviceShared, &[vk::Semaphore]) -> Result<u64, VulkanError>,
    ) {
        let want_acquire = !self.acquire_consumed;
        let want_present = self.present_signaled && !self.presented;
        if !want_acquire && !want_present { return; }
        let read_slot = |slot: &Mutex<BinarySemSlot>| {
            let guard = lock_unpoison(slot);
            (guard.raw, guard.poisoned)
        };
        let acq_slot = want_acquire.then(|| read_slot(&self.generation.acquire_semaphores[self.acquire_sem_idx]));
        let pres_slot = want_present.then(|| read_slot(&self.generation.present_semaphores[self.index as usize]));
        if acq_slot.is_some_and(|(raw, _)| raw.is_null()) { self.acquire_consumed = true; }
        if pres_slot.is_some_and(|(raw, _)| raw.is_null()) { self.present_signaled = false; }
        let acq_live = acq_slot.filter(|&(raw, poisoned)| !raw.is_null() && !poisoned).map(|(raw, _)| raw);
        let pres_live = pres_slot.filter(|&(raw, poisoned)| !raw.is_null() && !poisoned).map(|(raw, _)| raw);
        let pres_distinct = pres_live.filter(|&raw| acq_slot.map(|(a, _)| a) != Some(raw));
        if acq_live.is_none() && pres_distinct.is_none() {
            if pres_live.is_some() { self.poison_pending_semaphores(false, true, false); }
            return;
        }
        let dev = &self.generation.device;
        if dev.is_lost() {
            self.poison_pending_semaphores(acq_live.is_some(), pres_live.is_some(), !dev.is_hardware_lost());
            return;
        }
        let wait_sems: Vec<vk::Semaphore> = acq_live.into_iter().chain(pres_distinct).collect();
        match submit(dev, &wait_sems) {
            Ok(serial) => {
                if acq_live.is_some() {
                    lock_unpoison(&self.generation.acquire_semaphores[self.acquire_sem_idx]).previously_used_serial = serial;
                    self.acquire_consumed = true;
                }
                if pres_live.is_some() {
                    lock_unpoison(&self.generation.present_semaphores[self.index as usize]).previously_used_serial = serial;
                    self.present_signaled = false;
                }
                self.generation.mark_used(serial);
            }
            Err(err) => {
                let is_lost = matches!(err, VulkanError::DeviceLost) || dev.is_hardware_lost();
                self.poison_pending_semaphores(acq_live.is_some(), pres_live.is_some(), !is_lost);
            }
        }
    }
}

impl Drop for VulkanSurfaceTexture {
    fn drop(&mut self) {
        self.consume_pending_semaphores();
        // Without `VK_EXT_swapchain_maintenance1`, dropping an unpresented acquired image cannot
        // release it back to the swapchain; require recreation on the next acquire.
        if !self.presented {
            self.generation.needs_recreate.store(true, Ordering::Release);
        }
    }
}

struct SwapchainState {
    next_acquire_index: usize,
    next_acquire_timeout: Option<Duration>,
    present_rects: PresentRects,
    present_timing: PresentTimingState,
}

/// Active Vulkan swapchain owned by `VulkanSurface` (shared via `Arc` so acquire waits and
/// retirement run outside `VulkanSurface::state`).
pub struct VulkanSwapchain {
    generation: Arc<SwapchainGeneration>,
    presents_rects_supported: bool,
    retired: AtomicBool,
    op_lock: Mutex<()>,
    state: Mutex<SwapchainState>,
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
        let (inst, phd) = (&device.instance.raw, device.physical_device);
        // SAFETY: `phd` and `surface` belong to `device.instance`, and `graphics_queue_family` is valid on `phd`.
        let (caps, formats, modes) = unsafe {
            let can_present = inst
                .get_physical_device_surface_support(phd, device.graphics_queue_family, surface)
                .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfaceSupportKHR", e))?;
            if !can_present {
                return Err(VulkanError::Unsupported("graphics queue family does not support presenting to surface"));
            }
            (
                inst.get_physical_device_surface_capabilities(phd, surface)
                    .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfaceCapabilitiesKHR", e))?,
                inst.get_physical_device_surface_formats(phd, surface)
                    .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfaceFormatsKHR", e))?,
                inst.get_physical_device_surface_present_modes(phd, surface)
                    .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfacePresentModesKHR", e))?,
            )
        };
        let supports_mutable = device.has_image_format_list
            && device.enabled_extensions.contains(&vk::KHR_SWAPCHAIN_MUTABLE_FORMAT_NAME);
        let old_handle = old
            .filter(|o| Arc::ptr_eq(&o.generation.device, device))
            .map_or(vk::SwapchainKHR::null(), |o| o.generation.raw);
        let Some(mut plan) =
            plan_swapchain_create_with_pass_through(surface, config, &caps, &formats, &modes, supports_mutable, surface_handle.is_wayland && device.has_incremental_present, surface_handle.pass_through_color_space.load(Ordering::Acquire), old_handle)?
        else {
            return Ok(None);
        };
        let (extent, vk_format) = (plan.create_info.image_extent, plan.create_info.image_format);
        let mut format_list = vk::ImageFormatListCreateInfo::default();
        if let Some(vf) = &plan.view_formats {
            format_list.view_format_count = vf.len() as u32;
            format_list.p_view_formats = vf.as_ptr();
            // SAFETY: `plan.create_info`, `format_list`, and `plan.view_formats` stay live across `vkCreateSwapchainKHR`.
            unsafe { vk::push_next(&mut plan.create_info, &mut format_list) };
        }
        // SAFETY: `plan.create_info` and any chained `format_list` reference live handles/slices on `device`.
        let raw = unsafe { device.raw.create_swapchain(&plan.create_info) }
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
            acquire_semaphores.push(Mutex::new(BinarySemSlot::new(s)));
        }
        let mut present_semaphores = Vec::with_capacity(images.len());
        for _ in 0..images.len() {
            // SAFETY: creates a binary present semaphore on `device.raw`.
            let s = unsafe { device.raw.create_semaphore(&vk::SemaphoreCreateInfo::default()) }
                .map_err(|e| VulkanError::from_vk("vkCreateSemaphore(present)", e))?;
            guard.semaphores.push(s);
            present_semaphores.push(Mutex::new(BinarySemSlot::new(s)));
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
                presented_images_mask: AtomicU32::new(0),
                allows_preserving: plan.allows_preserving,
                needs_recreate: AtomicBool::new(false),
                defer_retire: AtomicBool::new(false),
                surface_handle: Arc::clone(surface_handle),
            }),
            presents_rects_supported: device.has_incremental_present,
            retired: AtomicBool::new(false),
            op_lock: Mutex::new(()),
            state: Mutex::new(SwapchainState {
                next_acquire_index: 0,
                next_acquire_timeout: None,
                present_rects: PresentRects::new(device.has_incremental_present, extent),
                present_timing: PresentTimingState::new(device.has_display_timing),
            }),
        }))
    }

    pub(crate) fn device(&self) -> &Arc<VulkanDeviceShared> { &self.generation.device }
    pub(crate) fn has_presented(&self) -> bool { self.generation.has_presented.load(Ordering::Acquire) }
    pub(crate) fn defer_retirement(&self) { self.generation.defer_retire.store(true, Ordering::Release); }
    pub(crate) fn lock_for_retire(&self) -> MutexGuard<'_, ()> { lock_unpoison(&self.op_lock) }
    pub(crate) fn mark_retired(&self) { self.retired.store(true, Ordering::Release); }
    pub(crate) fn retire_now(&self) {
        let _op = lock_unpoison(&self.op_lock);
        self.retired.store(true, Ordering::Release);
    }
    pub fn set_present_rects(&self, rects: &[[i32; 4]]) { lock_unpoison(&self.state).present_rects.set(rects); }
    #[must_use] pub const fn presents_rects(&self) -> bool { self.presents_rects_supported }
    pub fn set_next_acquire_timeout(&self, timeout: Option<Duration>) {
        lock_unpoison(&self.state).next_acquire_timeout = timeout;
    }
    #[must_use] pub fn supports_display_timing(&self) -> bool { self.generation.device.has_display_timing }
    pub fn set_next_present_id(&self, id: u32) { lock_unpoison(&self.state).present_timing.set_next(id); }
    #[must_use] pub fn refresh_cycle_duration_ns(&self) -> Option<u64> { display_timing::refresh_cycle_duration_ns(&self.generation, &self.retired, &self.op_lock) }
    pub fn take_past_presentation_timings(&self, out: &mut Vec<PastPresentationTiming>) { display_timing::drain_swapchain(&self.generation, &self.retired, &self.op_lock, out); }

    fn precheck_acquire(&self) -> Option<SurfaceStatus> {
        if self.generation.device.is_lost() {
            Some(SurfaceStatus::Lost)
        } else if self.retired.load(Ordering::Acquire) || self.generation.needs_recreate.load(Ordering::Acquire) {
            Some(SurfaceStatus::Outdated)
        } else {
            None
        }
    }

    pub fn acquire(&self, timeout: Option<Duration>) -> Result<AcquireOutcome, VulkanError> {
        let cap = {
            let mut state = lock_unpoison(&self.state);
            state.present_rects.on_acquire();
            if let Some(status) = self.precheck_acquire() {
                return Ok(AcquireOutcome::Status(status));
            }
            state.next_acquire_timeout.take()
        };
        let effective = match (timeout, cap) {
            (Some(t), Some(c)) => Some(t.min(c)),
            (None, Some(c)) => Some(c),
            (t, None) => t,
        };
        let deadline = effective.and_then(|d| rune_core::time::now().checked_add(d));
        let remaining = || deadline.map(|dl| dl.saturating_duration_since(rune_core::time::now()));

        let (sem_idx, index, raw_suboptimal, image_preserved) = loop {
            if let Some(status) = self.precheck_acquire() {
                return Ok(AcquireOutcome::Status(status));
            }
            let sem_idx = lock_unpoison(&self.state).next_acquire_index;
            let (prev_serial, poisoned) = {
                let slot = lock_unpoison(&self.generation.acquire_semaphores[sem_idx]);
                (slot.previously_used_serial, slot.poisoned)
            };
            if poisoned {
                self.generation.needs_recreate.store(true, Ordering::Release);
                return Ok(AcquireOutcome::Status(SurfaceStatus::Outdated));
            }
            // P0-7: wait strictly outside `op_lock` and `state` so callbacks run while polling
            // cannot deadlock, and bail on timeout instead of re-signaling an in-flight semaphore.
            if prev_serial > 0 && !self.generation.device.sync.wait_for_serial_fence_only(
                &self.generation.device, prev_serial, remaining(),
            )? {
                return Ok(AcquireOutcome::Status(SurfaceStatus::Timeout));
            }

            let timeout_ns = remaining().map_or(u64::MAX, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
            let acquire_res = {
                let _op = lock_unpoison(&self.op_lock);
                if let Some(status) = self.precheck_acquire() {
                    return Ok(AcquireOutcome::Status(status));
                }
                if lock_unpoison(&self.state).next_acquire_index != sem_idx {
                    continue;
                }
                let (acq_sem, cur_serial, cur_poisoned) = {
                    let slot = lock_unpoison(&self.generation.acquire_semaphores[sem_idx]);
                    (slot.raw, slot.previously_used_serial, slot.poisoned)
                };
                if cur_poisoned {
                    self.generation.needs_recreate.store(true, Ordering::Release);
                    return Ok(AcquireOutcome::Status(SurfaceStatus::Outdated));
                }
                if cur_serial != prev_serial {
                    continue;
                }
                // SAFETY: `self.generation.raw` is serialized by `op_lock`, and `acq_sem` is live,
                // unpoisoned, and idle through `prev_serial` on `self.generation.device`.
                let res = unsafe {
                    self.generation.device.raw.acquire_next_image(
                        self.generation.raw, timeout_ns, acq_sem, vk::Fence::null(),
                    )
                };
                match res {
                    Ok(pair) => {
                        let len = self.generation.acquire_semaphores.len();
                        lock_unpoison(&self.state).next_acquire_index = (sem_idx + 1) % len;
                        let preserved = take_presented_image(&self.generation.presented_images_mask, pair.0, self.generation.allows_preserving);
                        self.generation.set_image_layout(pair.0, acquired_image_layout(preserved));
                        Ok((pair.0, pair.1, preserved))
                    }
                    Err(vk::Result::ERROR_DEVICE_LOST) => {
                        self.generation.device.mark_hardware_lost_locked();
                        Err(vk::Result::ERROR_DEVICE_LOST)
                    }
                    Err(err) => Err(err),
                }
            };
            match acquire_res {
                Ok((idx, subopt, preserved)) => break (sem_idx, idx, subopt, preserved),
                Err(vk::Result::TIMEOUT) => return Ok(AcquireOutcome::Status(SurfaceStatus::Timeout)),
                Err(vk::Result::NOT_READY) if timeout_ns == 0 => return Ok(AcquireOutcome::Status(SurfaceStatus::Timeout)),
                Err(vk::Result::NOT_READY | vk::Result::ERROR_OUT_OF_DATE_KHR) => return Ok(AcquireOutcome::Status(SurfaceStatus::Outdated)),
                Err(vk::Result::ERROR_SURFACE_LOST_KHR) => return Ok(AcquireOutcome::Status(SurfaceStatus::Lost)),
                Err(vk::Result::ERROR_DEVICE_LOST) => {
                    self.generation.device.notify_hardware_lost();
                    return Ok(AcquireOutcome::Status(SurfaceStatus::Lost));
                }
                Err(err) => return Err(VulkanError::from_vk("vkAcquireNextImageKHR", err)),
            }
        };

        let texture = VulkanSurfaceTexture {
            generation: Arc::clone(&self.generation),
            index,
            acquire_sem_idx: sem_idx,
            suboptimal: normalize_suboptimal(raw_suboptimal),
            image_preserved,
            submit_failed: false,
            acquire_consumed: false,
            present_signaled: false,
            presented: false,
        };
        self.finalize_acquired(texture, |serial| {
            self.generation.device.sync.wait_for_serial_fence_only(
                &self.generation.device, serial, remaining(),
            )
        })
    }

    fn finalize_acquired(
        &self,
        mut texture: VulkanSurfaceTexture,
        wait_present: impl FnOnce(u64) -> Result<bool, VulkanError>,
    ) -> Result<AcquireOutcome, VulkanError> {
        let (present_prev, present_poisoned) = {
            let slot = lock_unpoison(&self.generation.present_semaphores[texture.index as usize]);
            (slot.previously_used_serial, slot.poisoned)
        };
        if present_poisoned || self.retired.load(Ordering::Acquire) {
            texture.consume_pending_semaphores();
            self.generation.needs_recreate.store(true, Ordering::Release);
            return Ok(AcquireOutcome::Status(SurfaceStatus::Outdated));
        }
        if present_prev > 0 && !wait_present(present_prev)? {
            texture.consume_pending_semaphores();
            self.generation.needs_recreate.store(true, Ordering::Release);
            return Ok(AcquireOutcome::Status(SurfaceStatus::Timeout));
        }
        if self.retired.load(Ordering::Acquire) {
            texture.consume_pending_semaphores();
            self.generation.needs_recreate.store(true, Ordering::Release);
            return Ok(AcquireOutcome::Status(SurfaceStatus::Outdated));
        }
        Ok(AcquireOutcome::Acquired(texture))
    }

    pub fn discard(&self, mut texture: VulkanSurfaceTexture) {
        { let mut st = lock_unpoison(&self.state); st.present_rects.on_discard(); st.present_timing.clear(); }
        texture.consume_pending_semaphores();
        // Without `VK_EXT_swapchain_maintenance1`, an unpresented acquired image stays owned by
        // the application until the swapchain is recreated with `old_swapchain`.
        if !texture.presented {
            texture.generation.needs_recreate.store(true, Ordering::Release);
        }
    }

    pub fn present(&self, queue: &VulkanQueue, texture: VulkanSurfaceTexture) -> Result<SurfaceStatus, VulkanError> {
        super::sync::flush_pending_writes_for_present(&self.generation.device, &queue.shared);
        self.present_with(queue, texture, |info| {
            let _lock = lock_unpoison(&queue.shared.queue_lock);
            // SAFETY: serialized by `op_lock` and `queue_lock`; `info` and any chained present regions outlive the call.
            unsafe { self.generation.device.raw.queue_present(queue.shared.graphics_queue, info) }
        })
    }

    fn present_with(
        &self,
        queue: &VulkanQueue,
        mut texture: VulkanSurfaceTexture,
        submit_present: impl FnOnce(&vk::PresentInfoKHR) -> Result<bool, vk::Result>,
    ) -> Result<SurfaceStatus, VulkanError> {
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
        let abort_lost = |tex: &mut VulkanSurfaceTexture| {
            tex.poison_pending_semaphores(false, true, !self.generation.device.is_hardware_lost());
            tex.present_signaled = false;
            tex.consume_pending_semaphores();
            Ok(SurfaceStatus::Lost)
        };
        if self.generation.device.is_lost() {
            return abort_lost(&mut texture);
        }
        let wait_sems = [texture.present_semaphore()];
        let swapchains = [self.generation.raw];
        let indices = [texture.index];
        let (present_result, device_lost) = {
            let _op = lock_unpoison(&self.op_lock);
            if self.retired.load(Ordering::Acquire) {
                drop(_op);
                texture.consume_pending_semaphores();
                return Ok(SurfaceStatus::Outdated);
            }
            if self.generation.device.is_lost() {
                drop(_op);
                return abort_lost(&mut texture);
            }
            let mut info = vk::PresentInfoKHR {
                wait_semaphore_count: wait_sems.len() as u32,
                p_wait_semaphores: wait_sems.as_ptr(),
                swapchain_count: swapchains.len() as u32,
                p_swapchains: swapchains.as_ptr(),
                p_image_indices: indices.as_ptr(),
                ..Default::default()
            };
            let (rects, present_id) = {
                let mut st = lock_unpoison(&self.state);
                (if texture.submit_failed { st.present_rects.on_discard(); Vec::new() } else { st.present_rects.take_for_present() }, st.present_timing.take_for_present())
            };
            let region;
            let mut regions;
            if !rects.is_empty() {
                region = [vk::PresentRegionKHR { rectangle_count: rects.len() as u32, p_rectangles: rects.as_ptr() }];
                regions = vk::PresentRegionsKHR { swapchain_count: 1, p_regions: region.as_ptr(), ..Default::default() };
                // SAFETY: `info` and `regions` have Vulkan headers and outlive `vkQueuePresentKHR`.
                unsafe { vk::push_next(&mut info, &mut regions) };
            }
            let present_time;
            let mut present_times;
            if present_id != 0 {
                present_time = [vk::PresentTimeGOOGLE { present_id, desired_present_time: 0 }];
                present_times = vk::PresentTimesInfoGOOGLE { swapchain_count: 1, p_times: present_time.as_ptr(), ..Default::default() };
                // SAFETY: `info` and `present_times` have Vulkan headers and outlive `vkQueuePresentKHR`.
                unsafe { vk::push_next(&mut info, &mut present_times) };
            }
            let res = submit_present(&info);
            lock_unpoison(&self.state).present_rects.on_present_result(res.is_ok());
            let mut lost = false;
            match res {
                Ok(_) => {
                    // Only `VK_SUCCESS` and `VK_SUBOPTIMAL_KHR` enqueue the present on the queue.
                    self.generation.has_presented.store(true, Ordering::Release);
                    mark_presented_image(&self.generation.presented_images_mask, texture.index, self.generation.allows_preserving && !texture.submit_failed);
                    texture.presented = true;
                }
                Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY | vk::Result::ERROR_OUT_OF_DEVICE_MEMORY) => {}
                Err(err) => {
                    // Wait-semaphore consumption is implementation-defined; set `has_presented`
                    // under `op_lock` (keeping `texture.presented = false`) so retirement runs
                    // `wait_graphics_queue_idle` and only defers if that wait fails.
                    self.generation.has_presented.store(true, Ordering::Release);
                    if err == vk::Result::ERROR_DEVICE_LOST {
                        self.generation.device.mark_hardware_lost_locked();
                        lost = true;
                    }
                }
            }
            (res, lost)
        };
        if device_lost {
            self.generation.device.notify_hardware_lost();
        }
        match present_result {
            Ok(raw_suboptimal) => {
                if normalize_suboptimal(raw_suboptimal) { Ok(SurfaceStatus::Suboptimal) } else { Ok(SurfaceStatus::Good) }
            }
            Err(err) => {
                self.generation.needs_recreate.store(true, Ordering::Release);
                // Per Vulkan `vkQueuePresentKHR` return-code semantics:
                // - `OUT_OF_HOST_MEMORY` / `OUT_OF_DEVICE_MEMORY`: present was not enqueued and the
                //   wait semaphore was NOT consumed, so drain via `consume_pending_semaphores`
                //   (poisons if drain fails; `VK_EXT_full_screen_exclusive` is not enabled).
                // - `OUT_OF_DATE_KHR` / `SURFACE_LOST_KHR` / `DEVICE_LOST` (and any other error):
                //   wait-semaphore consumption is implementation-defined, so poison the slot and
                //   clear `present_signaled` without pre-setting `defer_retire`; `has_presented`
                //   ensures `retire_displaced_swapchain` waits for queue idle and frees immediately
                //   once idle (or on hardware loss), deferring only on non-loss wait failure.
                match err {
                    vk::Result::ERROR_OUT_OF_HOST_MEMORY | vk::Result::ERROR_OUT_OF_DEVICE_MEMORY => {
                        texture.consume_pending_semaphores();
                        Err(VulkanError::from_vk("vkQueuePresentKHR", err))
                    }
                    other => {
                        texture.poison_pending_semaphores(false, true, false);
                        texture.present_signaled = false;
                        texture.consume_pending_semaphores();
                        match other {
                            vk::Result::ERROR_OUT_OF_DATE_KHR => Ok(SurfaceStatus::Outdated),
                            vk::Result::ERROR_SURFACE_LOST_KHR | vk::Result::ERROR_DEVICE_LOST => Ok(SurfaceStatus::Lost),
                            code => Err(VulkanError::from_vk("vkQueuePresentKHR", code)),
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "swapchain_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "swapchain_preserving_tests.rs"]
mod preserving_tests;