//! Native host orchestration for whole-window opacity (`Tx::set_window_opacity`,
//! `WindowHandle::set_opacity`, and `WindowHandle::bind_opacity`).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::Host;
use super::stepping::FrameMove;
use crate::time::Instant;
use crate::window::opacity::{OpacityRequest, should_land_opacity_on_occlude};

const PLATFORM_SUPPORTS_OPACITY: bool = cfg!(any(target_os = "macos", target_os = "windows"));

pub(super) trait OpacitySeam {
    fn set_cursor_hittest(&mut self, hittest: bool);
    fn set_native_alpha(&mut self, alpha: f32, keep_layered: bool);
}

/// Applies `opacity` via `seam`, toggling `set_cursor_hittest` only on `0.0` <-> `> 0.0` crossings.
pub(super) fn apply_opacity_with(opacity: f32, click_through: bool, concealed: bool, allow_visual: bool, zero_hittest: &mut bool, seam: &mut impl OpacitySeam) {
    let is_zero = opacity <= 0.0;
    if is_zero != *zero_hittest {
        *zero_hittest = is_zero;
        seam.set_cursor_hittest(!click_through && !concealed && !is_zero);
    }
    if allow_visual {
        seam.set_native_alpha(opacity, click_through || concealed || is_zero);
    }
}

struct NativeOpacitySeam<'a> { handle: &'a crate::WindowHandle, window: &'a winit::window::Window }

impl OpacitySeam for NativeOpacitySeam<'_> {
    fn set_cursor_hittest(&mut self, hittest: bool) {
        if self.window.set_cursor_hittest(hittest).is_ok() {
            self.handle.reapply_win32_styles_base(self.window);
        }
    }
    fn set_native_alpha(&mut self, alpha: f32, keep_layered: bool) {
        #[cfg(target_os = "macos")]
        { let _ = keep_layered; let _ok = crate::platform::macos::set_alpha(self.window, f64::from(alpha)); }
        #[cfg(target_os = "windows")]
        {
            let was = self.handle.native.opacity_layered.load(Ordering::Acquire);
            let next = crate::platform::win32::opacity::apply_window_opacity(self.window, alpha, was, keep_layered);
            self.handle.native.opacity_layered.store(next, Ordering::Release);
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let _ = (alpha, keep_layered);
    }
}

#[inline] pub(super) fn motion_moving(frame_move: &Option<FrameMove>, opacity: &crate::window::opacity::WindowOpacity) -> bool { FrameMove::moving(frame_move) || opacity.is_animating() }
#[inline] pub(super) fn motion_pending(rt: &crate::runtime::RuntimeCore, opacity: &crate::window::opacity::WindowOpacity) -> bool { rt.host.window_frame.is_some() || rt.host.window_opacity.is_some() || opacity.has_pending_live() }

impl Host {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    #[inline] pub(in crate::window) fn opacity_moving(&self) -> bool { self.opacity.is_animating() }
    #[inline] pub(in crate::window) fn window_motion_moving(&self) -> bool { motion_moving(&self.frame_move, &self.opacity) }
    #[inline] pub(in crate::window) fn window_motion_pending(&self) -> bool { motion_pending(self.app.rt(), &self.opacity) }
    #[inline] pub(in crate::window) fn sync_opacity_wake_visible(&self, shown: bool) { self.opacity.set_wake_visible(shown); }
    fn can_animate_opacity(&self) -> bool {
        PLATFORM_SUPPORTS_OPACITY && self.shown_win().is_some_and(|w| !w.minimized() && (!self.life.covered() || self.opacity.is_zero_alpha()))
    }
    pub(in crate::window) fn take_opacity_request(&mut self, start: f64, painting: bool) {
        let rt = self.app.rt_mut();
        let (request, reduced) = (rt.host.window_opacity.take(), rt.reduced_motion);
        let Some(request) = request else { return };
        self.opacity.set(request, start, reduced, painting && PLATFORM_SUPPORTS_OPACITY);
        if self.opacity.take_native_dirty() { self.flush_window_opacity(); }
    }
    pub(in crate::window) fn step_opacity(&mut self, now: f64, painting: bool) {
        self.take_opacity_request(now, painting);
        let reduced = self.app.rt().reduced_motion;
        if self.opacity.step(now, reduced, painting && PLATFORM_SUPPORTS_OPACITY).is_some() {
            self.flush_window_opacity();
        }
    }
    pub(in crate::window) fn land_opacity(&mut self) {
        if self.opacity.land().is_some() { self.flush_window_opacity(); }
    }
    pub(in crate::window) fn land_opacity_if_occluded(&mut self) {
        if should_land_opacity_on_occlude(self.opacity.current(), self.opacity.target(), self.opacity.is_animating()) {
            self.land_opacity();
        }
    }

