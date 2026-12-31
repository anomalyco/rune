//! Disposable-connection Wayland probe for cross-GPU Vulkan swapchain imports.
//!
//! On multi-GPU Linux Wayland sessions (for example KWin compositing on a discrete NVIDIA GPU
//! while `DRI_PRIME` or `VK_LOADER_DRIVERS_DISABLE` selects an integrated AMD GPU), Mesa's Vulkan
//! Wayland WSI exports swapchain dmabufs via `zwp_linux_buffer_params_v1::create_immed` during
//! `vkCreateSwapchainKHR`. If the compositor cannot import a cross-GPU dmabuf, it replies with a
//! fatal protocol error (such as error 7, `importing the supplied dmabufs failed`) that
//! permanently kills the `wl_display` connection.
//!
//! Before creating a swapchain on the app's real `wl_display`, [`probe_wayland_cross_gpu_present`]
//! tests a tiny `64x64` swapchain on a short-lived, disposable Wayland connection and caches the
//! definitive result per `(adapter_pci, compositor_pci)` pair. Single-GPU systems, adapters on the
//! compositor's own PCI device, software rasterizers (which present over `wl_shm`), X11 sessions,
//! and inherited `WAYLAND_SOCKET` connections skip the probe with zero overhead.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::sync::Mutex;

/// Maximum cached `(adapter_pci, compositor_pci)` probe outcomes per process.
#[cfg_attr(not(any(test, all(target_os = "linux", not(feature = "test-gpu-noop")))), allow(dead_code))]
pub(super) const MAX_CACHED_PROBES: usize = 16;

/// Maximum retained UTF-8 byte budget for cached probe keys and rejection messages.
#[cfg_attr(not(any(test, all(target_os = "linux", not(feature = "test-gpu-noop")))), allow(dead_code))]
pub(super) const MAX_CACHED_BYTES: usize = 8 * 1024;

/// Maximum UTF-8 byte length of a single formatted rejection message stored in the cache.
#[cfg_attr(not(any(test, all(target_os = "linux", not(feature = "test-gpu-noop")))), allow(dead_code))]
pub(super) const MAX_ERROR_BYTES: usize = 512;

/// Outcome of a single disposable-connection Wayland swapchain probe.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, all(target_os = "linux", not(feature = "test-gpu-noop")))), allow(dead_code))]
pub(super) enum ProbeOutcome {
    /// The compositor accepted the probe swapchain without a protocol error.
    Accepted,
    /// The compositor rejected the probe swapchain with a fatal Wayland protocol error.
    Rejected(String),
    /// The probe could not reach a definitive answer (for example, no connection or a non-protocol
    /// error); callers should proceed with normal surface setup and must not cache this result.
    Skipped,
}

/// Returns whether `info` should be probed on a disposable Wayland connection before creating a
/// swapchain on the app's main `wl_display`.
#[cfg_attr(not(any(test, all(target_os = "linux", not(feature = "test-gpu-noop")))), allow(dead_code))]
pub(super) fn needs_probe(
    info: &crate::AdapterInfo,
    compositor_pci: Option<&str>,
    wayland_display: Option<&OsStr>,
    wayland_socket: Option<&OsStr>,
    unix_backend: Option<&str>,
) -> bool {
    if info.backend != crate::Backend::Vulkan || super::is_software_info(info) {
        return false;
    }
    let Some(main_pci) = compositor_pci.filter(|pci| !pci.is_empty()) else {
        return false;
    };
    if info.device_pci_bus_id.is_empty()
        || crate::fallback::same_pci(main_pci, &info.device_pci_bus_id)
    {
        return false;
    }
    if unix_backend.is_some_and(|v| v.trim().eq_ignore_ascii_case("x11")) {
        return false;
    }
    // Never call `Connection::connect_to_env()` when `WAYLAND_SOCKET` is set, because
    // `wl_display_connect(NULL)` consumes and unsets the inherited fd meant for the main window.
    let has_display = wayland_display.is_some_and(|v| !v.is_empty());
    let has_socket = wayland_socket.is_some_and(|v| !v.is_empty());
    has_display && !has_socket
}

