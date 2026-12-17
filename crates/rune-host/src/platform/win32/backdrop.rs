//! Windows 11 whole-window system backdrops (`DWMWA_SYSTEMBACKDROP_TYPE`) and non-client
//! rendering policy (`DWMWA_NCRENDERING_POLICY`).
//!
//! Uses only documented Win32 DWM attributes:
//! - `DWMWA_SYSTEMBACKDROP_TYPE` (38, `DWM_SYSTEMBACKDROP_TYPE`, Windows 11 Build 22621+)
//! - `DWMWA_USE_IMMERSIVE_DARK_MODE` (20, `BOOL`, Windows 11 Build 22000+, synced while a
//!   backdrop is active so DWM tints Mica / Mica Alt / Acrylic for light or dark mode)
//! - `DWMWA_NCRENDERING_POLICY` (2, `DWMNCRENDERINGPOLICY`, set to `DWMNCRP_DISABLED` only on
//!   transparent borderless windows with no custom frame, no `undecorated_shadow`, and no active
//!   or requested system backdrop so Windows 11 does not draw a stray non-client border/top line
//!   or rounded corners above DirectComposition content)
//!
//! Never calls undocumented `SetWindowCompositionAttribute`, accent policies, or pre-22H2
//! `DWMWA_MICA_EFFECT` (1029). Does not call `DwmExtendFrameIntoClientArea(-1)` in this first
//! seam (matching winit, window-vibrancy, Windows Terminal, and GPUI so `CustomFrame` avoids
//! duplicate native caption buttons); the seam stays isolated so frame extension can be added in a
//! few lines if live Windows 11 testing shows standard or borderless windows require it.

use crate::WindowBackdrop;

/// Minimum Windows 11 build that documents `DWMWA_SYSTEMBACKDROP_TYPE` (Windows 11 22H2).
#[doc(hidden)] pub const MIN_BACKDROP_BUILD: u32 = 22621;

/// Documented `DWM_SYSTEMBACKDROP_TYPE` values from `dwmapi.h` (Windows 11 Build 22621+).
#[doc(hidden)] pub const DWMSBT_NONE: i32 = 1;
#[doc(hidden)] pub const DWMSBT_MAINWINDOW: i32 = 2;
#[doc(hidden)] pub const DWMSBT_TRANSIENTWINDOW: i32 = 3;
#[doc(hidden)] pub const DWMSBT_TABBEDWINDOW: i32 = 4;

/// Documented `DWMNCRENDERINGPOLICY` values from `dwmapi.h` (`DWMWA_NCRENDERING_POLICY = 2`).
#[doc(hidden)] pub const DWMNCRP_USEWINDOWSTYLE: i32 = 0;
#[doc(hidden)] pub const DWMNCRP_DISABLED: i32 = 1;

/// Desired `DWMWA_NCRENDERING_POLICY` state for a Windows top-level window or GPU overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum NcRenderingPolicy {
    /// Use the window's style bits (`DWMNCRP_USEWINDOWSTYLE = 0`). Preserves native titlebars,
    /// resize borders, drop shadows, Windows 11 rounded corners, and `DWMWA_SYSTEMBACKDROP_TYPE`
    /// (Mica / Mica Alt / Acrylic) rendering.
    UseWindowStyle,
    /// Disable DWM non-client rendering (`DWMNCRP_DISABLED = 1`) so borderless transparent
    /// windows without a shadow, custom frame, or system backdrop do not show a stray DWM border
    /// line or corner rounding above DirectComposition content.
    Disabled,
}

impl NcRenderingPolicy {
    /// Maps this policy to its documented `DWMNCRENDERINGPOLICY` (`i32`) constant.
    #[doc(hidden)] pub const fn dwm_value(self) -> i32 {
        match self {
            Self::UseWindowStyle => DWMNCRP_USEWINDOWSTYLE,
            Self::Disabled => DWMNCRP_DISABLED,
        }
    }
}