    /// Latches post-commit frame and opacity requests on one shared spring start timestamp.
    pub(in crate::window) fn latch_post_frame_requests(&mut self, frame_time: Instant) {
        let has_frame = cfg!(target_os = "macos") && self.app.rt().host.window_frame.is_some();
        let has_opacity = self.app.rt().host.window_opacity.is_some();
        if !has_frame && !has_opacity { return; }
        let shown = if has_frame && self.app.rt_mut().host.fit.take_held() { 0.0 } else { crate::frame::clock::RESUME_STEP };
        let start = self.frame_secs(frame_time) - shown;
        #[cfg(target_os = "macos")]
        if has_frame { self.take_frame_request(start, true); }
        if has_opacity { self.take_opacity_request(start, true); }
    }
    pub(in crate::window) fn apply_tx_window_opacity(&mut self) {
        let Some(req) = self.app.rt().host.window_opacity else { return };
        if req.spring.is_some() && !self.app.rt().reduced_motion && self.can_animate_opacity() {
            self.wake_for_opacity(req.target);
        } else {
            self.take_opacity_request(self.frame_secs(crate::time::now()), false);
        }
    }
    pub(in crate::window) fn queue_opacity_request(&mut self, request: OpacityRequest) {
        let reduced = self.app.rt().reduced_motion;
        let resolved = OpacityRequest::new(request.target, request.spring.filter(|_| !reduced));
        if resolved.spring.is_some() && self.can_animate_opacity() {
            self.app.rt_mut().host.window_opacity = Some(resolved);
            self.wake_for_opacity(resolved.target);
        } else {
            self.set_window_opacity_immediate(resolved);
        }
    }
    pub(in crate::window) fn set_window_opacity_immediate(&mut self, request: OpacityRequest) {
        self.app.rt_mut().host.window_opacity = None;
        let now = self.frame_secs(crate::time::now());
        self.opacity.set(OpacityRequest::new(request.target, None), now, true, false);
        if self.opacity.take_native_dirty() { self.flush_window_opacity(); }
    }
    pub(in crate::window) fn bind_window_opacity(&mut self, bound: crate::live::Bound) {
        self.app.rt_mut().host.window_opacity = None;
        let handle = self.native_handle.clone();
        let wake = crate::live::Wake::new(Arc::new(move || handle.send(crate::window::WakeEvent::Live)));
        wake.visible(self.life.shown());
        let (now, reduced, animate) = (self.frame_secs(crate::time::now()), self.app.rt().reduced_motion, self.can_animate_opacity());
        self.opacity.bind(bound, now, reduced, animate, Some(wake));
        if self.opacity.take_native_dirty() { self.flush_window_opacity(); }
        if self.opacity.is_animating() && self.shown_win().is_some() {
            self.reset_frame_hold();
            if let Some(w) = self.shown_win() { w.request_redraw(); }
        }
    }
    pub(in crate::window) fn handle_opacity_live_wake(&mut self) -> bool {
        if !self.opacity.take_wake() || !self.life.shown() { return false; }
        if self.opacity.is_zero_alpha() && self.life.covered() { self.nudge_macos_zero_alpha(1.0); }
        self.life.uncovered() || self.opacity.is_zero_alpha()
    }
    pub(in crate::window) fn sync_window_opacity_on_create(&mut self) {
        self.opacity_zero_hittest = false;
        #[cfg(target_os = "windows")]
        self.native_handle.native.opacity_layered.store(false, Ordering::Release);
        if self.opacity.is_touched() { self.opacity.mark_native_dirty(); self.flush_window_opacity(); }
    }
    pub(in crate::window) fn sync_window_opacity_on_show(&mut self) {
        self.sync_opacity_wake_visible(true);
        if self.opacity.is_touched() { self.opacity.mark_native_dirty(); self.flush_window_opacity(); }
    }
    #[cfg(target_os = "windows")]
    pub(in crate::window) fn reapply_win32_opacity(&self) {
        if self.opacity.is_touched() && let Some(w) = &self.win { self.native_handle.reapply_win32_opacity(&w.window); }
    }
    fn wake_for_opacity(&mut self, target: f32) {
        self.nudge_macos_zero_alpha(target);
        self.reset_frame_hold();
        if let Some(w) = self.shown_win() { w.request_redraw(); }
    }
    fn nudge_macos_zero_alpha(&self, target: f32) {
        #[cfg(target_os = "macos")]
        if self.opacity.is_zero_alpha() && target > 0.0 && self.life.covered()
            && !self.native_handle.native.concealed.load(Ordering::Acquire)
            && (!self.launcher() || self.life.shown())
            && let Some(w) = &self.win
        {
            let _ok = crate::platform::macos::set_alpha(&w.window, f64::from(crate::window::opacity::OPACITY_WAKE_FLOOR));
        }
        #[cfg(not(target_os = "macos"))] let _ = target;
    }
    pub(in crate::window) fn flush_window_opacity(&mut self) {
        let opacity = self.opacity.current();
        self.native_handle.set_opacity_state(opacity);
        let Some(w) = &self.win else { return };
        let concealed = self.native_handle.native.concealed.load(Ordering::Acquire);
        let click_through = self.native_handle.native.click_through.load(Ordering::Acquire);
        let allow_visual = !cfg!(target_os = "macos") || (!concealed && (!self.launcher() || self.life.shown()));
        let mut seam = NativeOpacitySeam { handle: &self.native_handle, window: &w.window };
        apply_opacity_with(opacity, click_through, concealed, allow_visual, &mut self.opacity_zero_hittest, &mut seam);
    }
}

#[cfg(test)]
#[path = "opacity_tests.rs"]
mod tests;