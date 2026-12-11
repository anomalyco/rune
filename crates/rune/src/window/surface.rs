//! Window GPU surface configuration, pacing, backoff, presentation tracking and platform handles.

#[cfg(not(target_arch = "wasm32"))]
use crate::render::Gpu;
use crate::render::Renderer;
use crate::runtime::RuntimeCore;

#[cfg(not(target_arch = "wasm32"))]
pub(in crate::window) mod backoff;
pub(in crate::window) mod configure;
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::window) mod corners;
pub(crate) mod damage;
#[cfg(any(test, target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
pub(crate) mod frame_cap;
#[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
pub(in crate::window) mod hidden_drawable;
#[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
pub(in crate::window) mod launch_display;
#[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
pub(in crate::window) mod launch_drawables;
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::window) mod loop_frame;
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::window) mod native;
pub(in crate::window) mod pacing;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod poll_pace;
pub(in crate::window) mod presented;
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::window) mod redraw;
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::window) mod retries;
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::window) mod setup;
#[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
pub(in crate::window) mod slot_wake;
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::window) mod usage;
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::window) mod win;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use backoff::{Backoff, BackoffEffect, BackoffEvent};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use configure::{ConfigureError, configure, configure_checked, generation as surface_generation};
#[cfg(test)]
pub(crate) use configure::{ConfigureErrorKind, classify_scope_error};
#[cfg(target_arch = "wasm32")]
pub(crate) use configure::configure_then;
#[cfg(target_os = "macos")]
pub(crate) use hidden_drawable::{HiddenDrawable, HiddenDrawableEffect, HiddenDrawableEvent};
#[cfg(target_os = "macos")]
pub(crate) use launch_display::{
    LaunchDisplay, LaunchDisplayEffect, LaunchDisplayEvent, should_attach_launch_hook,
    should_detach_temporary_hook,
};
#[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
pub(crate) use launch_drawables::LaunchDrawables;
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::window) use loop_frame::{FrameDecision, LoopFrame, LoopGate, PoseGate, TouchKind, decide_frame_path};
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::window) use native::Native;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use pacing::{
    HiddenPace, QuietOrigin, TimerFrame, acquire_checked, poll_timer_deadline_core,
    timer_deadline_core, timer_wants_frame_core,
};
#[cfg(all(not(target_arch = "wasm32"), any(test, not(target_os = "macos"))))]
pub(crate) use pacing::acquire;
#[cfg(all(
    not(target_arch = "wasm32"),
    any(
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    )
))]
pub(crate) use pacing::UnpacedPresent;
#[cfg(all(not(target_arch = "wasm32"), any(test, target_os = "macos")))]
pub(crate) use pacing::TIMEOUT_RETRY;
#[cfg(target_os = "macos")]
pub(crate) use pacing::{TimeoutCause, acquire_with_cause};
#[cfg(target_os = "macos")]
pub(in crate::window) use slot_wake::MetalSlotWake;
pub(crate) use pacing::{Missed, TIMER_FRAME};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use pacing::{motion_wake_wall_core, poll_wake_wall_core};
#[cfg(test)]
pub(crate) use pacing::{
    HIDDEN_REFRESH, OCCLUDED_MAX, OCCLUDED_RETRY, TIMER_FRAME_STALL, timer_deadline,
    timer_wants_frame, wall_wake_deadline,
};
pub(crate) use presented::Presented;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use presented::{PresentedSurface, resting_app_runtime_eligible};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use setup::{SurfaceParams, alpha_pass, build_renderer, configure_surface};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use usage::initial_surface_usage;
#[cfg(target_vendor = "apple")]
pub(crate) use usage::{
    MetalCopySrc, frame_needs_drawable_copy_src, sync_metal_copy_src_before_acquire,
    upgrade_metal_copy_src,
};
#[cfg(all(test, target_os = "macos"))]
pub(crate) use usage::COPY_SRC_IDLE_FRAMES;
#[cfg(test)]
pub(in crate::window) use presented::composing;
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::window) use redraw::{Redraw, RedrawEffect, RedrawEvent};
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::window) use win::{SurfaceRetries, SurfaceStep, SURFACE_TRIES, Win};

#[cfg(test)]
#[path = "surface/backoff_tests.rs"]
mod backoff_tests;
#[cfg(all(test, target_os = "macos"))]
#[path = "surface/occluded_surface_tests.rs"]
mod occluded_surface_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "surface/present_mode_tests.rs"]
mod present_mode_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "surface/wide_color_tests.rs"]
mod wide_color_tests;

