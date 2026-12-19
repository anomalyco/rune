//! One-shot `Tx::after_presented` coordination on native windows ([`Host`]).

use super::Host;
use crate::PresentedOutcome;
use crate::frame::after_presented::{InlineU64s, WaitKind};
use crate::window::DriverBridge;

/// Returns `true` when Wayland `wp_presentation_feedback` outcomes contain any
/// [`PresentedOutcome::Presented`] completion — including `Presented(None)` when timestamp
/// conversion cannot map the compositor clock to `Instant` — signalling authoritative compositor
/// feedback so `Unpaced` mode exits immediately. `Discarded`-only batches return `false`.
#[cfg(any(
    test, feature = "test-hooks",
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
))]
#[doc(hidden)] pub fn has_wayland_presented_feedback(
    outcomes: &[(u64, PresentedOutcome)],
) -> bool {
    outcomes
        .iter()
        .any(|&(_, o)| matches!(o, PresentedOutcome::Presented(_)))
}

impl Host {
    /// Zero-allocation inline variant of [`Self::record_window_presented`].
    #[doc(hidden)] pub fn record_window_presented_inline(
        &mut self,
        ids: InlineU64s,
        wait: Option<WaitKind>,
    ) {
        if ids.is_empty() {
            return;
        }
        match wait {
            Some(kind) => {
                let wake_next = matches!(kind, WaitKind::NextTurn { .. });
                let evicted = self.after_presented.push_inline(kind, ids);
                if wake_next {
                    (self.wake)();
                }
                if !evicted.is_empty() {
                    let mut discarded = self.after_presented.take_completed_scratch();
                    evicted.extend_outcomes(PresentedOutcome::Discarded, &mut discarded);
                    self.deliver_window_after_presented(discarded);
                }
            }
            None => {
                let mut discarded = self.after_presented.take_completed_scratch();
                ids.extend_outcomes(PresentedOutcome::Discarded, &mut discarded);
                self.deliver_window_after_presented(discarded);
            }
        }
    }

    /// Records `ids` claimed by a just-presented visible window frame, waking the loop when
    /// using the next-turn-after-present fallback.
    #[doc(hidden)] pub fn record_window_presented(&mut self, ids: Vec<u64>, wait: Option<WaitKind>) {
        self.record_window_presented_inline(InlineU64s::from_vec(ids), wait);
    }

    /// Advances next-turn-after-present waits at the start of a new event-loop turn.
    #[doc(hidden)] pub fn after_presented_new_turn(&mut self) {
        self.after_presented.on_new_turn();
    }

    /// Drains ready next-turn-after-present callbacks and delivers them on the UI thread.
    #[doc(hidden)] pub fn poll_window_after_presented_next_turn(&mut self) {
        if self.after_presented.is_empty() {
            return;
        }
        let mut completed = self.after_presented.take_completed_scratch();
        self.after_presented.take_ready_next_turn(&mut completed);
        if !completed.is_empty() {
            self.deliver_window_after_presented(completed);
        } else {
            self.after_presented.recycle_completed_scratch(completed);
        }
    }

    /// Attaches a superseding Wayland `wp_presentation_feedback` sequence `seq` from a newly
    /// committed frame to any already-pending Wayland `after_presented` batches on this window.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn rearm_window_wayland_presentation(&mut self, seq: u64) {
        self.after_presented.rearm_wayland_presentation(seq);
    }

    /// Schedules at most one follow-up redraw commit per batch when Wayland discards the last
    /// tracked `wp_presentation_feedback` sequence on a live, shown window with no newer feedback
    /// armed.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn maybe_retry_wayland_presentation(&mut self) {
        if !self.wayland
            || !self.life.shown()
            || self.life.finished()
            || self.life.covered()
            || self.gpu_loss_failed()
        {
            return;
        }
        let Some(w) = self.win.as_mut() else { return };
        let inner = w.window.inner_size();
        if w.minimized() || inner.width == 0 || inner.height == 0 {
            return;
        }
        if !self.after_presented.claim_wayland_discard_retry() {
            return;
        }
        crate::window::Presented::invalidate(&mut w.presented);
        w.timer_frame.no_longer_quiet();
        w.loop_frame.touched();
        w.request_redraw();
    }

    /// Applies completed Wayland `wp_presentation_feedback` outcomes to any waiting window
    /// `after_presented` callbacks. When `allow_retry` is true and the window stays shown,
    /// schedules at most one bounded follow-up commit if a batch's last tracked sequence was
    /// discarded with no newer feedback armed.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn apply_wayland_after_presented(
        &mut self,
        outcomes: &[(u64, PresentedOutcome)],
        allow_retry: bool,
    ) {
        if outcomes.is_empty() {
            return;
        }
        self.apply_retained_present_outcomes(outcomes);
        if self.after_presented.is_empty() {
            return;
        }
        let mut completed = Vec::new();
        for &(seq, outcome) in outcomes {
            self.after_presented.complete_wayland_presentation(seq, outcome, &mut completed);
        }
        if !completed.is_empty() {
            self.deliver_window_after_presented(completed);
        }
        if allow_retry {
            self.maybe_retry_wayland_presentation();
        }
    }

    /// Applies completed platform drawable outcomes (macOS Metal / Windows DXGI) to any waiting
    /// window `after_presented` callbacks.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[doc(hidden)] pub fn apply_drawable_after_presented(
        &mut self,
        outcomes: &[(u64, PresentedOutcome)],
    ) {
        if outcomes.is_empty() {
            return;
        }
        self.apply_retained_present_outcomes(outcomes);
        if self.after_presented.is_empty() {
            return;
        }
        let mut completed = self.after_presented.take_completed_scratch();
        for &(seq, outcome) in outcomes {
            self.after_presented.complete_drawable(seq, outcome, &mut completed);
        }
        if !completed.is_empty() {
            self.deliver_window_after_presented(completed);
        } else {
            self.after_presented.recycle_completed_scratch(completed);
        }
    }

    /// Drains Metal drawable completions directly from the window's `present_log` for one-shot
    /// `Tx::after_presented` callbacks when `App::on_frame_presented` is not actively driving the
    /// log, mapping skipped Metal drawables (`presentedTime == 0.0`) to
    /// [`PresentedOutcome::Discarded`].
    #[cfg(target_os = "macos")]
    fn max_registered_macos_drawable_seq(&self) -> Option<u64> {
        let a = self.frame_presented.max_pending_drawable_seq();
        let b = self.after_presented.max_pending_drawable_seq();
        let c = self
            .app
            .rt()
            .paint
            .present
            .as_deref()
            .and_then(crate::present::PresentBridge::max_pending_drawable_seq);
        [a, b, c].into_iter().flatten().max()
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn drain_macos_after_presented_only(&mut self) {
        if !self.after_presented.has_pending_drawable() && !self.app.rt().has_pending_present_confirmations() {
            return;
        }
        let Some(log) = self.win.as_ref().and_then(|w| w.native.present_log.clone()) else {
            return;
        };
        let Some(max_seq) = self.max_registered_macos_drawable_seq() else {
            return;
        };
        let mut raw = self.after_presented.take_raw_callbacks_scratch();
        log.poll_callbacks_up_to(&mut raw, true, max_seq);
        if !raw.is_empty() {
            let mut outcomes = self.after_presented.take_outcomes_scratch();
            outcomes.extend(
                raw.drain(..)
                    .map(|(seq, at)| (seq, crate::frame::present_time::metal_drawable_outcome(at))),
            );
            self.after_presented.recycle_raw_callbacks_scratch(raw);
            self.apply_drawable_after_presented(&outcomes);
            self.after_presented.recycle_outcomes_scratch(outcomes);
        } else {
            self.after_presented.recycle_raw_callbacks_scratch(raw);
        }
        // Match `maybe_detach_macos_launch_hook`: keep the callback log active while a callback
        // delivered above queued another `Tx::after_presented` or active retained layers still
        // want presentation feedback.
        if !self.after_presented.has_pending_drawable()
            && !self.app.rt().has_pending_after_presented()
            && !self.app.rt().wants_present_feedback()
            && !self.app.rt().has_pending_present_confirmations()
            && !self.has_metal_pose_lease_or_undrained()
        {
            log.set_after_presented_active(false);
            self.maybe_detach_macos_launch_hook();
        }
    }

    /// Resolves any waiting DXGI drawable entries as `Presented(None)` when DXGI stops waiting
    /// (for example `DXGI_ERROR_UNSUPPORTED`).
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn resolve_dxgi_after_presented_without_clock(&mut self) {
        self.clear_retained_present_pending();
        if !self.after_presented.has_pending_drawable() {
            return;
        }
        let mut completed = Vec::new();
        self.after_presented.resolve_drawables_without_clock(&mut completed);
        if !completed.is_empty() {
            self.deliver_window_after_presented(completed);
        }
    }

    /// Answers every in-flight and pending `after_presented` callback with
    /// [`PresentedOutcome::Discarded`] (used on window hide, close, or GPU/surface loss).
    #[doc(hidden)] pub fn cancel_window_after_presented(&mut self) {
        self.after_presented.clear();
        #[cfg(target_os = "macos")]
        if let Some(log) = self.win.as_ref().and_then(|w| w.native.present_log.as_ref()) {
            log.clear_callbacks();
        }
        self.app.driver(|rt, app| rt.cancel_after_presented(app));
        #[cfg(target_os = "macos")]
        self.maybe_detach_macos_launch_hook();
    }

    /// Delivers completed `after_presented` callbacks on the UI thread, flushing requests and
    /// arming a quiet redraw check on the live window if shown.
    #[doc(hidden)] pub fn deliver_window_after_presented(&mut self, mut completed: Vec<(u64, PresentedOutcome)>) {
        let mut any = false;
        for (id, outcome) in completed.drain(..) {
            any |= self.app.driver(|rt, app| rt.deliver_after_presented(app, id, outcome));
        }
        self.after_presented.recycle_completed_scratch(completed);
        if !any {
            return;
        }
        self.clipboard.flush_core(self.app.rt_mut());
        self.app.rt_mut().schedule_pending_wakes();
        let _ = self.app.driver(|rt, app| rt.try_route_pending_pose_scroll(app));
        let pose_clean = {
            let rt = self.app.rt();
            !rt.needs_commit()
                && !rt.stale()
                && !rt.live_pending()
                && !rt.has_pending_input()
                && rt.can_pose_only_frame_ignoring_poll()
        };
        if let Some(w) = self.win.as_mut()
            && self.life.shown()
        {
            if crate::window::Presented::is_valid(&w.presented) && !self.app.rt().has_pending_after_presented() && !self.app.rt().has_pending_frame_captures() {
                w.timer_frame.quiet();
            } else {
                w.timer_frame.no_longer_quiet();
            }
            if pose_clean {
                w.loop_frame.touched_wheel();
            } else {
                w.loop_frame.touched();
            }
            w.request_redraw();
        }
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn poll_dxgi_present(&mut self) {
        let has_retained = self.app.rt().has_pending_present_confirmations();
        if !self.frame_presented.has_pending() && !self.after_presented.has_pending_drawable() && !has_retained {
            if let Some(w) = self.win.as_mut() { w.native.dxgi_present.clear_waiting(); }
            return;
        }
        let mut retained_drawables = Vec::new();
        if has_retained {
            self.collect_waiting_retained_drawables(&mut retained_drawables);
        }
        let Some(w) = self.win.as_mut() else { return };
        if w.native.present.is_in_flight() {
            let hz = super::draw::display_hz(w);
            w.native.dxgi_present.defer_poll_while_in_flight(crate::time::now(), hz);
            return;
        }
        let Some(surface) = w.surface.as_ref() else { return };
        let hz = super::draw::display_hz(w);
        let mut after_comps = Vec::new();
        let stopped = w.native.dxgi_present.poll_surface(surface, &mut self.frame_presented, &self.after_presented, &retained_drawables, crate::time::now(), hz, &mut after_comps);
        let outcomes: Vec<_> = after_comps.into_iter().map(|(seq, at)| (seq, PresentedOutcome::Presented(at))).collect();
        self.apply_drawable_after_presented(&outcomes);
        if stopped { self.resolve_dxgi_after_presented_without_clock(); }
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn poll_wayland_present(&mut self) {
        self.poll_wayland_present_with(true);
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn poll_wayland_present_with(&mut self, allow_retry: bool) {
        let waiting = self.frame_presented.wanted() || self.after_presented.has_in_flight_wayland_presentation() || self.app.rt().has_pending_present_confirmations();
        let Some(wp) = self.win.as_mut().filter(|_| self.wayland).and_then(|w| w.native.wayland_present.as_mut()).filter(|wp| waiting || wp.needs_wake_on_read()) else { return };
        let mut outcomes = Vec::new();
        wp.poll_outcomes(&mut outcomes);
        if !outcomes.is_empty() {
            let had_presented = has_wayland_presented_feedback(&outcomes);
            self.frame_presented.apply_completions(outcomes.iter().map(|&(seq, o)| (seq, o.presented_at())));
            self.apply_wayland_after_presented(&outcomes, allow_retry);
            if had_presented
                && let Some(w) = self.win.as_ref()
                && w.note_settle_pace_compositor_feedback()
                && !self.idle
                && self.life.uncovered()
                && !w.minimized()
                && !w.backing_off(crate::time::now())
            {
                w.request_redraw();
            }
        }
    }
}

impl Host {
    /// Drains any landed presentation timestamps on the active platform without blocking.
    #[doc(hidden)] pub fn drain_frame_presented(&mut self) { self.drain_frame_presented_with(true); }

    /// Drains landed presentation timestamps, optionally suppressing Wayland discard retries
    /// during close, hide, surface replacement, or GPU device loss.
    #[cfg_attr(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))), allow(unused_variables))]
    #[doc(hidden)] pub fn drain_frame_presented_with(&mut self, allow_wayland_retry: bool) {
        #[cfg(target_os = "macos")]
        {
            let lease_flags = self.drain_metal_pose_lease_records();
            if let Some(max_seq) = self.max_registered_macos_drawable_seq() {
                let mut comps = self.after_presented.take_outcomes_scratch();
                self.frame_presented.drain_up_to_with(max_seq, |seq, at| {
                    comps.push((seq, crate::frame::present_time::metal_drawable_outcome(at)));
                });
                self.apply_drawable_after_presented(&comps);
                self.after_presented.recycle_outcomes_scratch(comps);
                if (self.after_presented.has_pending_drawable() || self.app.rt().has_pending_present_confirmations()) && !self.frame_presented.has_pending() {
                    self.drain_macos_after_presented_only();
                }
            }
            self.finish_metal_pose_lease_drain(lease_flags);
        }
        #[cfg(target_os = "windows")]
        self.poll_dxgi_present();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.poll_wayland_present_with(allow_wayland_retry);
        self.poll_window_after_presented_next_turn();
    }

    /// Drains landed completions, then drops orphaned in-flight presentation tracking after a
    /// surface replacement, hide, release, or device loss.
    #[doc(hidden)] pub fn reset_frame_presented(&mut self) {
        self.frame_reports.clear_input();
        self.drain_frame_presented_with(false);
        self.frame_presented.reset(); self.clear_retained_present_pending();
        #[cfg(target_os = "windows")]
        if let Some(w) = self.win.as_mut() { w.native.dxgi_present.reset(); }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(wp) = self.win.as_mut().and_then(|w| w.native.wayland_present.as_mut()) { wp.reset(); }
    }
}
