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
pub(in crate::window) const fn allows_quiet_app_platform(is_x11: bool) -> bool {
    !is_x11
}

/// Snapshots the live surface identity and pixel-affecting surface state owned by `win`.
#[inline]
pub(super) fn presented_surface(win: &Win, corners: f32) -> PresentedSurface {
    PresentedSurface {
        swap: win.swap_generation(),
        has_alpha: win.alpha.is_some(),
        corners,
    }
}

/// Full post-step `WindowFrame::is_unchanged` predicate including live surface state (swap-chain
/// generation, alpha pass, client-side corner radius), compositor markers, and quiet wake origin.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn quiet_frame_unchanged_with(
    app: &dyn super::super::WindowApp,
    presented: Option<&Presented>,
    config: &wgpu::SurfaceConfiguration,
    surface: PresentedSurface,
    renderer_srgb: bool,
    looped: bool,
    animating: bool,
    next_tick: Option<Instant>,
    origin: QuietOrigin,
) -> bool {
    quiet_frame_unchanged_with_layered(
        app,
        presented,
        config,
        surface,
        renderer_srgb,
        looped,
        animating,
        next_tick,
        origin,
        |_| false,
    )
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn quiet_frame_unchanged_with_layered(
    app: &dyn super::super::WindowApp,
    presented: Option<&Presented>,
    config: &wgpu::SurfaceConfiguration,
    surface: PresentedSurface,
    renderer_srgb: bool,
    looped: bool,
    animating: bool,
    next_tick: Option<Instant>,
    origin: QuietOrigin,
    is_layered: impl Fn(usize) -> bool,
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
        && presented.is_some_and(|p| {
            p.unchanged_surface_with_layered(rt, config, surface, animating, next_tick, is_layered)
        })
}

impl Host {
    /// Whether this host runs on X11 where `Expose` coalesces into `RedrawRequested`.
    #[inline]
    pub(in crate::window::host) fn is_x11_window(&self) -> bool {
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
    pub(in crate::window::host) fn can_arm_quiet_app_wake(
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
        let native_ok = {
            #[cfg(feature = "media")]
            let video_sync = w.native.video_layers.requires_sync();
            #[cfg(not(feature = "media"))]
            let video_sync = false;
            !macos_native_blocking(
                w.native.prime.presumes(),
                w.native.materials.requires_sync()
                    || w.native.native_views.requires_sync()
                    || w.native.dot_cycles.requires_sync()
                    || video_sync,
            )
        };
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        let native_ok = !w.native.materials.native();
        #[cfg(not(any(
            target_os = "macos",
            all(target_os = "windows", feature = "windows-system-material")
        )))]
        let native_ok = true;
        #[cfg(all(any(target_os = "windows", target_os = "macos"), feature = "media"))]
        let video_ok = !w.native.video_layers.needs_frame();
        #[cfg(not(all(any(target_os = "windows", target_os = "macos"), feature = "media")))]
        let video_ok = true;
        #[cfg(x11)]
        let resize_ok = !w.has_pending_surface_resize();
        #[cfg(not(x11))]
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
    /// A quiet result cannot satisfy a native repaint or reveal. X11 can coalesce an
    /// expose into any requested redraw, including a timer wake.
    pub(super) fn may_skip_native_present(&self, _win: &Win) -> bool {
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
    pub(super) fn quiet_gate_eligible(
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
            && !live_resize
            && Presented::is_valid(&l.presented)
            && !self.host.app.compositor_animating()
            && !self.host.app.compositor_draws_own()
            && !rt.paint.has_compositor_markers()
            && !tracing
            && rt.live_visible()
            && !window_frame_pending
            && !frame_moving
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_subtree_captures()
            && !rt.has_pending_after_presented()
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
                #[cfg(x11)]
                let resize_ok = !l.has_pending_surface_resize();
                #[cfg(not(x11))]
                let resize_ok = true;
                #[cfg(all(any(target_os = "windows", target_os = "macos"), feature = "media"))]
                let video_ok = !l.native.video_layers.needs_frame();
                #[cfg(not(all(any(target_os = "windows", target_os = "macos"), feature = "media")))]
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
    pub(super) fn quiet_is_unchanged(&mut self, info: &StepInfo) -> bool {
        let Some((_, renderer)) = self.host.gpu.as_ref() else {
            return false;
        };
        let renderer_srgb = renderer.srgb_blend();
        let origin = self.state.quiet_origin.unwrap_or(QuietOrigin::Timer);
        let Some(l) = self.host.win.as_ref() else {
            return false;
        };
        if !self.may_skip_native_present(l) {
            return false;
        }
        let surface = presented_surface(l, self.state.corners);
        if !l.surface_ok || surface.swap == 0 {
            return false;
        }
        #[cfg(x11)]
        if l.has_pending_surface_resize() {
            return false;
        }
        #[cfg(all(any(target_os = "windows", target_os = "macos"), feature = "media"))]
        if l.native.video_layers.needs_frame() {
            return false;
        }
        #[cfg(target_os = "macos")]
        {
            #[cfg(feature = "media")]
            let video_sync = l.native.video_layers.requires_sync();
            #[cfg(not(feature = "media"))]
            let video_sync = false;
            if macos_native_blocking(
                self.state.shown.is_some(),
                l.native.materials.requires_sync()
                    || l.native.native_views.requires_sync()
                    || l.native.dot_cycles.requires_sync()
                    || video_sync,
            ) {
                return false;
            }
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
        if self.host.wide_color_depth != self.host.app.rt().wide_color_depth()
            && crate::window::is_wide_color_config(&l.config)
        {
            return false;
        }
        let unchanged = quiet_frame_unchanged_with_layered(
            &*self.host.app,
            l.presented.as_ref(),
            &l.config,
            surface,
            renderer_srgb,
            self.state.looped.is_some(),
            info.animating,
            next_tick,
            origin,
            |key| {
                #[cfg(all(target_os = "macos", feature = "media"))]
                {
                    l.native.video_layers.is_layered(key)
                }
                #[cfg(not(all(target_os = "macos", feature = "media")))]
                {
                    let _ = key;
                    false
                }
            },
        );
        if !unchanged {
            return false;
        }
        #[cfg(all(target_os = "macos", feature = "media"))]
        {
            return self.try_macos_video_fast_update();
        }
        #[cfg(not(all(target_os = "macos", feature = "media")))]
        true
    }

    /// After a `Gate::QuietTimer` frame detects a change and finishes `acquire()`, latches any
    /// `Live<T>` / `LiveShape` / `Pixels` publication that arrived during the acquire wait into
    /// this frame without re-running `poll()`.
    pub(super) fn latch_post_acquire_live_if_needed(&mut self, info: &mut StepInfo) {
        if latch_post_acquire_live_core(
            self.state.quiet_step.is_some(),
            &mut self.state.post_acquire_live_checked,
            &mut *self.host.app,
            info,
        ) {
            self.state.looped = None;
            self.state.ran_loop_step = false;
        }
    }
}

/// Resets the post-acquire live-latch guard on every successful drawable acquire so a replacement
/// acquire (for example after `ReacquireReason::Reblend` or `ReacquireReason::NativeMaterials`)
/// also latches live publications arriving during its wait.
#[inline]
pub(super) fn note_post_acquire_ready(checked: &mut bool) {
    *checked = false;
}

/// Shared post-acquire live-latch step used by [`WindowFrame::post_step_check`] and unit tests.
/// Returns `true` when pending live publications were latched into the current frame.
pub(super) fn latch_post_acquire_live_core(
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
