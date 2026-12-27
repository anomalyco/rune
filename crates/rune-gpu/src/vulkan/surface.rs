//! Typed Vulkan window surface creation across Wayland, X11 (XCB & Xlib), and Android.
//!
//! Every surface creation path returns a typed `Result<VulkanSurface, CreateSurfaceError>` —
//! Wayland surface creation never `.expect()` panics when `vkCreateWaylandSurfaceKHR` fails.

use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::sync::{Arc, Mutex, Weak};

use super::vk_ffi as vk;
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};

use super::{VulkanError, lock_unpoison};
use super::device::{VulkanDevice, VulkanDeviceShared};
use super::sync::VulkanQueue;
use super::instance::{VulkanAdapter, VulkanInstance, VulkanInstanceShared};
use super::swapchain::{AcquireOutcome, ActiveSwapchainConfig, VulkanSurfaceTexture, VulkanSwapchain, acquire_requires_recreate, present_requires_recreate, uses_pass_through_color_space, vk_color_space_to_flags};
use crate::types::{
    CompositeAlphaMode, CreateSurfaceError, PastPresentationTiming, PresentMode, SurfaceCapabilities,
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
    pub(crate) is_wayland: bool,
    pub(crate) pass_through_color_space: AtomicBool,
    destroy: SurfaceDestroyer,
}

