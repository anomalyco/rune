//! Windows 11 per-element behind-window blur for `El::system_material`, behind the off-by-default
//! Cargo feature `windows-system-material`.
//!
//! Uses only Microsoft-documented Win32 and WinRT APIs (never `SetWindowCompositionAttribute`,
//! accent policies, Win2D, or screen capture):
//! - `DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &TRUE, 4)` (Windows 11 Build 22000+)
//! - `IDCompositionDevice::CreateTargetForHwnd` (topmost slot for Rune's premultiplied UI swap chain)
//! - `CoreMessaging.dll` `CreateDispatcherQueueController(DQTYPE_THREAD_CURRENT, DQTAT_COM_NONE)`
//!   loaded lazily from System32 on the first eligible material frame
//! - `Windows::UI::Composition::Compositor::CreateHostBackdropBrush` hosted via
//!   `ICompositorDesktopInterop::CreateDesktopWindowTarget(hwnd, false)` underneath the UI target
//! - Per-element rounded clipping via `Compositor::CreateRectangleClipWithSidesAndRadius` (default)
//!   or `CompositionGeometricClip` + `CompositionRoundedRectangleGeometry` (`RUNE_WIN_MATERIAL_CLIP=geo`)

use super::{MAX_NATIVE_MATERIALS_CAP, MaterialDraw, MaterialParams, Mode, SystemMaterial};
use crate::machine::Effects;

/// Minimum Windows 11 build that documents `DWMWA_USE_HOSTBACKDROPBRUSH` (`dwmapi.h`).
pub(crate) const MIN_HOST_BACKDROP_BUILD: u32 = 22000;

/// `GUID_POWER_SAVING_STATUS` (`{E00958C0-C213-4ACE-AC77-FECCED2EEEA5}`, WinNT.h):
/// legacy Battery Saver state (`DWORD`: 0 = off, 1 = on).
pub(crate) const GUID_POWER_SAVING_STATUS_PARTS: (u32, u16, u16, [u8; 8]) =
    (0xE009_58C0, 0xC213, 0x4ACE, [0xAC, 0x77, 0xFE, 0xCC, 0xED, 0x2E, 0xEE, 0xA5]);

/// `GUID_ENERGY_SAVER_STATUS` (`{550E8400-E29B-41D4-A716-446655440000}`, WinNT.h, Windows 11 24H2+):
/// three-state Energy Saver mode (`DWORD`: 0 = `ENERGY_SAVER_OFF`, 1 = `ENERGY_SAVER_STANDARD`,
/// 2 = `ENERGY_SAVER_HIGH_SAVINGS`).
pub(crate) const GUID_ENERGY_SAVER_STATUS_PARTS: (u32, u16, u16, [u8; 8]) =
    (0x550E_8400, 0xE29B, 0x41D4, [0xA7, 0x16, 0x44, 0x66, 0x55, 0x44, 0x00, 0x00]);

/// Decoded power-setting notification payload from `PowerSettingRegisterNotification`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PowerSettingUpdate {
    /// `GUID_POWER_SAVING_STATUS`: `true` when Battery Saver is active.
    PowerSaving(bool),
    /// `GUID_ENERGY_SAVER_STATUS`: `true` when Standard or High Savings Energy Saver is active.
    EnergySaver(bool),
}

/// Pure parser for `POWERBROADCAST_SETTING` payloads delivered by `PowerSettingRegisterNotification`.
pub(crate) fn parse_power_setting(
    guid: (u32, u16, u16, [u8; 8]),
    data: &[u8],
) -> Option<PowerSettingUpdate> {
    if data.len() < 4 {
        return None;
    }
    let value = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    if guid == GUID_POWER_SAVING_STATUS_PARTS {
        Some(PowerSettingUpdate::PowerSaving(value != 0))
    } else if guid == GUID_ENERGY_SAVER_STATUS_PARTS {
        // ENERGY_SAVER_OFF == 0; ENERGY_SAVER_STANDARD == 1, ENERGY_SAVER_HIGH_SAVINGS == 2.
        Some(PowerSettingUpdate::EnergySaver(value != 0))
    } else {
        None
    }
}

