//! When an overlay advances, commits, wakes and syncs: the turns that run without drawing, a
//! missed frame's wait, queued clipboard and drag-end delivery, and the timer that wakes it.

use super::*;
use crate::window::DriverBridge;

impl OverlayCore {
    /// Builds and hands over a requested primary selection in the current turn, shown or hidden,
    /// without waiting for a drawn frame.
    #[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
    #[doc(hidden)] pub fn primary_due(&mut self, app: &mut dyn OverlayApp) {
        if !app.rt().primary_selection_wanted() { return; }
        app.driver(|rt, app| rt.serve_primary(app));
        self.clipboard.flush_core(app.rt_mut());
    }

    /// Delivers clipboard replies or secret-copy changes from the worker. A shown overlay steps
    /// them on its next drawn frame; a hidden or occluded one advances now.
    #[doc(hidden)] pub fn clipboard_due(&mut self, app: &mut dyn OverlayApp) {
        #[cfg(target_os = "linux")]
        self.primary_due(app);
        let sub = if !self.subtree_readbacks.is_empty() {
            let device = self.gpu.as_deref().map(|g| &g.device);
            let lost = self.gpu.as_deref().is_none_or(|g| g.is_lost());
            let completed = self.subtree_readbacks.poll(device, lost);
            app.rt_mut().resolve_subtree_captures(completed)
        } else {
            false
        };
        let cb = self.clipboard.receive_core(app.rt_mut());
        let cap = self.frame_capture.receive_core(app.rt_mut());
        let ow = app.rt_mut().take_open_with_results();
        let ou = app.rt_mut().take_open_url_results();
        let trash = app.rt_mut().take_trash_answers();
        if !cb && !cap && !sub && !ow && !ou && !trash { return; }
        self.dirty = true;
        if self.frameless() { self.advance(app); }
    }

    /// Delivers drag ends a host reported. An `on_drag_start` may have hidden the overlay;
    /// its `on_drag_end` still runs.
    #[doc(hidden)] pub fn drag_ends_due(&mut self, app: &mut dyn OverlayApp) {
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        crate::platform::x11::drag_source::pump();
        if !app.rt().drag_ends_pending() { return; }
        self.dirty = true;
        if self.frameless() { self.advance(app); }
    }

    #[doc(hidden)] pub fn advance(&mut self, app: &mut dyn OverlayApp) { self.advance_at(app, crate::time::now()); }

    /// An overlay that draws nothing delivers queued input without drawing, such as the
    /// releases of the modifier keys held when it hid, rather than when it next shows.
    #[doc(hidden)] pub fn hidden_input(&mut self, app: &mut dyn OverlayApp) {
        if !self.presence.drawing()
            && !self.dialog_suspend.is_suspended()
            && (app.rt().has_input_waiting() || app.rt().keys_queued() || app.rt().drag_ends_pending())
        {
            self.advance(app);
        }
    }

    /// Drains queued keyboard input immediately without acquiring, encoding, or presenting a
    /// drawable when [`KeyboardDispatch::Immediate`](crate::KeyboardDispatch::Immediate) is
    /// active for this key-taking overlay. Visual presentation still waits for normal pacing.
    #[doc(hidden)] pub fn dispatch_immediate_keyboard(&mut self, app: &mut dyn OverlayApp) -> bool {
        if !self.options.keys.takes_keys() {
            return false;
        }
        self.keyboard_dispatch.effective().is_immediate() && self.run_immediate_dispatch(app)
    }

    /// Drains queued pointer press/release input immediately without acquiring, encoding, or
    /// presenting a drawable when [`PointerDispatch::Immediate`](crate::PointerDispatch::Immediate)
    /// is active for this input-taking overlay. Visual presentation still waits for normal pacing.
    #[doc(hidden)] pub fn dispatch_immediate_pointer(&mut self, app: &mut dyn OverlayApp) -> bool {
        if self.options.input.resolved(self.interactive) == OverlayInput::None {
            return false;
        }
        self.pointer_dispatch.effective().is_immediate() && self.run_immediate_dispatch(app)
    }

    /// Drains queued injected pointer press/release input immediately when
    /// [`PointerDispatch::Immediate`](crate::PointerDispatch::Immediate) is active (injected
    /// presses intentionally work even under [`OverlayInput::None`]).
    #[doc(hidden)] pub fn dispatch_immediate_injected_pointer(&mut self, app: &mut dyn OverlayApp) -> bool {
        self.pointer_dispatch.effective().is_immediate() && self.run_immediate_dispatch(app)
    }

    pub(crate) fn run_immediate_dispatch(&mut self, app: &mut dyn OverlayApp) -> bool {
        if !app.rt().has_input_waiting() {
            return false;
        }
        let now = crate::time::now();
        let compositing = app.compositor_animating();
        let can_hold = self.can_hold_frame(app, now);
        let _ = app.rt_mut().take_hold_frame();
        if !app.immediate_input_step(true, &mut self.clock, now, compositing) {
            return false;
        }
        let asked_hold = app.rt_mut().take_hold_frame();
        self.quiet.step(frame::QuietEvent::Forget);
        self.dirty = true;
        self.idle = false;
        if let Some(backdrop) = app.rt_mut().host.window_backdrop_request.take() {
            self.window_backdrop = backdrop;
            self.sync_window_backdrop(app.rt_mut(), false);
        }
        let closed = self.take_shell_close(app);
        self.take_window_requests(app.rt_mut());
        self.clipboard.flush_core(app.rt_mut());
        if closed {
            return true;
        }
        self.begin_drag_out(app.rt_mut());
        self.open_popup(app);
        self.open_file_dialog(app);
        let live = self.presence.shown() && !self.presence.occluded();
        if self.presence.shown() {
            let _ = self.sync_ime(app);
            self.publish_regions(app.rt());
            self.apply_cursor(app.rt());
        }
        crate::haptics::flush_live(app.rt_mut(), live);
        let can_hold = can_hold && !self.closed && !self.gpu_loss_failed() && !self.frameless() && !self.presence.fading();
        self.arm_frame_hold(asked_hold, can_hold, now);
        true
    }

    /// Handle updates, and the `setup` waker (new data arrived) re-runs the view. A shown
    /// overlay draws a frame, which polls; a hidden one polls now, as for a due timer, and
    /// re-runs the view when it shows (`advance_at`).
    /// Updates that changed nothing (`update_if`) only deliver their requests.
    #[doc(hidden)] pub fn apply_wake(&mut self, app: &mut dyn OverlayApp, woken: bool) {
        let _ = app.rt_mut().take_hold_frame();
        let (queued, updated) = app.drain_updates();
        self.apply_wake_drained(app, woken, queued, updated);
    }

    #[doc(hidden)] pub fn apply_wake_drained(&mut self, app: &mut dyn OverlayApp, woken: bool, queued: bool, updated: bool) {
        let now = crate::time::now();
        let can_hold = self.can_hold_frame(app, now);
        if woken { app.rt_mut().invalidate(); }
        #[cfg(target_os = "windows")]
        let pasted = {
            let pastes = self
                .live_window()
                .map_or(0, |w| crate::platform::win32::wm_paste::take(w));
            if pastes > 0 && self.presence.shown() && !self.closed {
                let _ = self.run_immediate_dispatch(app);
                if self.presence.shown() && !self.closed {
                    app.driver(|rt, drv| {
                        for _ in 0..pastes {
                            rt.perform_edit_action(drv, crate::runtime::EditAction::Paste);
                        }
                    });
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        #[cfg(not(target_os = "windows"))]
        let pasted = false;
        if queued || woken || pasted { self.clipboard.flush_core(app.rt_mut()); }
        if self.take_shell_close(app) {
            return;
        }
        if queued || woken || pasted { self.begin_drag_out(app.rt_mut()); }
        let urgent = app.rt_mut().take_urgent_frame();
        let asked_hold = app.rt_mut().take_hold_frame();
        if !woken && !updated {
            if !queued { return; }
            // A pop-up or file dialog they asked for may be answered at once, running its callback: a change.
            let stale = app.rt().needs_commit();
            self.open_popup(app);
            let dialog_answered = self.open_file_dialog(app);
            if !dialog_answered && (stale || !app.rt().needs_commit()) && !app.rt().has_pending_input() {
                crate::platform::reopen::dispatch_app_hide(app.rt_mut(), false);
                app.rt_mut().schedule_pending_wakes();
                return;
            }
            self.clipboard.flush_core(app.rt_mut());
        }
        self.dirty = true; // Queued updates already invalidate the cache before polling.
        #[cfg(target_os = "macos")]
        if urgent && !self.frameless() && !self.backoff.waiting(now)
            && let Some(pacing) = self.surface.live_mut().and_then(|l| l.pacing.as_mut())
        {
            pacing.admit_once();
        }
        #[cfg(target_os = "windows")]
        if urgent && !self.frameless() && !self.backoff.waiting(now)
            && let Some(live) = self.surface.live_mut()
        {
            live.compositor_pace.admit_once();
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let _ = urgent;
        if self.frameless() {
            self.reset_frame_hold();
            // While suspended for an active file dialog, defer advancing queued input/answers so
            // suspension reconciliation restores the overlay before `on_answer` runs.
            if !self.dialog_suspend.is_suspended() {
                // Register timer requests even before the first show; hidden or occluded overlays
                // don't draw.
                self.advance(app);
            }
        } else {
            self.arm_frame_hold(asked_hold, can_hold, now);
            if self.frame_hold.is_holding() {
                self.idle = false;
            }
        }
    }

    /// Runs a poll-only wake (such as a child Wayland popup event on a layer-shell overlay)
    /// without invalidating or redrawing the overlay unless `poll` itself changes visible state,
    /// and without waiting for an in-flight overlay `wl_surface.frame` callback.
    #[doc(hidden)] pub fn apply_poll_wake(&mut self, app: &mut dyn OverlayApp) {
        if self.closed || self.dialog_suspend.is_suspended() {
            return;
        }
        let now = crate::time::now();
        if !self.frameless() && !self.backing_off(now) && (!self.idle || self.dirty) {
            // A drawn frame is already queued or animating on this overlay and will run `poll`.
            return;
        }
        let (stale, needs_input) = app.driver(|rt, drv| {
            let stale = rt.poll_alone(drv);
            if rt.has_pending_input() || rt.drag_ends_pending() {
                let polled = rt.clock;
                rt.frame.set_follow_up_poll(polled);
                return (stale, true);
            }
            rt.frame.schedule_pending_wakes_from(rt.clock);
            (stale, false)
        });
        let _ = app.rt_mut().take_hold_frame();
        let closed = self.take_shell_close(app);
        self.take_window_requests(app.rt_mut());
        self.clipboard.flush_core(app.rt_mut());
        if closed {
            return;
        }
        self.begin_drag_out(app.rt_mut());
        self.open_popup(app);
        let dialog_answered = self.open_file_dialog(app);
        if needs_input && self.frameless() {
            self.commit_at(app, now);
            return;
        }
        if stale
            || needs_input
            || dialog_answered
            || app.rt().needs_commit()
            || app.rt().has_pending_input()
        {
            self.dirty = true;
            if !self.presence.drawing() && self.retained() && app.rt().needs_commit() {
                self.hidden_pace.changed(now);
            }
        }
    }

    /// Wayland layer-shell: true while a presented frame's `wl_surface.frame` callback is
    /// outstanding and the GPU device is still live, so the overlay must not acquire or present
    /// again until the compositor answers.
    #[doc(hidden)] pub fn awaiting_layer_frame(&self) -> bool {
        if self.has_pending_layer() {
            return true;
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let surface_ready = match self.surface.live().map(|l| &l.backing) {
            Some(Backing::Layer(layer)) => layer.frame_ready(),
            _ => true,
        };
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let surface_ready = true;
        #[cfg(any(test, feature = "test-hooks"))]
        let surface_ready = surface_ready && !self.layer_frame_pending;
        let lost = self.gpu.as_ref().is_some_and(|gpu| gpu.is_lost());
        frame::is_awaiting_frame(surface_ready, lost)
    }

    /// Hidden, shown but not on screen, or awaiting a Wayland layer frame callback: no frame will
    /// come on its own to run what's due.
    #[doc(hidden)] pub fn frameless(&self) -> bool {
        frame::is_frameless(self.presence.drawing(), self.presence.occluded(), self.awaiting_layer_frame())
    }

    #[doc(hidden)] pub fn advance_at(&mut self, app: &mut dyn OverlayApp, now: Instant) {
        // Covered, asleep or awaiting a Wayland layer frame callback, a shown overlay only polls.
        // What it would commit waits for the next drawn frame, which resumes running motion and
        // starts new motion fresh (`step`). Hidden, an overlay only polls too, and its view waits
        // for the frame that shows it; a retained one commits at most every `HIDDEN_REFRESH` to
        // keep its cached frame near. Input and drag ends still run their handlers now.
        let handlers = app.rt().has_pending_input() || app.rt().drag_ends_pending();
        let polls_only = !handlers && if self.presence.drawing() {
            frame::polls_only_when_drawing(self.presence.shown(), self.presence.occluded(), self.awaiting_layer_frame())
        } else {
            !self.retained() || !self.hidden_pace.ready(now)
        };
        if !polls_only { return self.commit_at(app, now); }
        if app.poll_hidden_for_wake() { return self.commit_at(app, now); }
        let _ = app.rt_mut().take_hold_frame();
        let closed = self.take_shell_close(app);
        self.take_window_requests(app.rt_mut());
        self.clipboard.flush_core(app.rt_mut());
        if closed {
            return;
        }
        self.begin_drag_out(app.rt_mut());
        self.open_popup(app);
        self.open_file_dialog(app);
        if self.presence.drawing() {
            self.dirty = true;
        } else if app.rt().needs_commit() {
            self.dirty = true;
            if self.retained() { self.hidden_pace.changed(now); }
        }
    }

    /// Runs a frame without drawing: handlers, poll, the view and layout.
    #[doc(hidden)] pub fn commit_at(&mut self, app: &mut dyn OverlayApp, now: Instant) {
        let commits = app.rt().stats.commits;
        if self.retained() {
            app.frame_split(now.saturating_duration_since(self.clock.last()).as_secs_f64(), 0.0);
            self.clock.hold(now);
        } else {
            app.frame(0.0);
        }
        app.drain_hidden_input();
        let _ = app.rt_mut().take_hold_frame();
        let closed = self.take_shell_close(app);
        self.take_window_requests(app.rt_mut());
        self.clipboard.flush_core(app.rt_mut());
        if !closed {
            self.begin_drag_out(app.rt_mut());
            self.open_popup(app);
            self.open_file_dialog(app);
        }
        let rt = app.rt();
        if !self.presence.drawing() && rt.stats.commits != commits { self.hidden_pace.rendered(now); }
        // Even a transition that finished in this step needs its current pixels submitted.
        // A scheduling-only poll with no motion still preserves the prepared frame.
        if rt.stats.commits != commits || rt.animating || !self.idle {
            self.dirty = true;
            self.idle = false;
        }
        if self.masks_released() {
            app.rt_mut().drop_hidden_masks();
        }
    }

    #[doc(hidden)] pub fn wake_due(&mut self, app: &mut dyn OverlayApp, now: Instant) {
        self.presence_due(app, now);
        self.poll_activation_tokens(now);
        self.tick_frame_hold(now);
        self.rest_step(app, crate::window::RestEvent::Woke { now }, now);
        let retired = self.retire.poll_due(now);
        #[cfg(target_os = "macos")]
        self.poll_hidden_drawable_drain(now, retired);
        if retired && self.rest == crate::window::Rest::Rested && let Some(renderer) = &self.renderer {
            renderer.trim_uploads();
        }
        // Paced to a frame interval: a hidden or covered overlay's poll that keeps asking for
        // the next frame runs once a frame, however often other events turn the loop.
        let deadline = self.poll_deadline(app.rt());
        if deadline.is_some_and(|deadline| deadline <= now) {
            // Backing off, the frame waits for the retry and would leave the timer due.
            if !self.frameless() && !self.backing_off(now) {
                // Like the window host, poll once in the upcoming frame, after acquiring
                // the drawable. A false poll result does not keep the display loop alive.
                // Resting, it may draw nothing new (`Quiet`).
                self.reset_frame_hold();
                self.quiet.step(frame::QuietEvent::TimerDue { resting: self.idle && !self.dirty });
                self.dirty = true;
            } else {
                // No frame will come to run it in time: a hidden, occluded or backing-off
                // overlay steps without drawing, so its timers fire (and may hide it) on time.
                self.advance_at(app, now);
                self.turn_frame.step(frame::TurnEvent::WakeStepped);
            }
        }
        // A hidden retained overlay's paced commit of what changed since its last.
        if !self.presence.drawing() && self.hidden_pace.take_due(now) { self.advance_at(app, now); }
        if self.backoff.deadline().is_some_and(|at| at <= now) {
            self.backoff_step(crate::window::BackoffEvent::Lapsed);
            self.dirty = true;
        }
    }

    /// A frame with no drawable still runs what it would have (updates, poll, due timers)
    /// without drawing, as a hidden overlay does, unless it already `stepped`. The next try
    /// waits, with the display link stopped so no tick tries sooner.
    #[doc(hidden)] pub fn missed(&mut self, app: &mut dyn OverlayApp, missed: crate::window::Missed, paced: bool, stepped: bool) {
        self.missed_at(app, missed, paced, stepped, crate::time::now());
    }

    #[doc(hidden)] pub fn missed_at(&mut self, app: &mut dyn OverlayApp, missed: crate::window::Missed, paced: bool, stepped: bool, now: Instant) {
        self.quiet.step(frame::QuietEvent::Forget);
        self.turn_frame.step(frame::TurnEvent::FrameMissed);
        if stepped {
            self.take_window_requests(app.rt_mut());
            self.begin_drag_out(app.rt_mut());
            self.clipboard.flush_core(app.rt_mut());
        } else {
            self.advance_at(app, now);
        }
        crate::haptics::flush_live(app.rt_mut(), false);
        self.backoff_step(crate::window::BackoffEvent::Missed { missed, paced, now });
        let pacing = self.pacing_state(missed != crate::window::Missed::Occluded);
        self.meter.set_pacing(pacing);
    }

    /// Steps the overlay's wait after a frame it couldn't draw, and carries out what that asks:
    /// a display link that would draw sooner than the wait stops.
    #[doc(hidden)] pub fn backoff_step(&mut self, event: crate::window::BackoffEvent) {
        for effect in self.backoff.step(event) {
            match effect {
                crate::window::BackoffEffect::StopPacing => {
                    #[cfg(target_os = "macos")]
                    if let Some(pacing) = self.surface.live_mut().and_then(|l| l.pacing.as_mut()) { pacing.stop(); }
                    #[cfg(target_os = "windows")]
                    if let Some(live) = self.surface.live_mut() { live.compositor_pace.stop(); }
                }
            }
        }
    }

    /// Waiting for a missed frame's retry, or for the timer pacing unpaced motion.
    #[doc(hidden)] pub fn backing_off(&self, now: Instant) -> bool { self.backoff.waiting(now) }

    /// What paces the overlay's frames, for its stats.
    #[doc(hidden)] pub fn pacing_state(&self, moving: bool) -> crate::Pacing {
        #[cfg(target_os = "macos")]
        return crate::platform::display_link::pacing(self.surface.live().and_then(|l| l.pacing.as_ref()), moving);
        #[cfg(target_os = "windows")]
        if moving && self.surface.live().is_some_and(|l| l.compositor_pace.paced()) {
            return crate::Pacing::DisplayLink;
        }
        #[cfg(not(target_os = "macos"))]
        crate::window::pacing_for_present_mode(moving, self.surface.live().map_or(rune_gpu::PresentMode::AutoVsync, |l| l.config.present_mode))
    }
}