/// All runtime facts that decide `DWMWA_NCRENDERING_POLICY` for a Windows window or overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct NcRenderingInputs {
    /// Whether the window is transparent (`WindowOptions::transparent`, `true` for overlays).
    pub transparent: bool,
    /// Whether the window is borderless (`WindowOptions::borderless`, `true` for overlays).
    pub borderless: bool,
    /// Whether Rune owns a custom titlebar frame (`App::titlebar` / `CustomFrame`).
    pub own_frame: bool,
    /// Whether `WindowsWindowOptions::undecorated_shadow(true)` requested a native drop shadow.
    pub undecorated_shadow: bool,
    /// Requested whole-window OS backdrop (`App::window_backdrop` / `Tx::set_window_backdrop`).
    pub requested_backdrop: WindowBackdrop,
    /// Currently active whole-window OS backdrop accepted by DWM.
    pub active_backdrop: WindowBackdrop,
    /// `true` while drawing through the CPU painter (`SurfaceMode::Cpu` / CPU layered overlay).
    pub cpu_painter: bool,
}

/// Window frame flags paired with [`BackdropInputs`] when syncing DWM attributes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct WindowFrameFlags {
    /// Whether the window is borderless (`WindowOptions::borderless`, `true` for overlays).
    pub borderless: bool,
    /// Whether Rune owns a custom titlebar frame (`App::titlebar` / `CustomFrame`).
    pub own_frame: bool,
    /// Whether `WindowsWindowOptions::undecorated_shadow(true)` requested a native drop shadow.
    pub undecorated_shadow: bool,
    /// Whether the target is a floating overlay (`opaque_fallback` stays `false` for overlays).
    pub is_overlay: bool,
}

impl WindowFrameFlags {
    /// Frame flags for window-backed overlays (always borderless, no custom frame, no shadow).
    #[doc(hidden)] pub const OVERLAY: Self = Self {
        borderless: true,
        own_frame: false,
        undecorated_shadow: false,
        is_overlay: true,
    };

    const fn nc_inputs(self, backdrop: BackdropInputs, active_backdrop: WindowBackdrop) -> NcRenderingInputs {
        NcRenderingInputs {
            transparent: backdrop.transparent,
            borderless: self.borderless,
            own_frame: self.own_frame,
            undecorated_shadow: self.undecorated_shadow,
            requested_backdrop: backdrop.requested,
            active_backdrop,
            cpu_painter: backdrop.cpu_painter,
        }
    }
}

/// Pure policy-selection predicate for Windows `DWMWA_NCRENDERING_POLICY`.
///
/// Returns [`NcRenderingPolicy::Disabled`] (`DWMNCRP_DISABLED`) **only** when every condition
/// holds:
/// 1. `transparent` is `true` (opaque windows keep native DWM frame policy);
/// 2. `borderless` is `true` (decorated windows keep native titlebar, borders, shadow, corners);
/// 3. `own_frame` is `false` (custom-titlebar `CustomFrame` windows keep native shadow, corners,
///    and Aero Snap);
/// 4. `undecorated_shadow` is `false` (opt-in native shadow requires DWM non-client rendering);
/// 5. neither `requested_backdrop` nor `active_backdrop` is active (Mica, Mica Alt, Acrylic, and
///    non-`None` requests that trigger opaque fallback keep `DWMNCRP_USEWINDOWSTYLE`);
/// 6. `cpu_painter` is `false` (CPU-first windows and `UpdateLayeredWindowIndirect` CPU overlays
///    never call `DwmSetWindowAttribute`).
#[doc(hidden)] pub const fn nc_rendering_policy(inputs: NcRenderingInputs) -> NcRenderingPolicy {
    if inputs.transparent
        && inputs.borderless
        && !inputs.own_frame
        && !inputs.undecorated_shadow
        && !inputs.requested_backdrop.is_active()
        && !inputs.active_backdrop.is_active()
        && !inputs.cpu_painter
    {
        NcRenderingPolicy::Disabled
    } else {
        NcRenderingPolicy::UseWindowStyle
    }
}