/// Builds the normalized cache key for an `(adapter_pci, compositor_pci)` pair.
#[cfg_attr(not(any(test, all(target_os = "linux", not(feature = "test-gpu-noop")))), allow(dead_code))]
pub(super) fn cache_key(adapter_pci: &str, compositor_pci: &str) -> String {
    format!(
        "{}->{}",
        adapter_pci.to_ascii_lowercase(),
        compositor_pci.to_ascii_lowercase(),
    )
}

/// Truncates `text` to at most `max_bytes` on a UTF-8 character boundary.
#[cfg_attr(not(any(test, all(target_os = "linux", not(feature = "test-gpu-noop")))), allow(dead_code))]
pub(super) fn truncate_utf8(mut text: String, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text
}

/// Classifies the raw result of creating a probe swapchain and roundtripping the disposable
/// Wayland connection.
///
/// Only a Wayland protocol error produces [`ProbeOutcome::Rejected`], preventing false positives
/// on drivers or compositors that refuse an unmapped probe surface without killing the display.
#[cfg_attr(not(any(test, all(target_os = "linux", not(feature = "test-gpu-noop")))), allow(dead_code))]
pub(super) fn classify_probe_result(
    info: &crate::AdapterInfo,
    compositor_pci: &str,
    create_ok: bool,
    roundtrip_ok: bool,
    protocol_error: Option<&str>,
) -> ProbeOutcome {
    if let Some(detail) = protocol_error {
        let msg = format!(
            "Wayland compositor (on {compositor_pci}) rejected cross-GPU swapchain buffers from {:?} ({}): {detail}",
            info.name, info.device_pci_bus_id,
        );
        return ProbeOutcome::Rejected(truncate_utf8(msg, MAX_ERROR_BYTES));
    }
    if create_ok && roundtrip_ok {
        ProbeOutcome::Accepted
    } else {
        ProbeOutcome::Skipped
    }
}

/// Entry- and byte-bounded FIFO cache of definitive [`ProbeOutcome`] values.
#[derive(Default)]
#[cfg_attr(not(any(test, all(target_os = "linux", not(feature = "test-gpu-noop")))), allow(dead_code))]
pub(super) struct ProbeCache {
    entries: VecDeque<(String, Result<(), String>)>,
    bytes: usize,
}

#[cfg_attr(not(any(test, all(target_os = "linux", not(feature = "test-gpu-noop")))), allow(dead_code))]
impl ProbeCache {
    #[cfg(all(target_os = "linux", not(feature = "test-gpu-noop")))]
    const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            bytes: 0,
        }
    }

    fn entry_bytes(key: &str, value: &Result<(), String>) -> usize {
        key.len().saturating_add(match value {
            Ok(()) => 0,
            Err(msg) => msg.len(),
        })
    }

    pub(super) fn get(&self, key: &str) -> Option<Result<(), String>> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }

    pub(super) fn insert(&mut self, key: String, value: Result<(), String>) {
        let value = value.map_err(|msg| truncate_utf8(msg, MAX_ERROR_BYTES));
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key)
            && let Some((old_k, old_v)) = self.entries.remove(pos)
        {
            self.bytes = self.bytes.saturating_sub(Self::entry_bytes(&old_k, &old_v));
        }
        let added = Self::entry_bytes(&key, &value);
        if added > MAX_CACHED_BYTES {
            return;
        }
        while self.entries.len() >= MAX_CACHED_PROBES
            || self.bytes.saturating_add(added) > MAX_CACHED_BYTES
        {
            let Some((old_k, old_v)) = self.entries.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(Self::entry_bytes(&old_k, &old_v));
        }
        self.bytes = self.bytes.saturating_add(added);
        self.entries.push_back((key, value));
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }
}