/// System-level Windows policy facts that decide whether DWM will actually draw
/// `HostBackdropBrush` rather than a solid black rectangle.
///
/// Mirrors Microsoft's documented Acrylic / `HostBackdropBrush` fallback conditions:
/// - `advanced_effects`: `Windows.UI.ViewManagement.UISettings::AdvancedEffectsEnabled`
///   (Settings -> Personalization -> Colors / Accessibility -> Visual effects -> Transparency effects;
///   also re-read on `WM_SETTINGCHANGE`).
/// - `energy_saver`: `true` while Battery Saver or Windows 11 24H2+ Energy Saver (Standard or
///   High Savings) is active (`GUID_POWER_SAVING_STATUS` / `GUID_ENERGY_SAVER_STATUS` via
///   `PowerSettingRegisterNotification`, seeded from `GetSystemPowerStatus().SystemStatusFlag`).
/// - `composition_effects`: `Windows.UI.Composition.CompositionCapabilities`
///   (`AreEffectsSupported() && AreEffectsFast()`, or `true` when unavailable on a non-CoreWindow
///   desktop thread so GPU adapter checks remain authoritative).
/// - `high_contrast`: `SystemParametersInfoW(SPI_GETHIGHCONTRAST)` (`HCF_HIGHCONTRASTON`).
/// - `remote_session`: `GetSystemMetrics(SM_REMOTESESSION) != 0`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use crate::window::shell_hooks::EffectsPolicy;

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EffectsPolicy {
    pub advanced_effects: bool,
    pub energy_saver: bool,
    pub composition_effects: bool,
    pub high_contrast: bool,
    pub remote_session: bool,
}

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
impl EffectsPolicy {
    /// All system conditions allowing DWM host backdrop blur.
    #[cfg(test)]
    pub(crate) const ENABLED: Self = Self {
        advanced_effects: true,
        energy_saver: false,
        composition_effects: true,
        high_contrast: false,
        remote_session: false,
    };

    /// Whether the Windows system policy permits `HostBackdropBrush` to render blur.
    pub(crate) const fn allows_blur(self) -> bool {
        self.advanced_effects
            && !self.energy_saver
            && self.composition_effects
            && !self.high_contrast
            && !self.remote_session
    }

    /// Compact bitmask encoding for change deduplication across event sources.
    #[cfg_attr(not(any(test, all(target_os = "windows", feature = "windows-system-material"))), allow(dead_code))]
    pub(crate) const fn bits(self) -> u8 {
        (self.advanced_effects as u8)
            | ((self.energy_saver as u8) << 1)
            | ((self.composition_effects as u8) << 2)
            | ((self.high_contrast as u8) << 3)
            | ((self.remote_session as u8) << 4)
    }
}

/// All runtime facts that decide whether Windows 11 per-element behind-window blur may activate
/// on a window or overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MaterialInputs {
    /// Whether the window was created transparent (always `true` for overlays).
    pub transparent: bool,
    /// Windows build number from `RtlGetVersion`, or `None` if unavailable.
    pub build: Option<u32>,
    /// Active DX12 swap-chain presentation path (`Gpu::dx12_swapchain_kind()`).
    pub swapchain: rune_gpu::Dx12SwapchainKind,
    /// Active surface composite alpha mode, or `None` when no GPU surface is configured.
    pub alpha_mode: Option<rune_gpu::CompositeAlphaMode>,
    /// `true` while drawing through the CPU painter (`SurfaceMode::Cpu` / `HandingOver`).
    pub cpu_painter: bool,
    /// Active renderer kind (`RendererKind::Cpu` overlays have no DXGI swap chain and never
    /// host Windows 11 backdrop visuals; views query `Cx::renderer_kind()`).
    pub renderer_kind: crate::RendererKind,
    /// Active GPU adapter type, or `None` when no GPU device is attached.
    pub device_type: Option<rune_gpu::DeviceType>,
    /// Active whole-window `WindowBackdrop` (`DWMWA_SYSTEMBACKDROP_TYPE` is mutually exclusive
    /// with `DWMWA_USE_HOSTBACKDROPBRUSH`).
    pub window_backdrop: crate::WindowBackdrop,
    /// `RUNE_SYSTEM_MATERIAL` mode (`Mode::Off` disables native materials).
    pub mode: Mode,
    /// Whether the window or overlay holds a live Rune-owned DirectComposition `Handover`.
    pub has_handover: bool,
    /// Whether the window opted into `WindowsWindowOptions::composition_topmost(true)`, reserving
    /// the `topmost = false` target slot for an external compositor and disabling Rune's built-in
    /// `windows-system-material` target on this window.
    pub composition_topmost: bool,
    /// Whether this frame mounts visible `El::native_view` child `HWND`s (promoting `Handover`
    /// to `topmost = true` would occlude child `HWND`s, so built-in materials fall back).
    pub has_native_views: bool,
    /// Live Windows effects policy (Transparency effects, Energy/Battery Saver,
    /// `CompositionCapabilities`, High Contrast, Remote Desktop).
    pub effects: EffectsPolicy,
}

