//! The window accessibility adapter: what an assistive client asked, and the tree changes it sends.

use super::*;

/// Per-turn accessibility gating and `FrameStage::A11y` attribution state on [`Host`].
///
/// Tracks whether the current event-loop turn rendered a `Drawn` frame, only an `Unchanged` frame,
/// or received an explicit `WakeEvent::A11y` so `about_to_wait` skips redundant flushes on
/// `FrameOutcome::Unchanged` frames and never attributes unrelated background `a11y` work onto a
/// stale drawn frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) struct A11yTurnState {
    drawn: bool,
    drawn_seq: Option<u64>,
    unchanged_only: bool,
    a11y_wake: bool,
}

impl A11yTurnState {
    #[inline]
    pub(in crate::window) fn note_drawn(&mut self, seq: Option<u64>) {
        self.drawn = true;
        self.drawn_seq = seq;
        self.unchanged_only = false;
    }

    #[inline]
    pub(in crate::window) fn note_unchanged(&mut self) {
        if !self.drawn {
            self.unchanged_only = true;
        }
    }

    #[inline]
    pub(in crate::window) fn note_wake(&mut self) {
        self.a11y_wake = true;
    }

    /// Whether `Host::a11y_turn` should sync this turn. Skips `FrameOutcome::Unchanged`-only turns
    /// unless an explicit `WakeEvent::A11y`, a due `sync_deadline`, an urgent semantic-only change
    /// (`a11y_urgent`), or deferred Linux adapter creation requires it.
    #[inline]
    pub(super) fn should_run(
        self,
        sync_deadline: Option<crate::time::Instant>,
        now: crate::time::Instant,
        a11y_owed: bool,
        a11y_urgent: bool,
    ) -> bool {
        if a11y_owed || self.drawn || self.a11y_wake || a11y_urgent {
            return true;
        }
        if sync_deadline.is_some_and(|due| due <= now) {
            return true;
        }
        !self.unchanged_only
    }
}

impl Host {
    /// Runs what assistive clients asked; an action or stale first activation builds or draws
    /// the frame that runs it.
    pub(super) fn a11y_receive(&mut self, event_loop: &ActiveEventLoop) {
        self.a11y_turn.note_wake();
        if self.poll_gpu_loss() { return; }
        let Some(w) = self.win.as_mut() else { return };
        let Some(adapter) = w.a11y.as_mut() else { return };
        if !adapter.receive_core(self.app.rt_mut(), self.geometry.title) { return; }
        if self.life.shown() && (self.life.covered() || w.minimized()) {
            self.covered_frame();
            self.shell(event_loop);
        } else {
            w.request_redraw();
            self.reset_frame_hold();
        }
    }

    /// Sends the tree's changes at the end of the turn, after its frames. Linux first makes the
    /// adapter the window opened without, in the turn after its first frame, so the tree is
    /// ready the moment a client asks for it.
    pub(in crate::window) fn a11y_turn(&mut self) {
        let turn = std::mem::take(&mut self.a11y_turn);
        #[cfg(target_os = "linux")]
        let a11y_owed = self.a11y_owed();
        #[cfg(not(target_os = "linux"))]
        let a11y_owed = false;
        let sync_deadline = self
            .win
            .as_ref()
            .and_then(|w| w.a11y.as_ref().and_then(crate::a11y::Adapter::sync_deadline));
        let a11y_urgent = turn.unchanged_only
            && !turn.drawn
            && !turn.a11y_wake
            && !a11y_owed
            && self.app.rt().a11y_urgent();
        if !turn.should_run(sync_deadline, crate::time::now(), a11y_owed, a11y_urgent) {
            return;
        }
        let _stages = turn.drawn.then(|| {
            self.observability
                .scope_stages(turn.drawn_seq.or_else(|| self.frame_reports.last_seq()))
        });
        let _a11y = turn
            .drawn
            .then(|| crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::A11y));
        #[cfg(target_os = "linux")]
        self.a11y_after_frame();
        let window_moving = self.window_motion_moving();
        self.app.rt_mut().host.window_motion_moving = window_moving;
        let Some(adapter) = self.win.as_mut().and_then(|w| w.a11y.as_mut()) else { return };
        adapter.sync_core(self.app.rt_mut());
    }

    /// The window's focus and place, which the accessibility adapter reports.
    pub(super) fn a11y_window_event(&mut self, event: &WindowEvent) {
        let Some(w) = self.win.as_mut() else { return };
        let Some(adapter) = w.a11y.as_mut() else { return };
        match event {
            WindowEvent::Focused(focused) => adapter.focus(*focused),
            WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                let rect = |p: winit::dpi::PhysicalPosition<i32>, s: winit::dpi::PhysicalSize<u32>| [f64::from(p.x), f64::from(p.y), f64::from(s.width), f64::from(s.height)];
                let (Ok(outer), Ok(inner)) = (w.window.outer_position(), w.window.inner_position()) else { return };
                adapter.bounds(rect(outer, w.window.outer_size()), rect(inner, w.window.inner_size()));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::A11yTurnState;

    #[test]
    fn unchanged_frame_skips_a11y_turn_unless_wake_or_due_deadline() {
        let now = crate::time::now();
        let mut turn = A11yTurnState::default();
        turn.note_unchanged();

        assert!(
            !turn.should_run(None, now, false, false),
            "FrameOutcome::Unchanged with no wake, urgent change, or deadline must skip a11y_turn",
        );
        assert!(
            !turn.should_run(Some(now + Duration::from_millis(40)), now, false, false),
            "future sync_deadline must not wake an Unchanged turn early",
        );
        assert!(
            turn.should_run(None, now, false, true),
            "urgent semantic-only change (focus/live text/range) must run even on an Unchanged turn",
        );
        assert!(
            turn.should_run(Some(now), now, false, false),
            "due sync_deadline must flush even on an Unchanged turn",
        );
        assert!(
            turn.should_run(None, now, true, false),
            "deferred adapter creation must still run",
        );

        let mut wake_turn = turn;
        wake_turn.note_wake();
        assert!(
            wake_turn.should_run(None, now, false, false),
            "explicit WakeEvent::A11y must run even on an Unchanged turn",
        );

        let mut drawn_turn = turn;
        drawn_turn.note_drawn(Some(7));
        assert!(drawn_turn.should_run(None, now, false, false));
        assert!(drawn_turn.drawn);
        assert_eq!(drawn_turn.drawn_seq, Some(7));
    }
}
