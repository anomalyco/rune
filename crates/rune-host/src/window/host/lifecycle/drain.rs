//! Draining cross-thread `AppHandle` / `Shared` / waker updates on [`super::Host`].

use winit::event_loop::ActiveEventLoop;

use super::Host;
use crate::app::{Activation, WindowRequest};
use crate::window::DriverBridge;
use crate::window::state::{MinimizeEvent, WakeFacts, WakeWork};
use crate::window::surface::Win;

impl Host {
    /// Applies everything other threads asked for since the last wake-up. A `wake` polls a
    /// hidden window first, so a reveal in the same turn sees what `poll` changed.
    #[doc(hidden)] pub fn drain(&mut self, event_loop: &ActiveEventLoop, wake: bool) {
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        crate::overlay::runtime_hooks::shell_presenters::drag_out_pump_x11();
        if self.poll_gpu_loss() { self.drain_terminal(event_loop, wake); return; }
        if wake && self.app.compositor_offscreen_pending() && self.app.rt().has_input_waiting() {
            #[cfg(target_os = "macos")]
            self.revoke_metal_pose_lease();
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
            | self.app.rt_mut().take_open_with_results()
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
        let (requests, had_updates, updated) = self.app.drain_window(&self.shortcuts, &mut self.menus);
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
        // A pure worker-drain wake (e.g. from `ThreadedPresenter`'s observer while a Metal pose
        // lease is active) carries no updates, no `AppHandle::wake()` (`only_updates()`), and no
        // window requests; treat it as quiet so draining does not revoke the lease.
        #[cfg(target_os = "macos")]
        if self.has_active_metal_pose_lease()
            && !changed
            && !had_updates
            && requests.only_updates()
            && poll_only
            && !self.app.rt().patch_pending()
            && (stale_before || !self.app.rt().needs_commit())
            && !self.app.compositor_animating()
        {
            quiet = true;
        }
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
        #[cfg(target_os = "macos")]
        if !quiet
            || changed
            || !requests.only_updates()
            || !poll_only
            || self.app.rt().shell_request.is_some()
            || self.app.rt().host.window_frame.is_some()
            || self.app.rt().host.window_opacity.is_some()
        {
            self.revoke_metal_pose_lease();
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
        if requests.activation == Some(Activation::Minimize) {
            self.app.rt_mut().minimize_step(MinimizeEvent::Asked);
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
        #[cfg(target_os = "macos")]
        if !matches!(work, WakeWork::Nothing) {
            self.revoke_metal_pose_lease();
        }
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
        #[cfg(target_os = "macos")]
        if self.has_metal_pose_lease_or_undrained() && !self.life.finished() && self.win.is_some() {
            self.drain_frame_presented();
        }
    }
}