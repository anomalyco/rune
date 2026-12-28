//! Window GPU surface configuration, pacing, backoff, presentation tracking and platform handles.

#[cfg(not(target_arch = "wasm32"))]
use crate::render::Gpu;
use crate::render::Renderer;
use crate::runtime::RuntimeCore;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod backoff;
#[doc(hidden)] pub mod configure;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod corners;
#[cfg(any(feature = "partial-damage", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod damage;
#[cfg(not(any(feature = "partial-damage", test, feature = "test-hooks")))]
#[path = "surface/damage/stub.rs"]
#[doc(hidden)] pub mod damage;
#[cfg(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows", all(unix, not(target_os = "ios"), not(target_os = "android"))))]
#[doc(hidden)] pub mod frame_cap;
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
#[doc(hidden)] pub mod hidden_drawable;
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
#[doc(hidden)] pub mod launch_display;
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
#[doc(hidden)] pub mod launch_drawables;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod loop_frame;
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
#[doc(hidden)] pub mod metal_alpha;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod native;
#[doc(hidden)] pub mod pacing;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod policy;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod poll_pace;
#[doc(hidden)] pub mod presented;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod redraw;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod retries;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod setup;
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
#[doc(hidden)] pub mod slot_wake;
#[cfg(any(
    all(test, not(target_arch = "wasm32")),
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
))]
#[doc(hidden)] pub mod under_alpha;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod usage;
#[cfg(any(
    all(test, not(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))),
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
))]
#[doc(hidden)] pub mod wayland_color;
#[cfg(any(
    all(test, not(target_arch = "wasm32")),
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"),
))]
#[doc(hidden)] pub mod wayland_hdr10;
#[doc(hidden)] pub mod wide_color;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod win;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use backoff::{Backoff, BackoffEffect, BackoffEvent};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use configure::{ConfigureError, configure, configure_checked, generation as surface_generation};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use configure::{ConfigureErrorKind, classify_scope_error};
#[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), test, feature = "test-hooks"))]
#[doc(hidden)] pub use configure::{PendingSurfaceResize, should_defer_surface_configure};
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub use configure::configure_then;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use hidden_drawable::{HiddenDrawable, HiddenDrawableEffect, HiddenDrawableEvent};
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use launch_display::{
    LaunchDisplay, LaunchDisplayEffect, LaunchDisplayEvent, should_attach_launch_hook,
    should_detach_temporary_hook,
};
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
#[doc(hidden)] pub use launch_drawables::LaunchDrawables;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use loop_frame::{FrameDecision, LoopFrame, LoopGate, PoseGate, TouchKind, decide_frame_path};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use native::Native;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use pacing::{
    HiddenPace, QuietOrigin, TimerFrame, acquire_checked, poll_timer_deadline_core,
    timer_deadline_core, timer_wants_frame_core,
};
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", not(target_os = "macos"))))]
#[doc(hidden)] pub use pacing::acquire;
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
#[doc(hidden)] pub use pacing::acquire_checked_capped;
#[cfg(all(
    not(target_arch = "wasm32"),
    any(
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    )
))]
#[doc(hidden)] pub use pacing::UnpacedPresent;
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
#[doc(hidden)] pub use pacing::TIMEOUT_RETRY;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use pacing::{TimeoutCause, acquire_with_cause};
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use slot_wake::MetalSlotWake;
#[doc(hidden)] pub use pacing::{Missed, TIMER_FRAME};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use pacing::{motion_wake_wall_core, poll_wake_wall_core};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use pacing::{
    HIDDEN_REFRESH, OCCLUDED_MAX, OCCLUDED_RETRY, TIMER_FRAME_STALL, timer_deadline,
    timer_wants_frame, wall_wake_deadline,
};
#[doc(hidden)] pub use presented::Presented;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use presented::{PresentedSurface, resting_app_runtime_eligible};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use policy::{
    ALLOW_NO_VSYNC, env_present_mode_override, env_vsync_override,
    env_win32_compositor_clock_override, pacing_for_present_mode,
    resolve_present_mode_with_compositor_clock, win32_compositor_clock_default_mailbox,
    win32_compositor_clock_kind,
};
#[cfg(any(target_os = "windows", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
#[doc(hidden)] pub use policy::Win32ClockKind;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use policy::resolve_win32_pacer_clock;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub use policy::resolve_present_mode;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use policy::present_mode_implies_vsync;
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
#[doc(hidden)] pub use policy::present_mode_tracks_fifo_drain;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub use policy::{present_mode, present_mode_with, present_mode_with_latency};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use setup::{SurfaceParams, alpha_pass, build_renderer, configure_surface};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use usage::initial_surface_usage;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub use metal_alpha::{
    MetalAlpha, draws_need_under_alpha, frame_needs_under_alpha, sync_metal_alpha_before_acquire,
    upgrade_metal_alpha,
};
#[cfg(target_vendor = "apple")]
#[doc(hidden)] pub use usage::{
    MetalCopySrc, frame_needs_drawable_copy_src, sync_metal_copy_src_before_acquire,
    upgrade_metal_copy_src,
};
#[cfg(all(any(test, feature = "test-hooks"), target_os = "macos"))]
#[doc(hidden)] pub use usage::COPY_SRC_IDLE_FRAMES;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use presented::composing;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use redraw::{Redraw, RedrawEffect, RedrawEvent};
pub use wide_color::{WideColorBlend, WideColorDepth};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use wide_color::{
    apply_wide_color_depth, effective_srgb_blend_for_config, is_wide_color_config,
    select_surface_format_with,
};
#[cfg(any(target_os = "macos", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
#[doc(hidden)] pub use wide_color::wide_color_space_of;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub use wide_color::{
    resolve_wide_color_reblend, select_surface_format, supports_wide_color,
    supports_wide_color_srgb,
};
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use win::{SurfaceRetries, SurfaceStep, SURFACE_TRIES, Win};


