//! `--window-script FILE`: a real window replays a script's input on the wall clock (tooling).
//!
//! The same parsed events a headless `--script` run feeds, landed by the same `script_point` and
//! `script_input`, but timed from the window's first drawn frame and delivered between real
//! frames: an idle gap in the script is a window that really sleeps. While a script replays, the
//! system's pointer events are dropped, so a desktop the system cursor never reaches (a harness's
//! hidden desktop answers every move with a leave) still drives hover and the wheel. What it
//! cannot show is the system's message path: it starts where those messages would arrive.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use winit::event::WindowEvent;

use crate::time::Instant;
use crate::tooling::{Ev, Kind};

static CLAIMED: AtomicBool = AtomicBool::new(false);

/// Without `--window KEY`, the first window the app opens replays the script: true once per process.
pub(in crate::window) fn claim_first() -> bool { !CLAIMED.swap(true, Ordering::SeqCst) }

/// What one replay turn did: the lines it printed, and whether any input ran (a frame is owed).
#[derive(Debug, Default, PartialEq)]
pub(in crate::window) struct Turn {
    pub lines: Vec<String>,
    pub ran: bool,
}

/// How long a window may go without drawing its first frame before the script says it never started.
pub(in crate::window) const NO_FRAME: Duration = Duration::from_secs(10);

pub(in crate::window) struct WindowScript {
    events: Vec<Ev>,
    next: usize,
    /// When the window's host was made: the no-frame wait counts from here.
    created: Instant,
    /// The window's first drawn frame: event times count from here.
    start: Option<Instant>,
    last_down: (f32, f32),
    /// Cached target centre for an in-progress `drag` with `"to"`.
    drag_target: Option<(f32, f32)>,
    /// An event could not run, or no frame came (`rune-script-error`): nothing more replays.
    stopped: bool,
    done_told: bool,
}

impl WindowScript {
    pub(in crate::window) fn new(events: Vec<Ev>, created: Instant) -> Self {
        Self { events, next: 0, created, start: None, last_down: (0.0, 0.0), drag_target: None, stopped: false, done_told: false }
    }

    /// The window drew its first frame at `at`; later calls change nothing.
    pub(in crate::window) fn start(&mut self, at: Instant) { self.start.get_or_insert(at); }

    /// When the loop should next turn for the script: the next event's time, or, before the first
    /// frame, the moment the no-frame wait runs out. None once it ended.
    pub(in crate::window) fn next_at(&self) -> Option<Instant> {
        if self.stopped { return None; }
        match self.start {
            None => self.created.checked_add(NO_FRAME),
            Some(_) => self.next_event_at(),
        }
    }

    /// The wall-clock instant at which `event` is scheduled to replay (`start + event.t`).
    pub(in crate::window) fn event_at(&self, event: &Ev) -> Option<Instant> {
        let start = self.start?;
        // A time no duration or instant can hold ends the replay here instead of panicking:
        // 1e300 s is a finite JSON number and a wait no clock can reach.
        let wait = Duration::try_from_secs_f64(event.t.max(0.0)).ok()?;
        start.checked_add(wait)
    }

    fn next_event_at(&self) -> Option<Instant> {
        if self.stopped { return None; }
        self.event_at(self.events.get(self.next)?)
    }

    /// The events due at `now`, in script order; each is handed out once. None before the first frame.
    pub(in crate::window) fn take_due(&mut self, now: Instant) -> Vec<Ev> {
        let mut due = Vec::new();
        while let Some(at) = self.next_event_at() && at <= now {
            due.push(self.events[self.next].clone());
            self.next += 1;
        }
        due
    }

    /// Seconds measured since the first drawn frame (before it, since the host was made): what
    /// each printed line carries beside the script's own time.
    pub(in crate::window) fn elapsed(&self, now: Instant) -> f64 {
        now.saturating_duration_since(self.start.unwrap_or(self.created)).as_secs_f64()
    }

