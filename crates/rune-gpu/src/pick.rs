//! Choosing the GPU adapter. On a machine with two GPUs, the one a Wayland compositor renders
//! and scans out with is the one whose buffers it can show: Hyprland on an NVIDIA card shows an
//! integrated GPU's buffers as black rectangles. So Rune asks the compositor for its main device
//! (`zwp_linux_dmabuf_v1` feedback) and takes the adapter on the same PCI device. A laptop that
//! drives its panel from the integrated GPU and offloads to the discrete one gets the integrated
//! GPU, as before.
//!
//! On Windows, every device takes the adapter that drives the primary display (the one with the
//! taskbar), else the next display's: windows, overlays, offscreen renders and tests alike.
//! Offscreen work for an existing window (snapshots, drag image, video) uses that window's own
//! device, whichever display it is on. Only when no display's GPU has an adapter (a headless
//! server, a remote session, a VM) does Rune take the lowest-power one. Offscreen work used to
//! take the lowest-power adapter: on a desktop that is often an integrated GPU no monitor uses,
//! far slower than the discrete card beside it, where a test's single submission ran past
//! Windows' 2-second limit and reset it. On a hybrid laptop whose panel is on the integrated GPU,
//! that GPU drives the primary display, so nothing changes there and the discrete GPU stays
//! asleep. On a hybrid laptop whose monitors hang off the discrete GPU, that's the discrete GPU,
//! for the main window and the HUD alike: an AMD integrated GPU presenting the HUD across to
//! them grew the process by gigabytes over an hour of dictation (hex#1268). A swapchain on a GPU
//! that drives none (a desktop's unused integrated GPU beside the discrete card the monitors
//! hang off) is presented across adapters: each one costs the display GPU's driver a device of
//! its own (about 37 threads with the NVIDIA driver, one of them waking 64 times a second) and
//! about 100 MB per full-screen surface on each GPU, and takes 50 to 160 ms to make instead of
//! 6 ms.
//!
//! `WGPU_ADAPTER_NAME` (a case-insensitive part of the adapter's name, software adapters
//! included: `Microsoft Basic Render Driver` is WARP) overrides the choice first, followed on
//! Linux by `DRI_PRIME` (Mesa's `1`/`2`/…, `pci-DDDD_BB_DD_F`, or `VVVV:DDDD`, ignoring a
//! trailing `!` and falling through when nothing matches), then an app's adapter selector
//! (`set_gpu_adapter_selector` / `App::gpu_adapter`, which falls back to normal automatic
//! selection if it returns `None` or an out-of-bounds/incompatible index), then
//! `WGPU_POWER_PREF` (`low`, `high` or `none`), and then an app's startup power preference
//! (`set_gpu_power_preference` / `App::gpu_power_preference`). A named adapter is picked or the
//! pick fails with an error: Rune never falls through to another GPU, and on Windows DX12 finds
//! it from DXGI without making a device on any other adapter. A replacement device after a loss
//! follows the same rule: the named adapter (or error), else the power preference if set, else
//! the GPU a window would get, never falling back to lowest power when a display GPU exists.
//! Without overrides, a compositor device or a display's GPU, Rune takes the lowest-power
//! adapter. `RUNE_GPU_LOG=1` prints every pick in a process with its reason; without it, a
//! machine with more than one GPU still prints the first once per process.

use crate::fallback::same_pci;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    EnvName,
    /// Linux `DRI_PRIME` environment override (Mesa syntax).
    DriPrime,
    /// App-configured adapter selector (`set_gpu_adapter_selector` / `App::gpu_adapter`).
    AppAdapter,
    EnvPower,
    /// App-configured power preference (`set_gpu_power_preference` / `App::gpu_power_preference`).
    AppPower(crate::PowerPreference),
    Compositor,
    Display,
    /// Offscreen or test work, on the GPU driving the primary display.
    WindowGpu,
    LowPower,
    /// Software adapter selected after repeated hardware device losses.
    SoftwareFallback,
}

impl Reason {
    pub(crate) fn describe(self) -> &'static str {
        match self {
            Reason::EnvName => "WGPU_ADAPTER_NAME",
            Reason::DriPrime => "DRI_PRIME",
            Reason::AppAdapter => "app adapter selector",
            Reason::EnvPower => "WGPU_POWER_PREF",
            Reason::AppPower(crate::PowerPreference::HighPerformance) => "app power preference (HighPerformance)",
            Reason::AppPower(crate::PowerPreference::LowPower) => "app power preference (LowPower)",
            Reason::AppPower(crate::PowerPreference::None) => "app power preference",
            Reason::Compositor => "the compositor's GPU",
            Reason::Display => "the GPU driving the primary display",
            Reason::WindowGpu => "the GPU a window would get (it drives the primary display)",
            Reason::LowPower => "lowest power",
            Reason::SoftwareFallback => "software fallback after repeated device loss",
        }
    }

    pub(crate) fn is_from_env(self) -> bool {
        matches!(self, Reason::EnvName | Reason::DriPrime | Reason::EnvPower)
    }

    pub(crate) fn policy(self) -> crate::fallback::Policy {
        if matches!(self, Reason::EnvName | Reason::SoftwareFallback) {
            crate::fallback::Policy::Pinned
        } else {
            crate::fallback::Policy::Automatic
        }
    }
}

