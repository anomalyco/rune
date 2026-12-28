//! Linux Vulkan ICD manifest discovery and direct-driver decision logic.
//!
//! On hybrid Linux laptops (e.g. Intel or AMD iGPU driving the Wayland compositor beside an
//! NVIDIA dGPU), an unlimited [`crate::Instance`] causes the Vulkan loader to `dlopen` every
//! installed ICD during `vkEnumerateInstanceExtensionProperties` / `vkCreateInstance`, which
//! keeps the discrete GPU out of runtime suspend and adds startup latency and memory.
//!
//! This module decides — via a single pure function [`decide`] — whether to try
//! `VK_LUNARG_direct_driver_loading` (exclusive mode) for the display server's kernel driver
//! alone (from `zwp_linux_dmabuf_v1` feedback on Wayland, or a caller-supplied
//! [`super::CompositorDevice`] such as an X11 DRI3 `Open` render node), or to leave the choice to
//! the Vulkan loader. On any doubt (override environment variable, debug/validation flags, app
//! GPU preference/selector, missing extension, unknown kernel driver,
//! unreadable/malformed/oversized matching manifest, or no matching adapter), it declines direct
//! loading so callers fall back cleanly to a normal [`crate::Instance::new`].
//!
//! Manifest discovery runs only during instance creation (never on the UI thread during frames)
//! and enforces strict bounds on directories, directory entries, manifest files, and bytes read
//! per file.

use std::ffi::OsString;
use std::path::PathBuf;

#[doc(hidden)]
pub mod discovery;

/// Pure inputs to [`decide`], describing whether direct Vulkan driver loading may be attempted.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct DirectDriverInput<'a> {
    /// Whether [`crate::Backends::VULKAN`] is requested.
    pub vulkan_backend: bool,
    /// Whether any debug/validation [`crate::InstanceFlags`] bit is set.
    pub debug_or_validation: bool,
    /// Whether direct driver loading is bypassed for this call (explicit unlimited request or
    /// latched after an earlier adapter/surface failure on a direct-driver instance).
    pub previously_failed: bool,
    /// Whether any variable in [`discovery::OVERRIDE_ENV_VARS`] is actively set.
    pub env_override: bool,
    /// Whether the app set an explicit GPU power preference or adapter selector.
    pub app_power_preference: bool,
    /// Whether the direct-driver hook is compiled in and active (false under `test-gpu-noop`).
    pub hal_hook_available: bool,
    /// Whether the Vulkan loader is eligible to support `VK_LUNARG_direct_driver_loading`.
    pub loader_extension_supported: bool,
    /// Kernel driver name of the display server's DRM device (Wayland dmabuf main device or X11
    /// DRI3 render node), if known.
    pub compositor_driver: Option<&'a str>,
    /// Candidate ICD library paths parsed from matching manifests.
    pub candidate_libraries: &'a [PathBuf],
}

/// Reason [`decide`] chose the unlimited [`crate::Instance::new`] path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum FallbackReason {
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

/// Outcome of [`decide`]: either the unlimited instance path, or direct loading of specific ICD
/// library paths.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum DirectDriverPlan<'a> {
    /// Build the [`crate::Instance`] through the unlimited loader path unchanged.
    Default(FallbackReason),
    /// Try `VK_LUNARG_direct_driver_loading` (exclusive mode) with these ICD library paths.
    Direct(&'a [PathBuf]),
}

/// Single pure decision function: chooses direct driver loading only when every precondition
/// holds, and falls back to the unlimited path on any doubt.
#[doc(hidden)]
pub fn decide<'a>(input: &DirectDriverInput<'a>) -> DirectDriverPlan<'a> {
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
#[doc(hidden)]
pub const fn has_debug_or_validation(flags: crate::InstanceFlags) -> bool {
    flags.intersects(
        crate::InstanceFlags::DEBUG
            .union(crate::InstanceFlags::VALIDATION)
            .union(crate::InstanceFlags::GPU_BASED_VALIDATION),
    )
}

