//! The open window: its surface, native handles, pacing and first-frame state.

use std::sync::Arc;
use std::time::Duration;

use winit::window::Window;

use super::*;
use crate::render::Gpu;
use crate::window::state::FirstFrame;
#[cfg(target_os = "windows")]
use crate::window::win32::covered_draw::CoveredDraw;

mod presentation;

/// How long `on_ready` waits for a first frame that never comes, as when the window opens
/// hidden or its drawable never arrives. A covered or occluded window doesn't wait for it.
#[doc(hidden)] pub const READY_FALLBACK: Duration = Duration::from_secs(1);

/// How long a sampled monitor refresh rate stays valid before re-querying the OS.
#[doc(hidden)] pub const DISPLAY_HZ_TTL: Duration = super::poll_pace::REFRESH_TTL;

/// Explicit state machine for caching one window's monitor refresh rate across frames.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum DisplayHzEntry {
    #[default]
    Empty,
    Sampled {
        hz: Option<f64>,
        scale_bits: u64,
        monitor_id: Option<u64>,
        sampled_at: crate::time::Instant,
    },
}

/// Outcome returned by [`DisplayHzEntry::step`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum DisplayHzOutcome {
    /// Cached refresh rate is fresh; return without querying the OS.
    Hit(Option<f64>),
    /// Cache is empty, expired, or invalidated; query the OS and feed [`DisplayHzEvent::Sampled`].
    Sample,
}

/// Events driving [`DisplayHzEntry`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum DisplayHzEvent {
    /// Looks up the cached rate for `(now, scale_bits)`. When `monitor_check` is `Some(id)`,
    /// a mismatched monitor handle invalidates immediately even within [`DISPLAY_HZ_TTL`].
    Query {
        now: crate::time::Instant,
        scale_bits: u64,
        monitor_check: Option<Option<u64>>,
    },
    /// Stores an OS-sampled refresh rate (including `None`, cached for [`DISPLAY_HZ_TTL`]).
    Sampled {
        hz: Option<f64>,
        scale_bits: u64,
        monitor_id: Option<u64>,
        now: crate::time::Instant,
    },
    /// Explicit invalidation on move, resize, scale change, or display change.
    Invalidate,
}

impl DisplayHzEntry {
    #[doc(hidden)] pub fn step(&mut self, event: DisplayHzEvent) -> DisplayHzOutcome {
        match event {
            DisplayHzEvent::Query {
                now,
                scale_bits,
                monitor_check,
            } => match *self {
                Self::Sampled {
                    hz,
                    scale_bits: cached_scale,
                    monitor_id,
                    sampled_at,
                } if cached_scale == scale_bits
                    && now.saturating_duration_since(sampled_at) < DISPLAY_HZ_TTL
                    && monitor_check.is_none_or(|id| monitor_id == id) =>
                {
                    DisplayHzOutcome::Hit(hz)
                }
                _ => {
                    *self = Self::Empty;
                    DisplayHzOutcome::Sample
                }
            },
            DisplayHzEvent::Sampled {
                hz,
                scale_bits,
                monitor_id,
                now,
            } => {
                *self = Self::Sampled {
                    hz,
                    scale_bits,
                    monitor_id,
                    sampled_at: now,
                };
                DisplayHzOutcome::Hit(hz)
            }
            DisplayHzEvent::Invalidate => {
                *self = Self::Empty;
                DisplayHzOutcome::Sample
            }
        }
    }

    /// Returns `true` when this entry already sampled `monitor_id` at `scale_bits`, without
    /// enforcing [`DISPLAY_HZ_TTL`] (TTL expiry refreshes lazily on the next [`DisplayHzEvent::Query`]).
    #[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn matches_monitor(self, monitor_id: u64, scale_bits: u64) -> bool {
        matches!(
            self,
            Self::Sampled {
                monitor_id: Some(cached),
                scale_bits: cached_scale,
                ..
            } if cached == monitor_id && cached_scale == scale_bits
        )
    }
}

#[cfg(target_os = "windows")]
fn platform_monitor_id(monitor: Option<&winit::monitor::MonitorHandle>) -> Option<u64> {
    use winit::platform::windows::MonitorHandleExtWindows;
    monitor.map(|m| m.hmonitor() as usize as u64)
}