/// Frames a window's swap chain may hold that the compositor hasn't shown. Windows: one, so a
/// frame shows at the first composition after it's done, and the window waits for room itself
/// (`slot`) rather than in `acquire`. Elsewhere two.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const FRAME_LATENCY: u32 = if cfg!(target_os = "windows") { 1 } else { 2 };

/// Whether the current target honours an explicit `.frame_latency(...)` request: macOS and
/// desktop Unix (Linux/BSD). Windows keeps `FRAME_LATENCY` (`1`) for its waitable swap-chain
/// slot; mobile platforms (iOS, Android) and the web ignore it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const ALLOW_FRAME_LATENCY: bool = cfg!(any(
    target_os = "macos",
    all(unix, not(target_os = "ios"), not(target_os = "android")),
));

/// Resolves an optional `frame_latency` request for a platform whose default is
/// `default_latency`.
///
/// Platforms with `honours_request == true` (macOS and desktop Unix/Linux) honour `requested`
/// clamped to `1..=2` (where `1` requests 2 drawables/swapchain images and `2` requests 3);
/// Windows (fixed at `1` for its waitable `Slot`), mobile platforms, and the web ignore it and
/// keep `default_latency`. When `requested` is `None`, both macOS and Linux keep
/// `default_latency` (`2`) across all refresh rates — on macOS including 60 Hz so
/// `nextDrawable()` never stalls continuous scrolling to 30 Hz (while `LaunchDrawables` caps new
/// windows to 2 drawables through launch), and on Linux so ordinary windows and animating overlays
/// keep triple-buffered pacing. Explicit `.frame_latency(1)` callers (auxiliary windows and
/// rarely-presenting overlays) receive `1`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn effective_frame_latency(
    requested: Option<u32>,
    honours_request: bool,
    default_latency: u32,
    _refresh_hz: Option<f64>,
) -> u32 {
    if !honours_request {
        return default_latency;
    }
    match requested {
        Some(n) if n <= 1 => 1,
        Some(_) => 2,
        None => default_latency,
    }
}

/// The frame latency a surface asked for `requested` gets on the current platform (defaults to
/// `FRAME_LATENCY` when `requested` is `None`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn frame_latency(requested: Option<u32>) -> u32 {
    frame_latency_for_refresh(requested, None)
}

/// The frame latency a surface asked for `requested` gets on the current platform. Defaults to
/// `FRAME_LATENCY` across all refresh rates unless an explicit `requested` value is passed on a
/// platform with `ALLOW_FRAME_LATENCY`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn frame_latency_for_refresh(requested: Option<u32>, refresh_hz: Option<f64>) -> u32 {
    effective_frame_latency(requested, ALLOW_FRAME_LATENCY, FRAME_LATENCY, refresh_hz)
}

/// Resolves automatic macOS frame latency (`FRAME_LATENCY`, 3 drawables across all display
/// refresh rates).
#[cfg(target_os = "macos")]
pub(crate) fn window_frame_latency_if_known(_window: &winit::window::Window) -> Option<u32> {
    Some(frame_latency(None))
}

/// Resolves `requested` for `window`'s surface on the current platform.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn window_frame_latency(requested: Option<u32>, _window: &winit::window::Window) -> u32 {
    frame_latency(requested)
}

/// The largest 2D surface side accepted while no GPU device is attached yet (Windows CPU boot, or
/// between surfaces): matches D3D12 and Metal's 2D texture limit, large enough for multi-monitor
/// desktops while rejecting wrapped negative Windows client sizes (such as `65527` for `-9`).
#[cfg(not(target_arch = "wasm32"))]
pub(in crate::window) const CPU_MAX_SURFACE_DIM: u32 = 16_384;

/// The largest 2D surface side the active GPU accepts, or `CPU_MAX_SURFACE_DIM` while no GPU is
/// attached yet.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn max_surface_dim(gpu: Option<&Gpu>) -> u32 {
    gpu.map_or(CPU_MAX_SURFACE_DIM, |gpu| gpu.device.limits().max_texture_dimension_2d.max(1))
}