/// Frames a window's swap chain may hold that the compositor hasn't shown: two across all native
/// targets (`BufferCount = 3` on Windows DX12, 3 drawables on Metal, 3 swapchain images on
/// Vulkan). At rest (`0` frames in flight), a wake still presents immediately with zero queued
/// frames ahead; during continuous motion, CPU work for frame `N + 1` overlaps GPU/compositor
/// work for frame `N` instead of serializing into a 60 -> 30 -> 20 Hz VSync cliff, while Windows
/// continues to wait for swap-chain room asynchronously via `slot` rather than blocking in
/// `acquire`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const FRAME_LATENCY: u32 = 2;

/// Whether the current target honours an explicit `.frame_latency(...)` request: desktop
/// platforms (macOS, Windows, and desktop Unix/Linux/BSD) and iOS (`CAMetalLayer`). Android and
/// the web ignore it.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const ALLOW_FRAME_LATENCY: bool = cfg!(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    all(unix, not(target_os = "android")),
));

/// Resolves an optional `frame_latency` request for a platform whose default is
/// `default_latency`.
///
/// Platforms with `honours_request == true` (macOS, iOS, Windows, and desktop Unix/Linux) honour
/// `requested` clamped to `1..=2` (where `1` requests 2 drawables/swapchain buffers and `2`
/// requests 3); Android and the web ignore it and keep `default_latency`. When `requested` is
/// `None`, all platforms keep `default_latency` (`2`) across all refresh rates — on macOS and
/// iOS including 60 Hz so `nextDrawable()` never stalls continuous scrolling to 30 Hz (while
/// `LaunchDrawables` caps new macOS windows to 2 drawables through launch), on Windows so DX12
/// overlaps CPU/GPU across 3 flip buffers while keeping 1-frame wake latency at rest, and on
/// Linux so ordinary windows and animating overlays keep triple-buffered pacing. Explicit
/// `.frame_latency(1)` callers (auxiliary windows, rarely-presenting overlays, and rarely-drawing
/// iOS apps) receive `1`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn effective_frame_latency(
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
#[doc(hidden)] pub fn frame_latency(requested: Option<u32>) -> u32 {
    frame_latency_for_refresh(requested, None)
}