#[cfg(not(target_os = "windows"))]
fn platform_monitor_id(_monitor: Option<&winit::monitor::MonitorHandle>) -> Option<u64> {
    None
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use super::retries::SURFACE_BACKOFF;
#[doc(hidden)] pub use super::retries::{SURFACE_TRIES, SurfaceRetries, SurfaceStep};

/// The open window. Fields drop in order: what's native to the OS, then the surface before its
/// window. On Windows, `Drop` tears down `a11y`, swap-chain waits/tracking, video layers, `alpha`,
/// and `surface` first so the DXGI swap chain drops before `native`'s DirectComposition `Handover`
/// and `window` (`HWND`).
#[doc(hidden)] pub struct Win {
    /// The OS accessibility adapter, which goes before the window it answers for.
    #[doc(hidden)] pub a11y: Option<crate::a11y_host::Adapter>,
    #[cfg_attr(
        not(any(
            target_os = "macos",
            all(unix, not(target_os = "ios"), not(target_os = "android"))
        )),
        allow(dead_code)
    )]
    #[doc(hidden)] pub native: Native,
    #[doc(hidden)] pub first_frame: FirstFrame,
    /// The surface it draws into. None only while `Host::reattach` replaces it: the old surface
    /// has to go before the new one is made (a DX12 surface takes the window's one
    /// DirectComposition target, `Dx12SwapchainKind::DxgiFromVisual`) and before the device it
    /// drew with.
    #[doc(hidden)] pub surface: Option<rune_gpu::Surface<'static>>,
    #[doc(hidden)] pub config: rune_gpu::SurfaceConfiguration,
    /// Whether the surface's last configuration took. False after a refused one, and for a lost
    /// device: no drawable can be taken from it (`acquire`), and its next frame replaces the
    /// surface and the device it drew with (`Host::reattach`).
    #[doc(hidden)] pub surface_ok: bool,
    /// Monotonic swap-chain configuration generation (`0` when no GPU surface is attached).
    /// Stored directly on `Win` so moving `wgpu::Surface` into `Win` preserves its generation.
    #[doc(hidden)] pub swap_generation: u64,
    /// How many times in a row a frame tried to replace that surface and device, and the wait
    /// between tries (`SurfaceRetries`).
    #[doc(hidden)] pub surface_retries: SurfaceRetries,
    #[doc(hidden)] pub window: Arc<Window>,
    /// When to redraw after a frame that had no drawable, or the next frame of motion when no
    /// display link paces it (macOS) (`Backoff`).
    #[doc(hidden)] pub backoff: Backoff,
    /// When a hidden launcher renders the changes it hasn't yet.
    #[doc(hidden)] pub hidden_pace: HiddenPace,
    #[doc(hidden)] pub cursor: crate::cursor::os::OsCursor,
    #[doc(hidden)] pub pointer_grab: crate::window::pointer_lock::WindowPointerGrab,
    #[doc(hidden)] pub alpha: Option<crate::render::surface_alpha::AlphaSurface>,
    /// The pass that fades the content outside the arcs a Wayland client-side frame leaves its
    /// bottom corners (`surface::corners`), once a surface here composites alpha.
    #[doc(hidden)] pub corners: Option<crate::render::csd_corners::CsdCorners>,
    /// The frame a due timer asked for, until the window draws it, and whether only it asked
    /// (`TimerFrame`).
    #[doc(hidden)] pub timer_frame: TimerFrame,
    /// Whether only its loops asked for the next frame (`LoopFrame`).
    #[doc(hidden)] pub loop_frame: LoopFrame,
    /// What its last frames changed, so the next redraws only that (`damage`).
    #[doc(hidden)] pub damage: damage::Damage,
    /// The last frame presented, while the window rests.
    #[doc(hidden)] pub presented: Option<Presented>,
    /// A frame asked for while other windows covered it, still to draw (`CoveredDraw`).
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub covered_draw: CoveredDraw,
    /// Its next frame (`redraw`).
    #[doc(hidden)] pub redraw: std::cell::Cell<Redraw>,
    /// `1 s` TTL-cached monitor refresh rate, invalidated on monitor/scale/display change (or any move/resize outside Windows).
    #[doc(hidden)] pub display_hz: std::cell::Cell<DisplayHzEntry>,
}