/// The physical drawable size for a platform-reported extent under `max_dim`.
///
/// Windows can report a transient negative client extent wrapped to `u16` (in `WM_SIZE`, e.g.
/// `65527` for `-9`) or `u32` (from `GetClientRect`), exceeding `max_texture_dimension_2d`. When
/// a window already has a drawable (`Some(prev)`), a zero or out-of-range size is ignored so the
/// surface, viewport and CPU buffer keep the previous size until a valid resize arrives; when
/// creating a surface (`None`), each edge is clamped to `1..=max_dim`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn drawable_size(current: Option<(u32, u32)>, reported: (u32, u32), max_dim: u32) -> (u32, u32) {
    let max_dim = max_dim.max(1);
    if reported.0 > 0 && reported.1 > 0 && reported.0 <= max_dim && reported.1 <= max_dim {
        return reported;
    }
    match current {
        Some(prev) => (prev.0.clamp(1, max_dim), prev.1.clamp(1, max_dim)),
        None => (reported.0.clamp(1, max_dim), reported.1.clamp(1, max_dim)),
    }
}

/// Whether the current target is a desktop platform that honours `vsync(false)`
/// ([`wgpu::PresentMode::AutoNoVsync`]): macOS, Windows, and desktop Unix (Linux/BSD). Mobile
/// platforms (iOS, Android) and the web ignore it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const ALLOW_NO_VSYNC: bool = cfg!(any(
    target_os = "macos",
    target_os = "windows",
    all(unix, not(target_os = "ios"), not(target_os = "android")),
));

/// What paces a non-display-link surface's frames for [`crate::SurfaceStats`].
///
/// An idle surface always reports [`crate::Pacing::Idle`] (it draws nothing). A moving surface
/// configured with [`wgpu::PresentMode::AutoNoVsync`] or [`wgpu::PresentMode::Immediate`] reports
/// [`crate::Pacing::Unpaced`] instead of [`crate::Pacing::Vsync`].
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) const fn pacing_for_present_mode(
    moving: bool,
    present_mode: wgpu::PresentMode,
) -> crate::Pacing {
    if !moving {
        crate::Pacing::Idle
    } else if matches!(present_mode, wgpu::PresentMode::AutoNoVsync | wgpu::PresentMode::Immediate) {
        crate::Pacing::Unpaced
    } else {
        crate::Pacing::Vsync
    }
}

/// Picks the swap-chain presentation mode from the surface's advertised `modes`, honouring an
/// opt-in `vsync == false` request (`App::vsync(false)`) where `allow_no_vsync` is true (every
/// desktop platform: macOS, Windows, and desktop Unix/Linux) and pairing an explicit
/// `frame_latency <= 1` request on frame-callback-paced Wayland surfaces with
/// [`wgpu::PresentMode::Fifo`].
///
/// When `!vsync && allow_no_vsync`, selects [`wgpu::PresentMode::AutoNoVsync`], which `wgpu`
/// resolves against `modes` in `Immediate -> Mailbox -> Fifo` order (and disables
/// `CAMetalLayer.displaySyncEnabled` on both Rune's native Metal backend and `wgpu-hal`'s Metal
/// backend). When `vsync` is true (or on mobile where `allow_no_vsync` is false):
/// - Frame-callback-paced surfaces (`wl_surface.frame` on Wayland) that opted into
///   `frame_latency <= 1` prefer [`wgpu::PresentMode::Fifo`] (falling back to `AutoVsync`)
///   instead of `Mailbox`, because Vulkan drivers typically allocate 3+ swapchain images under
///   `Mailbox` even with `min_image_count = 2`; gating every present on `wl_surface.frame`
///   means a FIFO slot is already free when the surface presents.
/// - Default (`frame_latency >= 2`) frame-callback-paced surfaces (Wayland or Android's
///   `Choreographer.FrameCallback`) prefer [`wgpu::PresentMode::Mailbox`] when offered so Vulkan
///   WSI does not stack a blocking FIFO barrier on top of the frame callback.
/// - All other surfaces keep [`wgpu::PresentMode::AutoVsync`].
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn present_mode_with_latency(
    modes: &[wgpu::PresentMode],
    frame_callback_paced: bool,
    vsync: bool,
    allow_no_vsync: bool,
    frame_latency: u32,
) -> wgpu::PresentMode {
    if !vsync && allow_no_vsync {
        wgpu::PresentMode::AutoNoVsync
    } else if frame_callback_paced && frame_latency <= 1 {
        if modes.contains(&wgpu::PresentMode::Fifo) {
            wgpu::PresentMode::Fifo
        } else {
            wgpu::PresentMode::AutoVsync
        }
    } else if frame_callback_paced && modes.contains(&wgpu::PresentMode::Mailbox) {
        wgpu::PresentMode::Mailbox
    } else {
        wgpu::PresentMode::AutoVsync
    }
}