/// The frame latency a surface asked for `requested` gets on the current platform. Defaults to
/// `FRAME_LATENCY` across all refresh rates unless an explicit `requested` value is passed on a
/// platform with `ALLOW_FRAME_LATENCY`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn frame_latency_for_refresh(requested: Option<u32>, refresh_hz: Option<f64>) -> u32 {
    effective_frame_latency(requested, ALLOW_FRAME_LATENCY, FRAME_LATENCY, refresh_hz)
}

/// Resolves automatic macOS frame latency (`FRAME_LATENCY`, 3 drawables across all display
/// refresh rates).
#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn window_frame_latency_if_known(_window: &winit::window::Window) -> Option<u32> {
    Some(frame_latency(None))
}

/// Resolves `requested` for `window`'s surface on the current platform.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn window_frame_latency(requested: Option<u32>, _window: &winit::window::Window) -> u32 {
    frame_latency(requested)
}

/// The largest 2D surface side accepted while no GPU device is attached yet (Windows CPU boot, or
/// between surfaces): matches D3D12 and Metal's 2D texture limit, large enough for multi-monitor
/// desktops while rejecting wrapped negative Windows client sizes (such as `65527` for `-9`).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const CPU_MAX_SURFACE_DIM: u32 = 16_384;

/// The largest 2D surface side the active GPU accepts, or `CPU_MAX_SURFACE_DIM` while no GPU is
/// attached yet.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn max_surface_dim(gpu: Option<&Gpu>) -> u32 {
    gpu.map_or(CPU_MAX_SURFACE_DIM, |gpu| gpu.max_texture_dimension_2d().max(1))
}

/// The physical drawable size for a platform-reported extent under `max_dim`.
///
/// Windows can report a transient negative client extent wrapped to `u16` (in `WM_SIZE`, e.g.
/// `65527` for `-9`) or `u32` (from `GetClientRect`), exceeding `max_texture_dimension_2d`. When
/// a window already has a drawable (`Some(prev)`), a zero or out-of-range size is ignored so the
/// surface, viewport and CPU buffer keep the previous size until a valid resize arrives; when
/// creating a surface (`None`), each edge is clamped to `1..=max_dim`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn drawable_size(current: Option<(u32, u32)>, reported: (u32, u32), max_dim: u32) -> (u32, u32) {
    let max_dim = max_dim.max(1);
    if reported.0 > 0 && reported.1 > 0 && reported.0 <= max_dim && reported.1 <= max_dim {
        return reported;
    }
    match current {
        Some(prev) => (prev.0.clamp(1, max_dim), prev.1.clamp(1, max_dim)),
        None => (reported.0.clamp(1, max_dim), reported.1.clamp(1, max_dim)),
    }
}

