//! Draining cross-thread `AppHandle` / `Shared` / waker updates on [`super::Host`].

use winit::event_loop::ActiveEventLoop;

use super::Host;
use crate::app::{Activation, WindowRequest};
use crate::window::DriverBridge;
use crate::window::state::{MinimizeEvent, Rest, WakeFacts, WakeWork};
use crate::window::surface::{Redraw, Win};

/// Whether a `WakeWork::Paint` drain reached a shown, uncovered, non-launcher Wayland host that
/// already paused live visibility and rested unseen after a stalled frame callback, with both its
/// redraw request and `TimerFrame` ask still latched.
///
/// Checks `timer_frame_asked` rather than `TimerFrame::stalled` because `Host::new_events_in_turn`
/// calls `stalled_again(now)` when entering unseen rest, advancing `asked` to `now` for the next
/// 250 ms while the window is already stalled and `!live_visible`. A visible window waiting on a
/// normal `< 250 ms` frame callback has `live_visible == true` and stays on the paint path.
#[doc(hidden)] pub const fn is_wayland_stalled_wake(
    wayland: bool,
    launcher: bool,
    live_visible: bool,
    rest: Rest,
    redraw_asked: bool,
    timer_frame_asked: bool,
) -> bool {
    wayland
        && !launcher
        && !live_visible
        && matches!(rest, Rest::Rested)
        && redraw_asked
        && timer_frame_asked
}