/// [`present_mode_with_latency`] using the default unset frame latency (`2`) for
/// frame-callback-paced surfaces.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn present_mode_with(
    modes: &[wgpu::PresentMode],
    frame_callback_paced: bool,
    vsync: bool,
    allow_no_vsync: bool,
) -> wgpu::PresentMode {
    present_mode_with_latency(modes, frame_callback_paced, vsync, allow_no_vsync, 2)
}

/// Picks the default (vsync-enabled) swap-chain presentation mode from the surface's advertised
/// `modes`: [`wgpu::PresentMode::Mailbox`] on Wayland frame-callback-paced surfaces when offered,
/// otherwise [`wgpu::PresentMode::AutoVsync`].
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn present_mode(
    modes: &[wgpu::PresentMode],
    frame_callback_paced: bool,
) -> wgpu::PresentMode {
    present_mode_with(modes, frame_callback_paced, true, ALLOW_NO_VSYNC)
}

/// Whether `present_mode` maintains a display-synced FIFO presentation queue that should feed
/// macOS `PresentDrain` lag recovery.
///
/// [`present_mode_with`] stores [`wgpu::PresentMode::AutoVsync`] in `wgpu::SurfaceConfiguration`
/// by default; `wgpu` resolves `AutoVsync` to `Fifo` only inside `Surface::configure` (Metal
/// advertises `Fifo` and `Immediate`), while `config.present_mode` keeps `AutoVsync`. Both `Fifo`
/// and `AutoVsync` therefore accumulate a `CAMetalLayer` FIFO backlog after a slow frame, whereas
/// `Immediate`, `AutoNoVsync`, `Mailbox`, and `FifoRelaxed` stay excluded.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) const fn present_mode_tracks_fifo_drain(present_mode: wgpu::PresentMode) -> bool {
    matches!(present_mode, wgpu::PresentMode::Fifo | wgpu::PresentMode::AutoVsync)
}

/// Blending transfer space for opt-in wide-color surfaces (`App::wide_color(true)`).
///
/// Defaults to [`Self::Linear`] so existing `wide_color(true)` windows keep linear-light
/// compositing (`Rgba16Float` + `ExtendedSrgbLinear`, `srgb_blend = false`). Opt into
/// [`Self::Srgb`] via [`App::wide_color_blend`](crate::App::wide_color_blend) to keep gamma-space
/// sRGB blending matching SDR CSS and Core Animation while preserving out-of-sRGB-gamut Display P3
/// UI colours on surfaces that advertise extended sRGB (`ExtendedSrgb`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WideColorBlend {
    /// Extended-range linear sRGB (`EXTENDED_SRGB_LINEAR`, `srgb_blend = false`).
    /// Default for [`App::wide_color(true)`](crate::App::wide_color).
    #[default]
    Linear,
    /// Extended-range gamma-encoded sRGB (`EXTENDED_SRGB`, `srgb_blend = true`) when advertised
    /// by the surface (macOS/iOS Metal and Vulkan drivers exposing
    /// `VK_COLOR_SPACE_EXTENDED_SRGB_NONLINEAR_EXT`), honouring
    /// [`App::srgb_blend`](crate::App::srgb_blend). Falls back to linear wide-color
    /// (`EXTENDED_SRGB_LINEAR`, `srgb_blend = false`) on surfaces that only expose linear wide
    /// color (such as DX12 scRGB), or to standard 8-bit SDR when wide color is unsupported.
    Srgb,
}

/// Whether `config` is an active wide-color extended-range sRGB surface
/// (`Rgba16Float` with `ExtendedSrgbLinear` or `ExtendedSrgb`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const fn is_wide_color_config(config: &wgpu::SurfaceConfiguration) -> bool {
    matches!(config.format, wgpu::TextureFormat::Rgba16Float)
        && matches!(
            config.color_space,
            wgpu::SurfaceColorSpace::ExtendedSrgbLinear | wgpu::SurfaceColorSpace::ExtendedSrgb
        )
}

/// Active wide-color `SurfaceColorSpace` of `config`, or `None` for standard SDR surfaces.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub(crate) const fn wide_color_space_of(
    config: &wgpu::SurfaceConfiguration,
) -> Option<wgpu::SurfaceColorSpace> {
    if is_wide_color_config(config) {
        Some(config.color_space)
    } else {
        None
    }
}

