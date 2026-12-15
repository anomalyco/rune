//! Typed Vulkan window surface creation across Wayland, X11 (XCB & Xlib), and Android.
//!
//! Every surface creation path returns a typed `Result<VulkanSurface, CreateSurfaceError>` —
//! Wayland surface creation never `.expect()` panics when `vkCreateWaylandSurfaceKHR` fails.

use core::time::Duration;
use std::sync::{Arc, Mutex, Weak};

use ash::{khr, vk};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

use super::{VulkanError, lock_unpoison};
use super::device::{VulkanDevice, VulkanDeviceShared};
use super::sync::VulkanQueue;
use super::instance::{VulkanAdapter, VulkanInstance, VulkanInstanceShared};
use super::swapchain::{AcquireOutcome, VulkanSurfaceTexture, VulkanSwapchain};
use crate::types::{
    CompositeAlphaMode, CreateSurfaceError, PresentMode, SurfaceCapabilities, SurfaceColorSpaces,
    SurfaceConfiguration, SurfaceFormatCapabilities, SurfaceStatus, TextureFormat, TextureUsages,
};

enum SurfaceDestroyer {
    Live {
        instance: Arc<VulkanInstanceShared>,
    },
    #[cfg(test)]
    Hook(Option<Box<dyn FnOnce(vk::SurfaceKHR) + Send + Sync>>),
}

/// Reference-counted owner of a `VkSurfaceKHR` that executes `vkDestroySurfaceKHR` on drop.
///
/// Shared via `Arc` by `VulkanSurface`, `SwapchainGeneration`, and `SwapchainRetired` so it is
/// structurally impossible for `vkDestroySurfaceKHR` to run while any live `VulkanSurfaceTexture`,
/// `SwapchainGeneration`, or concurrent `release_retained` thread still owns or destroys a
/// `VkSwapchainKHR` for this surface.
pub(crate) struct VulkanSurfaceHandle {
    pub(crate) raw: vk::SurfaceKHR,
    destroy: SurfaceDestroyer,
}

impl VulkanSurfaceHandle {
    pub(crate) fn new(instance: Arc<VulkanInstanceShared>, raw: vk::SurfaceKHR) -> Self {
        Self { raw, destroy: SurfaceDestroyer::Live { instance } }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        raw: vk::SurfaceKHR,
        on_drop: impl FnOnce(vk::SurfaceKHR) + Send + Sync + 'static,
    ) -> Self {
        Self { raw, destroy: SurfaceDestroyer::Hook(Some(Box::new(on_drop))) }
    }
}

impl Drop for VulkanSurfaceHandle {
    fn drop(&mut self) {
        match &mut self.destroy {
            SurfaceDestroyer::Live { instance } => {
                if let Some(loader) = instance.surface_loader.as_ref() {
                    // SAFETY: all swapchain generations and retired swapchains referencing this
                    // surface have already destroyed their `VkSwapchainKHR` and dropped their
                    // `Arc<VulkanSurfaceHandle>`; `instance` stays alive until after this call.
                    unsafe { loader.destroy_surface(self.raw, None) };
                }
            }
            #[cfg(test)]
            SurfaceDestroyer::Hook(hook) => {
                if let Some(cb) = hook.take() {
                    cb(self.raw);
                }
            }
        }
    }
}

/// Direct Vulkan window surface (`VkSurfaceKHR`) with an optional active `VulkanSwapchain`.
pub struct VulkanSurface {
    instance: Arc<VulkanInstanceShared>,
    surface_handle: Arc<VulkanSurfaceHandle>,
    swapchain: Mutex<Option<VulkanSwapchain>>,
    configured_devices: Mutex<Vec<Weak<VulkanDeviceShared>>>,
}