#[cfg(target_os = "macos")]
impl Drop for Win {
    fn drop(&mut self) {
        // Cancel any active AppKit user-attention request (e.g. a critical Dock bounce) and any
        // pending off-thread Metal completion wake, and invalidate the surface generation before
        // native views/observers and the surface drop.
        self.native.attention.cancel();
        self.native.slot_wake.detach_surface(self.surface.as_ref());
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
impl Drop for Win {
    fn drop(&mut self) {
        // Detach and tear down hosted X11 child windows or Wayland subsurfaces strictly before
        // `window` (and its parent `wl_surface` or X11 host window) drops.
        self.native.native_views.detach_all();
    }
}

#[cfg(target_os = "windows")]
impl Drop for Win {
    fn drop(&mut self) {
        // Drain and join any off-thread CPU GDI present worker, detach hosted native view HWNDs
        // back to their parking window while `window` is still live, then release the
        // accessibility adapter, swap-chain waits/tracking, video layers, and GPU surfaces before
        // `native` (which owns the DirectComposition `Handover`) and `window` (`HWND`) drop.
        self.shutdown_cpu_presenter();
        self.shutdown_present_worker();
        self.native.tooltip.destroy();
        self.native.native_views.detach_all();
        self.a11y.take();
        self.native.compositor_pace.stop();
        self.native.slot.reset();
        self.native.dxgi_present.reset();
        #[cfg(feature = "media")]
        self.native.video_layers.release(None);
        self.alpha.take();
        self.surface.take();
    }
}

/// Maps [`Attention`](crate::window::Attention) to winit's non-focus-stealing attention hint on
/// platforms without a direct attention backend (`Informational` -> `Informational`,
/// `Critical` -> `Critical`, `None` -> `None` to clear).
#[cfg(any(not(any(target_os = "windows", target_os = "macos")), test, feature = "test-hooks"))]
#[doc(hidden)] pub const fn user_attention_for_flash(
    attention: Option<crate::window::Attention>,
) -> Option<winit::window::UserAttentionType> {
    match attention {
        Some(crate::window::Attention::Informational) => {
            Some(winit::window::UserAttentionType::Informational)
        }
        Some(crate::window::Attention::Critical) => {
            Some(winit::window::UserAttentionType::Critical)
        }
        None => None,
    }
}

impl Win {
    /// Whether this window currently encodes through an offscreen post-pass (`alpha` straight-alpha
    /// conversion or active Wayland HDR10 BT.2020 PQ encoding).
    #[inline]
    #[doc(hidden)] pub fn has_offscreen_pass(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"))]
        { self.alpha.is_some() || self.native.wayland_hdr10.is_active() }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10")))]
        { self.alpha.is_some() }
    }