/// Effective `srgb_blend` mode matching a configured surface: wide-color `ExtendedSrgb` blends in
/// gamma space (`true`), `ExtendedSrgbLinear` blends in linear light (`false`), and standard SDR
/// surfaces follow `requested_srgb_blend`.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const fn effective_srgb_blend_for_config(
    config: &wgpu::SurfaceConfiguration,
    requested_srgb_blend: bool,
) -> bool {
    if matches!(config.format, wgpu::TextureFormat::Rgba16Float) {
        match config.color_space {
            wgpu::SurfaceColorSpace::ExtendedSrgbLinear => return false,
            wgpu::SurfaceColorSpace::ExtendedSrgb => return true,
            _ => {}
        }
    }
    requested_srgb_blend
}

#[cfg(not(target_arch = "wasm32"))]
fn supports_rgba16f_color_space(
    caps: &wgpu::SurfaceCapabilities,
    space: wgpu::SurfaceColorSpaces,
) -> bool {
    caps.formats.contains(&wgpu::TextureFormat::Rgba16Float)
        && caps.format_capabilities.iter().any(|fc| {
            fc.format == wgpu::TextureFormat::Rgba16Float && fc.color_spaces.contains(space)
        })
}

/// Whether `caps` advertises an opt-in wide-color extended-range linear sRGB surface
/// (`Rgba16Float` listed in `caps.formats` with `SurfaceColorSpaces::EXTENDED_SRGB_LINEAR`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn supports_wide_color(caps: &wgpu::SurfaceCapabilities) -> bool {
    supports_rgba16f_color_space(caps, wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR)
}

/// Whether `caps` advertises an opt-in wide-color extended-range gamma-encoded sRGB surface
/// (`Rgba16Float` listed in `caps.formats` with `SurfaceColorSpaces::EXTENDED_SRGB`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn supports_wide_color_srgb(caps: &wgpu::SurfaceCapabilities) -> bool {
    supports_rgba16f_color_space(caps, wgpu::SurfaceColorSpaces::EXTENDED_SRGB)
}

/// Resolves a live `Tx::set_srgb_blend(desired_srgb)` request on an already-configured wide-color
/// `Rgba16Float` surface, returning `(next_color_space, effective_srgb_blend)`.
///
/// Switches between `ExtendedSrgb` and `ExtendedSrgbLinear` when advertised; otherwise stays on
/// `current` and clamps `effective_srgb_blend` to match so callers never loop re-acquiring.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn resolve_wide_color_reblend(
    caps: &wgpu::SurfaceCapabilities,
    current: wgpu::SurfaceColorSpace,
    desired_srgb: bool,
) -> (wgpu::SurfaceColorSpace, bool) {
    if desired_srgb {
        if supports_wide_color_srgb(caps) {
            return (wgpu::SurfaceColorSpace::ExtendedSrgb, true);
        }
    } else if supports_wide_color(caps) {
        return (wgpu::SurfaceColorSpace::ExtendedSrgbLinear, false);
    }
    (current, matches!(current, wgpu::SurfaceColorSpace::ExtendedSrgb))
}

/// Selects the surface `(format, view_formats, color_space)` from `caps` for `srgb_blend` and
/// optional `wide_color` using default linear wide-color blending ([`WideColorBlend::Linear`]).
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn select_surface_format(
    caps: &wgpu::SurfaceCapabilities,
    srgb_blend: bool,
    wide_color: bool,
) -> Option<(wgpu::TextureFormat, Vec<wgpu::TextureFormat>, wgpu::SurfaceColorSpace)> {
    select_surface_format_with(caps, srgb_blend, wide_color, WideColorBlend::Linear)
}

/// Selects the surface `(format, view_formats, color_space)` from `caps` for `srgb_blend`,
/// optional `wide_color`, and `wide_color_blend`.
///
/// When `wide_color` is true:
/// - With `WideColorBlend::Srgb` and `srgb_blend == true`, selects `Rgba16Float` +
///   `SurfaceColorSpace::ExtendedSrgb` when advertised, falling back to `ExtendedSrgbLinear`
///   (linear wide-color) when only linear extended sRGB is supported (e.g. DX12 scRGB).
/// - Otherwise selects `Rgba16Float` + `SurfaceColorSpace::ExtendedSrgbLinear` when advertised.
/// - When the required extended sRGB color space is unsupported, falls back to standard 8-bit
///   sRGB / non-sRGB (`SurfaceColorSpace::Auto`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn select_surface_format_with(
    caps: &wgpu::SurfaceCapabilities,
    srgb_blend: bool,
    wide_color: bool,
    wide_color_blend: WideColorBlend,
) -> Option<(wgpu::TextureFormat, Vec<wgpu::TextureFormat>, wgpu::SurfaceColorSpace)> {
    let first = *caps.formats.first()?;
    if wide_color {
        if wide_color_blend == WideColorBlend::Srgb && srgb_blend && supports_wide_color_srgb(caps) {
            return Some((
                wgpu::TextureFormat::Rgba16Float,
                Vec::new(),
                wgpu::SurfaceColorSpace::ExtendedSrgb,
            ));
        }
        if supports_wide_color(caps) {
            return Some((
                wgpu::TextureFormat::Rgba16Float,
                Vec::new(),
                wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
            ));
        }
    }
    let srgb = caps.formats.iter().copied().find(|f| f.is_srgb()).unwrap_or(first);
    if srgb_blend {
        let non_srgb = srgb.remove_srgb_suffix();
        if caps.formats.contains(&non_srgb) {
            Some((non_srgb, Vec::new(), wgpu::SurfaceColorSpace::Auto))
        } else {
            Some((srgb, vec![non_srgb], wgpu::SurfaceColorSpace::Auto))
        }
    } else {
        Some((srgb, Vec::new(), wgpu::SurfaceColorSpace::Auto))
    }
}