/// Pure eligibility rule for Windows 11 `El::system_material`.
///
/// Returns `true` only when every precondition holds:
/// 1. window is transparent;
/// 2. `WindowsWindowOptions::composition_topmost` is `false` and no visible `El::native_view`
///    child `HWND`s are mounted (`!has_native_views`, otherwise promoting `Handover` to
///    `topmost = true` would occlude child `HWND`s);
/// 3. Windows build >= 22000 (`DWMWA_USE_HOSTBACKDROPBRUSH`);
/// 4. DX12 DirectComposition swap chain (`DxgiFromVisual`, never `DxgiFromHwnd`);
/// 5. surface composite alpha is `PreMultiplied`;
/// 6. not drawing on the CPU painter;
/// 7. a hardware/non-CPU GPU adapter is attached (`device_type != DeviceType::Cpu`, excluding WARP);
/// 8. no whole-window `WindowBackdrop` is active (mutually exclusive with `DWMWA_SYSTEMBACKDROP_TYPE`);
/// 9. `RUNE_SYSTEM_MATERIAL` is not `off`;
/// 10. the window or overlay holds a live DirectComposition `Handover`;
/// 11. Windows system effects policy permits host backdrop blur (`effects.allows_blur()`).
pub(crate) const fn eligible(inputs: MaterialInputs) -> bool {
    if !inputs.transparent || inputs.composition_topmost || inputs.has_native_views {
        return false;
    }
    let Some(build) = inputs.build else {
        return false;
    };
    if build < MIN_HOST_BACKDROP_BUILD {
        return false;
    }
    if !matches!(inputs.swapchain, rune_gpu::Dx12SwapchainKind::DxgiFromVisual) {
        return false;
    }
    if !matches!(inputs.alpha_mode, Some(rune_gpu::CompositeAlphaMode::PreMultiplied)) {
        return false;
    }
    if inputs.cpu_painter || inputs.renderer_kind.is_cpu() {
        return false;
    }
    if matches!(inputs.device_type, Some(rune_gpu::DeviceType::Cpu) | None) {
        return false;
    }
    if inputs.window_backdrop.is_active() {
        return false;
    }
    if matches!(inputs.mode, Mode::Off) {
        return false;
    }
    if !inputs.effects.allows_blur() {
        return false;
    }
    inputs.has_handover
}

/// Which rounded clip API backs each material visual (`RUNE_WIN_MATERIAL_CLIP`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ClipKind {
    /// `Compositor::CreateRectangleClipWithSidesAndRadius` (Windows 10 Build 20348+).
    #[default]
    Rectangle,
    /// `CompositionGeometricClip` + `CompositionRoundedRectangleGeometry` (Windows 10 Build 17763+).
    Geometric,
}

impl ClipKind {
    pub(crate) fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("geo" | "geometric") => Self::Geometric,
            _ => Self::Rectangle,
        }
    }

    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    pub(crate) fn from_env() -> Self {
        static VALUE: std::sync::OnceLock<ClipKind> = std::sync::OnceLock::new();
        *VALUE.get_or_init(|| Self::parse(rune_core::env::var("RUNE_WIN_MATERIAL_CLIP").as_deref()))
    }
}

