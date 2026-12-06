//! Frame, clock, wake-deadline, viewport and window-state forwarders on `Runtime`.

use super::*;

#[allow(dead_code)]
impl<S: 'static> Runtime<S> {
    /// Advances animation time by `dt` real seconds, runs queued handlers, re-runs the view only
    /// if state changed, steps `Scene`, growth, scroll and reveals, and builds this frame's
    /// instances.
    #[inline(always)]
    pub fn frame(&mut self, dt: f64) -> bool {
        self.drain_headless_handle_updates();
        let out = self.with_scoped_driver(|core, app| core.frame(app, dt));
        self.drain_headless_shared_windows();
        out
    }

    #[inline(always)]
    pub(crate) fn frame_split(&mut self, catch_up: f64, dt: f64) -> bool {
        self.drain_headless_handle_updates();
        let out = self.with_scoped_driver(|core, app| core.frame_split(app, catch_up, dt));
        self.drain_headless_shared_windows();
        out
    }

    #[inline(always)]
    pub(crate) fn hidden_timer_frame(&mut self) {
        self.with_scoped_driver(|core, app| core.hidden_timer_frame(app));
    }

    #[inline(always)]
    pub(crate) fn build_for_show(&mut self) -> bool {
        self.with_scoped_driver(|core, app| core.build_for_show(app))
    }

    #[inline(always)]
    pub(crate) fn hidden_wake(&mut self) -> bool {
        self.with_scoped_driver(|core, app| core.hidden_wake(app))
    }

    #[inline(always)]
    pub(crate) fn covered_wake(&mut self) -> bool {
        self.with_scoped_driver(|core, app| core.covered_wake(app))
    }

    /// Queue a native focus transition. Repeated notifications do not repeat the callback.
    #[inline(always)]
    pub fn window_focus(&mut self, focused: bool) {
        if self.with_scoped_driver(|core, app| core.window_focus(app, focused)) {
            self.sync_headless_primary_focus(focused);
        }
        self.drain_headless_shared_windows();
    }

    /// Whether the last focus notification delivered to this window reported it as focused.
    #[inline(always)]
    pub fn window_focused(&self) -> bool { self.core().host.window_focused == Some(true) }

    #[inline(always)]
    pub(crate) fn keys_lost(&mut self) { self.core_mut().keys_lost(); }

    #[inline(always)]
    pub(crate) fn keys_queued(&self) -> bool { self.core().keys_queued() }

    #[inline(always)]
    pub(crate) fn needs_commit(&self) -> bool { self.core().needs_commit() }

    #[inline(always)]
    pub(crate) fn stale(&self) -> bool { self.core().stale() }

    #[inline(always)]
    pub(crate) fn patch_pending(&self) -> bool { self.core().patch_pending() }

    /// Details of the active panic when this window is currently rendering its panic-recovery
    /// fallback UI (`None` while healthy or when panic recovery is disabled).
    #[inline(always)]
    pub fn panic_report(&self) -> Option<&crate::PanicReport> { self.core().panic_report() }

    /// Clears this window's panicked state so the next frame rebuilds its normal view from a
    /// fresh memo cache (same as [`Tx::recover_panic`]).
    #[inline(always)]
    pub fn recover_panic(&mut self) { self.core_mut().recover_panic(); }

    /// Custom element shaders emitted for the current frame's `instances`.
    #[inline(always)]
    pub(crate) fn element_shaders(&self) -> &[crate::render::ElementShaderDraw] { self.core().element_shaders() }

    /// Marks app state changed outside a handler (the next frame re-runs the view).
    #[inline(always)]
    pub fn invalidate(&mut self) {
        self.core_mut().invalidate();
        if let Some(shared) = self.hooks.shared_windows.as_deref_mut() {
            shared.note_mutated();
        }
    }

    /// Lands every track before the next frame: growth, reveals and follow-the-end.
    #[inline(always)]
    pub fn settle_all(&mut self) { self.core_mut().settle_all(); }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn settle_reveal(&mut self) { self.core_mut().settle_reveal(); }

    #[inline(always)]
    pub(crate) fn ignore_minimize(&mut self, what: &str) { self.core_mut().ignore_minimize(what); }

    #[inline(always)]
    pub(crate) fn take_user_close_request(&mut self) -> bool { self.core_mut().take_user_close_request() }

    #[inline(always)]
    pub(crate) fn minimize_step(&mut self, event: crate::window::MinimizeEvent) -> bool { self.core_mut().minimize_step(event) }

    #[inline(always)]
    pub(crate) fn schedule_pending_wakes(&mut self) { self.core_mut().schedule_pending_wakes(); }

    /// Next requested wake on the unscaled app clock. None lets the shell sleep indefinitely.
    #[inline(always)]
    pub fn wake_deadline(&self) -> Option<f64> { self.core().wake_deadline() }

    /// The native window or overlay's frame counts; `None` headless.
    #[inline(always)]
    pub fn surface_stats(&self) -> Option<crate::SurfaceStats> { self.core().surface_stats() }

    #[cfg(any(test, feature = "frame-profile"))]
    #[inline(always)]
    pub(crate) fn polled_at(&self) -> f64 { self.core().polled_at() }

    #[cfg(feature = "frame-profile")]
    #[inline(always)]
    pub(crate) fn poll_wake_deadline(&self) -> Option<f64> { self.core().poll_wake_deadline() }

    #[cfg(feature = "frame-profile")]
    #[inline(always)]
    pub(crate) fn motion_wake_deadline(&self) -> Option<f64> { self.core().motion_wake_deadline() }

    #[inline(always)]
    pub fn tracing(&self) -> bool { self.core().tracing() }

    /// A scalar from the actual draw path (e.g. `shell.width`).
    #[inline(always)]
    pub fn trace_channel(&mut self, name: &'static str, kind: &'static str, value: f32) {
        self.core_mut().trace_channel(name, kind, value);
    }

    /// Queues an app marker once for each attached writer. Formatting is skipped when off.
    #[inline(always)]
    pub fn trace_event(&mut self, event: impl std::fmt::Display) {
        self.core_mut().trace_event_dyn(&event);
    }

    #[cfg(feature = "frame-profile")]
    #[inline(always)]
    pub(crate) fn fp_loops(&self) -> Vec<String> { self.core().fp_loops() }

    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    #[inline(always)]
    pub(crate) fn loops_shown(&self) -> bool { self.core().loops_shown() }

    /// The window's size in its points and its scale.
    #[inline(always)]
    pub fn set_viewport(&mut self, viewport: (f32, f32), scale: f32) {
        self.core_mut().set_viewport(viewport, scale);
    }

    #[inline(always)]
    pub(crate) fn step_viewport(&mut self, viewport: (f32, f32), scale: f32) {
        self.core_mut().step_viewport(viewport, scale);
    }

    /// The view's UI zoom from the last commit (`Cx::zoom`), 1 when unzoomed.
    #[inline(always)]
    pub fn zoom(&self) -> f32 { self.core().host.zoom() }

    /// The window's size in its own points, before the view's zoom.
    #[inline(always)]
    pub fn window_viewport(&self) -> (f32, f32) { self.core().host.window_viewport() }

    /// The window's scale, before the view's zoom.
    #[inline(always)]
    pub fn window_scale(&self) -> f32 { self.core().host.window_scale() }

    /// Physical pixels per view point: what a host divides physical pointer coordinates by.
    #[inline(always)]
    pub fn input_scale(&self) -> f32 { self.core().input_scale() }

    /// A rect `[x, y, w, h]` from view points to window points.
    #[inline(always)]
    pub fn to_window(&self, r: [f32; 4]) -> [f32; 4] { self.core().host.to_window(r) }

    /// The root's natural height at the current width, in window points.
    #[inline(always)]
    pub fn content_height(&mut self) -> f32 {
        self.with_scoped_driver(|core, app| core.content_height(app))
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn measure_content(&mut self) -> (f32, f32) {
        self.with_scoped_driver(|core, app| core.measure_content(app))
    }

    /// The window's content top-left in global screen points (y down from the primary display's
    /// top-left), defaulting to `(0.0, 0.0)` until set by a host or
    /// [`set_window_origin`](Self::set_window_origin).
    #[inline(always)]
    pub fn window_origin(&self) -> (f32, f32) { self.core().host.window_origin() }

    /// Tells the runtime that the host's window content moved to `origin`, its top-left in global
    /// screen points (y down from the primary display's top-left; negative coordinates are valid
    /// for displays positioned left of or above the primary display).
    ///
    /// Called by native hosts when a window opens or moves, and by headless tests exercising
    /// [`El::on_screen_layout`](crate::El::on_screen_layout). Reopens layout feedback and queues
    /// `on_screen_layout` callbacks for laid-out elements whose screen rect moved past half a
    /// point (delivered on the next [`frame`](Self::frame), coalescing repeated moves before a
    /// frame to the latest origin). Returns `true` when at least one callback was queued, so a
    /// host knows to draw a frame. Unchanged or non-finite coordinates are ignored and return
    /// `false`.
    ///
    /// This updates only the logical screen-point origin reported to `El::on_screen_layout`; call
    /// [`set_window_pixels`](Self::set_window_pixels) as well when a test also reads physical
    /// desktop-pixel coordinates such as [`Drag::screen_point`](crate::Drag::screen_point).
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, el};
    /// # fn view(_: &Option<[f32; 4]>, _: &mut Cx<Option<[f32; 4]>>) -> El {
    /// #     el().key("root").w_full().h_full()
    /// #         .on_screen_layout(|s: &mut Option<[f32; 4]>, r| *s = Some(r))
    /// # }
    /// let mut rt = Runtime::new(None, view, (200.0, 100.0), Env::new(true, 1.0));
    /// assert_eq!(rt.window_origin(), (0.0, 0.0));
    /// rt.frame(0.0);
    /// rt.frame(0.0);
    /// assert_eq!(rt.state, Some([0.0, 0.0, 200.0, 100.0]));
    ///
    /// assert!(rt.set_window_origin((320.0, -140.0)));
    /// assert_eq!(rt.window_origin(), (320.0, -140.0));
    /// rt.frame(0.0);
    /// assert_eq!(rt.state, Some([320.0, -140.0, 200.0, 100.0]));
    /// ```
    #[inline(always)]
    pub fn set_window_origin(&mut self, origin: (f32, f32)) -> bool {
        self.core_mut().set_window_origin(origin)
    }
}
