//! The window accessibility adapter: what an assistive client asked, and the tree changes it sends.

use super::*;

/// Per-turn accessibility gating and `FrameStage::A11y` attribution state on [`Host`].
///
/// Tracks whether the current event-loop turn rendered a `Drawn` frame, only an `Unchanged` frame,
/// or received an explicit `WakeEvent::A11y` so `about_to_wait` skips redundant flushes on
/// `FrameOutcome::Unchanged` frames and never attributes unrelated background `a11y` work onto a
/// stale drawn frame.
#[cfg_attr(
    not(any(test, all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))),
    allow(dead_code)
)]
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

    #[cfg_attr(
        not(any(test, all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))),
        allow(dead_code)
    )]
    #[inline]
    pub(in crate::window) fn note_wake(&mut self) {
        self.a11y_wake = true;
    }

    /// Whether `Host::a11y_turn` should sync this turn. Skips `FrameOutcome::Unchanged`-only turns
    /// unless an explicit `WakeEvent::A11y`, a due `sync_deadline`, an urgent semantic-only change
    /// (or settled deferred motion flush via `a11y_urgent`), or deferred Linux adapter creation
    /// requires it.
    #[cfg_attr(
        not(any(test, all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))),
        allow(dead_code)
    )]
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

    /// Stage-scope sequence for `FrameStage::A11y`: attaches to the drawn frame when `self.drawn`
    /// is true and emits `None` on off-frame wakes or deadline flushes so perf-monitor accounting
    /// still records the `A11y` stage instead of leaving an unmeasured inter-frame blackout.
    #[cfg_attr(
        not(any(test, all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))),
        allow(dead_code)
    )]
    #[inline]
    pub(super) fn stage_seq(self, last_seq: Option<u64>) -> Option<u64> {
        self.drawn.then(|| self.drawn_seq.or(last_seq)).flatten()
    }
}

/// Combines app-driven window motion with active OS live window-border resize so geometry-only
/// accessibility updates defer smoothly while resizing without altering `Host::window_motion_moving`.
#[cfg_attr(
    not(any(test, all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))),
    allow(dead_code)
)]
#[inline]
const fn a11y_window_moving(host_motion_moving: bool, os_live_resize: bool) -> bool {
    host_motion_moving || os_live_resize
}