/// Windows 11 backdrop brush / tint mode (`RUNE_WIN_MATERIAL_TINT`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TintMode {
    /// Microsoft's Windows 11 Acrylic Luminosity + Color `CompositionEffectBrush` (default).
    /// Degrades gracefully to [`Self::Flat`] if `CreateEffectFactory` fails at runtime.
    #[default]
    Acrylic,
    /// WCAG >=4.5:1 flat-tint `CompositionColorBrush` child visual over `HostBackdropBrush`
    /// (diagnostic comparison and graceful fallback when `CreateEffectFactory` fails).
    Flat,
    /// Raw `CreateHostBackdropBrush()` with no Acrylic effect or tint layer (diagnostics).
    Raw,
}

impl TintMode {
    pub(crate) fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some("flat" | "subtle") => Self::Flat,
            Some("raw" | "none") => Self::Raw,
            _ => Self::Acrylic,
        }
    }

    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    pub(crate) fn from_env() -> Self {
        static VALUE: std::sync::OnceLock<TintMode> = std::sync::OnceLock::new();
        *VALUE.get_or_init(|| Self::parse(rune_core::env::var("RUNE_WIN_MATERIAL_TINT").as_deref()))
    }
}

/// Parses a boolean diagnostic env var (`"1"`, `"true"`, `"yes"`).
pub(crate) fn parse_bool_env(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1" | "true" | "TRUE" | "yes" | "YES"))
}

/// Diagnostic switch `RUNE_WIN_OVERLAY_NO_LAYERED=1`: omits `WS_EX_LAYERED` /
/// `SetLayeredWindowAttributes` on Windows overlays to isolate whether layered attributes
/// interfere with `DWMWA_USE_HOSTBACKDROPBRUSH`.
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
pub(crate) fn overlay_no_layered() -> bool {
    static VALUE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| parse_bool_env(rune_core::env::var("RUNE_WIN_OVERLAY_NO_LAYERED").as_deref()))
}

/// Per-visual geometry and appearance applied to one pooled `SpriteVisual` in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct VisualSpec {
    /// Physical-pixel `[x, y]` offset from the window's top-left corner.
    pub offset: [f32; 2],
    /// Physical-pixel `[width, height]`, clamped non-negative.
    pub size: [f32; 2],
    /// Physical-pixel corner radius, clamped to `0.0..=(min(w, h) * 0.5)`.
    pub radius: f32,
    /// Clamped opacity in `0.0..=1.0`.
    pub opacity: f32,
    /// Active clip implementation (`Rectangle` or `Geometric`).
    pub clip: ClipKind,
    /// Element's requested `SystemMaterial` (selects the Windows 11 Acrylic recipe).
    pub material: SystemMaterial,
    /// Per-element appearance overrides (`El::system_material_with`).
    pub params: MaterialParams,
    /// Active dark theme flag (selects dark vs light Acrylic / flat-tint recipe).
    pub dark: bool,
    /// Active brush/tint mode (`Acrylic`, `Flat`, or `Raw`).
    pub tint_mode: TintMode,
}

impl VisualSpec {
    /// Converts one `MaterialDraw` (already in physical pixels) into a `VisualSpec`.
    pub(crate) fn from_draw(
        draw: MaterialDraw,
        clip: ClipKind,
        tint_mode: TintMode,
        dark: bool,
    ) -> Self {
        let w = draw.rect[2].max(0.0);
        let h = draw.rect[3].max(0.0);
        let max_r = w.min(h) * 0.5;
        let radius = if draw.radius.is_finite() { draw.radius.clamp(0.0, max_r) } else { 0.0 };
        let opacity = if draw.opacity.is_finite() { draw.opacity.clamp(0.0, 1.0) } else { 0.0 };
        Self {
            offset: [draw.rect[0], draw.rect[1]],
            size: [w, h],
            radius,
            opacity,
            clip,
            material: draw.material,
            params: draw.params,
            dark,
            tint_mode,
        }
    }
}

