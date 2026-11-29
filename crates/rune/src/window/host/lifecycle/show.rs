//! Showing, opening, revealing, activating and focusing a window.

use super::*;
use crate::window::DriverBridge;

impl Host {
    pub(in crate::window) fn show(&mut self, event_loop: &ActiveEventLoop) {
        if self.launcher() { self.reveal_launcher(event_loop); return; }
        self.reveal(event_loop, Reveal::Show, None);
    }

    pub(in crate::window) fn open(&mut self, event_loop: &ActiveEventLoop, token: Option<String>) {
        if self.launcher() { self.reveal_launcher(event_loop); return; }
        // The launcher's startup token belongs to the first window only; else a handed-on launch's.
        let token = crate::open_url::instance::handed_token(token.or_else(|| self.startup_token(event_loop)));
        self.reveal(event_loop, Reveal::Open, token);
    }

    /// The window shown, or not, so far: the shown one, and nothing while it's hidden.
    pub(in crate::window) fn shown_win(&self) -> Option<&Win> { self.win.as_ref().filter(|_| self.life.shown()) }

    /// The window as a reveal finds it.
    fn found(&self) -> Found {
        let Some(w) = &self.win else { return Found::Missing };
        let minimized = w.is_minimized_native();
        match self.life {
            Life::Shown { sight } => Found::Shown { covered: sight.covered(), minimized },
            _ => Found::Hidden { minimized },
        }
    }

    /// Brings the window on screen (`Reveal`); a window closed for good stays closed.
    pub(in crate::window) fn reveal(&mut self, event_loop: &ActiveEventLoop, reveal: Reveal, mut token: Option<String>) {
        if self.life.finished() || self.poll_gpu_loss() { return; }
        let mut built = false;
        for effect in reveal.effects(self.found()) {
            match effect {
                RevealEffect::ReadSystem => {
                    let rt = self.app.rt_mut();
                    rt.set_system_accent(crate::system_accent());
                    rt.set_system_scroll_bars_state(crate::platform::scroll_bars::current().with_override(self.args.scroll_bars));
                    crate::input::host_events::refresh_accessibility_preferences(rt);
                }
                RevealEffect::Build => built = self.build_for_show(),
                RevealEffect::ApplyFrame => {
                    if self.take_frame_request(self.frame_secs(crate::time::now()), false) {
                        self.idle = false;
                    }
                }
                RevealEffect::Place => self.apply_placement(event_loop),
                RevealEffect::Create => {
                    let focus = reveal_focus(reveal, self.open_inactive, self.shown, self.no_activate());
                    self.create(event_loop, token.take(), focus);
                    // On macOS a new window becomes key without activating the app, so activate
                    // it like a reopen does. The launch open leaves activation to the platform.
                    #[cfg(target_os = "macos")]
                    if focus && self.started && let Some(w) = self.shown_win() { w.focus(); }
                }
                RevealEffect::OrderIn { focus } => {
                    let focus = focus && !self.no_activate();
                    if let Some(w) = &mut self.win { w.show(focus); }
                    #[cfg(target_os = "windows")]
                    self.sync_window_backdrop(true);
                }
                RevealEffect::Unminimize => if let Some(w) = &self.win && !w.is_panel() { w.window.set_minimized(false) },
                RevealEffect::Settle => {
                    if !built { self.app.rt_mut().settle_all(); }
                    self.idle = true;
                }
                RevealEffect::Shown { live } => {
                    self.life.show();
                    self.app.set_live_visible(live);
                    self.placement_watch.mark_dirty();
                }
                RevealEffect::CancelTimerFrame => self.app.rt_mut().cancel_timer_frame(),
                RevealEffect::Number => if let Some(w) = &self.win {
                    self.native_handle.native.number.store(native_window_number(&w.window).unwrap_or(0), Ordering::Release);
                },
                RevealEffect::Focus => if !self.no_activate() { self.activate(event_loop, token.take()); },
                RevealEffect::Redraw => if let Some(w) = &self.win { w.request_redraw() },
                // No settle, frame, surface configure or acquisition on a cached reveal, unless
                // the refreshed frame left motion running.
                RevealEffect::RedrawIfMoving => if !self.idle && let Some(w) = &self.win { w.request_redraw() },
            }
        }
    }