/// A vsynced sRGB (or non-sRGB when `srgb_blend` is set) configuration for the surface, and the
/// first alpha mode it supports that composites translucent pixels. `frame_callback_paced` is true
/// when the surface paces every frame on Wayland's `wl_surface.frame` callback so
/// [`present_mode`] can pick `Mailbox` when offered instead of stacking a `wp_fifo_v1` barrier on
/// top of it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn surface_config(
    surface: &wgpu::Surface,
    adapter: &wgpu::Adapter,
    size: (u32, u32),
    srgb_blend: bool,
    frame_callback_paced: bool,
) -> Option<(wgpu::SurfaceConfiguration, Option<wgpu::CompositeAlphaMode>)> {
    surface_config_with(surface, adapter, size, srgb_blend, frame_callback_paced, false, true)
}

/// [`surface_config`] with opt-in wide-color (`App::wide_color`) and vsync opt-out
/// (`App::vsync`): `wide_color` selects `Rgba16Float` with
/// `SurfaceColorSpace::ExtendedSrgbLinear` whenever the surface's capabilities advertise it
/// (macOS/iOS Metal, Windows DX12 scRGB, and Vulkan surfaces exposing
/// `VK_COLOR_SPACE_EXTENDED_SRGB_LINEAR_EXT`), falling back to standard 8-bit SDR sRGB when
/// unsupported; on every desktop platform (macOS, Windows, and desktop Unix/Linux),
/// `vsync == false` selects `PresentMode::AutoNoVsync` (resolving `Immediate -> Mailbox -> Fifo`
/// per surface capabilities, and disabling `CAMetalLayer.displaySyncEnabled` on macOS). Mobile
/// platforms and the web keep default vsync pacing.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn surface_config_with(
    surface: &wgpu::Surface,
    adapter: &wgpu::Adapter,
    size: (u32, u32),
    srgb_blend: bool,
    frame_callback_paced: bool,
    wide_color: bool,
    vsync: bool,
) -> Option<(wgpu::SurfaceConfiguration, Option<wgpu::CompositeAlphaMode>)> {
    surface_config_with_blend(
        surface,
        adapter,
        size,
        srgb_blend,
        frame_callback_paced,
        wide_color,
        WideColorBlend::Linear,
        vsync,
    )
}

/// Builds a [`wgpu::SurfaceConfiguration`] from queried surface capabilities `caps` using
/// `frame_latency` for both `desired_maximum_frame_latency` and present-mode selection.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn surface_config_from_caps(
    caps: &wgpu::SurfaceCapabilities,
    backend: wgpu::Backend,
    (width, height): (u32, u32),
    srgb_blend: bool,
    frame_callback_paced: bool,
    wide_color: bool,
    wide_color_blend: WideColorBlend,
    vsync: bool,
    frame_latency: u32,
) -> Option<wgpu::SurfaceConfiguration> {
    let (format, view_formats, color_space) =
        select_surface_format_with(caps, srgb_blend, wide_color, wide_color_blend)?;
    // On Metal, omit dead `COPY_DST` (retained damage restores through the fullscreen `Blit`
    // pipeline on Metal, #4136) and defer `COPY_SRC` so `CAMetalLayer.framebufferOnly` starts
    // `true` (preserving Apple Silicon AFBC compression, #4388). Hosts lazily upgrade `COPY_SRC`
    // only when a frame needs backdrop sampling (`ActivePass::split`) or staged frame capture.
    // Other backends keep eager `COPY_SRC | COPY_DST` as advertised by `caps.usages`.
    Some(wgpu::SurfaceConfiguration {
        usage: initial_surface_usage(caps.usages, backend),
        format,
        color_space,
        width,
        height,
        desired_maximum_frame_latency: frame_latency,
        present_mode: present_mode_with_latency(
            &caps.present_modes,
            frame_callback_paced,
            vsync,
            ALLOW_NO_VSYNC,
            frame_latency,
        ),
        alpha_mode: wgpu::CompositeAlphaMode::Auto,
        view_formats,
    })
}