impl Host {
    /// Applies everything other threads asked for since the last wake-up. A `wake` polls a
    /// hidden window first, so a reveal in the same turn sees what `poll` changed.
    #[doc(hidden)] pub fn drain(&mut self, event_loop: &ActiveEventLoop, wake: bool) {
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        crate::overlay::runtime_hooks::shell_presenters::drag_out_pump_x11();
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
        let answered = self.app.popup_answer(&mut self.popup)
            | self.file_dialog.answer_core(self.app.rt_mut())
            | self.app.rt_mut().take_share_answers()
            | self.app.rt_mut().take_auth_session_answers()
            | self.app.rt_mut().take_open_with_results()
            | self.app.rt_mut().take_open_url_results()
            | self.app.rt_mut().take_trash_answers();
        let producer_only = !(clipboard || captured || answered);
        #[cfg(all(target_os = "linux", feature = "dbus"))]
        if self.menus.needs_window_attach() && let Some(w) = &self.win {
            self.menus.attach_window(&w.window, self.wake.clone());
        }
        // Keep any active Metal pose lease alive across `drain_window` so non-mutating
        // `AppHandle::update_if` callbacks (including UI-thread stalls) do not interrupt worker
        // presentation; revoke immediately below if the drain actually mutated state or requested
        // host/window/shell work.
        let (commits_before, repaint_before, was_animating) = (
            self.app.rt().commit_generation(),
            self.app.rt().paint.repaint_pending,
            self.app.rt().animating || self.app.compositor_animating(),
        );
        let (requests, had_updates, updated) = self.app.drain_window(&self.shortcuts, &mut self.menus);
        if self.app.rt().commit_generation() != commits_before
            || (!repaint_before && self.app.rt().paint.repaint_pending)
        {
            // An `AppHandle::inspect` call stepped a zero-dt frame during drain: clear
            // resting-frame caches so the next paced draw presents it instead of skipping.
            if !was_animating && self.app.rt().animating {
                self.clock.hold(crate::time::now());
            }
            self.idle = false;
            if let Some(w) = self.win.as_mut() {
                crate::window::Presented::invalidate(&mut w.presented);
                w.timer_frame.no_longer_quiet();
                w.loop_frame.touched();
            }
        }
        let poll_only = requests.poll_only();
        let changed = clipboard
            || captured
            || answered
            || updated
            || self.app.rt().drag_ends_pending()
            || self.app.rt().has_pending_frame_captures()
            || self.app.rt().has_pending_after_presented();
        // Only updates that changed nothing (`AppHandle::update_if`), or an empty startup drain
        // after `try_create` already drew the first frame, ran: no poll, no frame.
        let mut quiet = (had_updates || (!wake && !stale_before))
            && !changed
            && requests.only_updates()
            && !self.app.rt().patch_pending()
            && (stale_before || !self.app.rt().needs_commit())
            && !self.app.compositor_animating();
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
        let keep_stall = crate::window::host::draw::stall_step::drain_keeps_stall_present(
            poll_only,
            self.app.has_compositor(),
            self.app.rt().has_pending_frame_captures(),
            self.app.rt().has_pending_after_presented(),
        );
        if !keep_stall { self.revoke_stall_present(); } else { self.drain_stall_present_records(); }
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
        let retired = self.retired_app_owner;
        let shows = !retired
            && (matches!(requests.window, Some(WindowRequest::Show | WindowRequest::Open(_)))
                || (requests.release_first_present && self.first_present.is_held()));
        let polled = wake && !quiet && self.poll_hidden(event_loop, shows);
        if !retired {
            if let Some(position) = requests.position { self.set_position(event_loop, position); }
            if let Some(position) = requests.logical_position { self.set_logical_position(event_loop, position); }
            if let Some(place) = requests.place { self.place(event_loop, place); }
            if let Some(request) = requests.window {
                self.native_handle.record_host_visibility_applied(&request);
                self.window_request(event_loop, request);
            }
            if requests.release_first_present {
                self.release_first_present(event_loop);
            }
            if requests.activation == Some(Activation::Focus) { self.focus(event_loop); }
            // After the show it may follow; `focus` and `minimize` are last-wins (`AppHandle`).
            if requests.activation == Some(Activation::Minimize) {
                self.app.rt_mut().minimize_step(MinimizeEvent::Asked);
            }
        }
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
        let launcher = self.launcher();
        let work = WakeWork::of(
            WakeFacts {
                window: self.win.is_some(),
                launcher,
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
            WakeWork::Paint
                if is_wayland_stalled_wake(
                    self.wayland,
                    launcher,
                    self.app.rt().live_visible(),
                    self.rest,
                    self.win.as_ref().is_some_and(|w| matches!(w.redraw.get(), Redraw::Asked { .. })),
                    self.win.as_ref().is_some_and(|w| w.timer_frame.asked().is_some()),
                ) =>
            {
                // Run `covered_wake()` directly instead of `covered_frame()` so `TimerFrame`
                // keeps its `asked` latch (and `Redraw::Asked` + `WaylandState.redraw_flags`
                // stay armed) for uncover and subsequent `WakeEvent::App` turns.
                let now = crate::time::now();
                self.reset_frame_hold();
                if let Some(w) = &mut self.win {
                    w.timer_frame.no_longer_quiet();
                    if w.timer_frame.stalled(now) {
                        w.timer_frame.stalled_again(now);
                    }
                    w.window.request_redraw();
                }
                let _guard = offscreen.is_some().then(crate::compose::suppress_offscreen_dialogs);
                self.app.covered_wake();
                let _ = self.app.rt_mut().take_hold_frame();
                self.clipboard.flush_core(self.app.rt_mut());
                self.shell_with_native_dialogs(event_loop, offscreen.is_none());
                if offscreen.is_some() { self.clipboard.flush_core(self.app.rt_mut()); }
                if !self.life.finished() && !event_loop.exiting() {
                    self.app.rt_mut().schedule_pending_wakes();
                }
                true
            }
            WakeWork::Paint => {
                let now = crate::time::now();
                if let Some(w) = &mut self.win && urgent && !w.backing_off(now) { w.admit_urgent_frame(); }
                let can_hold = shown && self.can_hold_frame(self.app.compositor_animating(), now);
                let quiet_app = self.can_arm_quiet_app_wake(
                    wake,
                    producer_only && !answered && !offscreen_changed,
                    !stale_before,
                    untouched_before,
                    poll_only,
                    urgent,
                    asked_hold.is_none(),
                    shown,
                    now,
                );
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

    /// Runs a single [`Tx::in_window`](crate::Tx::in_window) callback scoped to this window's
    /// runtime without marking shared state dirty in sibling windows, then flushes clipboard,
    /// shell, accessibility, and redraw scheduling just like a quiet `AppHandle::update_if`.
    #[doc(hidden)] pub fn apply_window_tx_in_turn(
        &mut self,
        event_loop: &ActiveEventLoop,
        f: Box<dyn FnOnce(&mut crate::Tx)>,
    ) {
        if !self.started || self.life.finished() || self.poll_gpu_loss() {
            return;
        }
        let (shown, stale_before) = (self.shown_win().is_some(), self.app.rt().needs_commit());
        let updated = self.app.run_window_tx(f);
        self.clipboard.flush_core(self.app.rt_mut());
        let changed = updated
            || self.app.rt().patch_pending()
            || (!stale_before && self.app.rt().needs_commit())
            || self.app.rt().has_pending_frame_captures()
            || self.app.rt().has_pending_after_presented();
        let keep_stall = crate::window::host::draw::stall_step::drain_keeps_stall_present(
            true,
            self.app.has_compositor(),
            self.app.rt().has_pending_frame_captures(),
            self.app.rt().has_pending_after_presented(),
        );
        if !keep_stall {
            self.revoke_stall_present();
        } else if changed {
            self.drain_stall_present_records();
        }
        self.shell(event_loop);
        let answered = !changed
            && ((!stale_before && self.app.rt().needs_commit()) || self.app.rt().has_pending_input());
        if answered {
            self.clipboard.flush_core(self.app.rt_mut());
        }
        let changed = changed || answered;
        let urgent = self.app.rt_mut().take_urgent_frame() || self.app.rt().patch_pending();
        let asked_hold = self.app.rt_mut().take_hold_frame();
        let work = WakeWork::of(
            WakeFacts {
                window: self.win.is_some(),
                launcher: self.launcher(),
                visible: self.life.shown(),
                was_shown: shown,
                changed,
                quiet: !changed,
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
                self.covered_frame();
                self.shell(event_loop);
                true
            }
            WakeWork::Paint => {
                let now = crate::time::now();
                if let Some(w) = &mut self.win {
                    w.loop_frame.touched();
                    if urgent && !w.backing_off(now) {
                        w.admit_urgent_frame();
                    }
                }
                let can_hold = shown && self.can_hold_frame(self.app.compositor_animating(), now);
                self.arm_or_redraw_frame_hold(asked_hold, can_hold, now)
            }
        };
        if !framed {
            self.app.rt_mut().schedule_pending_wakes();
        }
        if !self.life.finished() {
            self.a11y_turn();
        }
        self.publish();
    }

    /// Releases an active [`WindowOptions::defer_first_present`](crate::WindowOptions::defer_first_present)
    /// hold, revealing the already-created window and scheduling a redraw with the latest state.
    /// No-op when no hold is active, the window is already shown, or no native window exists.
    #[doc(hidden)] pub fn release_first_present(&mut self, event_loop: &ActiveEventLoop) {
        if self.life.finished() || self.poll_gpu_loss() {
            self.first_present.cancel();
            return;
        }
        for effect in self.first_present.step(crate::window::state::FirstPresentEvent::Release) {
            let crate::window::state::FirstPresentEffect::Reveal { focus } = effect;
            #[cfg(target_os = "macos")]
            let focus = crate::platform::macos::handover::first_present_focus(
                focus,
                !self.macos_window.nonactivating_panel
                    && !self.transient.has_parent()
                    && self.win.as_ref().is_some_and(|w| {
                        crate::platform::macos::handover::can_apply_incoming_placement(&w.window)
                    }),
            );
            #[cfg(target_os = "windows")]
            let focus = crate::platform::win32::handover::first_present_focus(
                focus,
                self.win.as_ref().is_some_and(|w| {
                    crate::platform::win32::handover::is_incoming_window(&w.window)
                }),
            );
            if self.win.is_some() && !self.life.shown() {
                let reveal = crate::window::state::first_present_reveal(focus, self.wayland);
                self.reveal(event_loop, reveal, None);
                self.publish();
            }
        }
    }
}