/// All runtime facts that decide whether `DWMWA_SYSTEMBACKDROP_TYPE` may activate on a Windows
/// window or overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct BackdropInputs {
    /// Requested backdrop from app/window/overlay builders or runtime setters.
    pub requested: WindowBackdrop,
    /// Windows build number from `RtlGetVersion`, or `None` if unavailable.
    pub build: Option<u32>,
    /// Whether the window was created transparent (always `true` for overlays).
    pub transparent: bool,
    /// Active DX12 swap-chain presentation path (`Gpu::dx12_swapchain_kind()`).
    pub swapchain: rune_gpu::Dx12SwapchainKind,
    /// Active surface composite alpha mode, or `None` when no GPU surface is configured.
    pub alpha_mode: Option<rune_gpu::CompositeAlphaMode>,
    /// `true` while drawing through the CPU painter (`SurfaceMode::Cpu` / `HandingOver` /
    /// `GpuJob::SoftwareDeferred` / `CpuFirst::Only`).
    pub cpu_painter: bool,
    /// Active GPU adapter type, or `None` when no GPU device is attached.
    pub device_type: Option<rune_gpu::DeviceType>,
}

/// Pure eligibility rule for Windows 11 `DWMWA_SYSTEMBACKDROP_TYPE`.
///
/// Returns `Some(inputs.requested)` only when every precondition holds:
/// 1. `requested` is not `WindowBackdrop::None`;
/// 2. Windows build >= 22621;
/// 3. window is transparent;
/// 4. DX12 DirectComposition swap chain (`DxgiFromVisual`, never `DxgiFromHwnd`);
/// 5. surface composite alpha is `PreMultiplied`;
/// 6. not drawing on the CPU painter;
/// 7. a hardware/non-CPU GPU adapter is attached (`device_type != DeviceType::Cpu`, excluding WARP).
///
/// Whether the Windows OS, swap-chain path, and GPU adapter support DWM system backdrops
/// (`Mica`, `MicaAlt`, `Acrylic`), independent of whether the window is currently opaque.
///
/// While a window is opaque (`!inputs.transparent`), any configured GPU surface
/// (`alpha_mode.is_some()`) satisfies the surface check because switching to transparent recreates
/// the DirectComposition surface with `PreMultiplied` alpha. Once transparent, the live surface
/// must already hold `PreMultiplied` alpha. CPU-painted windows (including `CpuFirst` before GPU
/// handover completes) and WARP software adapters return `false`.
#[doc(hidden)] pub const fn host_supports_dwm(inputs: BackdropInputs) -> bool {
    let Some(build) = inputs.build else {
        return false;
    };
    if build < MIN_BACKDROP_BUILD {
        return false;
    }
    if !matches!(inputs.swapchain, rune_gpu::Dx12SwapchainKind::DxgiFromVisual) {
        return false;
    }
    if inputs.cpu_painter {
        return false;
    }
    if matches!(inputs.device_type, Some(rune_gpu::DeviceType::Cpu) | None) {
        return false;
    }
    if inputs.transparent {
        matches!(inputs.alpha_mode, Some(rune_gpu::CompositeAlphaMode::PreMultiplied))
    } else {
        inputs.alpha_mode.is_some()
    }
}

/// Whether this Windows host and live transparent surface satisfy the preconditions to activate
/// DWM system backdrops (`Mica`, `MicaAlt`, `Acrylic`), independent of `inputs.requested`.
#[doc(hidden)] pub const fn surface_supports_dwm(inputs: BackdropInputs) -> bool {
    inputs.transparent && host_supports_dwm(inputs)
}

/// Bitmask of `WindowBackdrop` variants supported by this Windows host without issuing DWM calls
/// (`Mica | MicaAlt | Acrylic` when supported, independent of current transparency; `0` on older
/// builds, non-DirectComposition swap chains, WARP, or while CPU-painting before GPU handover).
/// `WindowBackdrop::Blur` is Wayland-only and never set on Windows.
#[doc(hidden)] pub const fn windows_supported_mask(inputs: BackdropInputs) -> u8 {
    if host_supports_dwm(inputs) {
        WindowBackdrop::Mica.support_bit()
            | WindowBackdrop::MicaAlt.support_bit()
            | WindowBackdrop::Acrylic.support_bit()
    } else {
        0
    }
}

#[doc(hidden)] pub const fn eligible_backdrop(inputs: BackdropInputs) -> Option<WindowBackdrop> {
    if !matches!(
        inputs.requested,
        WindowBackdrop::Mica | WindowBackdrop::MicaAlt | WindowBackdrop::Acrylic
    ) {
        return None;
    }
    if surface_supports_dwm(inputs) {
        Some(inputs.requested)
    } else {
        None
    }
}

