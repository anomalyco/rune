//! Linux Vulkan ICD manifest discovery and direct-driver decision logic.
//!
//! On hybrid Linux laptops (e.g. Intel or AMD iGPU driving the Wayland compositor beside an
//! NVIDIA dGPU), an unlimited `wgpu::Instance` causes the Vulkan loader to `dlopen` every
//! installed ICD during `vkEnumerateInstanceExtensionProperties` / `vkCreateInstance`, which
//! keeps the discrete GPU out of runtime suspend and adds startup latency and memory.
//!
//! This module decides — via a single pure function [`decide`] — whether to try
//! `VK_LUNARG_direct_driver_loading` (exclusive mode) for the display server's kernel driver
//! alone (from `zwp_linux_dmabuf_v1` feedback on Wayland, or DRI3 `Open` on the root window on
//! X11), or to take today's unlimited `wgpu::Instance::new` path unchanged. On any doubt
//! (override environment variable, debug/validation flags, unpatched `wgpu-hal`, missing
//! extension, unknown kernel driver, missing/failing DRI3, unreadable/malformed/oversized
//! matching manifest, or no matching adapter), it falls back completely to today's unlimited
//! path.
//!
//! Manifest discovery runs at most once during instance creation (never on the UI thread during
//! frames) and enforces strict bounds on directories, directory entries, manifest files, and bytes
//! read per file.

use std::ffi::OsString;
use std::path::PathBuf;

mod discovery;

#[cfg(test)]
use discovery::{
    MAX_MANIFEST_BYTES, MAX_MANIFEST_FILES, OVERRIDE_ENV_VARS, ParsedManifest, has_override_env,
    icd_prefixes, icd_search_dirs, parse_manifest_json, resolve_library_path,
    scan_candidate_libraries,
};

/// Pure inputs to [`decide`], describing whether direct Vulkan driver loading may be attempted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DirectDriverInput<'a> {
    /// Whether `wgpu::Backends::VULKAN` is requested.
    pub vulkan_backend: bool,
    /// Whether any debug/validation `wgpu::InstanceFlags` bit is set.
    pub debug_or_validation: bool,
    /// Whether direct driver loading is bypassed for this call (explicit unlimited request or
    /// latched after an earlier adapter/surface failure on a direct-driver instance).
    pub previously_failed: bool,
    /// Whether any variable in [`discovery::OVERRIDE_ENV_VARS`] is set.
    pub env_override: bool,
    /// Whether the app set an explicit GPU power preference (`set_gpu_power_preference`).
    pub app_power_preference: bool,
    /// Whether the vendored `wgpu-hal` direct-driver hook is compiled in.
    pub hal_hook_available: bool,
    /// Whether the Vulkan loader is eligible to support `VK_LUNARG_direct_driver_loading`.
    pub loader_extension_supported: bool,
    /// Kernel driver name of the display server's DRM device (Wayland dmabuf main device or X11
    /// DRI3 render node), if known.
    pub compositor_driver: Option<&'a str>,
    /// Candidate ICD library paths parsed from matching manifests.
    pub candidate_libraries: &'a [PathBuf],
}

/// Reason [`decide`] chose today's unlimited `wgpu::Instance::new` path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FallbackReason {
    NoVulkanBackend,
    DebugOrValidation,
    PreviouslyFailed,
    EnvOverride,
    AppPowerPreference,
    UnpatchedHal,
    ExtensionAbsent,
    UnknownDriver,
    NoCandidateLibraries,
}

/// Outcome of [`decide`]: either today's unlimited instance path, or direct loading of specific
/// ICD library paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DirectDriverPlan<'a> {
    /// Build the `wgpu::Instance` through today's unlimited path unchanged.
    Default(FallbackReason),
    /// Try `VK_LUNARG_direct_driver_loading` (exclusive mode) with these ICD library paths.
    Direct(&'a [PathBuf]),
}