/// Lifecycle state of one window or overlay's Windows system-material host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum State {
    /// Inactive: zero dispatcher queue, compositor, target, visuals, or DWM calls;
    /// `Handover` stays at `topmost = false`.
    #[default]
    Idle,
    /// Active on `hwnd`: `Handover` is at `topmost = true`, `DesktopWindowTarget(false)` sits
    /// underneath, and `DWMWA_USE_HOSTBACKDROPBRUSH` is enabled.
    Active { hwnd: isize },
    /// A DWM or COM call failed on `hwnd`: rolled back to idle resources and latched failed for
    /// this HWND so later frames draw fallback fills with zero seam calls.
    Failed { hwnd: isize },
    /// The single host-availability probe declared this host unable to run Windows 11
    /// `HostBackdropBrush` materials (e.g. Windows 10 or Session 0 / headless runner): remembered
    /// permanently so later frames draw fallback fills with zero probes or seam calls.
    HostUnavailable,
}

/// Lifecycle events for the Windows system-material host state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    /// A frame finished layout/paint and evaluated material eligibility.
    Frame {
        hwnd: Option<isize>,
        inputs: MaterialInputs,
        found: bool,
    },
    /// The OS system effects policy changed (Transparency effects, Energy/Battery Saver,
    /// `CompositionCapabilities`, High Contrast, or Remote Desktop session).
    PolicyChanged {
        policy: EffectsPolicy,
        had_materials: bool,
    },
    /// Activation failed on `hwnd`: latch failed for this HWND and rebuild fallback if mounted.
    ActivationFailed {
        hwnd: isize,
        found: bool,
    },
    /// The single host-availability probe returned `Unavailable`: latch permanently for this
    /// controller so later frames never retry the probe or touch `Handover`.
    HostProbeUnavailable {
        found: bool,
    },
    /// GPU device loss: tear down active visuals and clear any failure latch.
    DeviceLoss,
    /// Window or overlay teardown on close.
    Teardown,
}

/// Side effects emitted by [`step`] for the controller / seam to execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Activate `Handover(topmost = true)` -> `DesktopWindowTarget(false)` -> `DWMWA_USE_HOSTBACKDROPBRUSH`.
    Activate { hwnd: isize },
    /// Tear down `DesktopWindowTarget`, clear `DWMWA_USE_HOSTBACKDROPBRUSH`, and restore `Handover(topmost = false)`.
    Teardown { hwnd: isize },
    /// Rebuild this frame with the updated `native()` flag before rendering so neither activation
    /// nor fallback flashes a black or wrong-fill frame.
    RebuildFrame,
    /// Schedule a redraw so the window/overlay repaints with fallback fills or re-activates blur.
    RequestRedraw,
}