/// Maps a [`WindowBackdrop`] to its documented `DWM_SYSTEMBACKDROP_TYPE` (`i32`) constant.
#[doc(hidden)] pub const fn dwm_backdrop_value(backdrop: WindowBackdrop) -> i32 {
    match backdrop {
        WindowBackdrop::None | WindowBackdrop::Blur => DWMSBT_NONE,
        WindowBackdrop::Mica => DWMSBT_MAINWINDOW,
        WindowBackdrop::MicaAlt => DWMSBT_TABBEDWINDOW,
        WindowBackdrop::Acrylic => DWMSBT_TRANSIENTWINDOW,
        _ => DWMSBT_NONE,
    }
}

/// Whether a Windows window whose requested backdrop could not activate must clear its surface to
/// an opaque theme-matched fallback so it never opens a transparent hole.
///
/// Only applies to non-overlay transparent windows that explicitly requested a non-`None`
/// backdrop which did not activate. Overlays (floating transparent HUDs/pills) and default
/// `WindowBackdrop::None` windows keep their normal transparent clear.
#[doc(hidden)] pub const fn needs_opaque_fallback(
    is_overlay: bool,
    transparent: bool,
    requested: WindowBackdrop,
    active: WindowBackdrop,
) -> bool {
    !is_overlay && transparent && requested.is_active() && !active.is_active()
}

/// Narrow Win32 seam wrapping `DwmSetWindowAttribute` for off-screen unit testing.
#[doc(hidden)] pub trait BackdropSeam {
    /// Applies `DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &value, 4)`.
    /// Returns the Win32 `HRESULT` (`>= 0` indicates `S_OK` / success).
    fn set_system_backdrop(&mut self, hwnd: isize, value: i32) -> i32;

    /// Applies `DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark, 4)`.
    /// Returns the Win32 `HRESULT` (`>= 0` indicates `S_OK` / success).
    fn set_immersive_dark_mode(&mut self, hwnd: isize, dark: bool) -> i32;

    /// Applies `DwmSetWindowAttribute(hwnd, DWMWA_NCRENDERING_POLICY, &policy, 4)`.
    /// Returns the Win32 `HRESULT` (`>= 0` indicates `S_OK` / success).
    fn set_nc_rendering_policy(&mut self, hwnd: isize, policy: i32) -> i32;
}

/// Real Win32 seam backed by `DwmSetWindowAttribute`.
#[cfg(target_os = "windows")]
#[derive(Default)]
#[doc(hidden)] pub struct RealBackdropSeam;

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
impl BackdropSeam for RealBackdropSeam {
    fn set_system_backdrop(&mut self, hwnd: isize, value: i32) -> i32 {
        use rune_win32::Win32::Foundation::HWND;
        use rune_win32::Win32::Graphics::Dwm::{DWMWA_SYSTEMBACKDROP_TYPE, DwmSetWindowAttribute};
        // SAFETY: `hwnd` is a live top-level window handle owned by this thread; `value` is a
        // 4-byte `DWM_SYSTEMBACKDROP_TYPE` (`i32`) matching `DWMWA_SYSTEMBACKDROP_TYPE`.
        unsafe {
            DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_SYSTEMBACKDROP_TYPE as u32,
                (&raw const value).cast(),
                size_of::<i32>() as u32,
            )
        }
    }

    fn set_immersive_dark_mode(&mut self, hwnd: isize, dark: bool) -> i32 {
        use rune_win32::Win32::Foundation::HWND;
        use rune_win32::core::BOOL;
        use rune_win32::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
        let enabled: BOOL = i32::from(dark);
        // SAFETY: `hwnd` is a live top-level window handle owned by this thread; `enabled` is a
        // 4-byte Win32 `BOOL` matching `DWMWA_USE_IMMERSIVE_DARK_MODE`.
        unsafe {
            DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&raw const enabled).cast(),
                size_of::<BOOL>() as u32,
            )
        }
    }

    fn set_nc_rendering_policy(&mut self, hwnd: isize, policy: i32) -> i32 {
        use rune_win32::Win32::Foundation::HWND;
        use rune_win32::Win32::Graphics::Dwm::{DWMWA_NCRENDERING_POLICY, DwmSetWindowAttribute};
        // SAFETY: `hwnd` is a live top-level window handle owned by this thread; `policy` is a
        // 4-byte `DWMNCRENDERINGPOLICY` (`i32`) matching `DWMWA_NCRENDERING_POLICY`.
        unsafe {
            DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_NCRENDERING_POLICY as u32,
                (&raw const policy).cast(),
                size_of::<i32>() as u32,
            )
        }
    }
}