/// Single pure decision function: chooses direct driver loading only when every precondition
/// holds, and falls back to today's unlimited path on any doubt.
pub(crate) fn decide<'a>(input: &DirectDriverInput<'a>) -> DirectDriverPlan<'a> {
    if !input.vulkan_backend {
        return DirectDriverPlan::Default(FallbackReason::NoVulkanBackend);
    }
    if input.debug_or_validation {
        return DirectDriverPlan::Default(FallbackReason::DebugOrValidation);
    }
    if input.previously_failed {
        return DirectDriverPlan::Default(FallbackReason::PreviouslyFailed);
    }
    if input.env_override {
        return DirectDriverPlan::Default(FallbackReason::EnvOverride);
    }
    if input.app_power_preference {
        return DirectDriverPlan::Default(FallbackReason::AppPowerPreference);
    }
    if !input.hal_hook_available {
        return DirectDriverPlan::Default(FallbackReason::UnpatchedHal);
    }
    if !input.loader_extension_supported {
        return DirectDriverPlan::Default(FallbackReason::ExtensionAbsent);
    }
    if input.compositor_driver.and_then(discovery::icd_prefixes).is_none() {
        return DirectDriverPlan::Default(FallbackReason::UnknownDriver);
    }
    if input.candidate_libraries.is_empty() {
        return DirectDriverPlan::Default(FallbackReason::NoCandidateLibraries);
    }
    DirectDriverPlan::Direct(input.candidate_libraries)
}

/// Whether `flags` requests any debug or validation feature that requires full loader
/// discovery and layer support.
pub(crate) const fn has_debug_or_validation(flags: rune_gpu::InstanceFlags) -> bool {
    flags.intersects(
        rune_gpu::InstanceFlags::DEBUG
            .union(rune_gpu::InstanceFlags::VALIDATION)
            .union(rune_gpu::InstanceFlags::GPU_BASED_VALIDATION),
    )
}

/// Whether a direct-driver instance's enumerated adapters satisfy the compositor's GPU:
/// - When the compositor reported a PCI address, at least one adapter must sit on that exact PCI
///   device (case-insensitive).
/// - On non-PCI SoCs (`compositor_pci` is `None` or empty), at least one non-CPU adapter must
///   be present.
pub(crate) fn direct_adapters_match(
    compositor_pci: Option<&str>,
    adapters: &[rune_gpu::AdapterInfo],
) -> bool {
    match compositor_pci {
        Some(pci) if !pci.is_empty() => adapters.iter().any(|info| {
            !info.device_pci_bus_id.is_empty() && info.device_pci_bus_id.eq_ignore_ascii_case(pci)
        }),
        _ => adapters
            .iter()
            .any(|info| info.device_type != rune_gpu::DeviceType::Cpu),
    }
}

/// Executes [`DirectDriverPlan`]:
/// - For [`DirectDriverPlan::Default`], calls `build_default` directly without ever invoking
///   `build_direct` (identical to today's path).
/// - For [`DirectDriverPlan::Direct`], tries `build_direct(paths)`, accepts it only when
///   `matches(&direct)` returns `true`, and otherwise drops `direct` before calling
///   `build_default`.
///
/// Returns `(instance, used_direct)`.
pub(crate) fn select_direct_or_default_instance<I>(
    plan: DirectDriverPlan<'_>,
    mut build_direct: impl FnMut(&[PathBuf]) -> I,
    mut matches: impl FnMut(&I) -> bool,
    mut build_default: impl FnMut() -> I,
) -> (I, bool) {
    match plan {
        DirectDriverPlan::Default(_) => (build_default(), false),
        DirectDriverPlan::Direct(paths) => {
            let direct = build_direct(paths);
            if matches(&direct) {
                (direct, true)
            } else {
                drop(direct);
                (build_default(), false)
            }
        }
    }
}