/// Pure state transition function for the Windows system-material lifecycle.
pub(crate) fn step(state: &mut State, event: Event) -> Effects<Effect> {
    match (*state, event) {
        (State::HostUnavailable, _) => Effects::none(),
        (State::Idle, Event::Frame { hwnd: Some(hwnd), inputs, found: true }) if eligible(inputs) => {
            *state = State::Active { hwnd };
            Effects::two(Effect::Activate { hwnd }, Effect::RebuildFrame)
        }
        (State::Idle, Event::Frame { .. }) => Effects::none(),
        (State::Active { hwnd: active }, Event::Frame { hwnd, inputs, found }) => {
            let can_run = found && eligible(inputs);
            if can_run && hwnd == Some(active) {
                return Effects::none();
            }
            if can_run && let Some(next) = hwnd {
                *state = State::Active { hwnd: next };
                return Effects::two(Effect::Teardown { hwnd: active }, Effect::Activate { hwnd: next });
            }
            *state = State::Idle;
            if found {
                Effects::two(Effect::Teardown { hwnd: active }, Effect::RebuildFrame)
            } else {
                Effects::one(Effect::Teardown { hwnd: active })
            }
        }
        (State::Failed { hwnd: failed }, Event::Frame { hwnd, inputs, found }) => {
            if hwnd.is_some_and(|h| h != failed) {
                *state = State::Idle;
                return step(state, Event::Frame { hwnd, inputs, found });
            }
            Effects::none()
        }
        (State::Active { hwnd }, Event::PolicyChanged { policy, .. }) if !policy.allows_blur() => {
            *state = State::Idle;
            Effects::two(Effect::Teardown { hwnd }, Effect::RequestRedraw)
        }
        (State::Idle, Event::PolicyChanged { policy, had_materials: true }) if policy.allows_blur() => {
            Effects::one(Effect::RequestRedraw)
        }
        (_, Event::PolicyChanged { .. }) => Effects::none(),
        (_, Event::HostProbeUnavailable { found }) => {
            *state = State::HostUnavailable;
            if found { Effects::one(Effect::RebuildFrame) } else { Effects::none() }
        }
        (_, Event::ActivationFailed { hwnd, found }) => {
            *state = State::Failed { hwnd };
            if found { Effects::one(Effect::RebuildFrame) } else { Effects::none() }
        }
        (State::Active { hwnd }, Event::Teardown | Event::DeviceLoss) => {
            *state = State::Idle;
            Effects::one(Effect::Teardown { hwnd })
        }
        (State::Failed { .. }, Event::Teardown | Event::DeviceLoss) => {
            *state = State::Idle;
            Effects::none()
        }
        (State::Idle, Event::Teardown | Event::DeviceLoss) => Effects::none(),
    }
}

/// Narrow seam isolating all Win32 DWM, DirectComposition target-slot switching, and
/// `Windows.UI.Composition` operations for off-screen unit testing on every platform.
pub(crate) trait WindowsMaterialSeam {
    /// Runs the single host-availability probe before touching `Handover` or DWM.
    /// Production overrides this with the cached OS probe; test mocks default to `Available`.
    fn probe_host(&mut self) -> probe::HostAvailability {
        probe::HostAvailability::Available { build: MIN_HOST_BACKDROP_BUILD }
    }
    /// Moves Rune's DirectComposition swap-chain target (`Handover`) to `topmost` (`true` = above
    /// child/non-topmost targets, `false` = default slot).
    fn set_handover_topmost(&mut self, hwnd: isize, topmost: bool) -> Result<(), String>;

    /// Calls `DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &enabled, 4)`.
    fn set_host_backdrop_brush(&mut self, hwnd: isize, enabled: bool) -> Result<(), String>;

    /// Lazily initializes the UI thread's `DispatcherQueueController` (`CoreMessaging.dll`) and
    /// `Compositor`, creates the shared `HostBackdropBrush` and root `ContainerVisual`, and binds
    /// `ICompositorDesktopInterop::CreateDesktopWindowTarget(hwnd, false)`.
    fn create_target(&mut self, hwnd: isize) -> Result<(), String>;

    /// Closes and releases `DesktopWindowTarget`, all pooled visuals, and `Compositor`, freeing
    /// the `isTopmost = false` target slot before `Handover` returns to `topmost = false`.
    fn destroy_target(&mut self);

    /// Creates a new pooled `SpriteVisual` with the shared `HostBackdropBrush` in the root visual.
    fn create_visual(&mut self, slot_id: usize) -> Result<(), String>;

    /// Updates a pooled visual's physical-pixel offset, size, opacity, rounded clip, optional tint,
    /// and sets it visible.
    fn update_visual(&mut self, slot_id: usize, spec: VisualSpec) -> Result<(), String>;

    /// Hides a pooled visual without destroying it yet.
    fn hide_visual(&mut self, slot_id: usize) -> Result<(), String>;

    /// Removes and closes a spare pooled visual from the root visual.
    fn remove_visual(&mut self, slot_id: usize);

    /// Initiates a composition commit (`Compositor::RequestCommitAsync`) right after
    /// `gpu.queue.present(frame)`.
    fn commit(&mut self) -> Result<(), String>;
}

pub(crate) mod acrylic;
mod controller;
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
mod policy;
pub(crate) mod probe;
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
mod real;