/// Like [`surface_config_with_blend`], using an explicit `frame_latency` so both
/// `desired_maximum_frame_latency` and Wayland present-mode selection reflect it.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn surface_config_with_latency(
    surface: &wgpu::Surface,
    adapter: &wgpu::Adapter,
    (width, height): (u32, u32),
    srgb_blend: bool,
    frame_callback_paced: bool,
    wide_color: bool,
    wide_color_blend: WideColorBlend,
    vsync: bool,
    frame_latency: u32,
) -> Option<(wgpu::SurfaceConfiguration, Option<wgpu::CompositeAlphaMode>)> {
    let (width, height) = drawable_size(None, (width, height), adapter.limits().max_texture_dimension_2d);
    // The surface is asked what it can do once. A Vulkan driver answers each part of that with a
    // call of its own, and Mesa's Wayland surfaces answer each call by asking the compositor for
    // its globals again and waiting for it twice (`wsi_wl_display_init`). Asked three times here
    // (`get_default_config`, this, the alpha mode), a window's swap chain was made after 26
    // such requests and 52 round trips; asked once, after 16 and 32. What follows is
    // `get_default_config`'s answer.
    let caps = surface.get_capabilities(adapter);
    let config = surface_config_from_caps(
        &caps,
        adapter.get_info().backend,
        (width, height),
        srgb_blend,
        frame_callback_paced,
        wide_color,
        wide_color_blend,
        vsync,
        frame_latency,
    )?;
    Some((config, crate::render::translucency::mode_of(&caps, adapter)))
}

/// Like [`surface_config_with`], selecting `ExtendedSrgb` when `wide_color` is set and
/// `wide_color_blend == WideColorBlend::Srgb` (honouring `srgb_blend`).
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn surface_config_with_blend(
    surface: &wgpu::Surface,
    adapter: &wgpu::Adapter,
    size: (u32, u32),
    srgb_blend: bool,
    frame_callback_paced: bool,
    wide_color: bool,
    wide_color_blend: WideColorBlend,
    vsync: bool,
) -> Option<(wgpu::SurfaceConfiguration, Option<wgpu::CompositeAlphaMode>)> {
    surface_config_with_latency(
        surface,
        adapter,
        size,
        srgb_blend,
        frame_callback_paced,
        wide_color,
        wide_color_blend,
        vsync,
        FRAME_LATENCY,
    )
}

/// The format Rune renders into on a surface configured as `format`: its non-sRGB view when the
/// window blends in sRGB space (`srgb_blend`), so blending happens on gamma-encoded values, else
/// the surface's own format, which encodes linear results.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn blend_target(format: wgpu::TextureFormat, srgb_blend: bool) -> wgpu::TextureFormat {
    if srgb_blend { format.remove_srgb_suffix() } else { format }
}