/// Linux bridge into the vendored `wgpu-hal` direct-driver hook
/// (`wgpu_hal::vulkan::Instance::with_direct_drivers`), using the same `without_patch` trait
/// fallback idiom as Windows `gpu::pick::dxgi` so unpatched downstream workspaces still compile
/// and fall back directly to today's unlimited instance path.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod direct_vulkan {
    use std::cell::Cell;
    use std::path::PathBuf;

    // Unused when the vendored wgpu-hal's inherent `with_direct_drivers` takes the call.
    #[allow(unused_imports)]
    use without_patch::WithDirectDrivers as _;

    mod without_patch {
        use super::*;

        thread_local! {
            pub(super) static UNPATCHED: Cell<bool> = const { Cell::new(false) };
        }

        #[allow(dead_code)]
        pub(super) trait WithDirectDrivers {
            fn with_direct_drivers<R>(_paths: Vec<PathBuf>, f: impl FnOnce() -> R) -> R {
                UNPATCHED.with(|unpatched| unpatched.set(true));
                f()
            }
        }

        impl WithDirectDrivers for rune_gpu::hal::vulkan::Instance {}
    }

    pub(super) fn with_direct_drivers<R>(paths: Vec<PathBuf>, f: impl FnOnce() -> R) -> (R, bool) {
        without_patch::UNPATCHED.with(|unpatched| unpatched.set(false));
        let out = rune_gpu::hal::vulkan::Instance::with_direct_drivers(paths, f);
        let patched = !without_patch::UNPATCHED.with(|unpatched| unpatched.replace(false));
        (out, patched)
    }

    pub(super) fn hook_available() -> bool {
        with_direct_drivers(Vec::new(), || ()).1
    }

    pub(super) fn has_vulkan_hal(instance: &rune_gpu::Instance) -> bool {
        // SAFETY: borrows the Vulkan HAL instance handle for the duration of this check only.
        unsafe { instance.as_hal::<rune_gpu::hal::api::Vulkan>() }.is_some()
    }

    pub(super) fn is_direct_driver_instance(instance: &rune_gpu::Instance) -> bool {
        // SAFETY: borrows the Vulkan HAL instance handle to inspect its enabled extension list.
        unsafe { instance.as_hal::<rune_gpu::hal::api::Vulkan>() }.is_some_and(|hal| {
            hal.shared_instance()
                .extensions()
                .contains(&c"VK_LUNARG_direct_driver_loading")
        })
    }
}

/// Whether `instance` was created with `VK_LUNARG_direct_driver_loading` on Linux.
#[cfg(target_os = "linux")]
pub(crate) fn is_direct_driver_instance(instance: &rune_gpu::Instance) -> bool {
    direct_vulkan::is_direct_driver_instance(instance)
}

/// Active Linux display-server session selected from process environment variables, matching
/// `winit`'s backend priority (`WAYLAND_DISPLAY` / `WAYLAND_SOCKET` first, then `DISPLAY`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) enum DisplaySession {
    Wayland,
    X11,
    None,
}

/// Classifies the Linux display session from `lookup`, treating empty environment variables as
/// unset (matching `winit`, so `WAYLAND_DISPLAY=` with a non-empty `DISPLAY` selects X11).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn select_display_session(
    lookup: impl Fn(&str) -> Option<OsString>,
) -> DisplaySession {
    let non_empty = |name: &str| lookup(name).is_some_and(|val| !val.is_empty());
    if non_empty("WAYLAND_DISPLAY") || non_empty("WAYLAND_SOCKET") {
        DisplaySession::Wayland
    } else if non_empty("DISPLAY") {
        DisplaySession::X11
    } else {
        DisplaySession::None
    }
}

/// Dispatches to the matching display-server DRM device probe for `session`.
///
/// On [`DisplaySession::Wayland`], `probe_x11` is never called even if `probe_wayland` returns
/// `None`, avoiding spawning an on-demand XWayland server during native Wayland startup.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn resolve_display_device<D>(
    session: DisplaySession,
    probe_wayland: impl FnOnce() -> Option<D>,
    probe_x11: impl FnOnce() -> Option<D>,
) -> Option<D> {
    match session {
        DisplaySession::Wayland => probe_wayland(),
        DisplaySession::X11 => probe_x11(),
        DisplaySession::None => None,
    }
}

/// Validates a DRI3 `QueryVersion` + `Open` reply and `fstat(fd)` result (matching Mesa's
/// `wsi_dri3_open`): requires DRI3 major version >= 1, `nfd == 1`, and a character-device fd.
#[cfg_attr(not(all(target_os = "linux", x11)), allow(dead_code))]
pub(crate) const fn dri3_reply_rdev(
    major_version: u32,
    nfd: u8,
    is_char_device: bool,
    rdev: u64,
) -> Option<u64> {
    if major_version >= 1 && nfd == 1 && is_char_device {
        Some(rdev)
    } else {
        None
    }
}

#[cfg(all(target_os = "linux", x11))]
mod x11_dri3 {
    use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
    use x11rb::connection::Connection as _;
    use x11rb::protocol::dri3::ConnectionExt as _;

