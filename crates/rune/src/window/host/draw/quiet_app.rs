//! Pre-acquire eligibility and post-step unchanged checks for resting producer-only app wakes
//! (`QuietOrigin::App`) and quiet timer frames (`QuietOrigin::Timer`).

#[cfg(target_os = "macos")]
use super::macos_native_blocking;
use super::{Host, Presented};
use crate::time::Instant;

/// Full post-step `WindowFrame::is_unchanged` predicate including live surface state (swap-chain
/// generation, alpha pass, client-side corner radius) and quiet wake origin.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn quiet_frame_unchanged_with(
    app: &dyn super::super::WindowApp,
    presented: Option<&Presented>,
    config: &wgpu::SurfaceConfiguration,
    surface: crate::window::surface::PresentedSurface,
    renderer_srgb: bool,
    looped: bool,
    animating: bool,
    next_tick: Option<Instant>,
    origin: crate::window::surface::QuietOrigin,
) -> bool {
    let rt = app.rt();
    let origin_ok = match origin {
        crate::window::surface::QuietOrigin::Timer => true,
        crate::window::surface::QuietOrigin::App => {
            !rt.stale() && crate::window::surface::resting_app_runtime_eligible(rt)
        }
    };
    !looped
        && origin_ok
        && !app.compositor_animating()
        && !app.compositor_draws_own()
        && !rt.has_uncomposited_retained_frame()
        && renderer_srgb == rt.srgb_blend()
        && presented.is_some_and(|p| p.unchanged_surface(rt, config, surface, animating, next_tick))
}

impl Host {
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
        if !(wake && producer_only && clean_before && untouched_before && poll_only && !urgent && no_hold && was_shown)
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
        let swap = w.surface.as_ref().map_or(0, crate::window::surface::configure::generation);
        let surface = crate::window::surface::PresentedSurface {
            swap,
            has_alpha: w.alpha.is_some(),
            corners: self.corner_radius(w),
        };
        #[cfg(target_os = "macos")]
        let native_ok = !macos_native_blocking(
            w.native.prime.presumes(),
            w.native.materials.requires_sync() || w.native.native_views.requires_sync() || w.native.dot_cycles.requires_sync(),
        );
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        let native_ok = !w.native.materials.native();
        #[cfg(not(any(target_os = "macos", all(target_os = "windows", feature = "windows-system-material"))))]
        let native_ok = true;
        #[cfg(target_os = "windows")]
        let video_ok = !w.native.video_layers.needs_frame();
        #[cfg(not(target_os = "windows"))]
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
            && swap != 0
            && w.timer_frame.is_idle()
            && redraw_idle
            && !w.backing_off(now)
            && !w.waits_for_slot()
            && !w.paced()
            && native_ok
            && video_ok
            && resize_ok
            && renderer.srgb_blend() == rt.srgb_blend()
            && !rt.animating
            && !rt.has_immediate_wake_pending()
            && w.presented.as_ref().is_some_and(|p| p.matches_surface(surface))
            && crate::window::surface::resting_app_runtime_eligible(rt)
    }
}