impl VulkanInstance {
    /// Creates a `VulkanSurface` from `raw-window-handle` display and window handles.
    ///
    /// Supports Wayland (`VK_KHR_wayland_surface`), XCB (`VK_KHR_xcb_surface`), Xlib
    /// (`VK_KHR_xlib_surface`), and Android (`VK_KHR_android_surface`).
    ///
    /// # Safety
    ///
    /// `display` and `window` must be valid, live native handles that outlive the returned
    /// `VulkanSurface`.
    pub unsafe fn create_surface(
        &self,
        display: Option<RawDisplayHandle>,
        window: RawWindowHandle,
    ) -> Result<VulkanSurface, CreateSurfaceError> {
        if self.shared.surface_loader.is_none() {
            return Err(CreateSurfaceError::from_message(
                "VK_KHR_surface is not enabled on this Vulkan instance",
            ));
        }

        let raw = match (display, window) {
            #[cfg(target_os = "linux")]
            (Some(RawDisplayHandle::Wayland(d)), RawWindowHandle::Wayland(w)) => {
                if !self.supports_extension(khr::wayland_surface::NAME) {
                    return Err(CreateSurfaceError::from_message(
                        "VK_KHR_wayland_surface is not supported by the Vulkan driver",
                    ));
                }
                let loader = khr::wayland_surface::Instance::new(
                    &self.shared.entry,
                    &self.shared.raw,
                );
                let info = vk::WaylandSurfaceCreateInfoKHR::default()
                    .display(d.display.as_ptr())
                    .surface(w.surface.as_ptr());
                // SAFETY: caller guarantees `display` and `surface` are live Wayland pointers.
                unsafe { loader.create_wayland_surface(&info, None) }.map_err(|e| {
                    CreateSurfaceError::from_message(format!(
                        "vkCreateWaylandSurfaceKHR failed: {e:?}"
                    ))
                })?
            }
            #[cfg(target_os = "linux")]
            (Some(RawDisplayHandle::Xcb(d)), RawWindowHandle::Xcb(w)) => {
                if !self.supports_extension(khr::xcb_surface::NAME) {
                    return Err(CreateSurfaceError::from_message(
                        "VK_KHR_xcb_surface is not supported by the Vulkan driver",
                    ));
                }
                let Some(conn) = d.connection else {
                    return Err(CreateSurfaceError::from_message(
                        "XCB display handle has null connection pointer",
                    ));
                };
                let loader =
                    khr::xcb_surface::Instance::new(&self.shared.entry, &self.shared.raw);
                let info = vk::XcbSurfaceCreateInfoKHR::default()
                    .connection(conn.as_ptr())
                    .window(w.window.get());
                // SAFETY: caller guarantees `connection` and `window` are valid live XCB handles.
                unsafe { loader.create_xcb_surface(&info, None) }.map_err(|e| {
                    CreateSurfaceError::from_message(format!(
                        "vkCreateXcbSurfaceKHR failed: {e:?}"
                    ))
                })?
            }
            #[cfg(target_os = "linux")]
            (Some(RawDisplayHandle::Xlib(d)), RawWindowHandle::Xlib(w)) => {
                if !self.supports_extension(khr::xlib_surface::NAME) {
                    return Err(CreateSurfaceError::from_message(
                        "VK_KHR_xlib_surface is not supported by the Vulkan driver",
                    ));
                }
                let Some(dpy) = d.display else {
                    return Err(CreateSurfaceError::from_message(
                        "Xlib display handle has null Display pointer",
                    ));
                };
                let loader =
                    khr::xlib_surface::Instance::new(&self.shared.entry, &self.shared.raw);
                let info = vk::XlibSurfaceCreateInfoKHR::default()
                    .dpy(dpy.as_ptr())
                    .window(w.window);
                // SAFETY: caller guarantees `dpy` and `window` are valid live Xlib handles.
                unsafe { loader.create_xlib_surface(&info, None) }.map_err(|e| {
                    CreateSurfaceError::from_message(format!(
                        "vkCreateXlibSurfaceKHR failed: {e:?}"
                    ))
                })?
            }
            #[cfg(target_os = "android")]
            (_, RawWindowHandle::AndroidNdk(w)) => {
                if !self.supports_extension(khr::android_surface::NAME) {
                    return Err(CreateSurfaceError::from_message(
                        "VK_KHR_android_surface is not supported by the Vulkan driver",
                    ));
                }
                let loader =
                    khr::android_surface::Instance::new(&self.shared.entry, &self.shared.raw);
                let info =
                    vk::AndroidSurfaceCreateInfoKHR::default().window(w.a_native_window.as_ptr());
                // SAFETY: caller guarantees `a_native_window` is a valid live `ANativeWindow*`.
                unsafe { loader.create_android_surface(&info, None) }.map_err(|e| {
                    CreateSurfaceError::from_message(format!(
                        "vkCreateAndroidSurfaceKHR failed: {e:?}"
                    ))
                })?
            }
            _ => {
                return Err(CreateSurfaceError::from_message(
                    "unsupported or mismatched display/window handle pair for Vulkan surface",
                ));
            }
        };

        Ok(VulkanSurface {
            instance: Arc::clone(&self.shared),
            surface_handle: Arc::new(VulkanSurfaceHandle::new(Arc::clone(&self.shared), raw)),
            swapchain: Mutex::new(None),
            configured_devices: Mutex::new(Vec::new()),
        })
    }