    /// Runs the events due at `now`. `step` lands and feeds one event (`script_point`, then
    /// `script_input`): its point, and false for a kind a window does not replay, or why it could
    /// not land. Each printed line carries the script's time, then the measured one. A mark prints
    /// once the events before it ran, before the frame that shows them.
    pub(in crate::window) fn replay(
        &mut self,
        now: Instant,
        mut step: impl FnMut(&Ev, (f32, f32), &mut Option<(f32, f32)>) -> Result<((f32, f32), bool), String>,
    ) -> Turn {
        let elapsed = self.elapsed(now);
        let mut turn = Turn::default();
        if self.start.is_none() {
            if !self.stopped && self.created.checked_add(NO_FRAME).is_some_and(|at| now >= at) {
                turn.lines.push(format!("rune-script-error 0 {elapsed:.3} no frame was drawn within {} s: the script never started", NO_FRAME.as_secs()));
                self.stop();
            }
            return turn;
        }
        for e in self.take_due(now) {
            if let Kind::Mark(name) = &e.kind {
                turn.lines.push(format!("rune-mark {name} {} {elapsed:.3}", e.t));
                continue;
            }
            if matches!(e.kind, Kind::AwaitKey { .. }) {
                continue;
            }
            if e.kind.is_down() { self.drag_target = None; }
            let _input = if e.kind.stamps_input_time() {
                self.event_at(&e).map(|at| crate::input::time::scope(Some(at)))
            } else {
                None
            };
            match step(&e, self.last_down, &mut self.drag_target) {
                Ok((at, true)) => {
                    if e.kind.is_down() { self.last_down = at; }
                    if e.kind.is_up() { self.drag_target = None; }
                    turn.ran = true;
                }
                Ok((_, false)) => {
                    turn.lines.push(format!("rune-script-error {} {elapsed:.3} a window does not replay {:?}", e.t, e.kind));
                    self.stop();
                    break;
                }
                Err(why) => {
                    turn.lines.push(format!("rune-script-error {} {elapsed:.3} {why}", e.t));
                    self.stop();
                    break;
                }
            }
        }
        if let Some(t) = self.take_done() { turn.lines.push(format!("rune-script-done {t} {elapsed:.3}")); }
        turn
    }

    /// An event could not run: the replay ends here (the system's pointer stays dropped).
    pub(in crate::window) fn stop(&mut self) { self.stopped = true; }

    /// The script's last event time, once, after every event has run.
    pub(in crate::window) fn take_done(&mut self) -> Option<f64> {
        if self.stopped || self.done_told || self.start.is_none() || self.next < self.events.len() { return None; }
        self.done_told = true;
        Some(self.events.last().map_or(0.0, |e| e.t))
    }
}

impl super::Host {
    /// Runs the script's events that are due through the same `script_point` and `script_input` a
    /// headless run uses, prints what the turn says, and asks for a frame if any input ran.
    pub(in crate::window) fn replay_window_script(&mut self, now: Instant) {
        use std::io::Write as _;
        let Some(script) = self.window_script.as_mut() else { return };
        let app = &mut self.app;
        let turn = script.replay(now, |e, last_down, drag_target| {
            let at = super::tooling_hooks::script_point(app.rt(), e, last_down, drag_target)?;
            let mut handled = false;
            app.with_driver(&mut |rt, driver| handled = super::tooling_hooks::script_input_at(rt, driver, &e.kind, at, Some(e.t)));
            Ok((at, handled))
        });
        if !turn.lines.is_empty() {
            let mut out = std::io::stdout().lock();
            for line in &turn.lines { writeln!(out, "{line}").ok(); }
            out.flush().ok();
        }
        if turn.ran && let Some(w) = &mut self.win { w.request_redraw(); }
    }
}

/// Whether a window drops `event`: while it replays a script, the system's pointer.
pub(in crate::window) fn drops(replaying: bool, event: &WindowEvent) -> bool { replaying && is_system_pointer(event) }

/// Pointer input from the system, which a window replaying a script drops.
pub(in crate::window) fn is_system_pointer(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::CursorMoved { .. }
            | WindowEvent::CursorEntered { .. }
            | WindowEvent::CursorLeft { .. }
            | WindowEvent::CaptureLost
            | WindowEvent::MouseInput { .. }
            | WindowEvent::MouseWheel { .. }
            | WindowEvent::Touch(_)
            | WindowEvent::PinchGesture { .. }
            | WindowEvent::PanGesture { .. }
            | WindowEvent::RotationGesture { .. }
            | WindowEvent::DoubleTapGesture { .. }
            | WindowEvent::TouchpadPressure { .. }
    )
}

#[cfg(test)]
#[path = "window_script_tests.rs"]
mod tests;