    /// Queries the X server's DRM render device `st_rdev` via DRI3 `Open` on the default
    /// screen's root window (`provider = None`, as Mesa's `wsi_dri3_open` does) over a
    /// short-lived `x11rb` connection. Returns `None` if connecting fails, DRI3 is absent or
    /// below 1.0, `Open` fails or returns `nfd != 1` (Xvfb, remote X11, NVIDIA proprietary
    /// Xorg), or the returned descriptor is not a character device.
    pub(super) fn main_device_rdev() -> Option<u64> {
        let (conn, screen_num) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen_num)?.root;
        let version = conn.dri3_query_version(1, 0).ok()?.reply().ok()?;
        if version.major_version < 1 {
            return None;
        }
        let reply = conn.dri3_open(root, x11rb::NONE).ok()?.reply().ok()?;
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
}

/// The X11 server's DRM render device, queried once per process via DRI3 `Open` and sysfs.
/// Always returns `None` when built without the `x11` feature (Wayland-only builds).
#[cfg(target_os = "linux")]
fn x11_display_device() -> Option<crate::gpu::pick::CompositorDevice> {
    #[cfg(x11)]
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
    #[cfg(not(x11))]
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

/// Builds a Linux `wgpu::Instance`: tries `VK_LUNARG_direct_driver_loading` (exclusive mode)
/// for the display server's kernel driver (Wayland dmabuf feedback or X11 DRI3 `Open`) when
/// [`decide`] permits it, accepts it only when its adapters include that PCI device (or any
/// non-CPU adapter on non-PCI SoCs), and otherwise falls back cleanly to `build_unlimited`.
#[cfg(target_os = "linux")]
pub(crate) fn create_linux_instance(
    backends: rune_gpu::Backends,
    previously_failed: bool,
    make_descriptor: impl Fn(bool) -> rune_gpu::InstanceDescriptor,
    build_unlimited: impl FnOnce() -> rune_gpu::Instance,
) -> (rune_gpu::Instance, bool) {
    let base_desc = make_descriptor(false);
    let debug_or_validation = has_debug_or_validation(base_desc.flags);
    let env_override = discovery::has_override_env_process();
    let app_power_preference = crate::gpu::power::preferred().is_some() || crate::gpu::selector::is_set();
    let hal_hook_available = direct_vulkan::hook_available();
    let compositor = if backends.contains(rune_gpu::Backends::VULKAN)
        && !debug_or_validation
        && !previously_failed
        && !env_override
        && !app_power_preference
        && hal_hook_available
    {
        display_server_device()
    } else {
        None
    };
    let compositor_pci = compositor.as_ref().and_then(|d| d.pci.as_deref());
    let compositor_driver = compositor.as_ref().and_then(|d| d.driver.as_deref());
    let candidate_libraries = compositor_driver
        .and_then(discovery::discover_candidate_libraries)
        .unwrap_or_default();
    let plan = decide(&DirectDriverInput {
        vulkan_backend: backends.contains(rune_gpu::Backends::VULKAN),
        debug_or_validation,
        previously_failed,
        env_override,
        app_power_preference,
        hal_hook_available,
        loader_extension_supported: true,
        compositor_driver,
        candidate_libraries: &candidate_libraries,
    });
    let mut build_unlimited = Some(build_unlimited);
    select_direct_or_default_instance(
        plan,
        |paths| {
            let (instance, _) = direct_vulkan::with_direct_drivers(paths.to_vec(), || {
                let compliant = rune_gpu::Instance::new(make_descriptor(false));
                if !direct_vulkan::has_vulkan_hal(&compliant) {
                    return compliant;
                }
                if !rune_core::task::block_on(compliant.enumerate_adapters(rune_gpu::Backends::VULKAN)).is_empty() {
                    return compliant;
                }
                let noncompliant = rune_gpu::Instance::new(make_descriptor(true));
                if !rune_core::task::block_on(noncompliant.enumerate_adapters(rune_gpu::Backends::VULKAN)).is_empty() {
                    return noncompliant;
                }
                compliant
            });
            instance
        },
        |instance| {
            if !direct_vulkan::is_direct_driver_instance(instance) {
                return false;
            }
            let infos: Vec<_> = rune_core::task::block_on(instance.enumerate_adapters(rune_gpu::Backends::VULKAN))
                .into_iter()
                .map(|a| a.get_info())
                .collect();
            direct_adapters_match(compositor_pci, &infos)
        },
        || (build_unlimited.take().expect("build_unlimited called once"))(),
    )
}

#[cfg(test)]
#[path = "vulkan_icd_tests.rs"]
mod tests;