    /// Wraps an already-created `VkSurfaceKHR`, taking ownership for destruction on drop.
    ///
    /// # Safety
    ///
    /// `raw` must be a valid `VkSurfaceKHR` created on `self`.
    pub unsafe fn create_surface_from_raw_khr(
        &self,
        raw: vk::SurfaceKHR,
    ) -> Result<VulkanSurface, CreateSurfaceError> {
        if self.shared.surface_loader.is_none() {
            return Err(CreateSurfaceError::from_message(
                "VK_KHR_surface is not enabled on this Vulkan instance",
            ));
        }
        Ok(VulkanSurface {
            instance: Arc::clone(&self.shared),
            surface_handle: Arc::new(VulkanSurfaceHandle::new(Arc::clone(&self.shared), raw)),
            swapchain: Mutex::new(None),
            configured_devices: Mutex::new(Vec::new()),
        })
    }
}

impl VulkanSurface {
    #[must_use]
    pub fn raw(&self) -> vk::SurfaceKHR {
        self.surface_handle.raw
    }

    /// Checks whether `adapter`'s graphics queue family supports presenting to this surface.
    #[must_use]
    pub fn is_adapter_supported(&self, adapter: &VulkanAdapter) -> bool {
        let Some(loader) = self.instance.surface_loader.as_ref() else {
            return false;
        };
        let raw = self.surface_handle.raw;
        // SAFETY: `adapter.physical_device` and `raw` belong to the same `VkInstance`.
        unsafe {
            loader.get_physical_device_surface_support(
                adapter.physical_device,
                adapter.graphics_queue_family,
                raw,
            )
        }
        .unwrap_or(false)
    }

