//! A window's lifecycle: requests from other threads, showing, focusing, draining updates,
//! polling while hidden, closing, hiding, opening, creating, sight cover transitions and rest.

use std::sync::atomic::Ordering;

#[cfg_attr(target_os = "macos", allow(unused_imports))]
use winit::dpi::PhysicalPosition;
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::ModifiersState;
use winit::window::WindowLevel;

use super::{Host, WindowApp};
use crate::window::DriverBridge;
use crate::app::{Activation, WindowRequest};
use crate::el::Shell;
use crate::window::chrome::{self, sync_chrome_core};
use crate::window::file_drop::FileDrop;
use crate::window::handle::native_window_number;
use crate::window::is_wayland;
use crate::window::state::minimize::{HiddenPoll, shell_take_core};
use crate::window::state::{
    Cover, Found, FrameHoldEffect, FrameHoldEvent, HoldFacts, Life, MinimizeEvent, RestEffect,
    RestEvent, Reveal, RevealEffect, WakeFacts, WakeWork, found_for_window, hold, rest,
};
use crate::window::surface::{BackoffEvent, Win};
#[cfg(target_os = "windows")]
use crate::window::win32::covered_draw::CoveredDrawEvent;

mod appearance;
mod close;
mod offscreen;
mod outer_frame;
mod show;
mod transparency;
#[cfg(test)]
pub(in crate::window) use show::flash_applies_in_life;

#[cfg(test)]
pub(in crate::window) use close::{quit_cleanup_hook_core, should_ask_quit_consent_on_last_window_close, should_defer_close_for_quit_cleanup, should_park_released_gpu};

/// What `Host::shell` does with the pending shell, user-close, and minimize requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum ShellCloseAction {
    Quit(crate::quit::After),
    ProgrammaticClose,
    UserCloseRequest,
    Minimize,
    None,
}

/// Resolves the next shell action with precedence: `Quit`/`Relaunch` > programmatic
/// `Shell::Close` > user-initiated close request (`Tx::request_user_close`) > `Minimize`.
pub(in crate::window) fn take_shell_action(rt: &mut crate::runtime::RuntimeCore) -> ShellCloseAction {
    let minimize = shell_take_core(rt);
    let user_close = rt.take_user_close_request();
    match rt.shell_request.take() {
        Some(shell @ (Shell::Quit | Shell::Relaunch)) => {
            ShellCloseAction::Quit(shell.after().unwrap_or(crate::quit::After::Exit))
        }
        Some(Shell::Close) => ShellCloseAction::ProgrammaticClose,
        None if user_close => ShellCloseAction::UserCloseRequest,
        None if minimize => ShellCloseAction::Minimize,
        None => ShellCloseAction::None,
    }
}

/// What a host does after consulting [`crate::App::on_close_request`] for a native
/// `WindowEvent::CloseRequested`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum CloseDecision {
    /// Proceed to `Host::close` (no hook registered, hook returned `CloseResponse::Close`, the
    /// event loop is already exiting, or the window cannot close).
    Close,
    /// Keep the window open: clipboard has been flushed; apply `Host::shell` and request a
    /// redraw (or run a covered frame / schedule pending wakes) if the window stays open.
    Defer,
}

/// Evaluates [`crate::App::on_quit_request`] for an OS application-level quit request without
/// starting a quit or hiding the window. Flushes clipboard updates produced by the hook.
pub(in crate::window) fn quit_request_core(
    app: &mut dyn WindowApp,
    clipboard: &mut crate::clipboard::Client,
    finished: bool,
    exiting: bool,
    reason: crate::QuitReason,
) -> Option<crate::QuitResponse> {
    if finished || exiting {
        return None;
    }
    let response = app.run_on_quit_request(reason)?;
    clipboard.flush_core(app.rt_mut());
    Some(response)
}

/// Evaluates [`crate::App::on_close_request`] for a native `WindowEvent::CloseRequested` without
/// hiding the window or changing `Life` or `FirstFrame`.
///
/// Bypasses the hook when the event loop is already exiting or the window would not close
/// (`!closes`), and clears `ends_app` on deferral so a later non-final close never mistakes
/// itself for a fast-exiting last window.
pub(in crate::window) fn close_request_core(
    app: &mut dyn WindowApp,
    clipboard: &mut crate::clipboard::Client,
    closes: bool,
    exiting: bool,
    ends_app: &mut bool,
) -> CloseDecision {
    if exiting || !closes {
        return CloseDecision::Close;
    }
    match app.run_on_close_request() {
        None | Some(crate::CloseResponse::Close) => CloseDecision::Close,
        Some(crate::CloseResponse::Defer) => {
            *ends_app = false;
            clipboard.flush_core(app.rt_mut());
            CloseDecision::Defer
        }
    }
}