impl Host {
    /// Runs what assistive clients asked; an action or stale first activation builds or draws
    /// the frame that runs it.
    pub(super) fn a11y_receive(&mut self, event_loop: &ActiveEventLoop) {
        if crate::a11y::env_a11y_disabled() {
            return;
        }
        #[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            self.a11y_turn.note_wake();
            if self.poll_gpu_loss() { return; }
            let Some(w) = self.win.as_mut() else { return };
            let Some(adapter) = w.a11y.as_mut() else { return };
            let was_screen_reader = self.app.rt().host.system_screen_reader;
            let screen_reader = crate::a11y_host::system_screen_reader_active();
            self.app.rt_mut().set_system_screen_reader(screen_reader);
            let queued = adapter.receive_core(self.app.rt_mut(), self.geometry.title);
            let covered = self.life.shown() && (self.life.covered() || w.minimized());
            let sr_covered_dirty = !was_screen_reader
                && screen_reader
                && covered
                && self.app.rt().a11y_active()
                && self.app.rt().needs_commit();
            if !queued && !sr_covered_dirty { return; }
            if covered {
                self.covered_frame();
                self.shell(event_loop);
            } else {
                w.request_redraw();
                self.reset_frame_hold();
            }
        }
        #[cfg(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux"))))]
        {
            let _ = event_loop;
        }
    }

    /// Sends the tree's changes at the end of the turn, after its frames. Linux first makes the
    /// adapter the window opened without, in the turn after its first frame, so the tree is
    /// ready the moment a client asks for it.
    pub(in crate::window) fn a11y_turn(&mut self) {
        if crate::a11y::env_a11y_disabled() {
            self.a11y_turn = A11yTurnState::default();
            return;
        }
        #[cfg(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")))]
        {
            let turn = std::mem::take(&mut self.a11y_turn);
            #[cfg(target_os = "linux")]
            let a11y_owed = self.a11y_owed();
            #[cfg(not(target_os = "linux"))]
            let a11y_owed = false;
            #[cfg(target_os = "windows")]
            let os_live_resize = self
                .win
                .as_ref()
                .is_some_and(|w| crate::platform::win32::in_size_move(&w.window));
            #[cfg(target_os = "macos")]
            let os_live_resize = self
                .win
                .as_ref()
                .is_some_and(|w| crate::platform::macos::in_live_resize(&w.window));
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            let os_live_resize = false;
            let window_moving = a11y_window_moving(self.window_motion_moving(), os_live_resize);
            self.app.rt_mut().host.window_motion_moving = window_moving;
            let sync_deadline = self
                .win
                .as_ref()
                .and_then(|w| w.a11y.as_ref().and_then(crate::a11y_host::Adapter::sync_deadline));
            let deferred_motion_settled = self
                .win
                .as_ref()
                .is_some_and(|w| w.a11y.as_ref().is_some_and(crate::a11y_host::Adapter::is_deferred))
                && !self.app.rt().a11y_non_streaming_motion_active();
            let a11y_urgent = turn.unchanged_only
                && !turn.drawn
                && !turn.a11y_wake
                && !a11y_owed
                && (deferred_motion_settled || self.app.rt().a11y_urgent());
            if !turn.should_run(sync_deadline, crate::time::now(), a11y_owed, a11y_urgent) {
                return;
            }
            let _stages = self
                .observability
                .scope_stages(turn.stage_seq(self.frame_reports.last_seq()));
            let _a11y = crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::A11y);
            #[cfg(target_os = "linux")]
            self.a11y_after_frame();
            if self.app.rt().a11y_active() || a11y_owed || turn.a11y_wake {
                self.app.rt_mut().set_system_screen_reader(crate::a11y_host::system_screen_reader_active());
            }
            let Some(adapter) = self.win.as_mut().and_then(|w| w.a11y.as_mut()) else { return };
            adapter.sync_core(self.app.rt_mut());
        }
        #[cfg(not(all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux"))))]
        {
            self.a11y_turn = A11yTurnState::default();
        }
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

    use super::{A11yTurnState, a11y_window_moving};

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
        let cap_due = now + crate::a11y::throttle::MOTION_MAX_DEFER;
        assert!(
            !turn.should_run(Some(cap_due), now + Duration::from_millis(80), false, false),
            "1000 ms motion cap deadline must not fire at 80 ms on an Unchanged turn",
        );
        assert!(
            turn.should_run(Some(cap_due), cap_due, false, false),
            "1000 ms motion cap deadline must flush at 1000 ms even on an Unchanged turn",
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
        assert_eq!(drawn_turn.stage_seq(Some(9)), Some(7));
        assert_eq!(turn.stage_seq(Some(9)), None);
    }

    #[test]
    fn off_frame_a11y_turn_records_frame_stage_a11y_without_drawn_frame() {
        use std::cell::RefCell;
        use std::rc::Rc;

        use crate::frame::stage::{
            FrameStage, StageBoundary, StageGuard, new_host_observability,
        };
        use crate::{App, AppSpec, el};

        let events: Rc<RefCell<Vec<(FrameStage, StageBoundary, Option<u64>)>>> =
            Rc::new(RefCell::new(Vec::new()));
        let sink = events.clone();
        let mut app = App::new(AppSpec::new("off-frame", (160.0, 120.0), || (), |_, _| el()))
            .on_frame_stage(move |ev| {
                sink.borrow_mut().push((ev.stage(), ev.boundary(), ev.seq()));
            });
        let obs = new_host_observability(app.observability.take(), Some("off-frame"));

        // Off-frame deadline/wake turn (`drawn == false`) still scopes stages with `seq = None`
        // and records Begin/End for `FrameStage::A11y`.
        let mut off_frame = A11yTurnState::default();
        off_frame.note_unchanged();
        assert_eq!(off_frame.stage_seq(Some(42)), None);
        {
            let _stages = obs.scope_stages(off_frame.stage_seq(Some(42)));
            let _a11y = StageGuard::enter(FrameStage::A11y);
        }

        // Drawn turn attaches to its drawn sequence.
        let mut drawn = A11yTurnState::default();
        drawn.note_drawn(Some(43));
        assert_eq!(drawn.stage_seq(Some(42)), Some(43));
        {
            let _stages = obs.scope_stages(drawn.stage_seq(Some(42)));
            let _a11y = StageGuard::enter(FrameStage::A11y);
        }

        assert_eq!(
            *events.borrow(),
            vec![
                (FrameStage::A11y, StageBoundary::Begin, None),
                (FrameStage::A11y, StageBoundary::End, None),
                (FrameStage::A11y, StageBoundary::Begin, Some(43)),
                (FrameStage::A11y, StageBoundary::End, Some(43)),
            ],
        );
    }

    #[test]
    fn os_live_resize_marks_a11y_window_moving_until_settled() {
        assert!(!a11y_window_moving(false, false));
        assert!(a11y_window_moving(true, false));
        assert!(a11y_window_moving(false, true));
        assert!(a11y_window_moving(true, true));
    }

    #[test]
    fn a11y_adapter_is_uninhabited_when_disabled_and_runtime_tree_stays_available() {
        #[cfg(not(all(
            feature = "accessibility",
            any(target_os = "windows", target_os = "macos", target_os = "linux")
        )))]
        assert_eq!(std::mem::size_of::<Option<crate::a11y_host::Adapter>>(), 0);
        #[cfg(all(
            feature = "accessibility",
            any(target_os = "windows", target_os = "macos", target_os = "linux")
        ))]
        assert_ne!(std::mem::size_of::<Option<crate::a11y_host::Adapter>>(), 0);

        let mut rt = crate::Runtime::new(
            (),
            |_, _| crate::col().key("root").child(crate::text("Hello").key("greeting")),
            (200.0, 100.0),
            crate::Env::default(),
        );
        rt.frame(0.0);
        let tree = rt.accessibility_tree();
        assert!(
            !tree.nodes.is_empty(),
            "Runtime::accessibility_tree must remain populated regardless of OS adapter feature"
        );
    }
}