    /// Queries supported formats, color spaces, present modes, alpha modes, and usages.
    pub fn capabilities(
        &self,
        adapter: &VulkanAdapter,
    ) -> Result<SurfaceCapabilities, VulkanError> {
        let loader = self
            .instance
            .surface_loader
            .as_ref()
            .ok_or(VulkanError::Unsupported("VK_KHR_surface"))?;
        let raw = self.surface_handle.raw;
        // SAFETY: `adapter.physical_device` and `raw` are live on `self.instance`.
        let caps = unsafe {
            loader.get_physical_device_surface_capabilities(adapter.physical_device, raw)
        }
        .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfaceCapabilitiesKHR", e))?;
        // SAFETY: `adapter.physical_device` and `raw` are live on `self.instance`.
        let vk_formats = unsafe {
            loader.get_physical_device_surface_formats(adapter.physical_device, raw)
        }
        .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfaceFormatsKHR", e))?;
        // SAFETY: `adapter.physical_device` and `raw` are live on `self.instance`.
        let vk_modes = unsafe {
            loader.get_physical_device_surface_present_modes(adapter.physical_device, raw)
        }
        .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfacePresentModesKHR", e))?;

        let mut formats: Vec<TextureFormat> = Vec::new();
        let mut format_capabilities: Vec<SurfaceFormatCapabilities> = Vec::new();
        for sf in vk_formats {
            let Some(fmt) = super::vk_format_to_texture_format(sf.format) else {
                continue;
            };
            let cs = vk_color_space_to_flags(sf.color_space);
            if !formats.contains(&fmt) {
                formats.push(fmt);
            }
            if let Some(existing) = format_capabilities.iter_mut().find(|fc| fc.format == fmt) {
                existing.color_spaces |= cs;
            } else {
                format_capabilities.push(SurfaceFormatCapabilities {
                    format: fmt,
                    color_spaces: cs,
                });
            }
        }

        let mut present_modes: Vec<PresentMode> = Vec::new();
        for m in vk_modes {
            let mapped = match m {
                vk::PresentModeKHR::IMMEDIATE => Some(PresentMode::Immediate),
                vk::PresentModeKHR::MAILBOX => Some(PresentMode::Mailbox),
                vk::PresentModeKHR::FIFO => Some(PresentMode::Fifo),
                vk::PresentModeKHR::FIFO_RELAXED => Some(PresentMode::FifoRelaxed),
                _ => None,
            };
            if let Some(pm) = mapped {
                if !present_modes.contains(&pm) {
                    present_modes.push(pm);
                }
            }
        }
        if present_modes.is_empty() {
            present_modes.push(PresentMode::Fifo);
        }

        let mut alpha_modes = Vec::new();
        let flags = caps.supported_composite_alpha;
        if flags.contains(vk::CompositeAlphaFlagsKHR::OPAQUE) {
            alpha_modes.push(CompositeAlphaMode::Opaque);
        }
        if flags.contains(vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED) {
            alpha_modes.push(CompositeAlphaMode::PreMultiplied);
        }
        if flags.contains(vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED) {
            alpha_modes.push(CompositeAlphaMode::PostMultiplied);
        }
        if flags.contains(vk::CompositeAlphaFlagsKHR::INHERIT) {
            alpha_modes.push(CompositeAlphaMode::Inherit);
        }
        if alpha_modes.is_empty() {
            alpha_modes.push(CompositeAlphaMode::Opaque);
        }

        let mut usages = TextureUsages::empty();
        let u = caps.supported_usage_flags;
        if u.contains(vk::ImageUsageFlags::COLOR_ATTACHMENT) {
            usages |= TextureUsages::RENDER_ATTACHMENT;
        }
        if u.contains(vk::ImageUsageFlags::TRANSFER_SRC) {
            usages |= TextureUsages::COPY_SRC;
        }
        if u.contains(vk::ImageUsageFlags::TRANSFER_DST) {
            usages |= TextureUsages::COPY_DST;
        }
        if u.contains(vk::ImageUsageFlags::SAMPLED) {
            usages |= TextureUsages::TEXTURE_BINDING;
        }
        if u.contains(vk::ImageUsageFlags::STORAGE) {
            usages |= TextureUsages::STORAGE_BINDING;
        }

        Ok(SurfaceCapabilities {
            formats,
            format_capabilities,
            present_modes,
            alpha_modes,
            usages,
        })
    }

    fn record_configured_device(&self, device: &Arc<VulkanDeviceShared>) {
        let weak = Arc::downgrade(device);
        let mut devs = lock_unpoison(&self.configured_devices);
        devs.retain(|w| w.strong_count() > 0);
        if !devs.iter().any(|w| Weak::ptr_eq(w, &weak)) {
            devs.push(weak);
        }
    }

