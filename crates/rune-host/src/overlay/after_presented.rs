//! One-shot `Tx::after_presented` and `OverlayHandle::after_presented` coordination inside
//! [`OverlayCore`].
//!
//! Ordinary overlay frames pay zero cost: `wp_presentation` is probed lazily only on the first
//! frame that actually registered a callback, and `wp_presentation_feedback` is requested only
//! on frames with pending callbacks. On Wayland layer-shell surfaces without `wp_presentation`,
//! the existing `wl_surface.frame` callback serves as fallback (`Presented(None)`). Off Wayland
//! (and on Wayland toplevels without `wp_presentation`), callbacks run in the event-loop turn
//! after present (`Presented(None)`). Hiding, closing, or losing the surface or GPU while waiting
//! reports [`PresentedOutcome::Discarded`]. Callbacks queued while already hidden wait for the
//! next `show()`.

use super::*;
use crate::PresentedOutcome;
use crate::frame::after_presented::WaitKind;
use crate::window::DriverBridge;

/// Maximum time a dirty live Wayland layer surface holds staged updates behind an unreturned
/// `wl_surface.frame` callback before bypassing it so a covered overlay cannot hang indefinitely.
/// Absorbs normal 1–3 frame (`16–51 ms`) waits so visible updates still commit atomically.
#[doc(hidden)] pub const STAGED_FRAME_CALLBACK_TIMEOUT: Duration = Duration::from_millis(200);

/// Decision for a dirty live Wayland layer surface holding staged updates while awaiting a
/// `wl_surface.frame` callback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum StagedFrameWait {
    Inactive,
    Wait(Instant),
    DrawPastFrame,
    CommitBufferless,
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[derive(Clone, Copy)]
enum LayerCommitMode {
    All,
    GeometryOnly,
    WithoutStaged,
}

impl OverlayCore {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn has_live_wayland_present(&self) -> bool {
        self.surface
            .live()
            .and_then(|l| l.wayland_present.as_ref())
            .is_some_and(crate::platform::wayland::presentation::SurfacePresentation::needs_wake_on_read)
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn has_pending_wayland_present_events(&self) -> bool {
        self.surface
            .live()
            .and_then(|l| l.wayland_present.as_ref())
            .is_some_and(crate::platform::wayland::presentation::SurfacePresentation::has_pending_events)
    }

    /// Advances non-Wayland next-turn-after-present waits at the start of a new event-loop turn.
    #[doc(hidden)] pub fn after_presented_new_turn(&mut self) {
        self.after_presented.on_new_turn();
    }