pub struct Pick {
    pub adapter: crate::Adapter,
    pub reason: Reason,
    /// The compositor's main device as a PCI address, when it told us one.
    compositor: Option<String>,
}

impl Pick {
    /// The user chose the adapter; nothing else should swap it.
    pub fn from_env(&self) -> bool {
        self.reason.is_from_env()
    }

    /// Fallback policy for this pick: a user-named adapter (`WGPU_ADAPTER_NAME`) or a software
    /// fallback pick is pinned and never replaced; automatic choices may fall back on persistent
    /// adapter/surface failures.
    pub fn policy(&self) -> crate::fallback::Policy {
        self.reason.policy()
    }

    /// The compositor's main device as a PCI address, if known (Linux Wayland).
    pub fn compositor(&self) -> Option<&str> {
        self.compositor.as_deref()
    }

    /// Whether `info` is an adapter on the compositor's device.
    pub fn on_compositor_device(&self, info: &crate::AdapterInfo) -> bool {
        self.compositor.as_deref().is_some_and(|pci| same_pci(pci, &info.device_pci_bus_id))
    }

    /// Whether the compositor can show `info`'s buffers: any adapter's when it named no device,
    /// otherwise only its own device's.
    pub fn shows(&self, info: &crate::AdapterInfo) -> bool {
        shows(self.compositor.as_deref(), &info.device_pci_bus_id)
    }
}

/// `Pick::shows` for an adapter on PCI device `pci`.
fn shows(compositor: Option<&str>, pci: &str) -> bool {
    compositor.is_none_or(|compositor| same_pci(compositor, pci))
}

/// Resolves an explicit power preference override: `WGPU_POWER_PREF` first, then the app's
/// startup preference when set to `LowPower` or `HighPerformance`.
pub(crate) fn explicit_power(
    env_power: Option<crate::PowerPreference>,
    app_power: Option<crate::PowerPreference>,
) -> Option<(crate::PowerPreference, Reason)> {
    if let Some(power) = env_power {
        Some((power, Reason::EnvPower))
    } else {
        app_power
            .filter(|&p| p != crate::PowerPreference::None)
            .map(|power| (power, Reason::AppPower(power)))
    }
}

/// Known software rasterizer driver/adapter tokens (never VM vendor substrings, so accelerated
/// virtual GPUs such as `Virtio-GPU Venus`, `virgl`, and `SVGA3D` stay hardware).
const KNOWN_SOFTWARE_DRIVERS: &[&str] = &[
    "llvmpipe",
    "lavapipe",
    "softpipe",
    "swrast",
    "swiftshader",
    "microsoft basic render driver",
    "mesa offscreen",
    "software rasterizer",
];

fn is_software_driver_name(text: &str) -> bool {
    !text.is_empty() && KNOWN_SOFTWARE_DRIVERS.iter().any(|token| contains_ignore_case(text, token))
}

/// Whether `info` describes a software/CPU rasterizer (`wgpu::DeviceType::Cpu`, DX12 WARP
/// `0x1414:0x008C`, or a known software driver identity such as `lavapipe`, `llvmpipe`,
/// `softpipe`, `swrast`, `swiftshader`, or `Microsoft Basic Render Driver`).
pub fn is_software_info(info: &crate::AdapterInfo) -> bool {
    crate::fallback::is_software_adapter(info)
        || crate::present_policy::is_dx12_warp(info)
        || is_software_driver_name(&info.name)
        || is_software_driver_name(&info.driver)
}

/// Whether `info` is deferred during automatic hardware-only selection, fallback, and shared-pool
/// CPU-first checks (software rasterizers plus NVIDIA Kepler GPUs on Mesa `NVK`).
#[doc(hidden)]
pub fn is_auto_deferred_info(info: &crate::AdapterInfo) -> bool {
    is_software_info(info) || crate::present_policy::is_nvidia_kepler_nvk(info)
}

/// Failure returned by hardware-aware adapter selection ([`pick_quiet_with_requirement`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickError {
    /// `hardware_only` was requested (with no pinned `WGPU_ADAPTER_NAME` override), and only
    /// software adapters qualified.
    NoHardwareAdapter(String),
    /// No qualifying adapter existed or the backend returned an error.
    Unavailable(String),
    /// Backend failed while initializing or probing adapters rather than confirming absence.
    #[doc(hidden)] ProbeFailed(String),
}

impl PickError {
    pub fn into_message(self) -> String {
        match self { Self::NoHardwareAdapter(m) | Self::Unavailable(m) | Self::ProbeFailed(m) => m }
    }

    #[doc(hidden)] pub fn from_request(error: crate::RequestAdapterError) -> Self {
        let msg = format!("no GPU adapter: {error}");
        match error { crate::RequestAdapterError::ProbeFailed { .. } => Self::ProbeFailed(msg), crate::RequestAdapterError::NotFound { .. } | crate::RequestAdapterError::EnvNotSet => Self::Unavailable(msg) }
    }
}