/// Runs `probe` outside `cache`'s lock when `needs_probe` is true and no cached outcome exists.
#[cfg_attr(not(any(test, all(target_os = "linux", not(feature = "test-gpu-noop")))), allow(dead_code))]
pub(super) fn probe_with_cache(
    cache: &Mutex<ProbeCache>,
    info: &crate::AdapterInfo,
    compositor_pci: Option<&str>,
    wayland_display: Option<&OsStr>,
    wayland_socket: Option<&OsStr>,
    unix_backend: Option<&str>,
    probe: impl FnOnce(&str) -> ProbeOutcome,
) -> Result<(), String> {
    if !needs_probe(info, compositor_pci, wayland_display, wayland_socket, unix_backend) {
        return Ok(());
    }
    let Some(main_pci) = compositor_pci else {
        return Ok(());
    };
    let key = cache_key(&info.device_pci_bus_id, main_pci);
    let cached = {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(&key)
    };
    if let Some(result) = cached {
        return result;
    }
    let outcome = probe(main_pci);
    let result = match outcome {
        ProbeOutcome::Accepted => Ok(()),
        ProbeOutcome::Rejected(msg) => Err(msg),
        ProbeOutcome::Skipped => return Ok(()),
    };
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(key, result.clone());
    result
}

/// Checks whether the active Wayland compositor can import Vulkan swapchain buffers created by
/// `device` when `info` is a hardware GPU on a different PCI device than `compositor_pci`.
///
/// Returns `Err(reason)` only when a disposable Wayland connection observes a fatal protocol
/// error while creating a tiny probe swapchain, leaving the application's main `wl_display`
/// untouched. Returns `Ok(())` on non-Linux targets, under `test-gpu-noop`, when the adapter
/// matches the compositor's GPU, or when the probe is skipped.
#[doc(hidden)]
pub fn probe_wayland_cross_gpu_present(
    info: &crate::AdapterInfo,
    device: &crate::Device,
    compositor_pci: Option<&str>,
) -> Result<(), String> {
    #[cfg(all(target_os = "linux", not(feature = "test-gpu-noop")))]
    {
        static CACHE: Mutex<ProbeCache> = Mutex::new(ProbeCache::new());
        let display = rune_core::env::var_os("WAYLAND_DISPLAY");
        let socket = rune_core::env::var_os("WAYLAND_SOCKET");
        let backend = rune_core::env::var("RUNE_UNIX_BACKEND")
            .or_else(|| rune_core::env::var("WINIT_UNIX_BACKEND"));
        probe_with_cache(
            &CACHE,
            info,
            compositor_pci,
            display.as_deref(),
            socket.as_deref(),
            backend.as_deref(),
            |main_pci| linux::run_probe(&device.0.shared, info, main_pci),
        )
    }
    #[cfg(not(all(target_os = "linux", not(feature = "test-gpu-noop"))))]
    {
        let _ = (info, device, compositor_pci);
        Ok(())
    }
}

#[cfg(all(target_os = "linux", not(feature = "test-gpu-noop")))]
#[allow(unsafe_code)]
pub(super) mod linux {
    use core::ffi::c_void;
    use core::ptr::NonNull;

    use rune_wayland::globals::{GlobalListContents, registry_queue_init};
    use rune_wayland::protocol::wl_compositor::WlCompositor;
    use rune_wayland::protocol::wl_registry::WlRegistry;
    use rune_wayland::protocol::wl_surface::WlSurface;
    use rune_wayland::{Connection, Dispatch, DispatchError, Proxy, QueueHandle, WaylandError};

    use crate::types::PresentMode;
    use crate::vulkan::device::VulkanDeviceShared;
    use crate::vulkan::swapchain::{
        compute_swapchain_extent, select_pre_transform, select_present_mode,
    };
    use crate::vulkan::vk_ffi as vk;

    use super::{ProbeOutcome, classify_probe_result};

    const PROBE_EXTENT: u32 = 64;

    struct ProbeState;