/// A vsynced sRGB (or non-sRGB when `srgb_blend` is set) configuration for the surface, and the
/// first alpha mode it supports that composites translucent pixels. `frame_callback_paced` is true
/// when the surface paces every frame on Wayland's `wl_surface.frame` callback so
/// [`present_mode`] can pick `Mailbox` when offered instead of stacking a `wp_fifo_v1` barrier on
/// top of it.
#[cfg(any(target_os = "android", all(any(test, feature = "test-hooks"), target_os = "macos")))]
#[doc(hidden)] pub fn surface_config(
    surface: &rune_gpu::Surface,
    adapter: &rune_gpu::Adapter,
    size: (u32, u32),
    srgb_blend: bool,
    frame_callback_paced: bool,
) -> Option<(rune_gpu::SurfaceConfiguration, Option<rune_gpu::CompositeAlphaMode>)> {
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
#[cfg(any(target_os = "android", all(any(test, feature = "test-hooks"), target_os = "macos")))]
#[doc(hidden)] pub fn surface_config_with(
    surface: &rune_gpu::Surface,
    adapter: &rune_gpu::Adapter,
    size: (u32, u32),
    srgb_blend: bool,
    frame_callback_paced: bool,
    wide_color: bool,
    vsync: bool,
) -> Option<(rune_gpu::SurfaceConfiguration, Option<rune_gpu::CompositeAlphaMode>)> {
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

/// Builds a [`wgpu::SurfaceConfiguration`] from queried surface capabilities `caps` using explicit
/// present-mode policy inputs (builder mode + desktop env overrides + opt-in Win11 compositor
/// clock) and `frame_latency`.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn surface_config_from_caps_with_compositor_clock(
    caps: &rune_gpu::SurfaceCapabilities,
    backend: rune_gpu::Backend,
    (width, height): (u32, u32),
    srgb_blend: bool,
    frame_callback_paced: bool,
    wide_color: bool,
    wide_color_blend: WideColorBlend,
    vsync: bool,
    requested_mode: Option<rune_gpu::PresentMode>,
    env_present_mode: Option<rune_gpu::PresentMode>,
    env_vsync: Option<bool>,
    allow_no_vsync: bool,
    frame_latency: u32,
    win32_compositor_clock_mailbox: bool,
) -> Option<rune_gpu::SurfaceConfiguration> {
    let (format, view_formats, color_space) =
        select_surface_format_with(caps, srgb_blend, wide_color, wide_color_blend)?;
    // On Metal, omit dead `COPY_DST` (retained damage restores through the fullscreen `Blit`
    // pipeline on Metal, #4136) and defer `COPY_SRC` so `CAMetalLayer.framebufferOnly` starts
    // `true` (preserving Apple Silicon AFBC compression, #4388). Hosts lazily upgrade `COPY_SRC`
    // only when a frame needs backdrop sampling (`ActivePass::split`) or staged frame capture.
    // Other backends keep eager `COPY_SRC | COPY_DST` as advertised by `caps.usages`.
    Some(rune_gpu::SurfaceConfiguration {
        usage: initial_surface_usage(caps.usages, backend),
        format,
        color_space,
        width,
        height,
        desired_maximum_frame_latency: frame_latency,
        present_mode: resolve_present_mode_with_compositor_clock(
            &caps.present_modes,
            frame_callback_paced,
            vsync,
            requested_mode,
            env_present_mode,
            env_vsync,
            allow_no_vsync,
            frame_latency,
            win32_compositor_clock_mailbox,
        ),
        alpha_mode: rune_gpu::CompositeAlphaMode::Auto,
        view_formats,
    })
}

/// Builds a [`wgpu::SurfaceConfiguration`] from queried surface capabilities `caps` using explicit
/// present-mode policy inputs (builder mode + desktop env overrides) and `frame_latency`.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn surface_config_from_caps_with_policy(
    caps: &rune_gpu::SurfaceCapabilities,
    backend: rune_gpu::Backend,
    size: (u32, u32),
    srgb_blend: bool,
    frame_callback_paced: bool,
    wide_color: bool,
    wide_color_blend: WideColorBlend,
    vsync: bool,
    requested_mode: Option<rune_gpu::PresentMode>,
    env_present_mode: Option<rune_gpu::PresentMode>,
    env_vsync: Option<bool>,
    allow_no_vsync: bool,
    frame_latency: u32,
) -> Option<rune_gpu::SurfaceConfiguration> {
    surface_config_from_caps_with_compositor_clock(
        caps,
        backend,
        size,
        srgb_blend,
        frame_callback_paced,
        wide_color,
        wide_color_blend,
        vsync,
        requested_mode,
        env_present_mode,
        env_vsync,
        allow_no_vsync,
        frame_latency,
        false,
    )
}