/// How an app-level adapter selector supplies a candidate index during selection.
pub(crate) enum AppSelector<'a> {
    None,
    Callback(&'a crate::selector::AdapterSelector),
    Preselected(Option<usize>),
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn pick_with_dri_prime_and_requirement<A, E, D, R, S>(
    env_name: Option<&str>,
    env_dri_prime: Option<&str>,
    app_selector: AppSelector<'_>,
    env_power: Option<crate::PowerPreference>,
    app_power: Option<crate::PowerPreference>,
    compositor: Option<&str>,
    displays: D,
    has_surface: bool,
    presented: bool,
    hardware_only: bool,
    mut enumerate: E,
    mut request: R,
    mut software_label: S,
) -> Result<(A, Reason, Option<usize>), PickError>
where
    E: FnMut() -> (Vec<A>, Vec<(crate::AdapterInfo, bool)>),
    D: FnOnce() -> Vec<(u32, u32)>,
    R: FnMut(crate::PowerPreference) -> Result<A, String>,
    S: FnMut(&A) -> Option<String>,
{
    let mut cached: Option<(Vec<A>, Vec<(crate::AdapterInfo, bool)>)> = None;
    let mut enumerated = None;
    if let Some(name) = env_name {
        let (adapters, infos) = cached.get_or_insert_with(&mut enumerate);
        let found = by_name(name, infos);
        enumerated = Some(infos.len());
        let Some(index) = found else {
            return Err(PickError::Unavailable(format!("no GPU adapter matches WGPU_ADAPTER_NAME={name:?}")));
        };
        return Ok((adapters.swap_remove(index), Reason::EnvName, enumerated));
    }
    if let Some(prime) = env_dri_prime.and_then(dri_prime::DriPrime::parse) {
        let (adapters, infos) = cached.get_or_insert_with(&mut enumerate);
        enumerated = Some(infos.iter().filter(|(info, _)| !is_software_info(info)).count());
        if let Some(index) = prime.pick(compositor, infos)
            && (!hardware_only || !is_auto_deferred_info(&infos[index].0))
        {
            return Ok((adapters.swap_remove(index), Reason::DriPrime, enumerated));
        }
    }
    let no_hw_msg = |infos: &[(crate::AdapterInfo, bool)], label: &str| if infos.iter().any(|(i, u)| *u && crate::present_policy::is_nvidia_kepler_nvk(i)) { format!("only deferred NVIDIA Kepler NVK GPU adapter available ({label})") } else { format!("only software GPU adapter available ({label})") };
    let mut check_hw = |adapter: A, reason: Reason, power: crate::PowerPreference, count: Option<usize>, cached: &mut Option<(Vec<A>, Vec<(crate::AdapterInfo, bool)>)>, enumerate: &mut E| {
        if hardware_only && let Some(label) = software_label(&adapter) {
            let (adapters, infos) = cached.get_or_insert_with(enumerate);
            let count = Some(infos.iter().filter(|(info, _)| !is_software_info(info)).count());
            if let Some(index) = crate::fallback::pick_best_adapter_filtered(power, infos, |info| !is_auto_deferred_info(info)) {
                return Ok((adapters.swap_remove(index), reason, count));
            }
            return Err(PickError::NoHardwareAdapter(no_hw_msg(infos, &label)));
        }
        Ok((adapter, reason, count))
    };
    let mut try_request = |power: crate::PowerPreference, reason: Reason, count: Option<usize>, cached: &mut Option<(Vec<A>, Vec<(crate::AdapterInfo, bool)>)>, enumerate: &mut E| {
        if hardware_only && let Some((_, infos)) = cached.as_ref() && !infos.iter().any(|(i, u)| *u && !is_auto_deferred_info(i)) && let Some((info, _)) = infos.iter().find(|(_, u)| *u) {
            let label = if info.name.is_empty() { format!("{:?}", info.device_type) } else { info.name.clone() };
            return Err(PickError::NoHardwareAdapter(no_hw_msg(infos, &label)));
        }
        check_hw(request(power).map_err(PickError::Unavailable)?, reason, power, count, cached, enumerate)
    };
    if !matches!(app_selector, AppSelector::None | AppSelector::Preselected(None)) {
        let (adapters, infos) = cached.get_or_insert_with(&mut enumerate);
        enumerated = Some(infos.iter().filter(|(info, _)| !is_software_info(info)).count());
        let chosen = match app_selector {
            AppSelector::Callback(selector) => by_selector(selector.as_ref(), compositor, infos),
            AppSelector::Preselected(index) => by_selected_index(index, compositor, infos),
            AppSelector::None => None,
        };
        if let Some(index) = chosen
            && (!hardware_only || !is_auto_deferred_info(&infos[index].0))
        {
            return Ok((adapters.swap_remove(index), Reason::AppAdapter, enumerated));
        }
    }
    if let Some((power, reason)) = explicit_power(env_power, app_power) {
        return try_request(power, reason, enumerated, &mut cached, &mut enumerate);
    }
    if let Some(pci) = compositor {
        let (adapters, infos) = cached.get_or_insert_with(&mut enumerate);
        enumerated = Some(infos.iter().filter(|(info, _)| !is_software_info(info)).count());
        if let Some(index) = by_pci(pci, infos)
            && (!hardware_only || !is_auto_deferred_info(&infos[index].0))
        {
            return Ok((adapters.swap_remove(index), Reason::Compositor, enumerated));
        }
    }
    // Every device takes the GPU a window would get; `presented` only names the reason.
    let displays = displays();
    if !displays.is_empty() {
        let (adapters, infos) = cached.get_or_insert_with(&mut enumerate);
        enumerated = Some(infos.iter().filter(|(info, _)| !is_software_info(info)).count());
        let found = if hardware_only {
            displays.iter().find_map(|ids| infos.iter().position(|(info, usable)| *usable && !is_auto_deferred_info(info) && (info.vendor, info.device) == *ids))
        } else {
            by_display(&displays, infos)
        };
        if let Some(index) = found {
            let reason = if has_surface || presented { Reason::Display } else { Reason::WindowGpu };
            return Ok((adapters.swap_remove(index), reason, enumerated));
        }
    }
    try_request(crate::PowerPreference::LowPower, Reason::LowPower, enumerated, &mut cached, &mut enumerate)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn pick_with_selector_and_requirement<A, E, D, R, S>(
    env_name: Option<&str>,
    app_selector: AppSelector<'_>,
    env_power: Option<crate::PowerPreference>,
    app_power: Option<crate::PowerPreference>,
    compositor: Option<&str>,
    displays: D,
    has_surface: bool,
    presented: bool,
    hardware_only: bool,
    enumerate: E,
    request: R,
    software_label: S,
) -> Result<(A, Reason, Option<usize>), PickError>
where
    E: FnMut() -> (Vec<A>, Vec<(crate::AdapterInfo, bool)>),
    D: FnOnce() -> Vec<(u32, u32)>,
    R: FnMut(crate::PowerPreference) -> Result<A, String>,
    S: FnMut(&A) -> Option<String>,
{
    pick_with_dri_prime_and_requirement(
        env_name,
        None,
        app_selector,
        env_power,
        app_power,
        compositor,
        displays,
        has_surface,
        presented,
        hardware_only,
        enumerate,
        request,
        software_label,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn pick_with_requirement<A, E, D, R, S>(
    env_name: Option<&str>,
    env_power: Option<crate::PowerPreference>,
    app_power: Option<crate::PowerPreference>,
    compositor: Option<&str>,
    displays: D,
    has_surface: bool,
    presented: bool,
    hardware_only: bool,
    enumerate: E,
    request: R,
    software_label: S,
) -> Result<(A, Reason, Option<usize>), PickError>
where
    E: FnMut() -> (Vec<A>, Vec<(crate::AdapterInfo, bool)>),
    D: FnOnce() -> Vec<(u32, u32)>,
    R: FnMut(crate::PowerPreference) -> Result<A, String>,
    S: FnMut(&A) -> Option<String>,
{
    pick_with_selector_and_requirement(
        env_name,
        AppSelector::None,
        env_power,
        app_power,
        compositor,
        displays,
        has_surface,
        presented,
        hardware_only,
        enumerate,
        request,
        software_label,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn pick_with<A, E, D, R>(
    env_name: Option<&str>,
    env_power: Option<crate::PowerPreference>,
    app_power: Option<crate::PowerPreference>,
    compositor: Option<&str>,
    displays: D,
    has_surface: bool,
    presented: bool,
    enumerate: E,
    request: R,
) -> Result<(A, Reason, Option<usize>), String>
where
    E: FnMut() -> (Vec<A>, Vec<(crate::AdapterInfo, bool)>),
    D: FnOnce() -> Vec<(u32, u32)>,
    R: FnMut(crate::PowerPreference) -> Result<A, String>,
{
    pick_with_selector_and_requirement(
        env_name,
        AppSelector::None,
        env_power,
        app_power,
        compositor,
        displays,
        has_surface,
        presented,
        false,
        enumerate,
        request,
        |_| None,
    )
    .map_err(PickError::into_message)
}

/// Like [`pick_quiet`], optionally rejecting software adapters with [`PickError::NoHardwareAdapter`]
/// before device creation when `hardware_only` is true (while preserving pinned `WGPU_ADAPTER_NAME`
/// overrides and hardware adapter selection).
#[doc(hidden)]
pub fn pick_quiet_with_requirement(
    instance: &crate::Instance,
    surface: Option<&crate::Surface<'_>>,
    presented: bool,
    hardware_only: bool,
) -> Result<Pick, PickError> {
    pick_quiet_with_requirement_and_choice(instance, surface, presented, hardware_only, None)
}

/// Like [`pick_quiet_with_requirement`], accepting an optional pre-evaluated app selector choice
/// (`Some(choice)`) computed outside any caller mutex (such as `GPU_INIT`) so user callbacks that
/// call `gpu_adapters()` re-entrantly can never deadlock.
#[doc(hidden)]
pub fn pick_quiet_with_requirement_and_choice(
    instance: &crate::Instance,
    surface: Option<&crate::Surface<'_>>,
    presented: bool,
    hardware_only: bool,
    app_choice: Option<Option<usize>>,
) -> Result<Pick, PickError> {
    // DX12: the same order through DXGI's adapter list, probing only the chosen candidate.
    #[cfg(all(target_os = "windows", feature = "dx12-backend"))]
    if let Some((pick, adapters)) = dxgi::pick(instance, surface, presented, hardware_only, app_choice)? {
        if hardware_only && pick.reason != Reason::EnvName {
            let info = pick.adapter.get_info();
            if is_software_info(&info) {
                let label = if info.name.is_empty() { format!("{:?}", info.device_type) } else { info.name };
                return Err(PickError::NoHardwareAdapter(format!(
                    "only software GPU adapter available ({label})"
                )));
            }
        }
        return Ok(log(pick, Some(adapters)));
    }
    let usable = |adapter: &crate::Adapter| surface.is_none_or(|s| adapter.is_surface_supported(s));
    let compositor = compositor_pci();
    let env_name = rune_core::env::var("WGPU_ADAPTER_NAME");
    #[cfg(target_os = "linux")]
    let env_dri_prime = rune_core::env::var("DRI_PRIME");
    #[cfg(not(target_os = "linux"))]
    let env_dri_prime: Option<String> = None;
    let live_selector = if app_choice.is_none() { crate::selector::current() } else { None };
    let app_selector = match (app_choice, live_selector.as_ref()) {
        (Some(choice), _) => AppSelector::Preselected(choice),
        (None, Some(selector)) => AppSelector::Callback(selector),
        (None, None) => AppSelector::None,
    };
    #[cfg(all(target_os = "windows", feature = "dx12-backend"))]
    if env_name.is_none() && let Some((p, n)) = dxgi::pick_with_selector(instance, surface, presented, hardware_only, &app_selector, compositor.as_deref())? { return Ok(log(p, n)); }
    let mut request_probe_failed = false;
    let (adapter, reason, enumerated) = pick_with_dri_prime_and_requirement(
        env_name.as_deref(),
        env_dri_prime.as_deref(),
        app_selector,
        crate::PowerPreference::from_env(),
        crate::power::preferred(),
        compositor.as_deref(),
        display_devices,
        surface.is_some(),
        presented,
        hardware_only,
        || {
            let adapters = rune_core::task::block_on(instance.enumerate_adapters(crate::backend::default_wgpu_backends()));
            let infos: Vec<_> = adapters.iter().map(|a| (a.get_info(), usable(a))).collect();
            (adapters, infos)
        },
        |power| request(instance, surface, power).map_err(|e| { request_probe_failed = matches!(e, PickError::ProbeFailed(_)); e.into_message() }),
        |adapter| {
            let info = adapter.get_info();
            is_auto_deferred_info(&info).then(|| {
                if info.name.is_empty() { format!("{:?}", info.device_type) } else { info.name }
            })
        },
    ).map_err(|e| match e { PickError::Unavailable(m) if request_probe_failed => PickError::ProbeFailed(m), o => o })?;
    Ok(log(Pick { adapter, reason, compositor }, enumerated))
}

/// Like [`pick`], without printing or emitting a `GpuNoAdapter` diagnostic on failure.
/// Callers holding an internal lock (such as `GPU_INIT`) call this under the lock and pass any
/// `Err` to [`report_failure`] after releasing the lock.
#[doc(hidden)]
pub fn pick_quiet(instance: &crate::Instance, surface: Option<&crate::Surface<'_>>, presented: bool) -> Result<Pick, String> {
    pick_quiet_with_requirement(instance, surface, presented, false).map_err(PickError::into_message)
}

/// The adapter for `surface` (or for offscreen work without one, unless it's for a surface not
/// made yet: `presented`), by the order in the module docs.
pub fn pick(instance: &crate::Instance, surface: Option<&crate::Surface<'_>>, presented: bool) -> Result<Pick, String> {
    pick_quiet(instance, surface, presented).inspect_err(|error| report_failure(error))
}

/// Like [`pick_software`], without printing or emitting a `GpuNoAdapter` diagnostic on failure.
#[doc(hidden)]
pub fn pick_software_quiet(instance: &crate::Instance, surface: Option<&crate::Surface<'_>>) -> Result<Pick, String> {
    if env_policy() == crate::fallback::Policy::Pinned {
        return Err("software fallback is disabled while WGPU_ADAPTER_NAME is set".to_owned());
    }
    #[cfg(all(target_os = "windows", feature = "dx12-backend"))]
    if let Some(picked) = dxgi::pick_software(instance, surface) {
        return Ok(log(picked?, None));
    }
    let adapter = rune_core::task::block_on(instance.request_adapter(&crate::RequestAdapterOptions {
        power_preference: crate::PowerPreference::LowPower,
        force_fallback_adapter: true,
        compatible_surface: surface,
        apply_limit_buckets: false,
    }))
    .map_err(|error| format!("no software GPU adapter: {error}"))?;
    check_software_device_type(adapter.get_info().device_type)?;
    Ok(log(Pick { adapter, reason: Reason::SoftwareFallback, compositor: None }, None))
}

/// Picks a software GPU adapter (`DeviceType::Cpu`: DX12 WARP on Windows, `force_fallback_adapter`
/// elsewhere) for repeated device-loss fallback. Refuses when `WGPU_ADAPTER_NAME` pins an adapter,
/// and never returns a hardware adapter.
pub fn pick_software(instance: &crate::Instance, surface: Option<&crate::Surface<'_>>) -> Result<Pick, String> {
    pick_software_quiet(instance, surface).inspect_err(|error| report_failure(error))
}

fn check_software_device_type(device_type: crate::DeviceType) -> Result<(), String> {
    if device_type != crate::DeviceType::Cpu {
        return Err(format!("no software GPU adapter is available (fallback request returned {device_type:?})"));
    }
    Ok(())
}

fn request(instance: &crate::Instance, surface: Option<&crate::Surface<'_>>, power_preference: crate::PowerPreference) -> Result<crate::Adapter, PickError> {
    #[cfg(target_os = "linux")]
    if let Some(adapter) = crate::fallback::pick_linux_ranked(instance, surface, power_preference) {
        return Ok(adapter);
    }
    rune_core::task::block_on(instance.request_adapter(&crate::RequestAdapterOptions {
        power_preference, force_fallback_adapter: false, compatible_surface: surface, apply_limit_buckets: false,
    }))
    .map_err(PickError::from_request)
}

/// Whether `haystack` contains `needle` ignoring case, without allocating on ASCII inputs.
fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() { return true; }
    if haystack.is_ascii() && needle.is_ascii() {
        return haystack.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle.as_bytes()));
    }
    haystack.to_lowercase().contains(&needle.to_lowercase())
}

/// Enumerates candidate GPU adapters on `instance` in Rune's candidate evaluation order,
/// matching the indices passed to an app-level adapter selector during [`pick`].
pub fn enumerate_adapter_infos(instance: &crate::Instance) -> Vec<crate::AdapterInfo> {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if crate::metal::owns_instance(instance) {
        return crate::metal::adapter_infos();
    }
    rune_core::task::block_on(instance.enumerate_adapters(crate::backend::default_wgpu_backends()))
        .into_iter()
        .map(|adapter| adapter.get_info())
        .collect()
}

/// Evaluates an app-level adapter selector against enumerated adapters, returning the chosen
/// index only when it is in bounds, usable for the target surface, and compatible with the
/// compositor's device (`shows`).
fn by_selected_index(
    index: Option<usize>,
    compositor: Option<&str>,
    adapters: &[(crate::AdapterInfo, bool)],
) -> Option<usize> {
    let index = index?;
    let (info, usable) = adapters.get(index)?;
    (*usable && shows(compositor, &info.device_pci_bus_id)).then_some(index)
}

fn by_selector(
    selector: &(dyn Fn(&[crate::AdapterInfo]) -> Option<usize> + Send + Sync),
    compositor: Option<&str>,
    adapters: &[(crate::AdapterInfo, bool)],
) -> Option<usize> {
    let infos: Vec<crate::AdapterInfo> = adapters.iter().map(|(info, _)| info.clone()).collect();
    by_selected_index(selector(&infos), compositor, adapters)
}

/// The best usable adapter whose name contains `name`, ignoring case (primary backends before GL).
fn by_name(name: &str, adapters: &[(crate::AdapterInfo, bool)]) -> Option<usize> {
    adapters.iter().enumerate()
        .filter(|(_, (info, usable))| *usable && contains_ignore_case(&info.name, name))
        .min_by_key(|(i, (info, _))| (crate::fallback::backend_rank(info.backend), *i))
        .map(|(i, _)| i)
}

/// The usable adapter on PCI device `pci`, Vulkan first.
fn by_pci(pci: &str, adapters: &[(crate::AdapterInfo, bool)]) -> Option<usize> {
    let on = |(info, usable): &(crate::AdapterInfo, bool)| *usable && same_pci(pci, &info.device_pci_bus_id);
    adapters.iter().position(|a| on(a) && a.0.backend == crate::Backend::Vulkan).or_else(|| adapters.iter().position(on))
}

#[cfg(all(target_os = "windows", feature = "dx12-backend"))]
#[allow(unsafe_code)]
mod dxgi;

/// The usable hardware adapter for the first of `displays` (PCI vendor and device IDs, the
/// primary display's first) that has one.
fn by_display(displays: &[(u32, u32)], adapters: &[(crate::AdapterInfo, bool)]) -> Option<usize> {
    displays.iter().find_map(|ids| {
        adapters.iter().position(|(info, usable)| *usable && !is_software_info(info) && (info.vendor, info.device) == *ids)
    })
}

/// PCI vendor ID of Microsoft's WARP software rasterizer (`Microsoft Basic Render Driver`).
#[doc(hidden)]
pub const WARP_VENDOR_ID: u32 = 0x1414;
/// PCI device ID of Microsoft's WARP software rasterizer (`Microsoft Basic Render Driver`).
#[doc(hidden)]
pub const WARP_DEVICE_ID: u32 = 0x008C;

/// Whether a DXGI adapter description (`vendor_id`, `device_id`, `software_flag`) represents a
/// hardware GPU rather than WARP, another software adapter, or a D3D12-rejected Intel Haswell
/// (Gen7.5) iGPU.
///
/// Excludes adapters marked with `DXGI_ADAPTER_FLAG_SOFTWARE`, headless non-software WARP
/// entries (`0x1414:0x008C`) that Windows exposes on headless / RDP sessions, and Intel Haswell
/// (`0x8086` + [`crate::present_policy::is_intel_haswell_device_id`]) adapters rejected by
/// `wgpu-hal`'s `dxgi::factory::should_keep_adapter`.
pub(crate) const fn is_hardware_dxgi_adapter(vendor_id: u32, device_id: u32, software_flag: bool) -> bool {
    !software_flag
        && !(vendor_id == WARP_VENDOR_ID && device_id == WARP_DEVICE_ID)
        && !(vendor_id == crate::present_policy::INTEL_VENDOR_ID
            && crate::present_policy::is_intel_haswell_device_id(device_id))
}

/// Whether a slice of DXGI adapter descriptors `(vendor_id, device_id, software_flag)` contains
/// at least one hardware adapter.
#[doc(hidden)]
pub fn has_hardware_dxgi_in(adapters: &[(u32, u32, bool)]) -> bool {
    adapters.iter().any(|&(v, d, sw)| is_hardware_dxgi_adapter(v, d, sw))
}

/// Zero-device DXGI check on Windows: returns `Some(true)` if any hardware DXGI adapter exists
/// (excluding both `DXGI_ADAPTER_FLAG_SOFTWARE` and headless non-software WARP entries
/// `0x1414:0x008C`), `Some(false)` if only software adapters exist, or `None` if DXGI factory
/// creation fails. Makes no D3D12 device and loads no driver. Startup span `startup.dxgi_probe`.
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn dxgi_has_hardware_adapter() -> Option<bool> {
    #[cfg(feature = "dx12-backend")]
    {
        const PROBE: (&str, &str) = ("startup.dxgi_probe.begin", "startup.dxgi_probe.end");
        let found = rune_core::marks::timed(PROBE, dxgi::has_hardware_adapter);
        let kind = found.map(|hw| if hw { "hardware" } else { "software_only" });
        rune_core::marks::span_note("startup.dxgi_probe", kind.unwrap_or("unavailable"));
        found
    }
    #[cfg(not(feature = "dx12-backend"))]
    { None }
}

/// Fallback policy for an optional user-supplied adapter name (`WGPU_ADAPTER_NAME`).
pub const fn policy_for_adapter_name(adapter_name: Option<&str>) -> crate::fallback::Policy {
    if adapter_name.is_some() {
        crate::fallback::Policy::Pinned
    } else {
        crate::fallback::Policy::Automatic
    }
}

/// Fallback policy derived from the process environment (`WGPU_ADAPTER_NAME` pins the adapter).
pub fn env_policy() -> crate::fallback::Policy {
    policy_for_adapter_name(rune_core::env::var("WGPU_ADAPTER_NAME").as_deref())
}

/// `PowerPreference::LowPower`'s order; a software adapter comes last.
pub fn power_rank(device: crate::DeviceType) -> u8 {
    crate::fallback::power_rank(device)
}

/// The PCI vendor and device IDs of the GPUs driving a display on the desktop, the primary
/// display's first.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub fn display_devices() -> Vec<(u32, u32)> {
    use rune_win32::Win32::Graphics::Gdi::{DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_PRIMARY_DEVICE, DISPLAY_DEVICEW, EnumDisplayDevicesW};
    let mut found = Vec::new();
    for index in 0.. {
        // SAFETY: `DISPLAY_DEVICEW` is a plain Win32 C struct where all-zero bytes are valid.
        let mut device = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..unsafe { std::mem::zeroed() } };
        // SAFETY: `device` is a DISPLAY_DEVICEW with `cb` set, as the call requires.
        if unsafe { EnumDisplayDevicesW(std::ptr::null(), index, &mut device, 0) } == 0 { break; }
        if device.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP == 0 { continue; }
        let len = device.DeviceID.iter().position(|&c| c == 0).unwrap_or(device.DeviceID.len());
        let Some(ids) = pci_ids(&String::from_utf16_lossy(&device.DeviceID[..len])) else { continue };
        if device.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0 {
            found.retain(|other| *other != ids);
            found.insert(0, ids);
        } else if !found.contains(&ids) {
            found.push(ids);
        }
    }
    found
}

#[cfg(not(target_os = "windows"))]
pub fn display_devices() -> Vec<(u32, u32)> {
    Vec::new()
}

/// The vendor and device IDs in a PnP hardware ID (`PCI\VEN_10DE&DEV_2C05&SUBSYS_…`); None for
/// a display that isn't on a PCI GPU (a remote or indirect display).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn pci_ids(id: &str) -> Option<(u32, u32)> {
    let rest = id.get(..4).filter(|p| p.eq_ignore_ascii_case("PCI\\")).and_then(|_| id.get(4..))?;
    let field = |key: &str| rest.split('&').find_map(|part| {
        let value = part.get(..key.len()).filter(|k| k.eq_ignore_ascii_case(key)).and_then(|_| part.get(key.len()..))?;
        u32::from_str_radix(value, 16).ok()
    });
    Some((field("VEN_")?, field("DEV_")?))
}