    /// Configures or reconfigures the active `VkSwapchainKHR` on `device`.
    pub fn configure(
        &self,
        device: &VulkanDevice,
        config: &SurfaceConfiguration,
    ) -> Result<(), VulkanError> {
        if !Arc::ptr_eq(&self.instance, &device.shared.instance) {
            return Err(VulkanError::InvalidArgument("surface and device belong to different Vulkan instances"));
        }
        self.record_configured_device(&device.shared);
        let mut slot = lock_unpoison(&self.swapchain);
        let old = slot.take();
        drop(slot);

        let created = VulkanSwapchain::create(&device.shared, &self.surface_handle, config, old)?;
        let mut slot = self.swapchain.lock().unwrap_or_else(|e| e.into_inner());
        let displaced = slot.replace(created);
        drop(slot);
        drop(displaced);
        Ok(())
    }

    /// Unconfigures and destroys the active swapchain outside the surface lock.
    pub fn unconfigure(&self) {
        let old = {
            let mut slot = self.swapchain.lock().unwrap_or_else(|e| e.into_inner());
            slot.take()
        };
        drop(old);
    }

    /// Acquires the next swapchain image, honoring any one-shot timeout cap.
    pub fn acquire_next_texture(
        &self,
        timeout: Option<Duration>,
    ) -> Result<AcquireOutcome, VulkanError> {
        let mut slot = self.swapchain.lock().unwrap_or_else(|e| e.into_inner());
        let Some(sc) = slot.as_mut() else {
            return Ok(AcquireOutcome::Status(SurfaceStatus::Lost));
        };
        sc.acquire(timeout)
    }

    /// Presents `texture` on `queue`, forwarding clamped `VK_KHR_incremental_present` rectangles
    /// when armed.
    pub fn present(
        &self,
        queue: &VulkanQueue,
        texture: VulkanSurfaceTexture,
    ) -> Result<SurfaceStatus, VulkanError> {
        let mut slot = self.swapchain.lock().unwrap_or_else(|e| e.into_inner());
        let Some(sc) = slot.as_mut() else {
            return Ok(SurfaceStatus::Lost);
        };
        sc.present(queue, texture)
    }

    /// Discards an acquired surface texture without presenting and clears staged present rects.
    pub fn discard(&self, texture: VulkanSurfaceTexture) {
        let mut slot = self.swapchain.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sc) = slot.as_mut() {
            sc.discard(texture);
        }
    }

    /// Stages partial present damage rectangles (`[left, top, right, bottom]` px) for the next
    /// present via `VK_KHR_incremental_present`.
    pub fn set_present_rects(&self, rects: &[[i32; 4]]) {
        let mut slot = self.swapchain.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sc) = slot.as_mut() {
            sc.set_present_rects(rects);
        }
    }

    #[must_use]
    pub fn presents_rects(&self) -> bool {
        let slot = self.swapchain.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_ref().is_some_and(VulkanSwapchain::presents_rects)
    }

    /// Sets a one-shot timeout cap on the next `acquire_next_texture` call.
    pub fn set_next_acquire_timeout(&self, timeout: Option<Duration>) -> bool {
        let mut slot = self.swapchain.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sc) = slot.as_mut() {
            sc.set_next_acquire_timeout(timeout);
            true
        } else {
            false
        }
    }
}