pub(crate) use controller::Controller;
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
pub(crate) use policy::{advanced_effects_if_started, current_policy, notify_wm_setting_change, set_policy_waker};
#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
pub(crate) use real::Materials;

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
impl crate::window::shell_hooks::MaterialsHost for Materials {
    fn native(&self) -> bool {
        Materials::native(self)
    }

    fn update(
        &mut self,
        hwnd: Option<isize>,
        frame: crate::window::shell_hooks::WindowsMaterialFrame,
        found: bool,
        handover: Option<&mut crate::platform::win32::dcomp_handover::Handover>,
    ) -> bool {
        let mut effects = current_policy();
        effects.high_contrast |= frame.high_contrast;
        let inputs = MaterialInputs {
            transparent: frame.transparent,
            build: frame.build,
            swapchain: frame.swapchain,
            alpha_mode: frame.alpha_mode,
            cpu_painter: frame.cpu_painter,
            renderer_kind: frame.renderer_kind,
            device_type: frame.device_type,
            window_backdrop: frame.window_backdrop,
            mode: Materials::mode(self),
            has_handover: frame.has_handover,
            composition_topmost: frame.composition_topmost,
            has_native_views: frame.has_native_views,
            effects,
        };
        Materials::update(self, hwnd, inputs, found, handover)
    }

    fn present(
        &mut self,
        draws: &[MaterialDraw],
        dark: bool,
        handover: Option<&mut crate::platform::win32::dcomp_handover::Handover>,
        present: &mut dyn FnMut(),
    ) -> bool {
        Materials::present(self, draws, dark, handover, present)
    }

    fn on_policy_changed(
        &mut self,
        policy: EffectsPolicy,
        handover: Option<&mut crate::platform::win32::dcomp_handover::Handover>,
    ) -> bool {
        Materials::on_policy_changed(self, policy, handover)
    }

    fn teardown(
        &mut self,
        handover: Option<&mut crate::platform::win32::dcomp_handover::Handover>,
    ) {
        Materials::teardown(self, handover);
    }

    fn on_device_loss(
        &mut self,
        handover: Option<&mut crate::platform::win32::dcomp_handover::Handover>,
    ) {
        Materials::on_device_loss(self, handover);
    }
}

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
pub(super) fn ensure_windows_material_hooks() {
    crate::window::shell_hooks::register_windows_material_hooks(
        crate::window::shell_hooks::WindowsMaterialHooks {
            advanced_effects_if_started,
            notify_wm_setting_change,
            overlay_no_layered,
        },
    );
}

#[cfg(all(target_os = "windows", feature = "windows-system-material"))]
extern "C" fn register_windows_material_hooks_bootstrap_ctor() {
    crate::window::shell_hooks::register_windows_material_bootstrap(ensure_windows_material_hooks);
}

// SAFETY: ELF/GNU `.init_array` holds C-ABI function pointers invoked before `main`.
// `register_windows_material_bootstrap` only stores a static `fn` pointer into a `OnceLock` slot.
#[cfg(all(
    target_os = "windows",
    not(target_env = "msvc"),
    feature = "windows-system-material"
))]
#[allow(unsafe_code)]
#[used]
#[unsafe(link_section = ".init_array")]
static REGISTER_WINDOWS_MATERIAL_HOOKS_BOOTSTRAP: extern "C" fn() =
    register_windows_material_hooks_bootstrap_ctor;

// SAFETY: PE/COFF `.CRT$XCU` holds C-ABI static initializer pointers invoked by the MSVC CRT
// before `main`. `register_windows_material_bootstrap` only stores a static `fn` pointer into a
// `OnceLock` slot.
#[cfg(all(
    target_os = "windows",
    target_env = "msvc",
    feature = "windows-system-material"
))]
#[allow(unsafe_code)]
#[used]
#[unsafe(link_section = ".CRT$XCU")]
static REGISTER_WINDOWS_MATERIAL_HOOKS_BOOTSTRAP: extern "C" fn() =
    register_windows_material_hooks_bootstrap_ctor;

#[cfg(test)]
mod acrylic_tests;
#[cfg(test)]
mod probe_tests;
#[cfg(test)]
mod tests;