/// Whether a window creation reveal should request foreground activation.
/// `App::open_inactive` suppresses activation on the first open only;
/// `WindowsWindowOptions::no_activate` suppresses activation on every reveal.
pub(in crate::window) const fn reveal_focus(reveal: Reveal, open_inactive: bool, shown: bool, no_activate: bool) -> bool {
    matches!(reveal, Reveal::Open) && !(open_inactive && !shown) && !no_activate
}

impl Host {
    pub(in crate::window) fn window_request(&mut self, event_loop: &ActiveEventLoop, request: WindowRequest) {
        match request {
            WindowRequest::Open(token) => self.open(event_loop, token),
            WindowRequest::Show => self.show(event_loop),
            WindowRequest::Hide => self.hide(event_loop),
            WindowRequest::Close => self.close_programmatic(event_loop),
        }
    }

    pub(in crate::window) fn set_position(&mut self, event_loop: &ActiveEventLoop, position: (i32, i32)) {
        self.placement = None;
        self.logical_position = None;
        self.centered = false;
        self.app.rt_mut().host.fit.set_center_on_first_fit(false);
        self.options.position = Some(position);
        self.reopen.clear_position();
        if !is_wayland(event_loop) && let Some(w) = &self.win {
            #[cfg(target_os = "macos")]
            {
                let (screens, main_scale) = crate::platform::macos::screen_bounds();
                let current = w.window.scale_factor();
                let fallback = if current > 0.0 && current.is_finite() { current } else { main_scale };
                let resolved = crate::window::placement::resolve_mac_physical_position(
                    position,
                    None,
                    &screens,
                    fallback,
                );
                w.window.set_outer_position(winit::dpi::Position::Logical(
                    winit::dpi::LogicalPosition::new(resolved.logical_position.0, resolved.logical_position.1),
                ));
            }
            #[cfg(not(target_os = "macos"))]
            w.window.set_outer_position(PhysicalPosition::new(position.0, position.1));
        }
        self.sync_origin();
        self.placement_watch.mark_dirty();
    }

    pub(in crate::window) fn set_logical_position(&mut self, event_loop: &ActiveEventLoop, position: (f64, f64)) {
        self.placement = None;
        self.options.position = None;
        self.centered = false;
        self.app.rt_mut().host.fit.set_center_on_first_fit(false);
        self.logical_position = Some(position);
        self.reopen.clear_position();
        if !is_wayland(event_loop) && let Some(w) = &self.win {
            w.window.set_outer_position(winit::dpi::Position::Logical(
                winit::dpi::LogicalPosition::new(position.0, position.1),
            ));
        }
        self.sync_origin();
        self.placement_watch.mark_dirty();
    }

    /// Whether this window must never take foreground activation on reveal.
    pub(in crate::window) fn no_activate(&self) -> bool {
        (cfg!(target_os = "windows") && self.windows_window.no_activate) || self.inspect_background_locked()
    }

    pub(in crate::window) fn set_always_on_top(&mut self, event_loop: &ActiveEventLoop, on: bool) {
        self.options.always_on_top = on;
        self.macos_window.level = None;
        if !is_wayland(event_loop) && let Some(w) = &self.win {
            w.window.set_window_level(if on { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal });
            #[cfg(target_os = "windows")] { crate::platform::win32::apply_window_styles(&w.window, &self.windows_window); self.reapply_win32_opacity(); }
        }
    }

    pub(in crate::window) fn set_keep_awake(&mut self, keep_awake: bool) {
        self.native_handle.set_keep_awake_state(keep_awake);
        if self.app.rt_mut().set_keep_awake(keep_awake)
            && let Some(w) = self.win.as_ref().filter(|_| self.life.shown())
        {
            w.request_redraw();
        }
        let window = self.win.as_ref().filter(|_| self.life.shown() && !self.life.finished()).map(|w| &*w.window);
        self.idle_inhibit.set_requested(keep_awake, window, self.wayland);
    }

    pub(in crate::window) fn sync_keep_awake(&mut self) {
        let shown = self.life.shown() && !self.life.finished();
        let window = self.win.as_ref().filter(|_| shown).map(|w| &*w.window);
        self.idle_inhibit.set_shown(shown, window, self.wayland);
    }