    /// Format rendered into before any post-pass (`Rgba16Float` during Wayland HDR10, else the
    /// swap-chain target from [`blend_target`]).
    #[inline]
    #[doc(hidden)] pub fn composition_target_format(&self, srgb_blend: bool) -> rune_gpu::TextureFormat {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"))]
        if self.native.wayland_hdr10.is_active() { return super::wayland_hdr10::COMPOSE_FORMAT; }
        super::blend_target(self.config.format, srgb_blend)
    }

    /// Effective EDR headroom multiplier forwarded to [`crate::render::Renderer::set_edr_headroom`].
    #[inline]
    #[doc(hidden)] pub fn effective_edr_headroom(&self, runtime_current: f32) -> f32 {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"))]
        if self.native.wayland_hdr10.is_active() { return super::wayland_hdr10::HDR10_HEADROOM; }
        runtime_current
    }

    /// Drops any active Wayland HDR10 pass and restores its saved `srgb_blend` into `rt`.
    #[inline]
    #[doc(hidden)] pub fn reset_wayland_hdr10(&mut self, rt: &mut RuntimeCore) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"))]
        if let Some(saved) = self.native.wayland_hdr10.reset() { rt.set_srgb_blend(saved); }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10")))]
        let _ = rt;
    }

    /// Drains, detaches the worker-owned memory DC, and joins any active Win32 CPU present worker
    /// strictly before `DestroyWindow` (fast-close `destroy_window_now`, fast-exit
    /// `destroy_own_windows`, and `Win::drop`).
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn shutdown_cpu_presenter(&mut self) {
        self.native.mode.shutdown_cpu_presenter();
    }

    /// Blocks until any in-flight off-thread DX12 `Present1` for this window finishes.
    #[cfg(target_os = "windows")]
    #[inline]
    #[doc(hidden)] pub fn wait_present_worker(&mut self) {
        self.native.present.wait();
    }

    /// Drains any in-flight off-thread DX12 `Present1` and joins the worker thread.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn shutdown_present_worker(&mut self) {
        self.native.present.shutdown();
    }

    /// Consumes any pending off-thread Win32 CPU `BitBlt` failure wake so `WakeEvent::App`
    /// schedules a full synchronous recovery redraw even if `WM_PAINT` swallowed `InvalidateRect`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn take_cpu_present_failed_wake(&mut self) -> bool {
        self.native.mode.take_cpu_present_failed_wake()
    }

    /// Like [`Self::invalidate_display_hz`], returning `true` only when the window's active monitor
    /// or DPI scale changed (or could not be verified). On Windows, a same-`HMONITOR`, same-scale
    /// move or resize stays on the `MonitorFromWindow` fast path instead of resetting CPU pacing,
    /// re-querying `current_monitor()`, and waking `compositor_pace.on_display_changed`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn invalidate_display_hz_if_monitor_changed(&mut self) -> bool {
        let monitor = crate::platform::win32::vblank_clock::monitor_key_for_window(&self.window);
        let scale_bits = self.window.scale_factor().to_bits();
        if !monitor.is_unspecified()
            && self.display_hz.get().matches_monitor(monitor.0 as u64, scale_bits)
            && self.native.compositor_pace.monitor() == monitor
        {
            return false;
        }
        self.invalidate_display_hz();
        true
    }

    /// Clears this window's cached monitor refresh rate so the next `display_hz` query re-samples
    /// the OS (called on `ScaleFactorChanged`, `WM_DISPLAYCHANGE`, cross-monitor move/resize on
    /// Windows, and any move/resize on other platforms).
    #[doc(hidden)] pub fn invalidate_display_hz(&mut self) {
        #[cfg(target_os = "windows")]
        if self.reset_cpu_pacing() {
            self.request_redraw();
        }
        let mut entry = self.display_hz.get();
        let _ = entry.step(DisplayHzEvent::Invalidate);
        self.display_hz.set(entry);
        #[cfg(target_os = "windows")]
        {
            let hz = self.cached_display_hz();
            let monitor = crate::platform::win32::vblank_clock::monitor_key_for_window(&self.window);
            self.native.compositor_pace.on_display_changed(hz, monitor);
        }
    }

    /// Returns this window's monitor refresh rate in Hz using a `1 s` (`DISPLAY_HZ_TTL`) cache
    /// invalidated on monitor/scale/display change (or any move/resize outside Windows), avoiding
    /// per-frame `GetMonitorInfoW` + `EnumDisplaySettingsExW` queries.
    #[doc(hidden)] pub fn cached_display_hz(&self) -> Option<f64> {
        let now = crate::time::now();
        let scale_bits = self.window.scale_factor().to_bits();
        let mut entry = self.display_hz.get();
        if let DisplayHzOutcome::Hit(hz) = entry.step(DisplayHzEvent::Query {
            now,
            scale_bits,
            monitor_check: None,
        }) {
            return hz;
        }
        let monitor = self.window.current_monitor();
        let hz = monitor
            .as_ref()
            .and_then(|m| m.refresh_rate_millihertz())
            .map(|mhz| mhz as f64 / 1000.0);
        let monitor_id = platform_monitor_id(monitor.as_ref());
        let _ = entry.step(DisplayHzEvent::Sampled {
            hz,
            scale_bits,
            monitor_id,
            now,
        });
        self.display_hz.set(entry);
        hz
    }

    /// Current swap-chain configuration generation (`0` when no GPU surface is attached).
    #[inline]
    #[doc(hidden)] pub fn swap_generation(&self) -> u64 {
        if self.surface.is_some() {
            self.swap_generation
        } else {
            0
        }
    }

    /// Advances `swap_generation` after a GPU surface is attached or reconfigured.
    #[inline]
    #[doc(hidden)] pub fn bump_swap_generation(&mut self) -> u64 {
        let next = super::configure::next_generation();
        self.swap_generation = next;
        next
    }

    /// Windows: its next frame waits for room in the swap chain, and comes when there is (`slot`).
    #[doc(hidden)] pub fn waits_for_slot(&self) -> bool {
        #[cfg(target_os = "windows")]
        return self.native.slot.waiting();
        #[cfg(not(target_os = "windows"))]
        false
    }

    /// Asks for a frame: now, or at the turn's end while the window paints (`Redraw`).
    #[cfg_attr(feature = "frame-profile", track_caller)]
    #[doc(hidden)] pub fn request_redraw(&self) {
        self.redraw_step(RedrawEvent::Ask(crate::time::now()));
    }

    /// Advances `Redraw`, enforcing opt-in desktop `FrameCap` pacing on Windows and Linux.
    #[doc(hidden)] pub fn advance_redraw(&self, event: RedrawEvent) -> (Redraw, RedrawEffect) {
        #[cfg(any(
            target_os = "windows",
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        {
            self.advance_redraw_capped(event)
        }
        #[cfg(not(any(
            target_os = "windows",
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        )))]
        {
            self.redraw.get().step(event)
        }
    }

    #[cfg_attr(feature = "frame-profile", track_caller)]
    #[doc(hidden)] pub fn redraw_step(&self, event: RedrawEvent) {
        let (next, effect) = self.advance_redraw(event);
        self.redraw.set(next);
        #[cfg(feature = "frame-profile")]
        if matches!(event, RedrawEvent::Ask(_)) || effect != RedrawEffect::None {
            crate::frame::live_log::asked(std::panic::Location::caller());
        }
        if effect == RedrawEffect::Request {
            self.window.request_redraw();
        }
    }

    /// Matches the drawable to the window's size; false when it already did or when the reported
    /// size is zero or exceeds the texture limit (keeping the previous drawable until a valid size
    /// arrives). A surface that refuses the new size is marked so its next frame replaces it
    /// (`Host::reattach`) rather than drawing into a surface wgpu has no presentation for.
    #[doc(hidden)] pub fn resize_surface(
        &mut self,
        gpu: Option<&Gpu>,
        size: winit::dpi::PhysicalSize<u32>,
        meter: &mut crate::frame::surface_stats::SurfaceMeter,
    ) -> bool {
        let max_dim = super::max_surface_dim(gpu);
        let (width, height) = super::drawable_size(
            Some((self.config.width, self.config.height)),
            (size.width, size.height),
            max_dim,
        );
        #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
        if size.width > 0 && size.height > 0 && size.width <= max_dim && size.height <= max_dim {
            self.clear_pending_surface_resize();
        }
        if (self.config.width, self.config.height) == (width, height) {
            return false;
        }
        self.config.width = width;
        self.config.height = height;
        self.damage.reset();
        #[cfg(any(
            target_os = "windows",
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        {
            self.arm_frame_cap_urgent();
            self.on_settle_pace_display_changed();
        }
        // No surface: `Host::reattach` is between the old one and the new, and takes this size
        // from the window itself; or the CPU renderer draws it, whose buffer follows this size.
        #[cfg(target_os = "windows")]
        self.wait_present_worker();
        #[cfg(target_os = "macos")]
        if self.native.hidden_drawable == super::HiddenDrawable::Shrunk { return true; }
        let (Some(surface), Some(gpu)) = (&self.surface, gpu) else { return true; };
        let configured = super::configure(surface, gpu, &self.config);
        // DX12 `configure` calls `ResizeBuffers` on the same swap chain, preserving its waitable
        // semaphore and count; only a failed configure drops the swap chain.
        #[cfg(target_os = "windows")]
        {
            self.native.slot.reconfigured(configured.is_ok());
            let hz = self.cached_display_hz();
            let monitor = crate::platform::win32::vblank_clock::monitor_key_for_window(&self.window);
            self.native
                .compositor_pace
                .on_surface_reconfigured(hz, monitor);
        }
        #[cfg(target_os = "macos")]
        if configured.is_ok() {
            self.note_surface_configured();
        }
        if let Err(error) = configured {
            let msg = format!("a window's surface refused its new size: {error}");
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Error,
                rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                meter.name(),
                &msg,
            );
            self.surface_ok = false;
        } else {
            rune_core::diagnostic::reset_code_for_window(
                rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                meter.name(),
            );
            self.bump_swap_generation();
            meter.configured();
            if let Some(alpha) = &mut self.alpha {
                alpha.resize(&gpu.device, (width, height));
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"))]
            self.native.wayland_hdr10.resize(&gpu.device, (width, height));
            #[cfg(target_os = "macos")]
            if let Some(shadow) = &self.native.shadow {
                shadow.redraw();
            }
        }
        true
    }

    #[doc(hidden)] pub fn focus(&self) {
        #[cfg(target_os = "macos")]
        if let Some(panel) = &self.native.panel {
            panel.request_keys();
            return;
        }
        self.window.focus_window();
    }

    /// Requests (`Some(_)`) or clears (`None`) non-focus-stealing user attention without raising,
    /// unminimizing, or requesting keyboard focus.
    #[doc(hidden)] pub fn flash(&self, attention: Option<crate::window::Attention>) {
        #[cfg(target_os = "windows")]
        if crate::platform::win32::is_live_window(&self.window) {
            crate::platform::win32::taskbar::flash(&self.window, attention);
        }
        #[cfg(target_os = "macos")]
        self.native.attention.apply(attention);
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        self.window
            .request_user_attention(user_attention_for_flash(attention));
    }

    /// Whether this window is backed by an adopted macOS `NSPanel`.
    #[doc(hidden)] pub fn is_panel(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.native.panel.is_some();
        #[cfg(not(target_os = "macos"))]
        false
    }

    /// Whether the native window is currently minimized. Adopted macOS panels never minimize,
    /// avoiding a `isMiniaturized` query on winit's hidden source `NSWindow`.
    #[doc(hidden)] pub fn is_minimized_native(&self) -> bool {
        !self.is_panel() && self.window.is_minimized() == Some(true)
    }

    /// Whether the native window is currently maximized. Adopted macOS panels never maximize,
    /// avoiding winit's borderless `is_zoomed` style-mask mutation on the hidden source `NSWindow`.
    #[doc(hidden)] pub fn is_maximized(&self) -> bool {
        if self.is_panel() {
            return false;
        }
        #[cfg(target_os = "macos")]
        {
            crate::window::chrome::mac::is_maximized(&self.window)
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.window.is_maximized()
        }
    }

    /// Reconciles the macOS full-screen watch against the live window's winit and AppKit flags.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn sync_full_screen(&self) {
        if self.is_panel() {
            return;
        }
        let winit_full_screen = self.window.fullscreen().is_some();
        let style_mask_full_screen =
            crate::window::chrome::mac::style_mask_full_screen(&self.window);
        self.native
            .full_screen
            .sync(winit_full_screen, style_mask_full_screen);
    }

    /// Current macOS full-screen transition phase. Adopted panels always stay `Windowed`.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn full_screen_state(&self) -> crate::window::chrome::full_screen::State {
        if self.is_panel() {
            return crate::window::chrome::full_screen::State::Windowed;
        }
        self.native.full_screen.state()
    }

    /// Whether the native window is currently full screen. Adopted macOS panels never enter
    /// full screen. On macOS this reads the window's transition watch so full-screen state flips
    /// at AppKit's `WillEnter` / `WillExit` notifications instead of waiting for winit's `DidExit`.
    #[doc(hidden)] pub fn is_full_screen(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            crate::window::chrome::full_screen::window_is_full_screen(
                self.native.full_screen.state(),
                self.is_panel(),
            )
        }
        #[cfg(not(target_os = "macos"))]
        {
            !self.is_panel() && self.window.fullscreen().is_some()
        }
    }

    /// Carries out a titlebar action (`Drag` or `DoubleClick`) on the window's live native
    /// target. Adopted macOS panels drag the `NSPanel` directly and ignore `DoubleClick` so
    /// neither `miniaturize:` nor `zoom:` (nor winit's borderless `setStyleMask:` / frame
    /// fallback) can reach winit's hidden source `NSWindow`. Returns `true` when the action was
    /// dispatched (`drag_window()` returned `Ok(())`, a live macOS panel ran `drag_window()`, or
    /// `DoubleClick` executed), or `false` when the OS rejected the grab or the action was
    /// ignored.
    #[doc(hidden)] pub fn titlebar_action(&self, action: crate::runtime::TitlebarAction) -> bool {
        match crate::window::chrome::titlebar_target(action, self.is_panel()) {
            crate::window::chrome::TitlebarTarget::DragPanel => {
                #[cfg(target_os = "macos")]
                {
                    if let Some(panel) = &self.native.panel {
                        // `NSPanel::drag_window` reports whether the frame moved, not whether
                        // AppKit's tracking loop ran and consumed mouse-up; treat a live panel
                        // drag as started.
                        let _ = panel.drag_window();
                        true
                    } else {
                        false
                    }
                }
                #[cfg(not(target_os = "macos"))]
                {
                    false
                }
            }
            crate::window::chrome::TitlebarTarget::DragWindow => {
                self.window.drag_window().is_ok()
            }
            crate::window::chrome::TitlebarTarget::DoubleClickWindow => {
                crate::window::chrome::titlebar_double_click(&self.window);
                true
            }
            crate::window::chrome::TitlebarTarget::Ignore => false,
        }
    }

    /// Carries out a titlebar action while fencing `TitlebarAction::DoubleClick` in `rt`'s press
    /// machine so clicks whose native timestamps precede the end of a blocking toggle (macOS
    /// `NSWindow::zoom:`) are dropped instead of replaying queued drags and zooms. Returns
    /// whether the action started or executed (`false` when the OS rejected `drag_window()` or
    /// the action was ignored).
    #[doc(hidden)] pub fn run_titlebar_action(
        &self,
        rt: &mut crate::runtime::RuntimeCore,
        action: crate::runtime::TitlebarAction,
    ) -> bool {
        let mut started = false;
        rt.run_titlebar_action_with(action, |a| started = self.titlebar_action(a));
        started
    }

    /// Maximizes or restores this window. Adopted macOS panels ignore it.
    #[doc(hidden)] pub fn toggle_maximized(&self) {
        if self.is_panel() {
            return;
        }
        crate::window::chrome::toggle_maximized(&self.window);
    }

    /// Triggers macOS standard window zoom (`performZoom:` / `zoom:`), or toggles maximized state
    /// on other desktop platforms. Adopted macOS panels ignore it.
    #[doc(hidden)] pub fn zoom(&self) -> bool {
        if self.is_panel() {
            return false;
        }
        #[cfg(target_os = "macos")]
        {
            crate::window::chrome::mac::zoom(&self.window)
        }
        #[cfg(not(target_os = "macos"))]
        {
            crate::window::chrome::toggle_maximized(&self.window);
            true
        }
    }

    /// Restores a maximized window before applying an explicit outer frame on non-macOS/non-Win32
    /// desktop platforms.
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    #[doc(hidden)] pub fn unmaximize(&self) {
        if self.is_maximized() {
            self.window.set_maximized(false);
        }
    }

    /// Sets this window's full-screen state (`true` to enter, `false` to exit). Adopted macOS
    /// panels ignore it.
    #[doc(hidden)] pub fn set_full_screen(&self, full_screen: bool) {
        if self.is_panel() {
            return;
        }
        #[cfg(target_os = "windows")]
        let changing = full_screen != self.is_full_screen();
        #[cfg(target_os = "windows")]
        if changing {
            // Cloak with DWM transitions disabled until the resized frame lands so DWM never
            // composes the classic frame, a transition ghost, or a stale-size swap chain.
            self.native
                .cloak
                .hold_transition(&self.window, crate::time::now() + READY_FALLBACK);
        }
        crate::window::chrome::set_full_screen(&self.window, full_screen);
        #[cfg(target_os = "windows")]
        if changing {
            self.request_redraw();
        }
    }

    /// Takes this window full screen or brings it back. Adopted macOS panels ignore it.
    #[doc(hidden)] pub fn toggle_full_screen(&self) {
        #[cfg(target_os = "macos")]
        {
            if let Some(target) = crate::window::chrome::full_screen::toggle_target(
                self.native.full_screen.state(),
                self.is_panel(),
            ) {
                self.set_full_screen(target);
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            if self.is_panel() {
                return;
            }
            self.set_full_screen(!self.is_full_screen());
        }
    }

    /// Starts an interactive OS/compositor window resize from `edge`, returning whether the
    /// platform accepted the resize request. Ignored on macOS and on adopted panels.
    #[doc(hidden)] pub fn drag_resize_window(&self, edge: crate::ResizeEdge) -> bool {
        if self.is_panel() {
            return false;
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.window.drag_resize_window(crate::windows::resize_direction(edge)).is_ok()
        }
        #[cfg(target_os = "macos")]
        {
            let _ = edge;
            false
        }
    }
}