/// Builds a [`wgpu::SurfaceConfiguration`] from queried surface capabilities `caps` using
/// `frame_latency` for both `desired_maximum_frame_latency` and present-mode selection.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn surface_config_from_caps(
    caps: &rune_gpu::SurfaceCapabilities,
    backend: rune_gpu::Backend,
    size: (u32, u32),
    srgb_blend: bool,
    frame_callback_paced: bool,
    wide_color: bool,
    wide_color_blend: WideColorBlend,
    vsync: bool,
    frame_latency: u32,
) -> Option<rune_gpu::SurfaceConfiguration> {
    surface_config_from_caps_with_policy(
        caps,
        backend,
        size,
        srgb_blend,
        frame_callback_paced,
        wide_color,
        wide_color_blend,
        vsync,
        None,
        None,
        None,
        ALLOW_NO_VSYNC,
        frame_latency,
    )
}

/// Like [`surface_config_with_latency`], threading an explicit builder `present_mode` override and
/// applying desktop `RUNE_PRESENT_MODE` / `RUNE_VSYNC` runtime environment overrides.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn surface_config_with_present_mode(
    surface: &rune_gpu::Surface,
    adapter: &rune_gpu::Adapter,
    (width, height): (u32, u32),
    srgb_blend: bool,
    frame_callback_paced: bool,
    wide_color: bool,
    wide_color_blend: WideColorBlend,
    vsync: bool,
    requested_mode: Option<rune_gpu::PresentMode>,
    frame_latency: u32,
) -> Option<(rune_gpu::SurfaceConfiguration, Option<rune_gpu::CompositeAlphaMode>)> {
    let (width, height) = drawable_size(None, (width, height), adapter.limits().max_texture_dimension_2d);
    // The surface is asked what it can do once. A Vulkan driver answers each part of that with a
    // call of its own, and Mesa's Wayland surfaces answer each call by asking the compositor for
    // its globals again and waiting for it twice (`wsi_wl_display_init`). Asked three times here
    // (`get_default_config`, this, the alpha mode), a window's swap chain was made after 26
    // such requests and 52 round trips; asked once, after 16 and 32. What follows is
    // `get_default_config`'s answer.
    let caps = surface.get_capabilities(adapter);
    let backend = adapter.get_info().backend;
    let win32_compositor_clock_mailbox = win32_compositor_clock_default_mailbox(
        env_win32_compositor_clock_override(),
        win32_compositor_clock_kind(),
        backend,
    );
    let config = surface_config_from_caps_with_compositor_clock(
        &caps,
        backend,
        (width, height),
        srgb_blend,
        frame_callback_paced,
        wide_color,
        wide_color_blend,
        vsync,
        requested_mode,
        env_present_mode_override(),
        env_vsync_override(),
        ALLOW_NO_VSYNC,
        frame_latency,
        win32_compositor_clock_mailbox,
    )?;
    Some((config, crate::render::translucency::mode_of(&caps, adapter)))
}

/// Like `surface_config_with_blend`, using an explicit `frame_latency` so both
/// `desired_maximum_frame_latency` and Wayland present-mode selection reflect it.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(all(not(target_arch = "wasm32"), any(target_vendor = "apple", unix, target_os = "windows")), test, feature = "test-hooks")), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn surface_config_with_latency(
    surface: &rune_gpu::Surface,
    adapter: &rune_gpu::Adapter,
    size: (u32, u32),
    srgb_blend: bool,
    frame_callback_paced: bool,
    wide_color: bool,
    wide_color_blend: WideColorBlend,
    vsync: bool,
    frame_latency: u32,
) -> Option<(rune_gpu::SurfaceConfiguration, Option<rune_gpu::CompositeAlphaMode>)> {
    surface_config_with_present_mode(
        surface,
        adapter,
        size,
        srgb_blend,
        frame_callback_paced,
        wide_color,
        wide_color_blend,
        vsync,
        None,
        frame_latency,
    )
}