fn log(pick: Pick, adapters: Option<usize>) -> Pick {
    static FIRST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
    if gpu_log() || (adapters.is_some_and(|n| n > 1) && FIRST.swap(false, std::sync::atomic::Ordering::Relaxed)) {
        let info = pick.adapter.get_info();
        let pci = if info.device_pci_bus_id.is_empty() { String::new() } else { [", ", info.device_pci_bus_id.as_str()].concat() };
        let compositor = pick.compositor.as_deref().map(|c| ["; compositor on ", c].concat()).unwrap_or_default();
        rune_core::eprintln_lossy!("rune: GPU {:?} ({}; {:?}, {:?}{pci}): {}{compositor}", info.name, crate::backend::label(&pick.adapter), info.backend, info.device_type, pick.reason.describe());
    }
    pick
}

/// Logs and emits a `GpuNoAdapter` diagnostic for a pick that found no adapter. Callers holding
/// an internal lock (such as `GPU_INIT`) must release it before calling this.
#[doc(hidden)]
pub fn report_failure(error: &str) {
    let msg = ["no GPU: ", error].concat();
    rune_core::eprintln_lossy!("rune: {msg}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Gpu,
        rune_core::diagnostic::DiagnosticSeverity::Error,
        rune_core::diagnostic::DiagnosticCode::GpuNoAdapter,
        None,
        &msg,
    );
}

