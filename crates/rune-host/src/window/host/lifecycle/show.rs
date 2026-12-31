//! Showing, opening, revealing, activating and focusing a window.

use super::*;
use crate::window::DriverBridge;

/// Whether a live native window in `life` should receive an OS user-attention call.
///
/// Starting attention (`Some(_)`) requires `Life::Shown` (including minimized and occluded
/// windows). Clearing (`None`) also runs on `Life::Hidden` while the native window is still alive
/// so stale OS urgency hints (e.g. X11 `WM_HINTS.urgent`) can be cleared.
#[doc(hidden)] pub const fn flash_applies_in_life(
    life: Life,
    attention: Option<crate::window::Attention>,
) -> bool {
    match life {
        Life::Shown { .. } => true,
        Life::Hidden { .. } => attention.is_none(),
        Life::Unopened | Life::Finished => false,
    }
}

/// Resolves the activation token for an open with precedence:
/// explicit token > process startup environment token > handed-on single-instance token.
#[doc(hidden)] pub fn resolve_open_token(
    explicit: Option<String>,
    env: Option<String>,
    handed: impl FnOnce() -> Option<String>,
) -> Option<String> {
    explicit
        .filter(|t| !t.is_empty())
        .or_else(|| env.filter(|t| !t.is_empty()))
        .or_else(handed)
}

/// Takes a pre-queued activation token from `AppHandle::activate` or `WindowHandle::activate`
/// when `Host::resume` is about to create the window visibly. Leaves queued requests intact when
/// the window creates hidden (`!visible`) so `drain()` or `user_event()` maps and activates it.
#[doc(hidden)] pub fn take_startup_activation_token_from(
    visible: bool,
    shared: &crate::app::SharedCore,
    handle: &crate::window::WindowHandle,
) -> Option<String> {
    if !visible {
        return None;
    }
    let app_token = shared.take_activation_token();
    let handle_token = handle.take_startup_token();
    handle_token.or(app_token)
}