/// DWM backdrop state cached for one live native `HWND`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum AppliedBackdrop {
    /// No DWM backdrop attribute has ever been written to this `HWND`.
    #[default]
    Untouched,
    /// A previously active backdrop was cleared via `DWMSBT_NONE`.
    Cleared,
    /// DWM accepted `backdrop` (`HRESULT >= 0`).
    Active(WindowBackdrop),
}

/// Cached `DWMWA_NCRENDERING_POLICY` state for one live native `HWND`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum AppliedNcRendering {
    /// Never written on this `HWND`; Windows' default (`DWMNCRP_USEWINDOWSTYLE`) applies.
    #[default]
    Untouched,
    /// DWM accepted `DWMNCRP_DISABLED` (`HRESULT >= 0`).
    Disabled,
    /// Previously disabled, then restored via `DWMNCRP_USEWINDOWSTYLE` (`HRESULT >= 0`).
    Restored,
}

/// Per-HWND deduplicating tracker for `DWMWA_NCRENDERING_POLICY`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct NcRenderingTracker {
    applied: AppliedNcRendering,
}

impl NcRenderingTracker {
    /// Synchronizes `DWMWA_NCRENDERING_POLICY` for `hwnd` toward `target`.
    #[doc(hidden)] pub fn sync(
        &mut self,
        hwnd: isize,
        target: NcRenderingPolicy,
        force_reapply: bool,
        seam: &mut impl BackdropSeam,
    ) {
        match target {
            NcRenderingPolicy::Disabled => {
                let needs_call = force_reapply || self.applied != AppliedNcRendering::Disabled;
                if needs_call && seam.set_nc_rendering_policy(hwnd, target.dwm_value()) >= 0 {
                    self.applied = AppliedNcRendering::Disabled;
                }
            }
            NcRenderingPolicy::UseWindowStyle => {
                if self.applied == AppliedNcRendering::Disabled
                    && seam.set_nc_rendering_policy(hwnd, target.dwm_value()) >= 0
                {
                    self.applied = AppliedNcRendering::Restored;
                }
            }
        }
    }
}

/// Result of syncing [`BackdropTracker`] for a window or overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct BackdropSync {
    /// What [`Cx::window_backdrop`](crate::Cx::window_backdrop) should report.
    pub active: WindowBackdrop,
    /// Whether a non-overlay transparent window should clear to an opaque theme-matched fallback.
    pub opaque_fallback: bool,
}

/// Per-HWND deduplicating tracker for `DWMWA_SYSTEMBACKDROP_TYPE`,
/// `DWMWA_USE_IMMERSIVE_DARK_MODE`, and `DWMWA_NCRENDERING_POLICY`.
///
/// Guarantees:
/// - Zero DWM calls for decorated, opaque, own-frame, shadowed, or CPU-painted windows while
///   `WindowBackdrop::None` is unchanged from default.
/// - Disables DWM non-client rendering (`DWMNCRP_DISABLED`) on transparent borderless GPU windows
///   and overlays with no custom frame, no `undecorated_shadow`, and `WindowBackdrop::None`.
/// - Restores `DWMNCRP_USEWINDOWSTYLE` before applying a system backdrop, and sets
///   `DWMNCRP_DISABLED` only after clearing any previous system backdrop.
/// - Zero redundant DWM calls on steady-state frames.
/// - Re-application on demand (`force_reapply: true`) across hide/show, maximize/restore,
///   recreation, reattach, and theme updates.
/// - Clearing via `DWMSBT_NONE` when an active backdrop is turned off or becomes ineligible.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct BackdropTracker {
    #[doc(hidden)] pub applied: AppliedBackdrop,
    #[doc(hidden)] pub applied_dark: Option<bool>,
    #[doc(hidden)] pub nc: NcRenderingTracker,
}