/// Follows a blend switch (`Tx::set_srgb_blend`) on a configured surface: reconfigures it for
/// `rt`'s mode at its size and alpha mode, rebuilds `renderer` when its target format changes,
/// and rebuilds the `alpha` pass (when there is one) for the new format. Returns false when the
/// surface can't be configured.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn reblend_core(surface: &wgpu::Surface, gpu: &Gpu, config: &mut wgpu::SurfaceConfiguration,
    renderer: &mut Renderer, alpha: &mut Option<crate::render::surface_alpha::AlphaSurface>, rt: &mut RuntimeCore,
    meter: Option<&mut crate::frame::surface_stats::SurfaceMeter>) -> bool {
    // Wide-color `Rgba16Float` surfaces switch between `ExtendedSrgb` (gamma) and
    // `ExtendedSrgbLinear` (linear) when both are advertised; otherwise clamp to the active space.
    if is_wide_color_config(config) {
        let caps = surface.get_capabilities(&gpu.adapter);
        let (next_space, effective) = resolve_wide_color_reblend(&caps, config.color_space, rt.srgb_blend());
        if next_space != config.color_space {
            let prev_space = config.color_space;
            config.color_space = next_space;
            if let Err(error) = configure(surface, gpu, config) {
                config.color_space = prev_space;
                let msg = format!("could not reconfigure a wide-color surface for a blend switch: {error}");
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Surface,
                    rune_core::diagnostic::DiagnosticSeverity::Degraded,
                    rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
                    rt.window_key(),
                    &msg,
                );
                return false;
            }
            #[cfg(target_os = "macos")]
            crate::platform::macos::apply_wide_color_layer(surface, config.color_space);
            if let Some(meter) = meter {
                meter.configured();
            }
        }
        let prev_srgb = renderer.srgb_blend();
        rt.set_srgb_blend(effective);
        renderer.set_srgb_blend(effective);
        if prev_srgb != effective && !rt.text.atlas.resident_caches.is_empty() {
            rt.text.atlas.resident_caches.clear();
            rt.invalidate();
        }
        return true;
    }
    let srgb = rt.srgb_blend();
    let Some((next, _)) = surface_config(
        surface,
        &gpu.adapter,
        (config.width, config.height),
        srgb,
        config.present_mode == wgpu::PresentMode::Mailbox,
    ) else { return false };
    if (config.format, &config.view_formats) != (next.format, &next.view_formats) {
        (config.format, config.view_formats) = (next.format, next.view_formats);
        if let Err(error) = configure(surface, gpu, config) {
            let msg = format!("could not reconfigure a surface for a blend switch: {error}");
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
                rt.window_key(),
                &msg,
            );
            return false;
        }
        if let Some(meter) = meter {
            meter.configured();
        }
    }
    let old_layer_fmt = renderer.layer_format();
    let target = blend_target(config.format, srgb);
    if let Err(error) = renderer.try_set_format(&gpu.device, target) {
        let msg = format!("could not rebuild the renderer pipeline for a blend switch: {error}");
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Surface,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
            rt.window_key(),
            &msg,
        );
        return false;
    }
    let mid_layer_fmt = renderer.layer_format();
    renderer.set_srgb_blend(rt.srgb_blend());
    if (mid_layer_fmt != old_layer_fmt || renderer.layer_format() != old_layer_fmt)
        && !rt.text.atlas.resident_caches.is_empty()
    {
        rt.text.atlas.resident_caches.clear();
        rt.invalidate();
    }
    renderer.attach_text(&mut rt.text.atlas);
    if alpha.is_some() {
        *alpha = Some(crate::render::surface_alpha::AlphaSurface::new(&gpu.device, target, (config.width, config.height)));
    }
    true
}

/// Switches `renderer` to `target` when its format changed, keeping its atlases, layer targets
/// and extra pipelines, and sets its blend mode to `rt`'s.
pub(crate) fn rebuild_renderer_core(device: &wgpu::Device, renderer: &mut Renderer, target: wgpu::TextureFormat, rt: &mut RuntimeCore) {
    let old_layer_fmt = renderer.layer_format();
    renderer.set_format(device, target);
    let mid_layer_fmt = renderer.layer_format();
    renderer.set_srgb_blend(rt.srgb_blend());
    if (mid_layer_fmt != old_layer_fmt || renderer.layer_format() != old_layer_fmt)
        && !rt.text.atlas.resident_caches.is_empty()
    {
        rt.text.atlas.resident_caches.clear();
        rt.invalidate();
    }
    // Before the first frame, so its glyph masks go to the GPU fill when the renderer has one.
    renderer.attach_text(&mut rt.text.atlas);
}

/// A renderer that drew a hand-over frame went without taking the window (a failed CPU-to-GPU
/// hand-over), and the CPU draws on. Its first frame took the atlases' dirty rows, so the next
/// try's renderer, whose textures start empty, gets every placed row and image again; the text
/// system queues masks for the CPU fill again, and any mask the GPU filled (its CPU copy holds
/// zeros) goes back in the CPU's queue.
#[cfg_attr(not(any(test, target_os = "windows", target_os = "linux", target_arch = "wasm32")), allow(dead_code))]
pub(crate) fn cpu_takes_atlases_back(rt: &mut RuntimeCore) {
    let atlas = &mut rt.text.atlas;
    let had_dropped_outlines = !atlas.outlines.has_full_cpu_texels() || atlas.has_gpu_masks();
    atlas.set_backing(crate::text::AtlasBacking::Cpu);
    crate::render::cpu_boot::attach_text(atlas);
    let had_caches = !atlas.resident_caches.is_empty();
    atlas.refill_gpu_masks();
    atlas.invalidate();
    rt.images.invalidate();
    if had_caches || had_dropped_outlines {
        rt.invalidate();
    }
}
