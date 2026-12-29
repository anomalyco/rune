//! Host-side Linux Vulkan direct-driver startup wrapper.
//!
//! ICD manifest discovery, override rules, and the pure direct-driver decision live in
//! `rune_gpu::pick::vulkan_icd` (exposed to standalone `rune-gpu` callers as
//! `rune_gpu::pick::compositor_instance` and `rune_gpu::pick::compositor_instance_for_device`).
//! This module adds the optional X11 DRI3 `Open` display-server probe (behind the `x11` feature)
//! and re-exports the shared helpers for `rune-host` and its integration tests.

#[doc(hidden)]
pub use rune_gpu::pick::vulkan_icd::{
    DirectDriverInput, DirectDriverPlan, DisplaySession, FallbackReason, decide,
    direct_adapters_match, discovery, dri3_reply_rdev, has_debug_or_validation,
    resolve_display_device, select_direct_or_default_instance, select_display_session,
};

#[cfg(target_os = "linux")]
#[doc(hidden)]
pub use rune_gpu::pick::vulkan_icd::is_direct_driver_instance;

#[cfg(all(target_os = "linux", feature = "x11"))]
mod x11_dri3 {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
    use rune_x11 as x11;

    /// Queries the X server's DRM render device `st_rdev` via DRI3 `Open` on the default
    /// screen's root window (`provider = None`, as Mesa's `wsi_dri3_open` does) over a
    /// short-lived `libxcb` connection. Returns `None` if connecting fails, DRI3 is absent or
    /// below 1.0, `Open` fails or returns `nfd != 1` (Xvfb, remote X11, NVIDIA proprietary
    /// Xorg), or the returned descriptor is not a character device.
    #[doc(hidden)]
    pub fn main_device_rdev() -> Option<u64> {
        let (conn, screen_num) = x11::connect(None).ok()?;
        let root = conn.setup().roots.get(screen_num)?.root;
        let version = conn.dri3_query_version(1, 0).ok()?.reply().ok()?;
        if version.major_version < 1 {
            return None;
        }
        let reply = conn.dri3_open(root, x11::NONE).ok()?.reply().ok()?;
        if reply.nfd != 1 {
            return None;
        }
        // Transfer ownership of the `OwnedFd` to `File` for safe `fstat` and immediate close on drop.
        let file = std::fs::File::from(reply.device_fd);
        let meta = file.metadata().ok()?;
        super::dri3_reply_rdev(
            version.major_version,
            reply.nfd,
            meta.file_type().is_char_device(),
            meta.rdev(),
        )
    }

    /// Queries whether the default X11 server advertises the `DRI3` extension via
    /// `QueryExtension` over a short-lived `libxcb` connection. Returns `Some(true)` when
    /// present, `Some(false)` when absent, and `None` if connecting or querying fails.
    #[doc(hidden)]
    pub fn has_dri3() -> Option<bool> {
        let (conn, _screen_num) = x11::connect(None).ok()?;
        let info = conn.extension_information(x11::dri3::X11_EXTENSION_NAME).ok()?;
        Some(info.is_some())
    }
}

/// Whether the X11 server advertises the `DRI3` extension, queried at most once per process.
/// Returns `Some(true)` when present, `Some(false)` when confirmed absent, and `None` when the
/// query fails or when built without the `x11` feature (Wayland-only builds).
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn x11_has_dri3() -> Option<bool> {
    #[cfg(feature = "x11")]
    {
        static HAS_DRI3: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
        *HAS_DRI3.get_or_init(x11_dri3::has_dri3)
    }
    #[cfg(not(feature = "x11"))]
    {
        None
    }
}

/// The X11 server's DRM render device, queried once per process via DRI3 `Open` and sysfs.
/// Always returns `None` when built without the `x11` feature (Wayland-only builds).
#[cfg(target_os = "linux")]
fn x11_display_device() -> Option<crate::gpu::pick::CompositorDevice> {
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    {
        static DEVICE: std::sync::OnceLock<Option<crate::gpu::pick::CompositorDevice>> =
            std::sync::OnceLock::new();
        DEVICE
            .get_or_init(|| {
                x11_dri3::main_device_rdev()
                    .and_then(crate::gpu::pick::compositor_device_from_dev_t)
            })
            .clone()
    }
    #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
    {
        None
    }
}

#[cfg(target_os = "linux")]
fn display_server_device() -> Option<crate::gpu::pick::CompositorDevice> {
    static SESSION: std::sync::OnceLock<DisplaySession> = std::sync::OnceLock::new();
    let session = *SESSION.get_or_init(|| select_display_session(rune_core::env::var_os));
    resolve_display_device(
        session,
        crate::gpu::pick::compositor_device,
        x11_display_device,
    )
}

/// Builds a Linux `rune_gpu::Instance`: tries `VK_LUNARG_direct_driver_loading` (exclusive mode)
/// for the display server's kernel driver (Wayland dmabuf feedback or X11 DRI3 `Open`) when
/// [`decide`] permits it, accepts it only when its adapters include that PCI device (or any
/// non-CPU adapter on non-PCI SoCs), and otherwise falls back cleanly to `build_unlimited`.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn create_linux_instance(
    backends: rune_gpu::Backends,
    previously_failed: bool,
    make_descriptor: impl Fn(bool) -> rune_gpu::InstanceDescriptor,
    build_unlimited: impl FnOnce() -> rune_gpu::Instance,
) -> (rune_gpu::Instance, bool) {
    rune_gpu::pick::vulkan_icd::create_linux_instance_with_device(
        backends,
        previously_failed,
        display_server_device,
        make_descriptor,
        build_unlimited,
    )
}