fn gpu_log() -> bool {
    rune_core::env::var_os("RUNE_GPU_LOG").is_some_and(|v| v != "0")
}

/// A Linux display server's DRM device (PCI address and kernel driver), resolved via sysfs
/// from Wayland `zwp_linux_dmabuf_v1` feedback or an X11 DRI3 `Open` render-node fd.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompositorDevice {
    /// PCI address (`/sys/dev/char/<maj>:<min>/device`), lowercased; `None` on non-PCI SoCs.
    pub pci: Option<String>,
    /// Kernel driver name (file name of `/sys/dev/char/<maj>:<min>/device/driver`), e.g.
    /// `"i915"`, `"xe"`, `"amdgpu"`, `"nvidia"`, `"msm"`, `"panthor"`, `"v3d"`.
    pub driver: Option<String>,
}

/// Parses sysfs symlink targets for `/sys/dev/char/<maj>:<min>/device` and `.../device/driver`
/// into a [`CompositorDevice`], returning `None` when neither link yields a value.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn compositor_device_from_links(
    device_link: Option<&std::path::Path>,
    driver_link: Option<&std::path::Path>,
) -> Option<CompositorDevice> {
    let pci = device_link.and_then(pci_address);
    let driver = driver_link.and_then(driver_name);
    (pci.is_some() || driver.is_some()).then_some(CompositorDevice { pci, driver })
}