/// Whether a direct-driver instance's enumerated adapters satisfy the compositor's GPU:
/// - When the compositor reported a PCI address, at least one adapter must sit on that exact PCI
///   device (case-insensitive).
/// - On non-PCI SoCs (`compositor_pci` is `None` or empty), at least one non-CPU adapter must
///   be present.
#[doc(hidden)]
pub fn direct_adapters_match(
    compositor_pci: Option<&str>,
    adapters: &[crate::AdapterInfo],
) -> bool {
    match compositor_pci {
        Some(pci) if !pci.is_empty() => adapters.iter().any(|info| {
            !info.device_pci_bus_id.is_empty() && info.device_pci_bus_id.eq_ignore_ascii_case(pci)
        }),
        _ => adapters
            .iter()
            .any(|info| info.device_type != crate::DeviceType::Cpu),
    }
}

/// Selects the first adapter matching `compositor_pci` (case-insensitive), or the first non-CPU
/// adapter on non-PCI SoCs (`compositor_pci` is `None` or empty).
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn pick_direct_adapter<A>(
    compositor_pci: Option<&str>,
    adapters: Vec<(A, crate::AdapterInfo)>,
) -> Option<A> {
    match compositor_pci {
        Some(pci) if !pci.is_empty() => adapters
            .into_iter()
            .find(|(_, info)| {
                !info.device_pci_bus_id.is_empty()
                    && info.device_pci_bus_id.eq_ignore_ascii_case(pci)
            })
            .map(|(adapter, _)| adapter),
        _ => adapters
            .into_iter()
            .find(|(_, info)| info.device_type != crate::DeviceType::Cpu)
            .map(|(adapter, _)| adapter),
    }
}

/// Executes [`DirectDriverPlan`]:
/// - For [`DirectDriverPlan::Default`], calls `build_default` directly without ever invoking
///   `build_direct`.
/// - For [`DirectDriverPlan::Direct`], tries `build_direct(paths)`, accepts it only when
///   `matches(&direct)` returns `true`, and otherwise drops `direct` before calling
///   `build_default`.
///
/// Returns `(instance, used_direct)`.
#[doc(hidden)]
pub fn select_direct_or_default_instance<I>(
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

/// Whether `instance` was created with `VK_LUNARG_direct_driver_loading` on Linux.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn is_direct_driver_instance(instance: &crate::Instance) -> bool {
    instance.is_direct_driver_instance()
}

/// Active Linux display-server session selected from process environment variables
/// (`WAYLAND_DISPLAY` / `WAYLAND_SOCKET` first, then `DISPLAY`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum DisplaySession {
    Wayland,
    X11,
    None,
}