    impl Dispatch<WlRegistry, GlobalListContents> for ProbeState {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: <WlRegistry as Proxy>::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<WlCompositor, ()> for ProbeState {
        fn event(
            _: &mut Self,
            _: &WlCompositor,
            _: <WlCompositor as Proxy>::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    impl Dispatch<WlSurface, ()> for ProbeState {
        fn event(
            _: &mut Self,
            _: &WlSurface,
            _: <WlSurface as Proxy>::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    struct SurfaceGuard<'a> {
        instance: &'a vk::Instance,
        surface: vk::SurfaceKHR,
    }

    impl Drop for SurfaceGuard<'_> {
        fn drop(&mut self) {
            if self.instance.has_surface() {
                // SAFETY: any probe swapchain referencing `self.surface` is destroyed before this
                // guard drops, and the owning `wl_surface` / `wl_display` outlive this guard.
                unsafe { self.instance.destroy_surface(self.surface) };
            }
        }
    }

    fn pick_probe_format(formats: &[vk::SurfaceFormatKHR]) -> Option<vk::SurfaceFormatKHR> {
        const PREFERRED: &[vk::Format] = &[
            vk::Format::B8G8R8A8_SRGB,
            vk::Format::B8G8R8A8_UNORM,
            vk::Format::R8G8B8A8_SRGB,
            vk::Format::R8G8B8A8_UNORM,
        ];
        for &wanted in PREFERRED {
            if let Some(&sf) = formats
                .iter()
                .find(|sf| sf.format == wanted && sf.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR)
            {
                return Some(sf);
            }
        }
        formats.first().copied()
    }

    fn pick_probe_alpha(supported: vk::CompositeAlphaFlagsKHR) -> vk::CompositeAlphaFlagsKHR {
        const ORDER: &[vk::CompositeAlphaFlagsKHR] = &[
            vk::CompositeAlphaFlagsKHR::OPAQUE,
            vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
            vk::CompositeAlphaFlagsKHR::INHERIT,
            vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
        ];
        for &flag in ORDER {
            if supported.contains(flag) {
                return flag;
            }
        }
        let raw = supported.as_raw();
        if raw == 0 {
            vk::CompositeAlphaFlagsKHR::OPAQUE
        } else {
            vk::CompositeAlphaFlagsKHR::from_raw(raw & raw.wrapping_neg())
        }
    }

    /// Builds a minimal `VkSwapchainCreateInfoKHR` for the disposable Wayland dmabuf probe.
    pub(in super::super) fn plan_probe_swapchain(
        surface: vk::SurfaceKHR,
        caps: &vk::SurfaceCapabilitiesKHR,
        formats: &[vk::SurfaceFormatKHR],
        modes: &[vk::PresentModeKHR],
    ) -> Option<vk::SwapchainCreateInfoKHR> {
        if !caps
            .supported_usage_flags
            .contains(vk::ImageUsageFlags::COLOR_ATTACHMENT)
        {
            return None;
        }
        let surface_format = pick_probe_format(formats)?;
        let image_extent = compute_swapchain_extent(PROBE_EXTENT, PROBE_EXTENT, caps)
            .ok()
            .flatten()?;
        let mut min_image_count = caps.min_image_count.max(1);
        if caps.max_image_count > 0 {
            min_image_count = min_image_count.min(caps.max_image_count);
        }
        Some(vk::SwapchainCreateInfoKHR {
            surface,
            min_image_count,
            image_format: surface_format.format,
            image_color_space: surface_format.color_space,
            image_extent,
            image_array_layers: 1,
            image_usage: vk::ImageUsageFlags::COLOR_ATTACHMENT,
            image_sharing_mode: vk::SharingMode::EXCLUSIVE,
            pre_transform: select_pre_transform(caps.supported_transforms, caps.current_transform),
            composite_alpha: pick_probe_alpha(caps.supported_composite_alpha),
            present_mode: select_present_mode(PresentMode::Fifo, modes),
            clipped: vk::TRUE,
            old_swapchain: vk::SwapchainKHR::null(),
            ..Default::default()
        })
    }

    #[cold]
    #[inline(never)]
    pub(super) fn run_probe(
        device: &VulkanDeviceShared,
        info: &crate::AdapterInfo,
        compositor_pci: &str,
    ) -> ProbeOutcome {
        let inst = &device.instance;
        if !inst.raw.has_surface()
            || !inst.enabled_extensions.contains(&vk::KHR_WAYLAND_SURFACE_NAME)
            || !device.enabled_extensions.contains(&vk::KHR_SWAPCHAIN_NAME)
        {
            return ProbeOutcome::Skipped;
        }
        let Ok(conn) = Connection::connect_to_env() else {
            return ProbeOutcome::Skipped;
        };
        let Ok((globals, mut queue)) = registry_queue_init::<ProbeState>(&conn) else {
            return ProbeOutcome::Skipped;
        };
        let Ok(compositor) = globals.bind::<WlCompositor, _, _>(&queue.handle(), 1..=6, ()) else {
            return ProbeOutcome::Skipped;
        };
        let wl_surface = compositor.create_surface(&queue.handle(), ());
        let mut state = ProbeState;
        if queue.roundtrip(&mut state).is_err() {
            return ProbeOutcome::Skipped;
        }
        let Some(display_ptr) = NonNull::new(conn.backend().display_ptr().cast::<c_void>()) else {
            return ProbeOutcome::Skipped;
        };
        let Some(surface_ptr) = NonNull::new(wl_surface.id().as_ptr().cast::<c_void>()) else {
            return ProbeOutcome::Skipped;
        };
        let surf_info = vk::WaylandSurfaceCreateInfoKHR {
            display: display_ptr.as_ptr(),
            surface: surface_ptr.as_ptr(),
            ..Default::default()
        };
        // SAFETY: `conn` and `wl_surface` are live on this thread and outlive `surface_guard`.
        let Ok(raw_surface) = (unsafe { inst.raw.create_wayland_surface(&surf_info) }) else {
            return ProbeOutcome::Skipped;
        };
        let surface_guard = SurfaceGuard {
            instance: &inst.raw,
            surface: raw_surface,
        };
        let phd = device.physical_device;
        // SAFETY: `phd` and `raw_surface` are valid handles from `inst`.
        let supported = unsafe {
            inst.raw
                .get_physical_device_surface_support(phd, device.graphics_queue_family, raw_surface)
        };
        if !matches!(supported, Ok(true)) {
            let proto = conn.protocol_error().map(|e| e.to_string());
            drop(surface_guard);
            return classify_probe_result(info, compositor_pci, false, false, proto.as_deref());
        }
        // SAFETY: `phd` and `raw_surface` are valid handles from `inst`.
        let (Ok(caps), Ok(formats), Ok(modes)) = (
            unsafe { inst.raw.get_physical_device_surface_capabilities(phd, raw_surface) },
            unsafe { inst.raw.get_physical_device_surface_formats(phd, raw_surface) },
            unsafe { inst.raw.get_physical_device_surface_present_modes(phd, raw_surface) },
        ) else {
            let proto = conn.protocol_error().map(|e| e.to_string());
            drop(surface_guard);
            return classify_probe_result(info, compositor_pci, false, false, proto.as_deref());
        };
        let Some(create_info) = plan_probe_swapchain(raw_surface, &caps, &formats, &modes) else {
            drop(surface_guard);
            wl_surface.destroy();
            queue.flush().ok();
            return ProbeOutcome::Skipped;
        };
        // SAFETY: `create_info` references `raw_surface` (kept alive by `surface_guard`) and
        // parameters validated against `caps`, `formats`, and `modes` on `device`.
        let create_res = unsafe { device.raw.create_swapchain(&create_info) };
        let create_ok = create_res.is_ok();
        // Flush and roundtrip the disposable display so the compositor processes every
        // `zwp_linux_buffer_params_v1::create_immed` queued by WSI during `vkCreateSwapchainKHR`.
        let roundtrip_res = queue.roundtrip(&mut state);
        let roundtrip_ok = roundtrip_res.is_ok();
        let proto = conn.protocol_error().or_else(|| match roundtrip_res {
            Err(DispatchError::Backend(WaylandError::Protocol(err))) => Some(err),
            _ => None,
        });
        if let Ok(swapchain) = create_res {
            // SAFETY: `swapchain` was just created on `device.raw` and no images were acquired or
            // submitted, so destroying it synchronously before `surface_guard` is valid.
            unsafe { device.raw.destroy_swapchain(swapchain) };
        }
        drop(surface_guard);
        if proto.is_none() && roundtrip_ok {
            wl_surface.destroy();
            queue.flush().ok();
        }
        let proto_text = proto.map(|e| e.to_string());
        classify_probe_result(
            info,
            compositor_pci,
            create_ok,
            roundtrip_ok,
            proto_text.as_deref(),
        )
    }
}

#[cfg(test)]
#[path = "wayland_probe_tests.rs"]
mod tests;