impl BackdropTracker {
    /// Synchronizes DWM backdrop and non-client rendering state for `hwnd` using default window
    /// frame flags (`WindowFrameFlags::OVERLAY` when `is_overlay` is `true`, decorated flags
    /// otherwise).
    #[doc(hidden)] pub fn sync(
        &mut self,
        hwnd: isize,
        inputs: BackdropInputs,
        is_overlay: bool,
        force_reapply: bool,
        dark: Option<bool>,
        seam: &mut impl BackdropSeam,
    ) -> BackdropSync {
        let frame = if is_overlay { WindowFrameFlags::OVERLAY } else { WindowFrameFlags::default() };
        self.sync_with_frame(hwnd, inputs, frame, force_reapply, dark, seam)
    }

    /// Synchronizes DWM backdrop and `DWMWA_NCRENDERING_POLICY` state for `hwnd` against `inputs`
    /// and `frame`.
    ///
    /// Pass `dark: Some(is_dark)` to sync `DWMWA_USE_IMMERSIVE_DARK_MODE` whenever a backdrop is
    /// active (ensuring Mica / Mica Alt / Acrylic tint follows light/dark mode on both windows and
    /// overlays without touching DWM while no backdrop is active).
    #[doc(hidden)] pub fn sync_with_frame(
        &mut self,
        hwnd: isize,
        inputs: BackdropInputs,
        frame: WindowFrameFlags,
        force_reapply: bool,
        dark: Option<bool>,
        seam: &mut impl BackdropSeam,
    ) -> BackdropSync {
        let prior_active = match self.applied {
            AppliedBackdrop::Active(backdrop) => backdrop,
            AppliedBackdrop::Untouched | AppliedBackdrop::Cleared => WindowBackdrop::None,
        };
        let pre_nc = nc_rendering_policy(frame.nc_inputs(inputs, prior_active));
        // Restore DWMNCRP_USEWINDOWSTYLE before applying DWMWA_SYSTEMBACKDROP_TYPE so DWM
        // composites Mica / Mica Alt / Acrylic with non-client rendering enabled.
        if pre_nc == NcRenderingPolicy::UseWindowStyle {
            self.nc.sync(hwnd, pre_nc, force_reapply, seam);
        }

        let target = eligible_backdrop(inputs);
        let active = match target {
            None => {
                if matches!(self.applied, AppliedBackdrop::Active(_)) {
                    let _ = seam.set_system_backdrop(hwnd, DWMSBT_NONE);
                    self.applied = AppliedBackdrop::Cleared;
                    self.applied_dark = None;
                }
                WindowBackdrop::None
            }
            Some(backdrop) => {
                if let Some(is_dark) = dark
                    && (force_reapply || self.applied_dark != Some(is_dark))
                {
                    let _ = seam.set_immersive_dark_mode(hwnd, is_dark);
                    self.applied_dark = Some(is_dark);
                }
                let needs_call = force_reapply || self.applied != AppliedBackdrop::Active(backdrop);
                if !needs_call {
                    backdrop
                } else {
                    let hr = seam.set_system_backdrop(hwnd, dwm_backdrop_value(backdrop));
                    if hr >= 0 {
                        self.applied = AppliedBackdrop::Active(backdrop);
                        backdrop
                    } else {
                        if matches!(self.applied, AppliedBackdrop::Active(_)) {
                            let _ = seam.set_system_backdrop(hwnd, DWMSBT_NONE);
                            self.applied = AppliedBackdrop::Cleared;
                        }
                        self.applied_dark = None;
                        WindowBackdrop::None
                    }
                }
            }
        };

        // Apply DWMNCRP_DISABLED only after clearing any previously active backdrop, without
        // retrying a failed pre-backdrop restore twice in the same sync.
        let post_nc = nc_rendering_policy(frame.nc_inputs(inputs, active));
        if post_nc == NcRenderingPolicy::Disabled || pre_nc != NcRenderingPolicy::UseWindowStyle {
            self.nc.sync(hwnd, post_nc, force_reapply, seam);
        }

        let opaque_fallback =
            needs_opaque_fallback(frame.is_overlay, inputs.transparent, inputs.requested, active);
        BackdropSync { active, opaque_fallback }
    }
}