/// Classifies the Linux display session from `lookup`, treating empty environment variables as
/// unset (so `WAYLAND_DISPLAY=` with a non-empty `DISPLAY` selects X11).
#[doc(hidden)]
pub fn select_display_session(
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
#[doc(hidden)]
pub fn resolve_display_device<D>(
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
#[doc(hidden)]
pub const fn dri3_reply_rdev(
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

/// Pure, injectable core of [`compositor_instance`] and [`compositor_instance_for_device`].
///
/// Returns `(instance, adapter, normalized_compositor_pci, enumerated_adapter_count)` or `None` on
/// any doubt.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn compositor_instance_with<I, A>(
    backends: crate::Backends,
    flags: crate::InstanceFlags,
    env_override: bool,
    app_power_preference: bool,
    hal_hook_available: bool,
    probe_device: impl FnOnce() -> Option<super::CompositorDevice>,
    discover_libraries: impl FnOnce(&str) -> Option<Vec<PathBuf>>,
    build_direct: impl FnOnce(&[PathBuf]) -> I,
    is_direct: impl FnOnce(&I) -> bool,
    enumerate: impl FnOnce(&I) -> Vec<(A, crate::AdapterInfo)>,
) -> Option<(I, A, Option<String>, usize)> {
    let vulkan_backend = backends.contains(crate::Backends::VULKAN);
    let debug_or_validation = has_debug_or_validation(flags);
    if !vulkan_backend
        || debug_or_validation
        || env_override
        || app_power_preference
        || !hal_hook_available
    {
        return None;
    }
    let device = probe_device()?;
    let compositor_driver = device.driver.as_deref();
    let candidate_libraries = compositor_driver
        .and_then(discover_libraries)
        .unwrap_or_default();
    let plan = decide(&DirectDriverInput {
        vulkan_backend,
        debug_or_validation,
        previously_failed: false,
        env_override,
        app_power_preference,
        hal_hook_available,
        loader_extension_supported: true,
        compositor_driver,
        candidate_libraries: &candidate_libraries,
    });
    let DirectDriverPlan::Direct(paths) = plan else {
        return None;
    };
    let instance = build_direct(paths);
    if !is_direct(&instance) {
        return None;
    }
    let adapters = enumerate(&instance);
    let count = adapters.len();
    let compositor_pci = device.pci.as_deref().filter(|pci| !pci.is_empty());
    let adapter = pick_direct_adapter(compositor_pci, adapters)?;
    Some((instance, adapter, compositor_pci.map(str::to_ascii_lowercase), count))
}

#[cfg(target_os = "linux")]
fn compositor_instance_inner(
    descriptor: crate::InstanceDescriptor,
    probe_device: impl FnOnce() -> Option<super::CompositorDevice>,
) -> Option<(crate::Instance, super::Pick)> {
    let backends = descriptor.backends;
    let flags = descriptor.flags;
    let env_override = discovery::has_override_env_process();
    let app_power_preference = crate::power::preferred().is_some() || crate::selector::is_set();
    let hal_hook_available = !cfg!(feature = "test-gpu-noop");
    let (instance, adapter, compositor, count) = compositor_instance_with(
        backends,
        flags,
        env_override,
        app_power_preference,
        hal_hook_available,
        probe_device,
        discovery::discover_candidate_libraries,
        |paths| {
            let mut desc = descriptor;
            desc.backends = crate::Backends::VULKAN;
            crate::vulkan::with_direct_drivers(paths.to_vec(), || crate::Instance::new(desc))
        },
        is_direct_driver_instance,
        |instance| {
            rune_core::task::block_on(instance.enumerate_adapters(crate::Backends::VULKAN))
                .into_iter()
                .map(|adapter| {
                    let info = adapter.get_info();
                    (adapter, info)
                })
                .collect()
        },
    )?;
    let pick = super::log(
        super::Pick {
            adapter,
            reason: super::Reason::Compositor,
            compositor,
            selector_rejection: None,
        },
        Some(count),
    );
    Some((instance, pick))
}

/// Creates a Vulkan [`crate::Instance`] loading only the Wayland compositor's driver (via
/// `VK_LUNARG_direct_driver_loading` exclusive mode on Linux) and returns it with the matching
/// [`super::Pick`], avoiding loading unrelated ICDs or waking a sleeping discrete GPU.
///
/// Returns `None` on any doubt so callers can fall back to [`crate::Instance::new`]:
/// - non-Linux platforms, or `descriptor.backends` without [`crate::Backends::VULKAN`];
/// - debug or validation bits in `descriptor.flags` (`DEBUG`, `VALIDATION`,
///   `GPU_BASED_VALIDATION`);
/// - any active driver, GPU, or layer override environment variable (`WGPU_ADAPTER_NAME`,
///   `WGPU_POWER_PREF`, `VK_ICD_FILENAMES`, `VK_DRIVER_FILES`, `VK_ADD_DRIVER_FILES`,
///   `VK_LOADER_DRIVERS_SELECT`, `VK_LOADER_DRIVERS_DISABLE`, `VK_LOADER_SETTINGS_OVERRIDE`,
///   `VK_INSTANCE_LAYERS`, `VK_LOADER_LAYERS_ENABLE`, `VK_LOADER_LAYERS_DISABLE` when non-empty,
///   or `DRI_PRIME` when set to a valid selector other than `0`);
/// - an app-configured GPU power preference or adapter selector;
/// - no reported compositor device, an unknown kernel driver, or an unreadable, malformed, or
///   oversized matching ICD manifest;
/// - a loader/driver that cannot open with `VK_LUNARG_direct_driver_loading`, or no adapter
///   matching the compositor's PCI device (or any non-CPU adapter on non-PCI SoCs).
///
/// Callers that already resolved a [`super::CompositorDevice`] (for example from an X11 DRI3
/// `Open` render node via `compositor_device_from_dev_t`) can call
/// [`compositor_instance_for_device`] instead.
#[must_use]
pub fn compositor_instance(
    descriptor: crate::InstanceDescriptor,
) -> Option<(crate::Instance, super::Pick)> {
    #[cfg(target_os = "linux")]
    {
        compositor_instance_inner(descriptor, super::compositor_device)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = descriptor;
        None
    }
}

/// Like [`compositor_instance`], using a caller-supplied [`super::CompositorDevice`] (for example
/// resolved from X11 DRI3 `Open` via `compositor_device_from_dev_t`) instead of querying
/// Wayland `zwp_linux_dmabuf_v1` feedback.
#[must_use]
pub fn compositor_instance_for_device(
    descriptor: crate::InstanceDescriptor,
    device: &super::CompositorDevice,
) -> Option<(crate::Instance, super::Pick)> {
    #[cfg(target_os = "linux")]
    {
        compositor_instance_inner(descriptor, || Some(device.clone()))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (descriptor, device);
        None
    }
}

/// Builds a Linux [`crate::Instance`]: tries `VK_LUNARG_direct_driver_loading` (exclusive mode)
/// for the display server's kernel driver returned by `probe_device` when [`decide`] permits it,
/// accepts it only when its adapters include that PCI device (or any non-CPU adapter on non-PCI
/// SoCs), and otherwise falls back cleanly to `build_unlimited`.
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub fn create_linux_instance_with_device(
    backends: crate::Backends,
    previously_failed: bool,
    probe_device: impl FnOnce() -> Option<super::CompositorDevice>,
    make_descriptor: impl Fn(bool) -> crate::InstanceDescriptor,
    build_unlimited: impl FnOnce() -> crate::Instance,
) -> (crate::Instance, bool) {
    let base_desc = make_descriptor(false);
    let debug_or_validation = has_debug_or_validation(base_desc.flags);
    let env_override = discovery::has_override_env_process();
    let app_power_preference = crate::power::preferred().is_some() || crate::selector::is_set();
    let hal_hook_available = true;
    let compositor = if backends.contains(crate::Backends::VULKAN)
        && !debug_or_validation
        && !previously_failed
        && !env_override
        && !app_power_preference
        && hal_hook_available
    {
        probe_device()
    } else {
        None
    };
    let compositor_pci = compositor.as_ref().and_then(|d| d.pci.as_deref());
    let compositor_driver = compositor.as_ref().and_then(|d| d.driver.as_deref());
    let candidate_libraries = compositor_driver
        .and_then(discovery::discover_candidate_libraries)
        .unwrap_or_default();
    let plan = decide(&DirectDriverInput {
        vulkan_backend: backends.contains(crate::Backends::VULKAN),
        debug_or_validation,
        previously_failed,
        env_override,
        app_power_preference,
        hal_hook_available,
        loader_extension_supported: true,
        compositor_driver,
        candidate_libraries: &candidate_libraries,
    });
    match plan {
        DirectDriverPlan::Default(_) => (build_unlimited(), false),
        DirectDriverPlan::Direct(paths) => {
            let instance = crate::vulkan::with_direct_drivers(paths.to_vec(), || {
                let compliant = crate::Instance::new(make_descriptor(false));
                if cfg!(feature = "test-gpu-noop") {
                    return compliant;
                }
                if !rune_core::task::block_on(compliant.enumerate_adapters(crate::Backends::VULKAN))
                    .is_empty()
                {
                    return compliant;
                }
                let noncompliant = crate::Instance::new(make_descriptor(true));
                if !rune_core::task::block_on(
                    noncompliant.enumerate_adapters(crate::Backends::VULKAN),
                )
                .is_empty()
                {
                    return noncompliant;
                }
                compliant
            });
            let accepted = is_direct_driver_instance(&instance) && {
                let infos: Vec<_> =
                    rune_core::task::block_on(instance.enumerate_adapters(crate::Backends::VULKAN))
                        .into_iter()
                        .map(|a| a.get_info())
                        .collect();
                direct_adapters_match(compositor_pci, &infos)
            };
            if accepted {
                (instance, true)
            } else {
                drop(instance);
                (build_unlimited(), false)
            }
        }
    }
}

#[cfg(test)]
#[path = "vulkan_icd_tests.rs"]
mod tests;
