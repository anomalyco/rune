//! Pre-acquire eligibility, post-step unchanged checks, and post-acquire live latching for
//! resting producer-only app wakes (`QuietOrigin::App`) and quiet timer frames
//! (`QuietOrigin::Timer`).

#[cfg(target_os = "macos")]
use super::macos_native_blocking;
use super::{Host, Presented, Win, WindowFrame};
use crate::frame::host_step::StepInfo;
use crate::time::Instant;
use crate::window::DriverBridge;
use crate::window::surface::{PresentedSurface, QuietOrigin, resting_app_runtime_eligible};

/// Whether the current display backend can safely arm `QuietOrigin::App` without coalescing OS
/// `Expose` events into app `RedrawRequested` callbacks. On X11, winit delivers an `Expose`
/// arriving while `Redraw::Asked` through the same `RedrawRequested` event, so `QuietOrigin::App`
/// fails closed.
#[inline]
#[doc(hidden)] pub const fn allows_quiet_app_platform(is_x11: bool) -> bool {
    !is_x11
}

/// Runtime-side pre-acquire guard shared by `WindowFrame::quiet_gate_eligible` (`QuietOrigin::Timer`
/// and `QuietOrigin::App`): declines `Gate::QuietTimer` while scroll coasting is active so timer
/// wakes route straight to `Gate::Draw` instead of paying quiet-step + digest overhead.
#[inline]
#[doc(hidden)] pub fn quiet_gate_runtime_eligible(rt: &crate::runtime::RuntimeCore) -> bool {
    !rt.has_active_scroll_coast()
        && !rt.paint.has_compositor_markers()
        && rt.live_visible()
        && !rt.has_pending_frame_captures()
        && !rt.has_pending_subtree_captures()
        && !rt.has_pending_after_presented()
}

/// Pure surface-geometry and backing-scale agreement check used by
/// [`WindowFrame::quiet_surface_matches_window`] to fail closed when the live window size or
/// backing scale diverges from the configured swapchain or runtime viewport.
#[inline]
#[doc(hidden)] pub fn quiet_surface_matches_geometry(
    minimized: bool,
    inner_size: (u32, u32),
    config_size: (u32, u32),
    surface_ok: bool,
    max_dim: u32,
    window_scale: f32,
    runtime_scale: f32,
) -> bool {
    surface_ok
        && inner_size == config_size
        && super::prepare_window_acquire(minimized, inner_size, config_size, surface_ok, max_dim)
            == super::AcquirePrep::Ready
        && window_scale.is_finite()
        && runtime_scale.is_finite()
        && (window_scale - runtime_scale).abs() <= f32::EPSILON
}

/// Snapshots the live surface identity and pixel-affecting surface state owned by `win`.
#[inline]
#[doc(hidden)] pub fn presented_surface(win: &Win, corners: f32) -> PresentedSurface {
    PresentedSurface {
        swap: win.swap_generation(),
        has_alpha: win.has_offscreen_pass(),
        corners,
    }
}

/// Full post-step `WindowFrame::is_unchanged` predicate including live surface state (swap-chain
/// generation, alpha pass, client-side corner radius), compositor markers, and quiet wake origin.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn quiet_frame_unchanged_with(
    app: &dyn super::super::WindowApp,
    presented: Option<&Presented>,
    config: &rune_gpu::SurfaceConfiguration,
    surface: PresentedSurface,
    renderer_srgb: bool,
    looped: bool,
    animating: bool,
    next_tick: Option<Instant>,
    origin: QuietOrigin,
) -> bool {
    let rt = app.rt();
    let origin_ok = match origin {
        QuietOrigin::Timer => true,
        QuietOrigin::App => !rt.stale() && resting_app_runtime_eligible(rt),
    };
    !looped
        && origin_ok
        && !app.compositor_animating()
        && !app.compositor_draws_own()
        && !rt.paint.has_compositor_markers()
        && !rt.has_uncomposited_retained_frame()
        && renderer_srgb == rt.srgb_blend()
        && presented.is_some_and(|p| p.unchanged_surface(rt, config, surface, animating, next_tick))
}