    /// The first window's startup token (`XDG_ACTIVATION_TOKEN`, `DESKTOP_STARTUP_ID`), which
    /// later windows don't inherit.
    fn startup_token(&self, event_loop: &ActiveEventLoop) -> Option<String> {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if !self.shown {
            use winit::platform::startup_notify::{EventLoopExtStartupNotify, reset_activation_token_env};
            let token = event_loop.read_token_from_env().map(|t| t.into_raw());
            reset_activation_token_env();
            return token;
        }
        let _ = event_loop;
        None
    }

    /// Focuses a shown window; Wayland and X11 use the open's startup token for that, and
    /// Wayland requests an `xdg_activation_v1` token non-blockingly from the latest seat input
    /// serial when no explicit token was supplied.
    fn activate(&mut self, event_loop: &ActiveEventLoop, token: Option<String>) {
        if self.win.is_none() { return; }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if is_wayland(event_loop) {
            self.wayland_activate(token);
            return;
        } else if let Some(token) = token.as_deref()
            && let Some(w) = self.win.as_ref()
            && crate::platform::x11::activation::activate(&w.window, token)
        {
            return;
        }
        let _ = (event_loop, token);
        if let Some(w) = self.win.as_ref() {
            w.focus();
        }
    }

    /// A hidden or released window that fits its content builds what changed while it was
    /// away and takes its new height before it is ordered in (`Runtime::build_for_show`).
    /// Returns whether it built, settled.
    pub(in crate::window) fn build_for_show(&mut self) -> bool {
        if !self.app.build_for_show() { return false; }
        self.clipboard.flush_core(self.app.rt_mut());
        // macOS sets the frame and resizes the surface at once; elsewhere `Resized` brings it.
        self.take_frame_request(0.0, false);
        true
    }

    pub(in crate::window) fn focus(&mut self, event_loop: &ActiveEventLoop) {
        let Some(w) = self.shown_win() else { return };
        if w.is_minimized_native() { w.window.set_minimized(false); }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if is_wayland(event_loop) {
            self.wayland_activate(None);
            return;
        }
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let _ = event_loop;
        if let Some(w) = self.shown_win() {
            w.focus();
        }
    }

    /// Wayland: activates this window with an explicit token, or requests an `xdg_activation_v1`
    /// token non-blockingly using the latest per-seat input serial and requesting `wl_surface`.
    /// Falls back to `request_user_attention(Informational)` when no serial exists or the protocol
    /// is unavailable.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn wayland_activate(&mut self, token: Option<String>) {
        let allow_async = !self.gpu_loss_failed();
        let app_id = crate::windows::effective_app_id(self.app_id.as_deref(), crate::tooling::app_id());
        let Some(w) = self.win.as_mut() else { return };
        let input = if token.is_none() && allow_async {
            crate::platform::wayland::serial::wire::latest_activation_input(&w.window)
        } else {
            None
        };
        let outcome = w.native.activator.request_activation(
            &w.window,
            token,
            input,
            app_id,
            allow_async,
            crate::time::now(),
        );
        if outcome == crate::platform::activation::Outcome::RequestAttention {
            w.window.request_user_attention(Some(winit::window::UserAttentionType::Informational));
        }
    }

    /// Wayland: dispatches any queued `xdg_activation_token_v1.done` event without blocking and
    /// applies the token or timeout fallback.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    pub(in crate::window) fn poll_wayland_activation(&mut self, now: crate::time::Instant) {
        if !self.wayland {
            return;
        }
        if !self.life.shown() || self.life.finished() || self.gpu_loss_failed() {
            self.cancel_wayland_activation();
            return;
        }
        let Some(w) = self.win.as_mut() else { return };
        if w.native.activator.poll(now) == crate::platform::activation::Outcome::RequestAttention {
            w.window.request_user_attention(Some(winit::window::UserAttentionType::Informational));
        }
    }

    /// Wayland: cancels any in-flight self-activation token request when the window hides, closes,
    /// or tears down.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    pub(in crate::window) fn cancel_wayland_activation(&mut self) {
        if let Some(w) = self.win.as_mut() {
            w.native.activator.cancel();
        }
    }
}