#[cfg(target_os = "linux")]
fn compositor_device_from_numbers(major: u32, minor: u32) -> Option<CompositorDevice> {
    let device_link = std::fs::read_link(format!("/sys/dev/char/{major}:{minor}/device")).ok();
    let driver_link =
        std::fs::read_link(format!("/sys/dev/char/{major}:{minor}/device/driver")).ok();
    compositor_device_from_links(device_link.as_deref(), driver_link.as_deref())
}

/// Resolves a Linux character-device `dev_t` (such as `fstat(fd).st_rdev` from X11 DRI3 `Open`)
/// through the same `/sys/dev/char/<maj>:<min>` lookup used for Wayland dmabuf feedback.
#[cfg(target_os = "linux")]
pub fn compositor_device_from_dev_t(dev: u64) -> Option<CompositorDevice> {
    let (major, minor) = dev_numbers(&dev.to_ne_bytes())?;
    compositor_device_from_numbers(major, minor)
}

/// The Wayland compositor's main DRM device (PCI address and kernel driver), asked once per
/// process.
#[cfg(target_os = "linux")]
pub fn compositor_device() -> Option<CompositorDevice> {
    static DEVICE: std::sync::OnceLock<Option<CompositorDevice>> = std::sync::OnceLock::new();
    DEVICE.get_or_init(|| {
        let (major, minor) = dev_numbers(&dmabuf::main_device()?)?;
        compositor_device_from_numbers(major, minor)
    }).clone()
}