impl Host {
    #[doc(hidden)] pub fn take_startup_activation_token(&self) -> Option<String> {
        take_startup_activation_token_from(self.options.visible, &self.shared, &self.native_handle)
    }

    #[doc(hidden)] pub fn show(&mut self, event_loop: &ActiveEventLoop) {
        if self.retired_app_owner { return; }
        if let Some(t) = self.gpu_telemetry.as_deref_mut() { t.invalidate_gpu_meta(); }
        if self.launcher() { self.reveal_launcher(event_loop); return; }
        self.reveal(event_loop, Reveal::Show, None);
    }

    #[doc(hidden)] pub fn open(&mut self, event_loop: &ActiveEventLoop, token: Option<String>) {
        if self.retired_app_owner { return; }
        if let Some(t) = self.gpu_telemetry.as_deref_mut() { t.invalidate_gpu_meta(); }
        if self.launcher() { self.reveal_launcher(event_loop); return; }
        // Always read and clear the process's initial startup token env on the first window so
        // child processes and later windows never inherit it, while letting an explicit token win.
        let env_token = self.startup_token(event_loop);
        let token = resolve_open_token(token, env_token, || crate::window::shell_hooks::instance_handed_token(None));
        self.reveal(event_loop, Reveal::Open, token);
    }

    /// The window shown, or not, so far: the shown one, and nothing while it's hidden.
    #[doc(hidden)] pub fn shown_win(&self) -> Option<&Win> { self.win.as_ref().filter(|_| self.life.shown()) }

    /// Marks the currently shown window active (clearing `idle` and any cached resting snapshot),
    /// non-quiet and touched, drops any active frame hold, and requests a redraw.
    #[doc(hidden)] pub fn request_active_redraw(&mut self) {
        if !self.life.shown() || self.win.is_none() {
            return;
        }
        self.reset_frame_hold();
        self.idle = false;
        if let Some(w) = self.win.as_mut() {
            crate::window::Presented::invalidate(&mut w.presented);
            w.timer_frame.no_longer_quiet();
            w.loop_frame.touched();
            w.request_redraw();
        }
    }

    /// The window as a reveal finds it.
    fn found(&self) -> Found {
        let Some(w) = &self.win else { return Found::Missing };
        found_for_window(self.life, w.is_minimized_native(), w.is_visible_native(), self.wayland)
    }

    /// Brings the window on screen (`Reveal`); a window closed for good stays closed.
    #[doc(hidden)] pub fn reveal(&mut self, event_loop: &ActiveEventLoop, reveal: Reveal, mut token: Option<String>) {
        if self.life.finished() || self.poll_gpu_loss() { return; }
        self.native_handle.clear_vanish_snapshot();
        #[cfg(target_os = "macos")]
        { self.pending_fullscreen_release = false; }
        let mut built = false;
        #[cfg(target_os = "macos")]
        let (mut ordered_in, mut restored_hidden) = (false, false);
        #[cfg(target_os = "windows")]
        let mut restore_maximized = false;
        #[cfg(not(target_os = "windows"))]
        let restore_maximized = false;
        for effect in reveal.effects(self.found()) {
            match effect {
                RevealEffect::ReadSystem => {
                    let rt = self.app.rt_mut();
                    let accent_dark = crate::platform::accent::initial_dark(self.args.theme.as_deref());
                    rt.set_system_accent(crate::platform::accent::reread_for_scheme(self.color_scheme, accent_dark));
                    rt.set_system_scroll_bars_state(crate::platform::scroll_bars::reread().with_override(self.args.scroll_bars));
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
                    #[cfg(target_os = "windows")]
                    if reveal == Reveal::Open && let Some(w) = &self.win {
                        restore_maximized = crate::platform::win32::is_minimized_from_maximized(&w.window);
                    }
                    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                    if !self.wayland
                        && self.linux_window.skip_taskbar
                        && let Some(w) = &self.win
                    {
                        let level = if self.options.always_on_top {
                            winit::window::WindowLevel::AlwaysOnTop
                        } else {
                            winit::window::WindowLevel::Normal
                        };
                        crate::platform::x11::skip_taskbar::apply_before_remap(&w.window, true, level);
                    }
                    #[cfg(target_os = "macos")]
                    {
                        if let Some(w) = &self.win {
                            ordered_in |= !self.life.shown() || !w.is_visible_native();
                            restored_hidden |= w.native.hidden_drawable == crate::window::surface::HiddenDrawable::Shrunk;
                        }
                        restored_hidden |= self.note_hidden_surface_shown();
                        self.sync_macos_panel_input();
                    }
                    if let Some(w) = &mut self.win { w.show(focus); }
                    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                    if !self.wayland
                        && self.linux_window.skip_taskbar
                        && self.options.always_on_top
                        && let Some(w) = &self.win
                    {
                        w.window.set_window_level(winit::window::WindowLevel::AlwaysOnTop);
                    }
                    #[cfg(target_os = "windows")]
                    if let Some(w) = &self.win {
                        crate::platform::win32::apply_window_skip_taskbar(&w.window, &self.windows_window);
                    }
                    #[cfg(target_os = "windows")]
                    self.sync_window_backdrop(true);
                }
                RevealEffect::Unminimize => {
                    #[cfg(target_os = "macos")]
                    { restored_hidden |= self.note_hidden_surface_shown(); }
                    if let Some(w) = &mut self.win {
                        #[cfg(target_os = "macos")]
                        {
                            restored_hidden |= w.restore_hidden_drawable_internal();
                            if !w.is_panel() {
                                w.native.prime.arm_window(crate::time::now());
                            }
                        }
                        unminimize_window(w, true, restore_maximized);
                        #[cfg(target_os = "macos")]
                        self.native_handle.refresh_macos_minimized(&w.window);
                    }
                    self.note_window_restored();
                }
                RevealEffect::Settle => {
                    if !built { self.app.rt_mut().settle_reveal(); }
                    self.idle = true;
                }
                RevealEffect::Shown { live } => {
                    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                    let was_shown = self.life.shown();
                    self.first_present.cancel();
                    self.life.show();
                    self.native_handle.set_shown(true);
                    #[cfg(target_os = "macos")]
                    if let Some(w) = &self.win {
                        self.native_handle.refresh_macos_minimized(&w.window);
                    }
                    #[cfg(target_os = "macos")]
                    self.sync_display_frame_latency();
                    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                    if !was_shown {
                        self.note_wayland_flash_shown();
                    }
                    self.sync_recover_wake();
                    self.app.set_live_visible(live);
                    self.placement_watch.mark_dirty();
                    self.sync_keep_awake(); self.sync_shortcuts_inhibit_visibility();
                    self.sync_window_opacity_on_show();
                    if self.release_gpu_minimized.is_some() && !self.is_minimized_now() {
                        self.note_window_restored();
                    }
                    #[cfg(target_os = "macos")]
                    if !self.is_away_for_hidden_surface() { restored_hidden |= self.note_hidden_surface_shown(); }
                    #[cfg(target_os = "windows")]
                    if let Some(hwnd) = self.win.as_ref().and_then(|w| crate::platform::win32::hwnd(&w.window)) {
                        let _ = crate::platform::win32::dpi_drag::refresh_system_occluded(hwnd, false);
                    }
                }
                RevealEffect::KeepSystemCover => {
                    self.life.show_preserving_system_cover();
                    self.native_handle.set_shown(true);
                    #[cfg(target_os = "macos")]
                    if let Some(w) = &self.win {
                        self.native_handle.refresh_macos_minimized(&w.window);
                    }
                    self.sync_recover_wake();
                    self.app.set_live_visible(false);
                    self.placement_watch.mark_dirty();
                    self.sync_keep_awake(); self.sync_shortcuts_inhibit_visibility();
                    self.sync_window_opacity_on_show();
                }
                RevealEffect::CancelTimerFrame => self.app.rt_mut().cancel_timer_frame(),
                RevealEffect::Number => if let Some(w) = &self.win {
                    self.native_handle.native.number.store(native_window_number(&w.window).unwrap_or(0), Ordering::Release);
                },
                RevealEffect::Focus => if !self.no_activate() { self.activate(event_loop, token.take()); },
                RevealEffect::Redraw => {
                    if let Some(w) = &self.win { w.request_redraw(); }
                    #[cfg(target_os = "macos")]
                    if crate::window::state::macos_reveal_draws_synchronously(false, ordered_in, restored_hidden) {
                        self.trigger_macos_launch_redraw(event_loop);
                    }
                }
                // No settle, frame, surface configure or acquisition on a cached reveal, unless
                // the refreshed frame left motion running.
                RevealEffect::RedrawIfMoving => {
                    if !self.idle && let Some(w) = &self.win { w.request_redraw(); }
                    #[cfg(target_os = "macos")]
                    if crate::window::state::macos_reveal_draws_synchronously(true, ordered_in, restored_hidden) {
                        self.trigger_macos_launch_redraw(event_loop);
                    }
                }
            }
        }
    }

    /// The first window's startup token (`XDG_ACTIVATION_TOKEN`, `DESKTOP_STARTUP_ID`), which
    /// later windows don't inherit.
    fn startup_token(&self, event_loop: &ActiveEventLoop) -> Option<String> {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if !self.shown {
            use winit::platform::startup_notify::{EventLoopExtStartupNotify, reset_activation_token_env};
            let token = event_loop.read_token_from_env().map(|t| t.into_raw()).filter(|t| !t.is_empty());
            reset_activation_token_env();
            return token;
        }
        let _ = event_loop;
        None
    }

    /// Focuses a shown window; Wayland and X11 use the open's startup token for that, and
    /// Wayland requests an `xdg_activation_v1` token non-blockingly from the latest seat input
    /// serial when no explicit token was supplied.
    #[doc(hidden)] pub fn activate(&mut self, event_loop: &ActiveEventLoop, token: Option<String>) {
        if self.win.is_none() { return; }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if is_wayland(event_loop) {
            self.wayland_activate(token);
            return;
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let Some(token) = token.as_deref()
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
    #[doc(hidden)] pub fn build_for_show(&mut self) -> bool {
        if !self.app.build_for_show() { return false; }
        self.clipboard.flush_core(self.app.rt_mut());
        // macOS sets the frame and resizes the surface at once; elsewhere `Resized` brings it.
        self.take_frame_request(0.0, false);
        true
    }

    /// Whether `--inspect-background` currently locks this window out of foreground activation.
    #[inline]
    #[doc(hidden)] pub fn inspect_background_locked(&self) -> bool {
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        {
            self.inspect.background_lock
        }
        #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
        {
            false
        }
    }

    #[doc(hidden)] pub fn focus(&mut self, event_loop: &ActiveEventLoop) {
        if self.retired_app_owner || self.inspect_background_locked() {
            return;
        }
        #[cfg(target_os = "macos")]
        if self.life.shown() {
            let _ = self.note_hidden_surface_shown();
            if let Some(w) = self.win.as_mut() {
                let _ = w.restore_hidden_drawable_internal();
                if w.is_minimized_native() && !w.is_panel() { w.native.prime.arm_window(crate::time::now()); }
            }
        }
        let Some(w) = self.shown_win() else { return };
        unminimize_window(w, w.is_minimized_native(), false);
        self.note_window_restored();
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

    /// Requests (`Some(_)`) or clears (`None`) non-focus-stealing user attention without raising,
    /// unminimizing, requesting focus, or scheduling a redraw.
    #[doc(hidden)] pub fn flash(&mut self, attention: Option<crate::window::Attention>) {
        if !flash_applies_in_life(self.life, attention) { return; }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland && self.flash_wait.is_some() {
            self.wayland_flash(attention);
            return;
        }
        let Some(w) = self.win.as_ref() else { return };
        w.flash(attention);
    }

    /// Wayland: activates this window with an explicit token, or requests an `xdg_activation_v1`
    /// token non-blockingly using the latest per-seat input serial and requesting `wl_surface`.
    /// Falls back to `request_user_attention(Informational)` when no serial exists or the protocol
    /// is unavailable.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn wayland_activate(&mut self, token: Option<String>) {
        let allow_async = !self.gpu_loss_failed();
        let app_id = crate::windows::effective_app_id(self.app_id.as_deref(), crate::app::app_id());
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

    /// Wayland: drains any deferred `Tx::open_url` links queued on the runtime and starts
    /// non-blocking `xdg_activation_v1` token requests when the window is live, or falls back to
    /// launching `xdg-open` immediately without a token.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn flush_deferred_open_urls(&mut self, event_loop: Option<&ActiveEventLoop>) {
        let links = self.app.rt_mut().host.take_pending_open_urls();
        if links.is_empty() {
            return;
        }
        let allow_async = self.wayland
            && self.life.shown()
            && !self.life.finished()
            && !self.gpu_loss_failed()
            && self.win.is_some();
        if !allow_async {
            let ready = links.into_iter().map(|link| (link, None)).collect();
            self.launch_external_links(ready, event_loop);
            return;
        }
        let now = crate::time::now();
        let input = self
            .win
            .as_ref()
            .and_then(|w| crate::platform::wayland::serial::wire::latest_activation_input(&w.window));
        let mut ready = Vec::new();
        if let Some(w) = self.win.as_mut() {
            for link in links {
                ready.extend(w.native.activator.request_external_link(
                    &w.window,
                    link,
                    input.clone(),
                    true,
                    now,
                ));
            }
        } else {
            ready.extend(links.into_iter().map(|link| (link, None)));
        }
        self.launch_external_links(ready, event_loop);
    }

    /// Wayland: flushes all in-flight and deferred external-link requests immediately (destroying
    /// any unanswered `xdg_activation_token_v1` proxies and launching `xdg-open` without a token)
    /// so hide, close, release, drop, or terminal GPU loss never leaks proxies or drops a click.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn flush_wayland_external_links(&mut self, event_loop: Option<&ActiveEventLoop>) {
        let mut ready = Vec::new();
        if let Some(w) = self.win.as_mut() {
            ready.extend(w.native.activator.flush_external_links());
        }
        for link in self.app.rt_mut().host.take_pending_open_urls() {
            ready.push((link, None));
        }
        self.launch_external_links(ready, event_loop);
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn launch_external_links(
        &mut self,
        links: Vec<(rune_el::open_url::Link, Option<String>)>,
        event_loop: Option<&ActiveEventLoop>,
    ) {
        if links.is_empty() {
            return;
        }
        let mut queued_callbacks = false;
        for (link, token) in links {
            let result = self.app.rt_mut().host.open_link_with_token(&link, token.as_deref());
            if let Some(f) = link.opened.as_ref().and_then(rune_el::open_url::Opened::take) {
                self.app.rt_mut().url_opened(f, result);
                queued_callbacks = true;
            }
        }
        if queued_callbacks {
            self.deliver_url_opened_callbacks(event_loop);
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn deliver_url_opened_callbacks(&mut self, event_loop: Option<&ActiveEventLoop>) {
        let now = crate::time::now();
        let minimized = self.win.as_ref().is_some_and(Win::minimized);
        let backing_off = self.win.as_ref().is_some_and(|w| w.backing_off(now));
        let delivery = decide_url_callback_delivery(
            self.life.finished(),
            self.gpu_loss_failed(),
            self.life.shown(),
            self.life.covered(),
            minimized,
            backing_off,
        );
        match delivery {
            UrlCallbackDelivery::Skip => {}
            UrlCallbackDelivery::Hidden => {
                if let Some(el) = event_loop {
                    self.hidden_input(el);
                }
            }
            UrlCallbackDelivery::CoveredFrame | UrlCallbackDelivery::BackoffWake => {
                std::thread_local! {
                    static DEPTH: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
                }
                let depth = DEPTH.get();
                if depth >= 4 {
                    return;
                }
                DEPTH.set(depth + 1);
                if delivery == UrlCallbackDelivery::CoveredFrame {
                    self.covered_frame();
                } else {
                    // Match `any_host/turn.rs`: drain the callback while pacing in `backing_off`
                    // without clearing `live_visible` or reporting the frame as covered.
                    self.app.covered_wake();
                    self.clipboard.flush_core(self.app.rt_mut());
                }
                if let Some(el) = event_loop {
                    self.shell(el);
                }
                DEPTH.set(depth);
            }
            UrlCallbackDelivery::RedrawWithStallFallback => {
                self.reset_frame_hold();
                self.app.rt_mut().wake_now();
                if let Some(w) = self.win.as_mut() {
                    w.timer_frame.asked_quiet(now);
                    w.timer_frame.no_longer_quiet();
                    w.loop_frame.touched();
                    w.request_redraw();
                }
            }
        }
    }

    /// Wayland: dispatches any queued `xdg_activation_token_v1.done` event without blocking and
    /// applies self-activation or external-link launches (and timeout fallbacks).
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn poll_wayland_activation(
        &mut self,
        event_loop: &ActiveEventLoop,
        now: crate::time::Instant,
    ) {
        if !self.wayland {
            return;
        }
        if !self.life.shown() || self.life.finished() || self.gpu_loss_failed() {
            self.cancel_wayland_activation();
            self.flush_wayland_external_links(Some(event_loop));
            self.flush_deferred_wayland_flash_close(event_loop);
            return;
        }
        let Some(w) = self.win.as_mut() else {
            self.flush_deferred_wayland_flash_close(event_loop);
            return;
        };
        if w.native.activator.poll(now) == crate::platform::activation::Outcome::RequestAttention {
            w.window.request_user_attention(Some(winit::window::UserAttentionType::Informational));
        }
        w.native.activator.poll_flash(now);
        let ready = w.native.activator.poll_external_links(now);
        self.launch_external_links(ready, Some(event_loop));
        self.flush_deferred_wayland_flash_close(event_loop);
    }

    /// Wayland: cancels any in-flight self-activation and flash requests when the window hides,
    /// closes, or tears down.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn cancel_wayland_activation(&mut self) {
        if let Some(w) = self.win.as_mut() {
            w.native.activator.cancel();
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn wayland_flash(&mut self, attention: Option<crate::window::Attention>) {
        if attention.is_none() {
            self.cancel_wayland_flash();
            if let Some(w) = self.win.as_ref() {
                w.flash(None);
            }
            return;
        }
        let Some(wait) = self.flash_wait else { return };
        if self.gpu_loss_failed()
            || self.deferred_flash_close.is_pending()
            || crate::platform::wayland::flash::has_deferred_quit()
        {
            return;
        }
        let Some(w) = self.win.as_mut() else { return };
        if w.native.activator.request_flash(&w.window, wait, crate::time::now()) {
            crate::platform::wayland::flash::set_any_blocking(true);
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn wayland_flash_blocks_close(&self) -> bool {
        self.wayland
            && self.life.shown()
            && !self.life.finished()
            && !self.gpu_loss_failed()
            && self.win.as_ref().is_some_and(|w| w.native.activator.flash_blocks_close())
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn cancel_wayland_flash(&mut self) {
        if let Some(w) = self.win.as_mut() {
            w.native.activator.cancel_flash();
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn note_wayland_flash_shown(&mut self) {
        if self.wayland && let Some(w) = self.win.as_mut() {
            w.native.activator.note_flash_shown();
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn try_defer_close_for_wayland_flash(&mut self, event_loop: &ActiveEventLoop) -> bool {
        if !self.wayland_flash_blocks_close() {
            return false;
        }
        let display_error = crate::platform::wayland::flash::has_display_error(event_loop);
        if display_error {
            self.cancel_wayland_flash();
        }
        let facts = crate::platform::wayland::flash::DeferFacts {
            wayland: self.wayland,
            has_blocking_flash: !display_error,
            shown: self.life.shown(),
            finished: self.life.finished(),
            gpu_loss_failed: self.gpu_loss_failed(),
            loop_exiting: event_loop.exiting(),
            quitting: crate::quit::quitting(),
            quit_cleanup_active: crate::quit::cleanup::is_active(),
            session_end: crate::platform::wayland::flash::is_session_end_reason(),
            display_error,
        };
        if crate::platform::wayland::flash::should_defer_programmatic_close(facts) {
            self.deferred_flash_close.mark_pending();
            return true;
        }
        false
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn try_defer_quit_for_wayland_flash(
        &mut self,
        event_loop: &ActiveEventLoop,
        after: crate::quit::After,
    ) -> bool {
        if !self.wayland || !crate::platform::wayland::flash::any_blocking() {
            return false;
        }
        let display_error = crate::platform::wayland::flash::has_display_error(event_loop);
        if display_error {
            self.cancel_wayland_flash();
            return false;
        }
        crate::platform::wayland::flash::try_defer_quit(
            self.wayland,
            self.gpu_loss_failed(),
            event_loop.exiting(),
            false,
            after,
        )
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn flush_deferred_wayland_flash_close(&mut self, event_loop: &ActiveEventLoop) {
        if self.deferred_flash_close.is_pending() && !self.wayland_flash_blocks_close() {
            self.deferred_flash_close.clear();
            if !self.life.finished() && !event_loop.exiting() {
                self.close(event_loop);
            }
        }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn reconcile_wayland_flash_in_turn(
        &mut self,
        event_loop: &ActiveEventLoop,
        mode: crate::platform::wayland::flash::FlashReconcile,
    ) -> bool {
        if !self.wayland {
            return false;
        }
        match mode {
            crate::platform::wayland::flash::FlashReconcile::Poll => {
                self.flush_deferred_wayland_flash_close(event_loop);
                self.wayland_flash_blocks_close()
            }
            crate::platform::wayland::flash::FlashReconcile::CancelForDisplayError => {
                self.cancel_wayland_flash();
                self.flush_deferred_wayland_flash_close(event_loop);
                false
            }
            crate::platform::wayland::flash::FlashReconcile::CancelForSessionEnd => {
                self.cancel_wayland_flash();
                self.deferred_flash_close.clear();
                false
            }
        }
    }
}

/// How an asynchronously completed `Tx::open_url_then` callback is delivered to the runtime.
#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum UrlCallbackDelivery {
    /// Window finished or permanently latched on GPU loss: do not redraw.
    Skip,
    /// Window is hidden: deliver via `hidden_input` without drawing.
    Hidden,
    /// Window is shown but covered or minimized: run `covered_frame` now so the
    /// callback never stalls behind a missing `RedrawRequested`.
    CoveredFrame,
    /// Window is shown, uncovered, and not minimized, but currently backing off: run
    /// `covered_wake` without clearing `live_visible` so the callback executes promptly while
    /// animations and loops stay live.
    BackoffWake,
    /// Window is shown and drawable: request a redraw and arm a stall-bounded wake so a Wayland
    /// surface that became physically covered without an occlusion event still runs `covered_wake`.
    RedrawWithStallFallback,
}

#[cfg_attr(
    not(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub const fn decide_url_callback_delivery(
    finished: bool,
    gpu_loss_failed: bool,
    shown: bool,
    covered: bool,
    minimized: bool,
    backing_off: bool,
) -> UrlCallbackDelivery {
    if finished || gpu_loss_failed {
        UrlCallbackDelivery::Skip
    } else if !shown {
        UrlCallbackDelivery::Hidden
    } else if covered || minimized {
        UrlCallbackDelivery::CoveredFrame
    } else if backing_off {
        UrlCallbackDelivery::BackoffWake
    } else {
        UrlCallbackDelivery::RedrawWithStallFallback
    }
}

/// How `Host::focus` and `Host::reveal` (`RevealEffect::Unminimize`) restore a minimized window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum UnminimizeMethod {
    /// Window is not minimized (or is an adopted macOS panel) and needs no restore command.
    None,
    /// Non-Windows platforms: delegate to `winit::window::Window::set_minimized(false)`.
    WinitSetMinimizedFalse,
    /// Windows: issue a single Win32 `ShowWindow(hwnd, SW_RESTORE)` (or `SW_MAXIMIZE` when a
    /// hidden `OrderIn` already unminimized a `WPF_RESTORETOMAXIMIZED` window) instead of
    /// `winit`'s multi-`ShowWindow` `set_minimized(false)` sequence.
    Win32ShowWindow {
        #[cfg_attr(not(any(test, feature = "test-hooks", target_os = "windows")), allow(dead_code))]
        restore_maximized: bool,
    },
}

#[doc(hidden)] pub const fn decide_unminimize(
    is_windows: bool,
    is_panel: bool,
    minimized: bool,
    was_minimized_from_maximized: bool,
) -> UnminimizeMethod {
    if is_panel || !(minimized || (is_windows && was_minimized_from_maximized)) {
        UnminimizeMethod::None
    } else if is_windows {
        UnminimizeMethod::Win32ShowWindow { restore_maximized: was_minimized_from_maximized }
    } else {
        UnminimizeMethod::WinitSetMinimizedFalse
    }
}

#[doc(hidden)] pub fn unminimize_window(w: &Win, minimized: bool, was_minimized_from_maximized: bool) {
    match decide_unminimize(
        cfg!(target_os = "windows"),
        w.is_panel(),
        minimized,
        was_minimized_from_maximized,
    ) {
        UnminimizeMethod::None => {}
        UnminimizeMethod::WinitSetMinimizedFalse => w.window.set_minimized(false),
        #[cfg(target_os = "windows")]
        UnminimizeMethod::Win32ShowWindow { restore_maximized } => {
            crate::platform::win32::restore_minimized(&w.window, restore_maximized);
        }
        #[cfg(not(target_os = "windows"))]
        UnminimizeMethod::Win32ShowWindow { .. } => unreachable!(),
    }
}