/// Waits for `shared.graphics_queue` to go idle, falling back to `vkDeviceWaitIdle` on
/// non-device-loss errors. Returns `true` when the queue/device is confirmed idle or
/// hardware-lost (safe to destroy swapchains and semaphores), or `false` when waiting failed
/// with a non-device-loss error so callers must defer destruction.
pub(crate) fn wait_graphics_queue_idle(shared: &VulkanDeviceShared) -> bool {
    if shared.is_hardware_lost() {
        return true;
    }
    let queue_res = {
        let _guard = lock_unpoison(&shared.queue_lock);
        // SAFETY: serialized via `queue_lock`; waits for queued `vkQueuePresentKHR` and submits.
        unsafe { shared.raw.queue_wait_idle(shared.graphics_queue) }
    };
    match queue_res {
        Ok(()) => true,
        Err(vk::Result::ERROR_DEVICE_LOST) => {
            shared.mark_lost();
            true
        }
        Err(_) => {
            let dev_res = {
                let _guard = lock_unpoison(&shared.queue_lock);
                // SAFETY: serialized via `queue_lock`; fallback wait after non-loss queue error.
                unsafe { shared.raw.device_wait_idle() }
            };
            match dev_res {
                Ok(()) => true,
                Err(vk::Result::ERROR_DEVICE_LOST) => {
                    shared.mark_lost();
                    true
                }
                Err(_) => false,
            }
        }
    }
}

impl Drop for VulkanSurface {
    fn drop(&mut self) {
        let old = {
            let mut slot = lock_unpoison(&self.swapchain);
            slot.take()
        };
        let mut live_devices: Vec<Arc<VulkanDeviceShared>> = {
            let mut devs = lock_unpoison(&self.configured_devices);
            core::mem::take(&mut *devs)
                .into_iter()
                .filter_map(|weak| weak.upgrade())
                .collect()
        };
        if let Some(sc) = old.as_ref() {
            let active_dev = sc.device();
            if !live_devices.iter().any(|d| Arc::ptr_eq(d, active_dev)) {
                live_devices.push(Arc::clone(active_dev));
            }
        }

        // Wait for graphics queue idle BEFORE dropping the active swapchain so
        // `SwapchainGeneration::drop` -> `retire_at()` can never destroy the swapchain or its
        // presentation semaphores while a queued `vkQueuePresentKHR` is still pending. If waiting
        // fails with a non-device-loss error, defer retirement so neither the swapchain nor
        // `Arc<VulkanSurfaceHandle>` is eagerly destroyed while presentation may still be active.
        let mut idle_devices = Vec::with_capacity(live_devices.len());
        let mut active_idle_ok = true;
        for dev in live_devices {
            let ok = wait_graphics_queue_idle(&dev);
            if old.as_ref().is_some_and(|sc| Arc::ptr_eq(sc.device(), &dev)) && !ok {
                active_idle_ok = false;
            }
            if ok {
                idle_devices.push(dev);
            }
        }
        if !active_idle_ok {
            if let Some(sc) = old.as_ref() {
                sc.defer_retirement();
            }
        }
        drop(old);

        // Drain and destroy every retired swapchain generation associated with this surface on
        // every confirmed-idle configured device. When no live `VulkanSurfaceTexture`, deferred
        // swapchain, or concurrent `release_retained` thread retains `Arc<VulkanSurfaceHandle>`,
        // dropping `self.surface_handle` afterward synchronously invokes `vkDestroySurfaceKHR`.
        let raw = self.surface_handle.raw;
        for dev in idle_devices {
            dev.sync.drain_surface_swapchains(&dev, raw);
        }
    }
}

fn vk_color_space_to_flags(cs: vk::ColorSpaceKHR) -> SurfaceColorSpaces {
    match cs {
        vk::ColorSpaceKHR::SRGB_NONLINEAR => SurfaceColorSpaces::SRGB,
        vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT => SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
        vk::ColorSpaceKHR::EXTENDED_SRGB_NONLINEAR_EXT => SurfaceColorSpaces::EXTENDED_SRGB,
        vk::ColorSpaceKHR::DISPLAY_P3_NONLINEAR_EXT => SurfaceColorSpaces::DISPLAY_P3,
        vk::ColorSpaceKHR::HDR10_ST2084_EXT => SurfaceColorSpaces::BT2100_PQ,
        vk::ColorSpaceKHR::HDR10_HLG_EXT => SurfaceColorSpaces::BT2100_HLG,
        _ => SurfaceColorSpaces::empty(),
    }
}