#[cfg(not(target_os = "linux"))]
pub fn compositor_device() -> Option<CompositorDevice> {
    None
}

/// The compositor's main device as a PCI address, asked once per process.
pub fn compositor_pci() -> Option<String> {
    compositor_device().and_then(|device| device.pci)
}

/// The kernel driver name of the compositor's main device, asked once per process.
pub fn compositor_driver() -> Option<String> {
    compositor_device().and_then(|device| device.driver)
}

/// A `dev_t` sent as native-endian bytes, split into major and minor numbers (glibc's and the
/// kernel's encoding).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn dev_numbers(bytes: &[u8]) -> Option<(u32, u32)> {
    let dev = match bytes.len() {
        8 => u64::from_ne_bytes(bytes.try_into().ok()?),
        4 => u64::from(u32::from_ne_bytes(bytes.try_into().ok()?)),
        _ => return None,
    };
    let major = ((dev >> 32) & 0xffff_f000) | ((dev >> 8) & 0x0fff);
    let minor = ((dev >> 12) & 0xffff_ff00) | (dev & 0xff);
    Some((major as u32, minor as u32))
}

/// The PCI address a DRM node's `device` link points at (`../../../0000:01:00.0`), lowercased;
/// None for a device that isn't on PCI.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn pci_address(link: &std::path::Path) -> Option<String> {
    let name = link.file_name()?.to_str()?;
    let (domain, rest) = name.split_once(':')?;
    let (bus, rest) = rest.split_once(':')?;
    let (device, function) = rest.split_once('.')?;
    let hex = |s: &str, len: usize| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
    (hex(domain, 4) && hex(bus, 2) && hex(device, 2) && hex(function, 1)).then(|| name.to_ascii_lowercase())
}

/// The kernel driver name a DRM node's `device/driver` link points at
/// (`../../../../bus/pci/drivers/i915` -> `"i915"`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn driver_name(link: &std::path::Path) -> Option<String> {
    let name = link.file_name()?.to_str()?;
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(target_os = "linux")]
mod dmabuf;
mod dri_prime;
#[doc(hidden)]
pub mod vulkan_icd;
pub use vulkan_icd::{compositor_instance, compositor_instance_for_device};

#[cfg(test)]
#[path = "pick_tests.rs"]
mod tests;