impl VulkanSurfaceHandle {
    pub(crate) fn new(instance: Arc<VulkanInstanceShared>, raw: vk::SurfaceKHR, is_wayland: bool) -> Self {
        Self { raw, is_wayland, pass_through_color_space: AtomicBool::new(false), destroy: SurfaceDestroyer::Live { instance } }
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(
        raw: vk::SurfaceKHR,
        on_drop: impl FnOnce(vk::SurfaceKHR) + Send + Sync + 'static,
    ) -> Self {
        Self { raw, is_wayland: false, pass_through_color_space: AtomicBool::new(false), destroy: SurfaceDestroyer::Hook(Some(Box::new(on_drop))) }
    }
}

impl Drop for VulkanSurfaceHandle {
    fn drop(&mut self) {
        match &mut self.destroy {
            SurfaceDestroyer::Live { instance } => {
                if instance.raw.has_surface() {
                    // SAFETY: all swapchain generations and retired swapchains referencing this
                    // surface have already destroyed their `VkSwapchainKHR` and dropped their
                    // `Arc<VulkanSurfaceHandle>`; `instance` stays alive until after this call.
                    unsafe { instance.raw.destroy_surface(self.raw) };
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

enum SurfaceState {
    Unconfigured,
    Occluded {
        device: Arc<VulkanDeviceShared>,
        config: SurfaceConfiguration,
    },
    Active { swapchain: Arc<VulkanSwapchain>, configured: ActiveSwapchainConfig },
}

impl SurfaceState {
    fn into_active(self) -> Option<Arc<VulkanSwapchain>> {
        match self {
            Self::Active { swapchain, .. } => Some(swapchain),
            Self::Unconfigured | Self::Occluded { .. } => None,
        }
    }

    fn as_active(&self) -> Option<&Arc<VulkanSwapchain>> {
        match self {
            Self::Active { swapchain, .. } => Some(swapchain),
            Self::Unconfigured | Self::Occluded { .. } => None,
        }
    }
}

enum PromoteStep {
    Ready(Arc<VulkanSwapchain>),
    Status(SurfaceStatus),
    Create(Arc<VulkanDeviceShared>, SurfaceConfiguration),
}

/// Direct Vulkan window surface (`VkSurfaceKHR`) with its current lifecycle state.
pub struct VulkanSurface {
    instance: Arc<VulkanInstanceShared>,
    surface_handle: Arc<VulkanSurfaceHandle>,
    /// Serializes swapchain creation, reconfiguration, unconfiguration, and `Occluded -> Active`
    /// promotion so competing `VkSwapchainKHR`s cannot be created for the same `VkSurfaceKHR`
    /// (`VUID-VkSwapchainCreateInfoKHR-surface-01270`). Strictly ordered outside `state` and never
    /// held across `acquire`, `present`, `discard`, or `retire_displaced_swapchain`.
    config_lock: Mutex<()>,
    state: Mutex<SurfaceState>,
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
        if !self.supports_extension(vk::KHR_SURFACE_NAME) || !self.shared.raw.has_surface() {
            return Err(CreateSurfaceError::from_message(
                "VK_KHR_surface is not enabled on this Vulkan instance",
            ));
        }

        let raw = match (display, window) {
            #[cfg(target_os = "linux")]
            (Some(RawDisplayHandle::Wayland(d)), RawWindowHandle::Wayland(w)) => {
                if !self.supports_extension(vk::KHR_WAYLAND_SURFACE_NAME) {
                    return Err(CreateSurfaceError::from_message(
                        "VK_KHR_wayland_surface is not supported by the Vulkan driver",
                    ));
                }
                let info = vk::WaylandSurfaceCreateInfoKHR {
                    display: d.display.as_ptr(),
                    surface: w.surface.as_ptr(),
                    ..Default::default()
                };
                // SAFETY: caller guarantees `display` and `surface` are live Wayland pointers.
                unsafe { self.shared.raw.create_wayland_surface(&info) }.map_err(|e| {
                    CreateSurfaceError::from_message(format!(
                        "vkCreateWaylandSurfaceKHR failed: {e:?}"
                    ))
                })?
            }
            #[cfg(target_os = "linux")]
            (Some(RawDisplayHandle::Xcb(d)), RawWindowHandle::Xcb(w)) => {
                if !self.supports_extension(vk::KHR_XCB_SURFACE_NAME) {
                    return Err(CreateSurfaceError::from_message(
                        "VK_KHR_xcb_surface is not supported by the Vulkan driver",
                    ));
                }
                let Some(conn) = d.connection else {
                    return Err(CreateSurfaceError::from_message(
                        "XCB display handle has null connection pointer",
                    ));
                };
                let info = vk::XcbSurfaceCreateInfoKHR {
                    connection: conn.as_ptr(),
                    window: w.window.get(),
                    ..Default::default()
                };
                // SAFETY: caller guarantees `connection` and `window` are valid live XCB handles.
                unsafe { self.shared.raw.create_xcb_surface(&info) }.map_err(|e| {
                    CreateSurfaceError::from_message(format!(
                        "vkCreateXcbSurfaceKHR failed: {e:?}"
                    ))
                })?
            }
            #[cfg(target_os = "linux")]
            (Some(RawDisplayHandle::Xlib(d)), RawWindowHandle::Xlib(w)) => {
                if !self.supports_extension(vk::KHR_XLIB_SURFACE_NAME) {
                    return Err(CreateSurfaceError::from_message(
                        "VK_KHR_xlib_surface is not supported by the Vulkan driver",
                    ));
                }
                let Some(dpy) = d.display else {
                    return Err(CreateSurfaceError::from_message(
                        "Xlib display handle has null Display pointer",
                    ));
                };
                let info = vk::XlibSurfaceCreateInfoKHR {
                    dpy: dpy.as_ptr(),
                    window: w.window,
                    ..Default::default()
                };
                // SAFETY: caller guarantees `dpy` and `window` are valid live Xlib handles.
                unsafe { self.shared.raw.create_xlib_surface(&info) }.map_err(|e| {
                    CreateSurfaceError::from_message(format!(
                        "vkCreateXlibSurfaceKHR failed: {e:?}"
                    ))
                })?
            }
            #[cfg(target_os = "android")]
            (_, RawWindowHandle::AndroidNdk(w)) => {
                if !self.supports_extension(vk::KHR_ANDROID_SURFACE_NAME) {
                    return Err(CreateSurfaceError::from_message(
                        "VK_KHR_android_surface is not supported by the Vulkan driver",
                    ));
                }
                let info = vk::AndroidSurfaceCreateInfoKHR {
                    window: w.a_native_window.as_ptr(),
                    ..Default::default()
                };
                // SAFETY: caller guarantees `a_native_window` is a valid live `ANativeWindow*`.
                unsafe { self.shared.raw.create_android_surface(&info) }.map_err(|e| {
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

        let is_wayland = cfg!(target_os = "linux")
            && matches!((display, window), (Some(RawDisplayHandle::Wayland(_)), RawWindowHandle::Wayland(_)));
        Ok(VulkanSurface {
            instance: Arc::clone(&self.shared),
            surface_handle: Arc::new(VulkanSurfaceHandle::new(Arc::clone(&self.shared), raw, is_wayland)),
            config_lock: Mutex::new(()),
            state: Mutex::new(SurfaceState::Unconfigured),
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
        if !self.supports_extension(vk::KHR_SURFACE_NAME) || !self.shared.raw.has_surface() {
            return Err(CreateSurfaceError::from_message(
                "VK_KHR_surface is not enabled on this Vulkan instance",
            ));
        }
        Ok(VulkanSurface {
            instance: Arc::clone(&self.shared),
            surface_handle: Arc::new(VulkanSurfaceHandle::new(Arc::clone(&self.shared), raw, false)),
            config_lock: Mutex::new(()),
            state: Mutex::new(SurfaceState::Unconfigured),
            configured_devices: Mutex::new(Vec::new()),
        })
    }
}

impl VulkanSurface {
    #[cfg(test)]
    pub(crate) fn new_for_test(
        instance: Arc<VulkanInstanceShared>,
        surface_handle: Arc<VulkanSurfaceHandle>,
    ) -> Self {
        Self {
            instance,
            surface_handle,
            config_lock: Mutex::new(()),
            state: Mutex::new(SurfaceState::Unconfigured),
            configured_devices: Mutex::new(Vec::new()),
        }
    }

    #[must_use]
    pub fn raw(&self) -> vk::SurfaceKHR {
        self.surface_handle.raw
    }

    /// Checks whether `adapter`'s graphics queue family supports presenting to this surface.
    #[must_use]
    pub fn is_adapter_supported(&self, adapter: &VulkanAdapter) -> bool {
        if !self.instance.raw.has_surface() {
            return false;
        }
        let raw = self.surface_handle.raw;
        // SAFETY: `adapter.physical_device` and `raw` belong to the same `VkInstance`.
        unsafe {
            self.instance.raw.get_physical_device_surface_support(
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
        if !self.instance.raw.has_surface() {
            return Err(VulkanError::Unsupported("VK_KHR_surface"));
        }
        let raw = self.surface_handle.raw;
        // SAFETY: `adapter.physical_device` and `raw` are live on `self.instance`.
        let caps = unsafe {
            self.instance.raw.get_physical_device_surface_capabilities(adapter.physical_device, raw)
        }
        .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfaceCapabilitiesKHR", e))?;
        // SAFETY: `adapter.physical_device` and `raw` are live on `self.instance`.
        let vk_formats = unsafe {
            self.instance.raw.get_physical_device_surface_formats(adapter.physical_device, raw)
        }
        .map_err(|e| VulkanError::from_vk("vkGetPhysicalDeviceSurfaceFormatsKHR", e))?;
        // SAFETY: `adapter.physical_device` and `raw` are live on `self.instance`.
        let vk_modes = unsafe {
            self.instance.raw.get_physical_device_surface_present_modes(adapter.physical_device, raw)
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

    fn mark_active_dirty(&self, sc: &Arc<VulkanSwapchain>) {
        if let SurfaceState::Active { swapchain, configured } = &*lock_unpoison(&self.state)
            && Arc::ptr_eq(swapchain, sc)
        {
            configured.mark_dirty();
        }
    }

    /// Configures or reconfigures the active `VkSwapchainKHR` on `device`.
    ///
    /// When the surface currently reports a zero extent (minimized or occluded), stores the
    /// requested configuration in `Occluded` state so [`Self::acquire_next_texture`] returns
    /// [`SurfaceStatus::Occluded`] and lazily promotes back to active once non-zero.
    pub fn configure(
        &self,
        device: &VulkanDevice,
        config: &SurfaceConfiguration,
    ) -> Result<(), VulkanError> {
        let pass_through = self.surface_handle.pass_through_color_space.load(Ordering::Acquire);
        let next_pt = uses_pass_through_color_space(config.color_space, pass_through);
        let needs_handoff = {
            let _cfg = lock_unpoison(&self.config_lock);
            if let SurfaceState::Active { swapchain, configured } = &*lock_unpoison(&self.state) {
                if configured.can_reuse(swapchain, &device.shared, config, pass_through) {
                    return Ok(());
                }
                self.surface_handle.is_wayland && configured.needs_wayland_color_handoff(next_pt)
            } else {
                false
            }
        };
        let res = self.configure_with(&device.shared, config, |dev, cfg, old| {
            VulkanSwapchain::create(dev, &self.surface_handle, cfg, old)
        });
        // Synchronously drain a driver-tagged Wayland HDR swapchain before returning so WSI
        // releases its `wp_color_management_surface_v1` before the host claims one.
        if needs_handoff && res.is_ok() && wait_graphics_queue_idle(&device.shared) {
            device.shared.sync.poll_completed(&device.shared).ok();
            device.shared.sync.drain_surface_swapchains(&device.shared, self.surface_handle.raw);
        }
        res
    }

    /// Opts extended-range sRGB swapchains into `VK_COLOR_SPACE_PASS_THROUGH_EXT` on configure.
    #[inline]
    pub fn set_pass_through_color_space(&self, enabled: bool) {
        self.surface_handle.pass_through_color_space.store(enabled, Ordering::Release);
    }

    pub(crate) fn configure_with<F>(
        &self,
        device: &Arc<VulkanDeviceShared>,
        config: &SurfaceConfiguration,
        create: F,
    ) -> Result<(), VulkanError>
    where
        F: FnOnce(
            &Arc<VulkanDeviceShared>,
            &SurfaceConfiguration,
            Option<&VulkanSwapchain>,
        ) -> Result<Option<VulkanSwapchain>, VulkanError>,
    {
        if !Arc::ptr_eq(&self.instance, &device.instance) {
            return Err(VulkanError::InvalidArgument("surface and device belong to different Vulkan instances"));
        }
        if config.width == 0 || config.height == 0 {
            return Err(VulkanError::InvalidArgument("swapchain extent must be non-zero"));
        }
        self.record_configured_device(device);
        let _cfg = lock_unpoison(&self.config_lock);
        let old = lock_unpoison(&self.state).as_active().cloned();
        let create_res = {
            let _old_op = old.as_ref().map(|sc| sc.lock_for_retire());
            let res = create(device, config, old.as_deref());
            if let Some(sc) = old.as_ref() {
                sc.mark_retired();
            }
            res
        };
        let (result, next) = match create_res {
            Ok(Some(sc)) => (Ok(()), SurfaceState::Active { swapchain: Arc::new(sc), configured: ActiveSwapchainConfig::new(device.key, config.clone(), self.surface_handle.pass_through_color_space.load(Ordering::Acquire)) }),
            Ok(None) => (
                Ok(()),
                SurfaceState::Occluded {
                    device: Arc::clone(device),
                    config: config.clone(),
                },
            ),
            Err(err) => (Err(err), SurfaceState::Unconfigured),
        };
        let displaced = {
            let mut state = lock_unpoison(&self.state);
            core::mem::replace(&mut *state, next)
        }
        .into_active();
        drop(_cfg);
        drop(old);
        retire_displaced_swapchain(displaced);
        result
    }

    /// Unconfigures and safely retires any active swapchain outside the surface locks.
    pub fn unconfigure(&self) {
        let _cfg = lock_unpoison(&self.config_lock);
        let old = {
            let mut state = lock_unpoison(&self.state);
            core::mem::replace(&mut *state, SurfaceState::Unconfigured)
        }
        .into_active();
        if let Some(sc) = old.as_ref() {
            sc.retire_now();
        }
        drop(_cfg);
        retire_displaced_swapchain(old);
    }

    /// Acquires the next swapchain image, honoring any one-shot timeout cap and lazily promoting an
    /// occluded surface back to active once it reports a non-zero extent.
    ///
    /// Clones `Arc<VulkanSwapchain>` and drops `state` (and `config_lock` after promotion) before
    /// invoking [`VulkanSwapchain::acquire`] so reentrant callbacks fired while polling fences can
    /// never deadlock on the surface locks.
    pub fn acquire_next_texture(
        &self,
        timeout: Option<Duration>,
    ) -> Result<AcquireOutcome, VulkanError> {
        let active = {
            let state = lock_unpoison(&self.state);
            match &*state {
                SurfaceState::Active { swapchain: sc, .. } => Some(Arc::clone(sc)),
                SurfaceState::Unconfigured => {
                    return Ok(AcquireOutcome::Status(SurfaceStatus::Lost));
                }
                SurfaceState::Occluded { device, .. } => {
                    if device.is_lost() {
                        return Ok(AcquireOutcome::Status(SurfaceStatus::Lost));
                    }
                    None
                }
            }
        };
        let sc = match active {
            Some(sc) => sc,
            None => match self.promote_occluded_with(|device, config| {
                VulkanSwapchain::create(device, &self.surface_handle, config, None)
            })? {
                Ok(sc) => sc,
                Err(status) => return Ok(AcquireOutcome::Status(status)),
            },
        };
        let res = sc.acquire(timeout);
        if acquire_requires_recreate(&res) { self.mark_active_dirty(&sc); }
        res
    }

    pub(crate) fn promote_occluded_with<F>(
        &self,
        create: F,
    ) -> Result<Result<Arc<VulkanSwapchain>, SurfaceStatus>, VulkanError>
    where
        F: FnOnce(
            &Arc<VulkanDeviceShared>,
            &SurfaceConfiguration,
        ) -> Result<Option<VulkanSwapchain>, VulkanError>,
    {
        let _cfg = lock_unpoison(&self.config_lock);
        let step = {
            let state = lock_unpoison(&self.state);
            match &*state {
                SurfaceState::Active { swapchain: sc, .. } => PromoteStep::Ready(Arc::clone(sc)),
                SurfaceState::Unconfigured => PromoteStep::Status(SurfaceStatus::Lost),
                SurfaceState::Occluded { device, .. } if device.is_lost() => {
                    PromoteStep::Status(SurfaceStatus::Lost)
                }
                SurfaceState::Occluded { device, config } => {
                    PromoteStep::Create(Arc::clone(device), config.clone())
                }
            }
        };
        match step {
            PromoteStep::Ready(sc) => Ok(Ok(sc)),
            PromoteStep::Status(status) => Ok(Err(status)),
            PromoteStep::Create(device, config) => {
                let Some(created) = create(&device, &config)? else {
                    return Ok(Err(SurfaceStatus::Occluded));
                };
                let arc = Arc::new(created);
                *lock_unpoison(&self.state) = SurfaceState::Active { swapchain: Arc::clone(&arc), configured: ActiveSwapchainConfig::new(device.key, config, self.surface_handle.pass_through_color_space.load(Ordering::Acquire)) };
                Ok(Ok(arc))
            }
        }
    }

    /// Presents `texture` on `queue`, forwarding clamped `VK_KHR_incremental_present` rectangles
    /// when armed.
    pub fn present(
        &self,
        queue: &VulkanQueue,
        texture: VulkanSurfaceTexture,
    ) -> Result<SurfaceStatus, VulkanError> {
        let sc = lock_unpoison(&self.state).as_active().cloned();
        let Some(sc) = sc else {
            drop(texture);
            return Ok(SurfaceStatus::Lost);
        };
        let res = sc.present(queue, texture);
        if present_requires_recreate(&res) { self.mark_active_dirty(&sc); }
        res
    }

    /// Discards an acquired surface texture without presenting and clears staged present rects.
    pub fn discard(&self, texture: VulkanSurfaceTexture) {
        let sc = lock_unpoison(&self.state).as_active().cloned();
        if let Some(sc) = sc {
            sc.discard(texture);
        } else {
            drop(texture);
        }
    }

    /// Stages partial present damage rectangles (`[left, top, right, bottom]` px) for the next
    /// present via `VK_KHR_incremental_present`.
    pub fn set_present_rects(&self, rects: &[[i32; 4]]) {
        if let Some(sc) = lock_unpoison(&self.state).as_active() {
            sc.set_present_rects(rects);
        }
    }

    #[must_use]
    pub fn presents_rects(&self) -> bool {
        lock_unpoison(&self.state).as_active().is_some_and(|sc| sc.presents_rects())
    }

    /// Returns `true` while this surface holds a live configured swapchain generation.
    #[must_use]
    pub(crate) fn has_active_swapchain(&self) -> bool {
        lock_unpoison(&self.state).as_active().is_some()
    }

    /// Sets a one-shot timeout cap on the next `acquire_next_texture` call.
    pub fn set_next_acquire_timeout(&self, timeout: Option<Duration>) -> bool {
        if let Some(sc) = lock_unpoison(&self.state).as_active() {
            sc.set_next_acquire_timeout(timeout);
            true
        } else {
            false
        }
    }

    #[must_use] pub fn supports_display_timing(&self) -> bool {
        lock_unpoison(&self.state).as_active().is_some_and(|sc| sc.supports_display_timing())
    }

    pub fn set_next_present_id(&self, id: u32) {
        if let Some(sc) = lock_unpoison(&self.state).as_active() { sc.set_next_present_id(id); }
    }

    #[must_use] pub fn refresh_cycle_duration_ns(&self) -> Option<u64> {
        let sc = lock_unpoison(&self.state).as_active().cloned()?;
        sc.refresh_cycle_duration_ns()
    }

    pub fn take_past_presentation_timings(&self, out: &mut Vec<PastPresentationTiming>) {
        // Clone and drop `self.state` before draining so a synchronous device-loss callback can
        // never re-enter `self.state` while it is held.
        let sc = lock_unpoison(&self.state).as_active().cloned();
        if let Some(sc) = sc { sc.take_past_presentation_timings(out); }
    }
}

/// Safely retires a displaced swapchain strictly outside `VulkanSurface::state` and `config_lock`.
///
/// When `sc` has ever run `vkQueuePresentKHR`, waits for `graphics_queue` idle before dropping so
/// `SwapchainGeneration::drop` cannot destroy the swapchain or its present semaphores while a
/// queued present is still reading them; if waiting fails without device loss, marks the
/// generation for deferred retirement (honored even if another `Arc<VulkanSwapchain>` exits later).
fn retire_displaced_swapchain(old: Option<Arc<VulkanSwapchain>>) {
    if let Some(sc) = old {
        if sc.has_presented() && !wait_graphics_queue_idle(sc.device()) {
            sc.defer_retirement();
        }
        drop(sc);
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
            let mut state = lock_unpoison(&self.state);
            core::mem::replace(&mut *state, SurfaceState::Unconfigured)
        }
        .into_active();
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
            // Reap completed `ImageView`s before draining any deferred `SwapchainGen`.
            dev.sync.poll_completed(&dev).ok();
            dev.sync.drain_surface_swapchains(&dev, raw);
        }
    }
}