impl Host {
    /// Whether this host runs on X11 where `Expose` coalesces into `RedrawRequested`.
    #[inline]
    #[doc(hidden)] pub fn is_x11_window(&self) -> bool {
        #[cfg(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        {
            !self.wayland
        }
        #[cfg(not(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )))]
        {
            false
        }
    }

    /// Host-side eligibility proof for arming `TimerFrame::QuietApp` on a resting, producer-only
    /// `WakeEvent::App` invalidation in `Host::drain`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn can_arm_quiet_app_wake(
        &self,
        wake: bool,
        producer_only: bool,
        clean_before: bool,
        untouched_before: bool,
        poll_only: bool,
        urgent: bool,
        no_hold: bool,
        was_shown: bool,
        now: Instant,
    ) -> bool {
        if !allows_quiet_app_platform(self.is_x11_window())
            || !(wake
                && producer_only
                && clean_before
                && untouched_before
                && poll_only
                && !urgent
                && no_hold
                && was_shown)
            || !self.idle
            || !self.life.shown()
            || !self.life.uncovered()
            || self.frame_hold.is_holding()
            || self.is_tracing()
            || self.app_woken.is_pending()
            || self.app.compositor_animating()
            || self.app.compositor_draws_own()
            || self.app.compositor_offscreen_pending()
            || self.window_motion_moving()
            || self.window_motion_pending()
            || self.opacity_moving()
            || !self.after_presented.is_empty()
            || !self.subtree_readbacks.is_empty()
        {
            return false;
        }
        let (Some(w), Some((_, renderer))) = (self.win.as_ref(), self.gpu.as_ref()) else {
            return false;
        };
        #[cfg(target_os = "macos")]
        let redraw_idle = matches!(
            w.redraw.get(),
            crate::window::surface::Redraw::Idle | crate::window::surface::Redraw::Satisfied
        );
        #[cfg(not(target_os = "macos"))]
        let redraw_idle = w.redraw.get() == crate::window::surface::Redraw::Idle;
        let surface = presented_surface(w, self.corner_radius(w));
        #[cfg(target_os = "macos")]
        let native_ok = !macos_native_blocking(
            w.native.prime.presumes(),
            w.native.materials.requires_sync()
                || w.native.native_views.requires_sync()
                || w.native.dot_cycles.requires_sync()
                || w.native.carets.requires_sync(),
        );
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        let native_ok = !w.native.materials.native();
        #[cfg(not(any(
            target_os = "macos",
            all(target_os = "windows", feature = "windows-system-material")
        )))]
        let native_ok = true;
        #[cfg(all(target_os = "windows", feature = "media"))]
        let video_ok = !w.native.video_layers.needs_frame();
        #[cfg(not(all(target_os = "windows", feature = "media")))]
        let video_ok = true;
        #[cfg(target_os = "windows")]
        let video_ok = video_ok && !w.native.under_alpha.opaque_due(now);
        #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
        let resize_ok = !w.has_pending_surface_resize();
        #[cfg(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows")))]
        let resize_ok = true;
        let rt = self.app.rt();
        !w.minimized()
            && w.first_frame.ready()
            && w.rests()
            && w.surface_ok
            && surface.swap != 0
            && w.timer_frame.is_idle()
            && redraw_idle
            && !w.backing_off(now)
            && !w.waits_for_slot()
            && !w.paced()
            && native_ok
            && video_ok
            && resize_ok
            && renderer.srgb_blend() == rt.srgb_blend()
            && !(self.wide_color_depth != rt.wide_color_depth()
                && crate::window::is_wide_color_config(&w.config))
            && !rt.animating
            && !rt.has_immediate_wake_pending()
            && w.presented
                .as_ref()
                .is_some_and(|p| p.matches_surface(surface))
            && resting_app_runtime_eligible(rt)
    }
}