    pub(in crate::window) fn set_exclude_from_capture(&mut self, exclude: bool) {
        self.exclude_from_capture = Some(exclude);
        let Some(w) = &self.win else { return };
        #[cfg(target_os = "windows")]
        let _ = crate::platform::win32::set_exclude_from_capture(&w.window, exclude);
        #[cfg(target_os = "macos")]
        match &w.native.panel {
            Some(panel) => { let _ = panel.set_capture_exclusion(exclude); }
            None => crate::platform::macos::set_exclude_from_capture(&w.window, exclude),
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let _ = w;
    }

    pub(in crate::window) fn set_resize_anchor(&mut self, anchor: crate::ResizeAnchor) {
        self.resize_anchor = anchor;
        self.app.rt_mut().host.set_resize_anchor(anchor);
        #[cfg(target_os = "macos")]
        if let Some(w) = self.win.as_mut() {
            if let Some(surface) = w.surface.as_ref() {
                crate::platform::macos::set_contents_gravity(surface, anchor);
            } else if let Some(cpu) = w.native.mode.cpu() {
                cpu.frames.set_anchor(anchor);
            }
        }
    }

    pub(in crate::window) fn set_size_limits(&mut self, limits: crate::window::spec::WindowSizeLimits) {
        let prev = self.options.size_limits(self.geometry.min_size);
        limits.apply_to_options(&mut self.options);
        let next = self.options.size_limits(self.geometry.min_size);
        let Some(w) = &mut self.win else { return };
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if w.native.float_on_open.is_locked() {
            // Keep the fixed opening limits until `float_on_open::release` runs after the
            // mapping frame callback; release reads the updated `self.options` limits.
            return;
        }
        let (count, ops) = crate::window::spec::plan_size_limit_ops(prev, next);
        if count == 0 { return; }
        #[cfg(target_os = "macos")]
        if let Some(panel) = &w.native.panel {
            panel.set_size_limits(&ops[..count]);
        }
        for &op in &ops[..count] {
            match op {
                crate::window::spec::SizeLimitOp::Min((min_w, min_h)) => {
                    w.window.set_min_inner_size(Some(winit::dpi::LogicalSize::new(min_w, min_h)));
                }
                crate::window::spec::SizeLimitOp::Max(max) => {
                    w.window.set_max_inner_size(max.map(|(max_w, max_h)| winit::dpi::LogicalSize::new(max_w, max_h)));
                }
            }
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland {
            // Ensure the pending `xdg_toplevel` size-limit state commits even while idle.
            w.presented = None;
            #[cfg(target_os = "linux")]
            w.native.mode.commit_surface();
        }
    }

    pub(in crate::window) fn set_aspect_ratio(&mut self, ratio: Option<(f32, f32)>) {
        let ratio = crate::window::spec::sanitize_aspect_ratio(ratio);
        self.aspect_ratio = ratio;
        let Some(w) = &mut self.win else { return };
        #[cfg(target_os = "macos")]
        w.native.aspect_ratio.set(&w.window, ratio);
        #[cfg(target_os = "windows")]
        if let Some(guard) = &w.native.aspect_ratio {
            guard.set(ratio);
        } else if let Some(r) = ratio {
            w.native.aspect_ratio = crate::platform::win32::AspectRatio::install(&w.window, r);
        }
        #[cfg(x11)]
        if !self.wayland {
            crate::platform::x11::aspect_ratio::set_aspect_ratio(&w.window, ratio);
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", x11)))]
        let _ = w;
    }

    /// Whether this window is currently idle and eligible to defer a redraw for `Tx::hold_frame`.
    pub(in crate::window) fn can_hold_frame(&self, compositing: bool, now: crate::time::Instant) -> bool {
        let Some(w) = self.shown_win() else { return false };
        HoldFacts {
            drawable: !self.life.covered() && !w.minimized(),
            waiting: w.backing_off(now) || w.waits_for_slot(),
            paced: w.paced(),
            animating: self.app.rt().animating || compositing || self.window_motion_moving(),
            window_frame_pending: self.window_motion_pending(),
            idle: self.idle,
            already_holding: self.frame_hold.is_holding(),
        }
        .can_hold()
    }

    /// Re-verifies after `Host::shell` that the window is still shown, drawable, and not resizing.
    pub(in crate::window) fn post_shell_can_hold(&self, now: crate::time::Instant) -> bool {
        let Some(w) = self.shown_win() else { return false };
        !self.life.covered()
            && !w.minimized()
            && !w.backing_off(now)
            && !w.waits_for_slot()
            && !w.paced()
            && !self.window_motion_moving()
            && !self.window_motion_pending()
    }

    /// Steps `frame_hold` for a completed off-draw dispatch, either arming a deferred redraw hold
    /// or requesting a redraw immediately. Returns `true` if a redraw was requested.
    pub(in crate::window) fn arm_or_redraw_frame_hold(
        &mut self,
        asked: Option<std::time::Duration>,
        can_hold: bool,
        now: crate::time::Instant,
    ) -> bool {
        let mut requested = false;
        for effect in hold::step(&mut self.frame_hold, FrameHoldEvent::Arm { asked, can_hold, now }) {
            match effect {
                FrameHoldEffect::RequestRedraw => {
                    if let Some(w) = self.win.as_ref().filter(|_| self.life.shown() || self.launcher()) {
                        w.request_redraw();
                        requested = true;
                    }
                }
            }
        }
        requested
    }

    /// Releases an active `Tx::hold_frame` hold immediately and requests a redraw if shown.
    pub(in crate::window) fn release_frame_hold(&mut self) {
        for effect in hold::step(&mut self.frame_hold, FrameHoldEvent::Release) {
            match effect {
                FrameHoldEffect::RequestRedraw => {
                    if !self.life.finished()
                        && !self.gpu_loss_failed()
                        && let Some(w) = self.shown_win()
                    {
                        w.request_redraw();
                    }
                }
            }
        }
    }

    /// Clears any active `Tx::hold_frame` hold without requesting an extra redraw.
    pub(in crate::window) fn reset_frame_hold(&mut self) {
        let _ = hold::step(&mut self.frame_hold, FrameHoldEvent::Reset);
    }

    /// Advances an active `Tx::hold_frame` deadline at `now`, requesting a redraw on expiry.
    pub(in crate::window) fn tick_frame_hold(&mut self, now: crate::time::Instant) {
        for effect in hold::step(&mut self.frame_hold, FrameHoldEvent::Tick { now }) {
            match effect {
                FrameHoldEffect::RequestRedraw => {
                    if !self.life.finished()
                        && !self.gpu_loss_failed()
                        && let Some(w) = self.shown_win()
                    {
                        w.request_redraw();
                    }
                }
            }
        }
    }

    /// Applies everything other threads asked for since the last wake-up. A `wake` polls a
    /// hidden window first, so a reveal in the same turn sees what `poll` changed.
    pub(in crate::window) fn drain(&mut self, event_loop: &ActiveEventLoop, wake: bool) {
        #[cfg(x11)]
        crate::drag_out::pump_x11();
        if self.poll_gpu_loss() { self.drain_terminal(event_loop, wake); return; }
        if wake && self.app.compositor_offscreen_pending() && self.app.rt().has_input_waiting() {
            self.run_immediate_dispatch(event_loop);
            if self.life.finished() || event_loop.exiting() || self.gpu_loss_failed() { return; }
        }
        let _ = self.app.rt_mut().take_hold_frame();
        let (shown, stale_before) = (self.shown_win().is_some(), self.app.rt().needs_commit());
        #[cfg(target_os = "linux")]
        if self.app.rt().primary_selection_wanted() {
            self.app.driver(|rt, app| rt.serve_primary(app));
        }
        let clipboard = self.clipboard.receive_core(self.app.rt_mut());
        let captured = self.frame_capture.receive_core(self.app.rt_mut());
        let answered = self.app.popup_answer(&mut self.popup) | self.file_dialog.answer_core(self.app.rt_mut()) | self.app.rt_mut().take_share_answers();
        let producer_only = !(clipboard || captured || answered);
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        if self.menus.needs_window_attach() && let Some(w) = &self.win { self.menus.attach_window(&w.window, self.wake.clone()); }
        let (requests, had_updates, updated) = self.app.drain_window(&self.shortcuts, &mut self.menus);
        let poll_only = requests.poll_only();
        let changed = clipboard || captured || answered || updated || self.app.rt().drag_ends_pending() || self.app.rt().has_pending_frame_captures() || self.app.rt().has_pending_after_presented();
        // Only updates that changed nothing (`AppHandle::update_if`), or an empty startup drain
        // after `try_create` already drew the first frame, ran: no poll, no frame.
        let mut quiet = (had_updates || (!wake && !stale_before)) && !changed && requests.only_updates()
            && !self.app.rt().patch_pending() && (stale_before || !self.app.rt().needs_commit()) && !self.app.compositor_animating();
        self.clipboard.flush_core(self.app.rt_mut());
        // The next frame polls for the wake.
        if wake && !quiet { self.app.rt_mut().cancel_timer_frame(); }
        // A plain visible wake polls first. A no-op neither requests pixels nor disqualifies
        // the next loop-only frame. Covered/hidden hosts keep their own polling and input drain.
        if wake && !quiet && !changed && poll_only && shown
            && self.idle && self.life.uncovered() && self.win.as_ref().is_some_and(|w| !w.minimized() && w.rests())
            && !self.app.compositor_animating()
            && let Some(frame) = self.app.app_wake()
        {
            quiet = !frame;
            self.clipboard.flush_core(self.app.rt_mut());
        }
        if let Some(after) = requests.quit {
            self.quit_from(event_loop, after);
            return;
        }
        if let Some(consent) = requests.quit_consent {
            self.apply_handle_quit_consent(event_loop, consent);
            if self.life.finished() || event_loop.exiting() || crate::quit::cleanup::has_pending_quit() {
                return;
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(visible) = requests.dock {
            crate::platform::macos::set_dock_icon(visible);
        }
        if let Some(scheme) = requests.color_scheme {
            self.set_app_color_scheme(scheme);
        }
        let shows = matches!(requests.window, Some(WindowRequest::Show | WindowRequest::Open(_)));
        let polled = wake && !quiet && self.poll_hidden(event_loop, shows);
        if let Some(position) = requests.position { self.set_position(event_loop, position); }
        if let Some(position) = requests.logical_position { self.set_logical_position(event_loop, position); }
        if let Some(place) = requests.place { self.place(event_loop, place); }
        if let Some(request) = requests.window { self.window_request(event_loop, request); }
        if requests.activation == Some(Activation::Focus) { self.focus(event_loop); }
        // After the show it may follow; `focus` and `minimize` are last-wins (`AppHandle`).
        if requests.activation == Some(Activation::Minimize) { self.app.rt_mut().minimize_step(MinimizeEvent::Asked); }
        self.shell(event_loop);
        let offscreen = (wake && self.win.is_some() && !self.life.finished() && !event_loop.exiting())
            .then(|| self.run_offscreen_turn(event_loop))
            .flatten();
        let offscreen_changed = offscreen.is_some_and(|result| result.redraw);
        // A pop-up or file dialog a quiet update asked for may have been answered at once.
        let answered = quiet && ((!stale_before && self.app.rt().needs_commit()) || self.app.rt().has_pending_input());
        if quiet { self.clipboard.flush_core(self.app.rt_mut()); }
        let (changed, quiet) = (changed || answered || offscreen_changed, quiet && !answered && !offscreen_changed);
        let untouched_before = self.win.as_ref().is_some_and(|w| w.loop_frame.is_untouched());
        if wake && !quiet && let Some(w) = &mut self.win { w.loop_frame.touched(); }
        let urgent = requests.urgent || self.app.rt_mut().take_urgent_frame() || self.app.rt().patch_pending();
        let asked_hold = self.app.rt_mut().take_hold_frame();
        // A launcher's cached reveal draws nothing; a hidden one renders its changes hidden,
        // paced (`refresh_hidden`). A covered or minimised one runs them without asking for a
        // frame it wouldn't draw.
        let work = WakeWork::of(
            WakeFacts {
                window: self.win.is_some(),
                launcher: self.launcher(),
                visible: self.life.shown(),
                was_shown: shown,
                changed,
                quiet,
                covered: self.life.covered(),
            },
            || self.win.as_ref().is_some_and(Win::minimized),
        );
        let framed = match work {
            WakeWork::Nothing => false,
            WakeWork::HiddenFrame => {
                self.reset_frame_hold();
                self.refresh_hidden()
            }
            WakeWork::CoveredFrame => {
                self.reset_frame_hold();
                let _guard = offscreen.is_some().then(crate::compose::suppress_offscreen_dialogs);
                self.covered_frame();
                self.shell_with_native_dialogs(event_loop, offscreen.is_none());
                if offscreen.is_some() { self.clipboard.flush_core(self.app.rt_mut()); }
                true
            }
            WakeWork::Paint => {
                let now = crate::time::now();
                if let Some(w) = &mut self.win && urgent && !w.backing_off(now) { w.admit_urgent_frame(); }
                let can_hold = shown && self.can_hold_frame(self.app.compositor_animating(), now);
                let quiet_app = self.can_arm_quiet_app_wake(wake, producer_only && !answered && !offscreen_changed, !stale_before, untouched_before, poll_only, urgent, asked_hold.is_none(), shown, now);
                let requested = self.arm_or_redraw_frame_hold(asked_hold, can_hold, now);
                if quiet_app && requested && let Some(w) = self.win.as_mut() { w.timer_frame.asked_quiet_app(); }
                if !requested && self.frame_hold.is_holding() {
                    self.idle = false;
                    if let Some(w) = self.win.as_mut() {
                        crate::window::Presented::invalidate(&mut w.presented);
                        w.timer_frame.no_longer_quiet();
                        w.loop_frame.touched();
                    }
                }
                requested
            }
        };
        // Neither a poll nor a frame comes to schedule the updates' `wake_after`s.
        if !polled && !framed { self.app.rt_mut().schedule_pending_wakes(); }
        if !framed && !self.app.rt().needs_commit() { self.apply_post_frame_cold_trim(); }
        if offscreen.is_some() { self.app.compositor_offscreen_wake_finished(); }
    }

    /// A hidden, keep-running or windowless window still reads its inbox when woken: `poll` runs
    /// with no drawable, present or animation, and its changes render when the window is next
    /// shown. A hidden launcher renders poll's changes hidden, paced, keeping its cached frame
    /// fresh. A minimize waits for a show in the same turn (`Minimize`). Returns whether it
    /// polled.
    pub(in crate::window) fn poll_hidden(&mut self, event_loop: &ActiveEventLoop, shows: bool) -> bool {
        if event_loop.exiting() || self.shown_win().is_some() { return false; }
        let changed = if !shows && !self.launcher() { self.app.hidden_wake() } else { self.app.poll_hidden() };
        let _ = self.app.rt_mut().take_hold_frame();
        self.clipboard.flush_core(self.app.rt_mut());
        // A show this turn minimizes after it: this poll holds the ask across its own shell, and
        // a callback's ask during that shell is the one it takes first.
        let poll = HiddenPoll::new(shows);
        poll.enter_core(self.app.rt_mut());
        self.shell(event_loop);
        poll.leave_core(self.app.rt_mut());
        if changed && self.launcher() { self.refresh_hidden(); }
        true
    }

    /// A hidden launcher renders what changed into its cached frame: at once after a quiet
    /// spell, then at most every `HIDDEN_REFRESH` (`HiddenPace`). A show of state newer than
    /// that frame renders it hidden first (`reveal_launcher`), as for an update in the same
    /// turn. A frame being prepared, or one a reveal waits on, renders at once. Returns whether
    /// it asked for a frame.
    pub(in crate::window) fn refresh_hidden(&mut self) -> bool {
        let now_due = self.hidden_launcher_renders();
        let Some(w) = &mut self.win else { return false };
        let render = now_due || w.first_frame.deadline().is_some() || w.hidden_pace.changed(crate::time::now());
        if render { w.request_redraw(); }
        render
    }

    /// What a hidden launcher's frame must render as it commits: queued input and drag ends.
    /// Committed without a render, they'd leave a cached frame that looks fresh.
    pub(in crate::window) fn hidden_launcher_renders(&self) -> bool {
        self.app.rt().has_pending_input() || self.app.rt().drag_ends_pending()
    }

    /// Carries out what a handler or update asked with `Tx::close_window` / `Tx::quit`, then
    /// opens the pop-up menu it asked for, if the window is still there to open it over.
    pub(in crate::window) fn shell(&mut self, event_loop: &ActiveEventLoop) {
        self.shell_with_native_dialogs(event_loop, true);
    }

    pub(super) fn shell_with_native_dialogs(&mut self, event_loop: &ActiveEventLoop, native_dialogs: bool) {
        let _guard = (!native_dialogs).then(crate::compose::suppress_offscreen_dialogs);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if native_dialogs { self.flush_deferred_open_urls(Some(event_loop)); }
        self.apply_gpu_resource_requests();
        self.apply_tx_macos_document();
        self.show_title();
        self.apply_tx_color_scheme();
        self.apply_tx_resize_anchor();
        self.apply_tx_size_limits();
        self.apply_tx_aspect_ratio();
        self.apply_tx_keep_awake(); self.apply_tx_inhibit_shortcuts(); self.apply_tx_system_chrome(); self.apply_tx_window_opacity();
        if !self.gpu_loss_failed() {
            self.apply_tx_window_appearance(event_loop);
            if self.life.shown() && let Some(w) = &mut self.win {
                let focused = w.window.has_focus();
                let rt = self.app.rt_mut();
                w.apply_pointer_lock_core(rt, focused);
                w.apply_cursor_core(rt, focused);
            }
        }
        if self.app.rt_mut().take_toggle_maximized() && let Some(w) = self.shown_win() {
            w.toggle_maximized();
            #[cfg(target_os = "windows")] { crate::platform::win32::apply_window_styles(&w.window, &self.windows_window); self.reapply_win32_opacity(); }
            self.placement_watch.mark_dirty();
        }
        if let Some(req) = self.app.rt_mut().take_full_screen_request() && let Some(w) = self.shown_win() {
            match req {
                crate::el::FullScreenRequest::Toggle => w.toggle_full_screen(),
                crate::el::FullScreenRequest::Set(on) => w.set_full_screen(on),
            }
            #[cfg(target_os = "windows")] { crate::platform::win32::apply_window_styles(&w.window, &self.windows_window); self.reapply_win32_opacity(); }
            self.placement_watch.mark_dirty();
        }
        if let Some(menu) = self.app.rt_mut().take_window_menu() && native_dialogs && let Some(w) = self.shown_win() {
            let rt = self.app.rt();
            let at = (menu == crate::runtime::WindowMenu::Pointer)
                .then(|| rt.pointer().map(|(x, y)| (x * rt.zoom(), y * rt.zoom()))).flatten();
            chrome::window_menu(&w.window, menu, at);
        }
        // A new `Cx::set_titlebar` or `Cx::titlebar_height` resizes the caption buttons and the band
        // the frame hit-tests, and moves the traffic lights.
        if !self.gpu_loss_failed() && self.app.rt_mut().take_titlebar_changed() && let Some(w) = &self.win {
            sync_chrome_core(self.app.rt_mut(), w, self.chrome, self.titlebar);
            if self.app.rt().stale() { w.request_redraw(); }
        }
        for _ in 0..8 {
            if !native_dialogs { self.refuse_offscreen_in_shell(); }
            let consent = self.app.rt_mut().take_quit_consent();
            match take_shell_action(self.app.rt_mut()) {
                ShellCloseAction::Quit(after) => self.quit_from(event_loop, after),
                other => {
                    if let Some(consent) = consent { self.apply_tx_quit_consent(event_loop, consent); }
                    match other {
                        ShellCloseAction::ProgrammaticClose => self.close_programmatic(event_loop),
                        ShellCloseAction::UserCloseRequest => self.close_requested_with_native_dialogs(event_loop, native_dialogs),
                        ShellCloseAction::Minimize => self.minimize(),
                        ShellCloseAction::Quit(_) | ShellCloseAction::None => {}
                    }
                }
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            if self.deferred_flash_close.is_pending() || crate::platform::wayland::flash::has_deferred_quit() {
                return;
            }
            if self.life.finished() || event_loop.exiting() || crate::quit::cleanup::has_pending_quit() {
                if !native_dialogs { self.app.driver(|rt, app| { rt.refuse_offscreen_requests(app, false); }); }
                self.app.popup_cancel(&mut self.popup);
                self.app.file_dialog_cancel(&mut self.file_dialog);
                if crate::runtime::hooks::share_registered() { self.app.share_cancel(); }
                if crate::runtime::hooks::user_presence_registered() { self.app.user_presence_cancel(); }
                return;
            }
            if self.gpu_loss_failed() {
                if self.app.rt().shell_request.is_none()
                    && !self.app.rt().has_quit_consent()
                    && !self.app.rt().has_user_close_request()
                    && !self.app.rt().host.minimize.field()
                {
                    return;
                }
                continue;
            }
            let paints = self.shown_win().is_some_and(|w| !self.life.covered() && !w.minimized());
            // A painting macOS window moves its frame over its next frames (`redraw`).
            if self.app.rt().host.window_frame.is_some() && !(paints && cfg!(target_os = "macos")) {
                let resized = self.take_frame_request(self.frame_secs(crate::time::now()), false);
                if resized && !self.life.shown() && self.launcher() && let Some(w) = &mut self.win {
                    // The hidden surface resized, invalidating its old-size cached pixels; draw at
                    // the new height before any pending reveal orders it in.
                    w.first_frame.missed();
                    w.request_redraw();
                }
            }
            let shown = self.win.as_ref().filter(|_| self.life.shown());
            if native_dialogs {
                let window = shown.map(|w| &w.window);
                if self.app.popup_open(&mut self.popup, window, paints) && let Some(w) = shown { w.request_redraw(); }
                if !self.file_dialog.virtual_dialogs() && self.file_dialog.open_core(self.app.rt_mut(), window.map(|w| &**w)) && let Some(w) = shown { w.request_redraw(); }
                if crate::share::show_in_window(self.app.rt_mut(), window.map(|w| &**w), || super::setup_waker(&self.shared)) && let Some(w) = shown { w.request_redraw(); }
                #[cfg(target_os = "macos")]
                if let Some(req) = self.app.rt_mut().host.take_look_up_requests().pop() && let Some(w) = shown { crate::platform::macos::lookup::show_definition_deferred(&w.window, req); }
                if crate::runtime::hooks::user_presence_registered() && self.app.rt_mut().refuse_user_presence() && let Some(w) = shown { w.request_redraw(); }
            } else {
                self.refuse_offscreen_in_shell();
            }
            // A callback that ran (a menu that couldn't open) may have asked to close, quit or
            // minimize.
            if self.app.rt().shell_request.is_none()
                && !self.app.rt().has_quit_consent()
                && !self.app.rt().has_user_close_request()
                && !self.app.rt().host.minimize.field()
            {
                return;
            }
        }
    }

    /// `cover` starts or stops covering the window. Covered, it stops pacing and rests, and is
    /// no longer live; uncovered, its first frame paints the settled state of what changed
    /// meanwhile (guarantee 8).
    pub(in crate::window) fn set_cover(&mut self, cover: Cover, on: bool) {
        let Some(l) = self.win.as_mut() else { return };
        #[cfg(target_os = "macos")]
        { l.native.prime.stop(); }
        let was = self.life.cover(cover, on);
        l.backoff_step(BackoffEvent::Uncovered);
        if was != self.life.covered() {
            l.presented = None;
        }
        let live = self.life.uncovered() && !l.minimized();
        if self.life.covered() {
            let _ = hold::step(&mut self.frame_hold, FrameHoldEvent::Reset);
            self.secure_input.set(false);
            l.stop_pacing();
            #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            let _ = l.native.poll_pace.step(crate::window::poll_pace::PollPaceEvent::Reset);
            self.idle = true;
            self.app.set_live_visible(live);
            self.app.rt_mut().cancel_timer_frame();
            self.edr_watch.reset_armed();
            self.rest_step(RestEvent::Unseen);
            if !self.launcher() && !rune_image::gpu_budget_active() {
                self.app.rt_mut().drop_images();
            }
            return;
        }
        // Its first frame uncovered draws what a covered one owed.
        #[cfg(target_os = "windows")]
        { l.covered_draw = l.covered_draw.step(CoveredDrawEvent::Drawn); }
        self.app.set_live_visible(live);
        let Some(l) = self.win.as_mut() else { return };
        sync_chrome_core(self.app.rt_mut(), l, self.chrome, self.titlebar);
        // Rebuild on uncover even when CGDirectDisplayID/NSView* are unchanged; create if missing.
        #[cfg(target_os = "macos")]
        if !l.native.mode.cpu_draws() {
            crate::platform::display_link::DisplayLink::rebuild_or_create_slot(&mut l.native.pacing, &l.window, &self.frame_wake, |p| self.pacing_config.apply(p));
        }
        if was {
            self.app.rt_mut().settle_reveal(); l.request_redraw(); self.reset_frame_hold();
        } else if self.app.rt().stale() {
            l.request_redraw(); self.reset_frame_hold();
        } else {
            self.release_frame_hold(); self.note_edr_screen_change();
        }
        #[cfg(target_os = "macos")] self.sync_display_frame_latency();
    }

    pub(in crate::window) fn rest_step(&mut self, event: RestEvent) {
        #[cfg(target_os = "macos")] if matches!(event, RestEvent::Unseen) { crate::platform::macos::launch::on_window_rest(self.slot as u64); }
        for effect in rest::step_with_delay(&mut self.rest, event, self.rest_after) {
            match effect {
                RestEffect::TrimUnused => self.trim_unused(),
                RestEffect::GiveBackUnused => self.give_back(false),
                RestEffect::GiveBackAll => self.give_back(true),
            }
        }
    }

    /// Runs a due non-blocking retry of what a give-back left in flight; once it retires on a
    /// rested window, the staging chunks it held are trimmed too.
    pub(in crate::window) fn retire_due(&mut self, now: crate::time::Instant) {
        if !self.retire.poll_due(now) { return; }
        #[cfg(target_os = "macos")] self.on_macos_drawable_retire_due();
        if self.rest == crate::window::Rest::Rested {
            if let Some((_, renderer)) = &mut self.gpu { renderer.trim_uploads(); }
            #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
            if let Some((_, renderer)) = &mut self.parked_gpu { renderer.trim_uploads(); }
        }
    }

    fn trim_unused(&mut self) {
        if super::app::trim_unused_app(&mut *self.app) {
            self.request_active_redraw();
        }
        if let Some((gpu, renderer)) = &mut self.gpu {
            let pools = self.retire.trim_unused(gpu, renderer, self.app.rt_mut(), self.native_handle.residency_detail());
            self.native_handle.sync_runtime_residency(self.app.rt(), pools);
        } else {
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            if let Some(p) = self.win.as_mut().and_then(|w| w.native.mode.cpu_painter_mut()) {
                p.trim_unused(&mut self.app.rt_mut().text.atlas.resident_caches);
            }
        }
        crate::window::rest::maybe_trim_heap();
    }

    fn give_back(&mut self, all: bool) { self.give_back_with_warning(all, false); }

    pub(in crate::window) fn give_back_with_warning(&mut self, all: bool, memory_warning: bool) {
        if let Some(w) = self.win.as_mut() && (all || !crate::window::Presented::is_valid(&w.presented)) {
            w.presented = None;
        }
        let launcher = self.launcher();
        let stale = if memory_warning {
            super::app::memory_warning_app(&mut *self.app, all, launcher)
        } else {
            super::app::give_back_app(&mut *self.app, all, launcher)
        };
        if stale { self.request_active_redraw(); }
        if let Some((gpu, renderer)) = &mut self.gpu {
            // Out of sight, what the last frame used goes too, and the staging chunks, without
            // waiting on the GPU: work still in flight retires on a later turn (`retire_due`).
            let pools = self.retire.give_back(gpu, renderer, self.app.rt_mut(), all, crate::time::now(), self.native_handle.residency_detail());
            self.native_handle.sync_runtime_residency(self.app.rt(), pools);
        } else {
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            if let Some(p) = self.win.as_mut().and_then(|w| w.native.mode.cpu_painter_mut())
                && p.give_back(all, &mut self.app.rt_mut().text.atlas.resident_caches) { self.app.rt_mut().invalidate(); }
        }
        #[cfg(target_os = "macos")]
        if !memory_warning { self.on_macos_drawable_rest(all); crate::platform::macos::launch::on_window_rest(self.slot as u64); }
        crate::window::rest::maybe_trim_heap();
    }
}