/// Like [`surface_config_with`], selecting `ExtendedSrgb` when `wide_color` is set and
/// `wide_color_blend == WideColorBlend::Srgb` (honouring `srgb_blend`).
#[cfg(any(target_os = "android", all(any(test, feature = "test-hooks"), target_os = "macos")))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn surface_config_with_blend(
    surface: &rune_gpu::Surface,
    adapter: &rune_gpu::Adapter,
    size: (u32, u32),
    srgb_blend: bool,
    frame_callback_paced: bool,
    wide_color: bool,
    wide_color_blend: WideColorBlend,
    vsync: bool,
) -> Option<(rune_gpu::SurfaceConfiguration, Option<rune_gpu::CompositeAlphaMode>)> {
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
#[doc(hidden)] pub fn blend_target(format: rune_gpu::TextureFormat, srgb_blend: bool) -> rune_gpu::TextureFormat {
    if srgb_blend { format.remove_srgb_suffix() } else { format }
}

/// Updates only `config.format` and `config.view_formats` for an SDR blend switch while
/// preserving `config.present_mode`, `config.desired_maximum_frame_latency`, `config.alpha_mode`,
/// and `config.usage`. Returns `Some(true)` when the format or view formats changed.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn apply_sdr_reblend_format(
    config: &mut rune_gpu::SurfaceConfiguration,
    caps: &rune_gpu::SurfaceCapabilities,
    srgb_blend: bool,
) -> Option<bool> {
    let (format, view_formats, _) =
        select_surface_format_with(caps, srgb_blend, false, WideColorBlend::Linear)?;
    let changed = (config.format, &config.view_formats) != (format, &view_formats);
    if changed {
        config.format = format;
        config.view_formats = view_formats;
    }
    Some(changed)
}

/// Follows a blend (`Tx::set_srgb_blend`) or wide-color depth (`Tx::set_wide_color_depth`)
/// switch on a configured surface: reconfigures it for `rt`'s mode at its size and alpha mode,
/// rebuilds `renderer` when its target format changes, and rebuilds the `alpha` pass (when there
/// is one) for the new format. Returns false when the surface can't be configured.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn reblend_core(surface: &rune_gpu::Surface, gpu: &Gpu, config: &mut rune_gpu::SurfaceConfiguration,
    renderer: &mut Renderer, alpha: &mut Option<crate::render::surface_alpha::AlphaSurface>, rt: &mut RuntimeCore,
    wide_color_depth: &mut WideColorDepth,
    meter: Option<&mut crate::frame::surface_stats::SurfaceMeter>) -> bool {
    if is_wide_color_config(config) {
        let ok = wide_color::reblend_wide_color(surface, gpu, config, renderer, rt, wide_color_depth, meter);
        if ok {
            rt.set_outline_gliding(gpu.outline_gliding());
        }
        return ok;
    }
    *wide_color_depth = rt.wide_color_depth();
    let srgb = rt.srgb_blend();
    let caps = surface.get_capabilities(&gpu.adapter);
    let Some(format_changed) = apply_sdr_reblend_format(config, &caps, srgb) else {
        return false;
    };
    if format_changed {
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
    rt.set_outline_gliding(gpu.outline_gliding());
    if alpha.is_some() {
        *alpha = Some(crate::render::surface_alpha::AlphaSurface::new(&gpu.device, target, (config.width, config.height)));
    }
    true
}

/// Switches `renderer` to `target` when its format changed, keeping its atlases, layer targets
/// and extra pipelines, and sets its blend mode to `rt`'s.
#[doc(hidden)] pub fn rebuild_renderer_core(device: &rune_gpu::Device, renderer: &mut Renderer, target: rune_gpu::TextureFormat, rt: &mut RuntimeCore) {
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
    if let Some(outline_gliding) = renderer.outline_gliding() {
        rt.set_outline_gliding(outline_gliding);
    }
}

/// A renderer that drew a hand-over frame went without taking the window (a failed CPU-to-GPU
/// hand-over), and the CPU draws on. Its first frame took the atlases' dirty rows, so the next
/// try's renderer, whose textures start empty, gets every placed row and image again; the text
/// system queues masks for the CPU fill again, and any mask the GPU filled (its CPU copy holds
/// zeros) goes back in the CPU's queue.
#[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows", target_os = "linux", target_arch = "wasm32")), allow(dead_code))]
#[doc(hidden)] pub fn cpu_takes_atlases_back(rt: &mut RuntimeCore) {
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