impl WindowFrame<'_> {
    /// Fails closed if the live window extent or backing scale no longer matches the configured
    /// swapchain and runtime scale.
    #[doc(hidden)] pub fn quiet_surface_matches_window(&self, win: &Win) -> bool {
        let Some((gpu, _)) = self.host.gpu.as_ref() else {
            return false;
        };
        let inner = win.window.inner_size();
        let scale = win.window.scale_factor() as f32;
        quiet_surface_matches_geometry(
            win.minimized(),
            (inner.width, inner.height),
            (win.config.width, win.config.height),
            win.surface_ok,
            crate::window::surface::max_surface_dim(Some(gpu)),
            scale,
            self.host.app.rt().window_scale(),
        )
    }

    /// Quiet-path macOS native blocking check: ignores `PresentFlag::live` alone during non-resize
    /// ticks inside a live resize while keeping `PresumeShown`, non-live window transactions, and
    /// any unsettled or mismatched native materials/views/dot-cycles blocking.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn macos_quiet_native_blocking(&self, win: &Win) -> bool {
        let ignore_live_resize = self.state.live_resize && !self.resizing;
        let rt = self.host.app.rt();
        let (draws, scale) = crate::window::shell_hooks::system_material_present_draws(rt);
        let (nv_draws, _) = crate::window::shell_hooks::native_view_present_draws(rt);
        let dc_draws = rt.paint.host_dot_cycles();
        let caret_draws = rt.paint.host_carets();
        let dc_color = crate::platform::macos::dot_cycle::DotCycleColorConfig {
            color_space: self.host.macos_window.color_space,
            wide_color: crate::window::is_wide_color_config(&win.config),
        };
        macos_native_blocking(
            self.state.shown.is_some(),
            win.native
                .materials
                .requires_quiet_sync(draws, scale, ignore_live_resize)
                || win
                    .native
                    .native_views
                    .requires_quiet_sync(nv_draws, scale, ignore_live_resize)
                || win.native.dot_cycles.requires_quiet_sync(
                    dc_draws,
                    scale,
                    dc_color,
                    ignore_live_resize,
                )
                || win.native.carets.requires_quiet_sync(
                    caret_draws,
                    scale,
                    dc_color,
                    ignore_live_resize,
                ),
        )
    }

    /// A quiet result cannot satisfy a native repaint or reveal. X11 can coalesce an
    /// expose into any requested redraw, including a timer wake.
    #[doc(hidden)] pub fn may_skip_native_present(&self, _win: &Win) -> bool {
        #[cfg(target_os = "windows")]
        if _win.native.slot.probing()
            || _win.native.cloak.held()
            || !self.host.life.uncovered()
            || crate::platform::win32::repaint_owed(&_win.window)
        {
            return false;
        }
        !self.host.is_x11_window()
    }

    /// Pre-step gate deciding whether this frame may run `Gate::QuietTimer` (build before acquire).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn quiet_gate_eligible(
        &self,
        quiet_origin: Option<QuietOrigin>,
        hidden: bool,
        live_resize: bool,
        tracing: bool,
        window_frame_pending: bool,
        frame_moving: bool,
        native_blocking: bool,
        app_wake_pending: bool,
        urgent_admitted: bool,
    ) -> bool {
        let Some(origin) = quiet_origin else {
            return false;
        };
        let (Some(l), Some((_, renderer))) = (self.host.win.as_ref(), self.host.gpu.as_ref())
        else {
            return false;
        };
        let rt = self.host.app.rt();
        let base_ok = !hidden
            && !self.resizing
            && (!live_resize || self.quiet_surface_matches_window(l))
            && Presented::is_valid(&l.presented)
            && !self.host.app.compositor_animating()
            && !self.host.app.compositor_draws_own()
            && !tracing
            && !window_frame_pending
            && !frame_moving
            && quiet_gate_runtime_eligible(rt)
            && renderer.srgb_blend() == rt.srgb_blend()
            && !(self.host.wide_color_depth != rt.wide_color_depth()
                && crate::window::is_wide_color_config(&l.config))
            && !native_blocking;
        if !base_ok || !self.may_skip_native_present(l) {
            return false;
        }
        match origin {
            QuietOrigin::Timer => true,
            QuietOrigin::App => {
                let surface = presented_surface(l, self.state.corners);
                #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
                let resize_ok = !l.has_pending_surface_resize();
                #[cfg(not(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows")))]
                let resize_ok = true;
                #[cfg(all(target_os = "windows", feature = "media"))]
                let video_ok = !l.native.video_layers.needs_frame();
                #[cfg(not(all(target_os = "windows", feature = "media")))]
                let video_ok = true;
                l.surface_ok
                    && surface.swap != 0
                    && resize_ok
                    && video_ok
                    && !app_wake_pending
                    && !urgent_admitted
                    && self.host.after_presented.is_empty()
                    && self.host.subtree_readbacks.is_empty()
                    && l.presented
                        .as_ref()
                        .is_some_and(|p| p.matches_surface(surface))
                    && resting_app_runtime_eligible(rt)
            }
        }
    }

    /// Post-step unchanged check for `WindowFrame::is_unchanged`.
    #[doc(hidden)] pub fn quiet_is_unchanged(&self, info: &StepInfo) -> bool {
        let (Some(l), Some((_, renderer))) = (self.host.win.as_ref(), self.host.gpu.as_ref())
        else {
            return false;
        };
        let origin = self.state.quiet_origin.unwrap_or(QuietOrigin::Timer);
        if self.resizing
            || (self.state.live_resize && !self.quiet_surface_matches_window(l))
            || !self.may_skip_native_present(l)
        {
            return false;
        }
        let surface = presented_surface(l, self.state.corners);
        if !l.surface_ok || surface.swap == 0 {
            return false;
        }
        #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
        if l.has_pending_surface_resize() {
            return false;
        }
        #[cfg(all(target_os = "windows", feature = "media"))]
        if l.native.video_layers.needs_frame() {
            return false;
        }
        #[cfg(target_os = "windows")]
        if l.native.under_alpha.opaque_due(self.state.now.unwrap_or_else(crate::time::now)) {
            return false;
        }
        #[cfg(target_os = "macos")]
        if self.macos_quiet_native_blocking(l) {
            return false;
        }
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        if l.native.materials.native() {
            return false;
        }
        let now = self.state.now.unwrap_or_else(crate::time::now);
        #[cfg(target_os = "macos")]
        let next_tick = if self.state.deferred {
            l.native.pacing.as_ref().map(|p| p.tick_after(now))
        } else {
            l.next_tick(now)
        };
        #[cfg(not(target_os = "macos"))]
        let next_tick = l.next_tick(now);
        if self.window_needs_reblend() {
            return false;
        }
        quiet_frame_unchanged_with(
            &*self.host.app,
            l.presented.as_ref(),
            &l.config,
            surface,
            renderer.srgb_blend(),
            self.state.looped.is_some(),
            info.animating,
            next_tick,
            origin,
        )
    }

    /// After a `Gate::QuietTimer` frame detects a change and finishes `acquire()`, latches any
    /// `Live<T>` / `LiveShape` / `Pixels` publication that arrived during the acquire wait into
    /// this frame without re-running `poll()`.
    #[doc(hidden)] pub fn latch_post_acquire_live_if_needed(&mut self, info: &mut StepInfo) {
        if latch_post_acquire_live_core(
            self.state.quiet_step.is_some(),
            &mut self.state.post_acquire_live_checked,
            &mut *self.host.app,
            info,
        ) {
            if let Some(buf) = self.state.looped.take() {
                super::quiet::recycle_loop_patched_scratch(buf);
            }
            self.state.ran_loop_step = false;
        }
    }
}

/// Resets the post-acquire live-latch guard on every successful drawable acquire so a replacement
/// acquire (for example after `ReacquireReason::Reblend` or `ReacquireReason::NativeMaterials`)
/// also latches live publications arriving during its wait.
#[inline]
#[doc(hidden)] pub fn note_post_acquire_ready(checked: &mut bool) {
    *checked = false;
}

/// Shared post-acquire live-latch step used by [`WindowFrame::post_step_check`] and unit tests.
/// Returns `true` when pending live publications were latched into the current frame.
#[doc(hidden)] pub fn latch_post_acquire_live_core(
    quiet_stepped: bool,
    checked: &mut bool,
    app: &mut dyn super::super::WindowApp,
    info: &mut StepInfo,
) -> bool {
    if !quiet_stepped || *checked {
        return false;
    }
    *checked = true;
    if !app.rt().live_pending() {
        return false;
    }
    let more = app.latch_post_acquire_live();
    info.runtime_animating |= more;
    info.animating |= more;
    true
}