    /// Records `ids` claimed by a just-presented visible frame with `wait`, or immediately
    /// reports `Discarded` when `wait` is `None`.
    #[doc(hidden)] pub fn record_overlay_presented(
        &mut self,
        app: &mut dyn OverlayApp,
        ids: Vec<u64>,
        wait: Option<WaitKind>,
    ) {
        if ids.is_empty() {
            return;
        }
        match wait {
            Some(kind) => {
                let wake_next = matches!(kind, WaitKind::NextTurn { .. });
                let evicted = self.after_presented.push(kind, ids);
                if wake_next {
                    self.shared.wake();
                }
                if !evicted.is_empty() {
                    let discarded = evicted
                        .into_iter()
                        .map(|id| (id, PresentedOutcome::Discarded))
                        .collect();
                    self.deliver_after_presented(app, discarded);
                }
            }
            None => {
                let discarded = ids
                    .into_iter()
                    .map(|id| (id, PresentedOutcome::Discarded))
                    .collect();
                self.deliver_after_presented(app, discarded);
            }
        }
    }

    /// Re-arms pending Wayland `wp_presentation` batches onto a fresh feedback sequence from
    /// `request_feedback` before a superseding commit while the overlay is shown.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn rearm_wayland_presentation_with(
        &mut self,
        request_feedback: impl FnOnce() -> Option<u64>,
    ) -> Option<u64> {
        if !self.presence.drawing() || !self.after_presented.has_pending_wayland_presentation() {
            return None;
        }
        let seq = request_feedback()?;
        self.after_presented.rearm_wayland_presentation(seq);
        Some(seq)
    }

    /// Arms a fresh `wp_presentation_feedback` right before a live Wayland layer surface performs
    /// a bufferless `wl_surface.commit()` while `after_presented` callbacks are waiting on a
    /// prior commit. If the compositor discards the earlier feedback because this commit
    /// superseded it before scanout, the callbacks carry forward to this commit's scanout.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn rearm_wayland_presentation_before_layer_commit(&mut self) {
        if !self.presence.drawing() || !self.after_presented.has_pending_wayland_presentation() {
            return;
        }
        let Some(wp) = self.surface.live_mut().and_then(|l| l.wayland_present.as_mut()) else {
            return;
        };
        if let Some(seq) = wp.request_feedback() {
            self.after_presented.rearm_wayland_presentation(seq);
        }
    }

    /// True when a live Wayland layer surface holds staged layer, placement, or scale/viewport
    /// updates awaiting the next commit or buffer presentation.
    #[doc(hidden)] pub fn has_staged_live_layer(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(Live { backing: Backing::Layer(layer), .. }) = self.surface.live() {
            return layer.has_staged();
        }
        #[cfg(any(test, feature = "test-hooks"))]
        if self.test_layer_staged || self.test_layer_staged_scale_only {
            return true;
        }
        false
    }

    /// True when a live Wayland layer surface holds staged `layer` or `placement` updates
    /// (excluding `scale_and_size`, which waits for a compatible buffer, and `SessionLock` roles).
    #[doc(hidden)] pub fn has_staged_live_layer_geometry(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(Live { backing: Backing::Layer(layer), .. }) = self.surface.live() {
            return layer.has_staged_geometry();
        }
        #[cfg(any(test, feature = "test-hooks"))]
        if self.test_layer_staged {
            return true;
        }
        false
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn commit_live_layer_inner(&mut self, mode: LayerCommitMode) {
        let can_commit = matches!(
            self.surface.live(),
            Some(Live { backing: Backing::Layer(layer), .. }) if layer.can_commit_bufferless()
        );
        if !can_commit {
            return;
        }
        if !matches!(mode, LayerCommitMode::WithoutStaged) {
            self.staged_layer_deadline = None;
        }
        self.rearm_wayland_presentation_before_layer_commit();
        if let Some(Live { backing: Backing::Layer(layer), .. }) = self.surface.live_mut() {
            match mode {
                LayerCommitMode::All => layer.commit(),
                LayerCommitMode::GeometryOnly => layer.commit_staged_geometry_only(),
                LayerCommitMode::WithoutStaged => layer.commit_without_staged(),
            }
        }
    }

    /// Commits pending bufferless state (hit regions, placement, interactivity) on a live Wayland
    /// layer surface, re-arming `wp_presentation_feedback` first whenever `after_presented`
    /// callbacks are waiting on an earlier commit.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn commit_live_layer(&mut self) {
        self.commit_live_layer_inner(LayerCommitMode::All);
    }

    /// Commits pending bufferless state plus staged layer/placement only, leaving `scale_and_size`
    /// staged until a compatible buffer is presented.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn commit_live_layer_geometry_only(&mut self) {
        self.commit_live_layer_inner(LayerCommitMode::GeometryOnly);
    }

    /// Commits pending non-staged bufferless state (such as input regions or a size-configure
    /// request) on a live Wayland layer surface without flushing staged geometry or scale state.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    #[doc(hidden)] pub fn commit_live_layer_without_staged(&mut self) {
        self.commit_live_layer_inner(LayerCommitMode::WithoutStaged);
    }

    /// Flushes and commits only staged layer/placement state (leaving `scale_and_size` staged for
    /// the next buffer present) when no `configure` is pending.
    #[doc(hidden)] pub fn commit_staged_live_layer_geometry_only(&mut self) {
        if self.wayland_resize.is_pending() || !self.has_staged_live_layer_geometry() {
            return;
        }
        self.staged_layer_deadline = None;
        #[cfg(any(test, feature = "test-hooks"))]
        if self.surface.live().is_none() {
            self.test_layer_staged = false;
            return;
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.commit_live_layer_geometry_only();
    }

    /// Flushes and commits staged live Wayland layer geometry while resting when no compositor
    /// `configure` is pending.
    #[doc(hidden)] pub fn commit_staged_live_layer_on_rest(&mut self) {
        self.commit_staged_live_layer_geometry_only();
    }

    /// Clears any armed `wl_surface.frame` bypass deadline after staged geometry has been flushed.
    #[doc(hidden)] pub fn clear_staged_frame_wait(&mut self) {
        self.staged_layer_deadline = None;
    }

    /// Arms or evaluates the bounded timeout for staged geometry blocked behind an unreturned
    /// `wl_surface.frame` callback on a dirty or animating live Wayland layer surface.
    #[doc(hidden)] pub fn poll_staged_frame_wait(
        &mut self,
        prewarm: bool,
        wants_draw: bool,
        now: Instant,
    ) -> StagedFrameWait {
        if prewarm
            || self.closed
            || !self.presence.drawing()
            || !wants_draw
            || self.frame_hold.is_holding()
            || !self.has_staged_live_layer_geometry()
            || self.has_pending_layer()
            || self.wayland_resize.is_pending()
            || !self.awaiting_layer_frame()
        {
            self.staged_layer_deadline = None;
            return StagedFrameWait::Inactive;
        }
        let deadline = *self
            .staged_layer_deadline
            .get_or_insert(now + STAGED_FRAME_CALLBACK_TIMEOUT);
        if now < deadline {
            return StagedFrameWait::Wait(deadline);
        }
        self.staged_layer_deadline = None;
        if self.can_commit_past_layer_frame() {
            StagedFrameWait::DrawPastFrame
        } else {
            StagedFrameWait::CommitBufferless
        }
    }

    /// Whether this overlay is currently shown and live enough to schedule a bounded follow-up
    /// commit after Wayland discards its last tracked `wp_presentation_feedback` sequence.
    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    fn can_retry_wayland_presentation(&self) -> bool {
        if self.closed || !self.presence.shown() || self.presence.occluded() {
            return false;
        }
        if self.gpu.as_ref().is_some_and(|gpu| gpu.is_lost()) {
            return false;
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(live) = self.surface.live() {
            let live_ready = match &live.backing {
                Backing::Layer(layer) => layer.can_present(),
                Backing::Window(window) => {
                    let inner = window.inner_size();
                    !window.is_minimized().unwrap_or(false) && inner.width > 0 && inner.height > 0
                }
                #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                Backing::Xwayland(_) => false,
            };
            if !live_ready {
                return false;
            }
        }
        true
    }

    /// Schedules at most one follow-up commit per batch when Wayland discards the last tracked
    /// `wp_presentation_feedback` sequence on a still-shown overlay with no newer feedback armed.
    ///
    /// Forgets the resting frame snapshot so a static overlay bypasses identical-frame skipping
    /// and presents once with fresh `wp_presentation_feedback` armed. On an idle, occluded, or
    /// DPMS-off output where the single retry is also discarded, the batch stays quietly in
    /// `WaylandPresentationAwaitingCommit` without scheduling further redraws.
    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    fn maybe_retry_wayland_presentation(&mut self) {
        if !self.can_retry_wayland_presentation() {
            return;
        }
        if !self.after_presented.claim_wayland_discard_retry() {
            return;
        }
        self.quiet.step(frame::QuietEvent::Forget);
        self.dirty = true;
        self.release_frame_hold();
        self.shared.wake();
    }

    /// Applies completed Wayland `wp_presentation_feedback` outcomes to waiting overlay callbacks.
    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)] pub fn apply_wayland_presentation_outcomes(
        &mut self,
        app: &mut dyn OverlayApp,
        outcomes: &[(u64, PresentedOutcome)],
    ) {
        if outcomes.is_empty() || self.after_presented.is_empty() {
            return;
        }
        let mut completed = Vec::new();
        for &(seq, outcome) in outcomes {
            self.after_presented.complete_wayland_presentation(seq, outcome, &mut completed);
        }
        if !completed.is_empty() {
            self.deliver_after_presented(app, completed);
        }
        self.maybe_retry_wayland_presentation();
    }

    /// Polls Wayland `wp_presentation_feedback` (when active) and ready next-turn waits,
    /// running completed callbacks on the UI thread.
    #[doc(hidden)] pub fn poll_after_presented(&mut self, app: &mut dyn OverlayApp) {
        // Also drain any trailing pre-armed feedback whose earlier commit already presented so
        // `wp_presentation_feedback` proxies retire and `needs_wake_on_read` returns to false.
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            let mut outcomes = Vec::new();
            let waiting = self.after_presented.has_in_flight_wayland_presentation();
            if let Some(wp) = self.surface.live_mut().and_then(|l| l.wayland_present.as_mut())
                && (waiting || wp.needs_wake_on_read())
            {
                wp.poll_outcomes(&mut outcomes);
            }
            if !outcomes.is_empty() {
                self.apply_wayland_presentation_outcomes(app, &outcomes);
            }
        }
        if self.after_presented.is_empty() {
            return;
        }
        let mut completed = Vec::new();
        self.after_presented.take_ready_next_turn(&mut completed);
        if !completed.is_empty() {
            self.deliver_after_presented(app, completed);
        }
    }

    /// Completes any Wayland layer-shell `wl_surface.frame` fallback callbacks whose `done`
    /// arrived in `done_ids`.
    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    #[doc(hidden)] pub fn on_layer_frames_done(&mut self, app: &mut dyn OverlayApp, done_ids: &[u64]) {
        if done_ids.is_empty() || self.after_presented.is_empty() {
            return;
        }
        let mut completed = Vec::new();
        for &frame_id in done_ids {
            self.after_presented.complete_wayland_frame(frame_id, &mut completed);
        }
        if !completed.is_empty() {
            self.deliver_after_presented(app, completed);
        }
    }

    /// Reports `Discarded` for every in-flight or shown-pending `after_presented` callback when
    /// a shown overlay finishes hiding or loses its surface.
    #[doc(hidden)] pub fn discard_after_presented_on_hide(&mut self, app: &mut dyn OverlayApp) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(wp) = self.surface.live_mut().and_then(|l| l.wayland_present.as_mut()) {
            wp.reset();
        }
        let mut completed = Vec::new();
        self.after_presented.discard_all(&mut completed);
        for id in app.rt_mut().take_after_presented() {
            completed.push((id, PresentedOutcome::Discarded));
        }
        if !completed.is_empty() {
            self.deliver_after_presented(app, completed);
        }
    }

    /// Closes `OverlayHandle::after_presented` and reports `Discarded` for every unanswered
    /// callback (in-flight, pending, or still in the handle queue) before the host tears down.
    #[doc(hidden)] pub fn close_after_presented(&mut self, app: &mut dyn OverlayApp) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if let Some(wp) = self.surface.live_mut().and_then(|l| l.wayland_present.as_mut()) {
            wp.reset();
        }
        self.after_presented.clear();
        let _ = app.close_after_presented();
        app.driver(|rt, app| rt.cancel_after_presented(app));
    }

    /// Runs `completed` callbacks on the UI thread in order and flushes any `Tx` requests they
    /// made. When the overlay is shown and resting, triggers a quiet check so callbacks that do
    /// not change the view skip a redundant GPU draw while callbacks that mutate state repaint.
    #[doc(hidden)] pub fn deliver_after_presented(
        &mut self,
        app: &mut dyn OverlayApp,
        completed: Vec<(u64, PresentedOutcome)>,
    ) {
        let mut any = false;
        for (id, outcome) in completed {
            any |= app.driver(|rt, app| rt.deliver_after_presented(app, id, outcome));
        }
        if !any {
            return;
        }
        self.clipboard.flush_core(app.rt_mut());
        self.open_popup(app);
        self.open_file_dialog(app);
        app.rt_mut().schedule_pending_wakes();
        let close_requested = matches!(app.rt_mut().shell_request.take(), Some(crate::el::Shell::Close));
        self.take_window_requests(app.rt_mut());
        if close_requested {
            self.hide(app);
            return;
        }
        self.begin_drag_out(app.rt_mut());
        if self.presence.drawing() {
            self.quiet.step(frame::QuietEvent::TimerDue { resting: self.idle && !self.dirty });
            self.dirty = true;
            self.release_frame_hold();
        } else {
            self.dirty = true;
            if self.retained() && app.rt().needs_commit() {
                self.hidden_pace.changed(crate::time::now());
            }
        }
    }
}
