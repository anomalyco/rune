//! `--window-script FILE`: a real window replays a script's input on the wall clock (tooling).
//!
//! The same parsed events a headless `--script` run feeds, landed by the same `script_point` and
//! `script_input`, but timed from the window's first drawn frame and delivered between real
//! frames: an idle gap in the script is a window that really sleeps. While a script replays, the
//! system's pointer events are dropped, so a desktop the system cursor never reaches (a harness's
//! hidden desktop answers every move with a leave) still drives hover and the wheel. What it
//! cannot show is the system's message path: it starts where those messages would arrive.

use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::time::Duration;

use winit::event::WindowEvent;

use crate::runtime::{AppDriver, RuntimeCore};
use crate::time::Instant;
#[cfg(test)]
use crate::tooling::Ev;

#[cfg(test)]
pub(in crate::window) use super::tooling_hooks::{
    WINDOW_SCRIPT_NO_FRAME as NO_FRAME, WindowScriptTurn as Turn,
};
use super::tooling_hooks::{WindowScriptSession, WindowScriptTarget};

static CLAIMED: AtomicBool = AtomicBool::new(false);

/// Without `--window KEY`, the first window the app opens replays the script: true once per process.
pub(in crate::window) fn claim_first() -> bool {
    !CLAIMED.swap(true, Ordering::SeqCst)
}

#[cfg(not(test))]
pub(in crate::window) struct WindowScript(Box<dyn WindowScriptSession>);

#[cfg(not(test))]
impl WindowScript {
    /// The window drew its first frame at `at`; later calls change nothing.
    pub(in crate::window) fn start(&mut self, at: Instant) {
        self.0.start(at);
    }

    /// When the loop should next turn for the script, or `None` once it ended.
    pub(in crate::window) fn next_at(&self) -> Option<Instant> {
        self.0.next_at()
    }
}

#[cfg(test)]
pub(in crate::window) use crate::tooling::window_hooks::WindowScriptCore as WindowScript;

/// Opens the `--window-script` configured in `args`, timed from `created`.
pub(in crate::window) fn open(args: &crate::app::Args, created: Instant) -> Option<WindowScript> {
    #[cfg(not(test))]
    {
        super::tooling_hooks::open_window_script(args, created).map(WindowScript)
    }
    #[cfg(test)]
    {
        crate::tooling::window_hooks::open_window_script_core(args, created)
    }
}

struct AppScriptTarget<'a>(&'a mut dyn super::WindowApp);

impl WindowScriptTarget for AppScriptTarget<'_> {
    fn rt(&self) -> &RuntimeCore {
        self.0.rt()
    }

    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.0.with_driver(f);
    }
}

impl super::Host {
    /// Runs the script's events that are due through the same `script_point` and `script_input` a
    /// headless run uses, prints what the turn says, and asks for a frame if any input ran.
    pub(in crate::window) fn replay_window_script(&mut self, now: Instant) {
        use std::io::Write as _;
        let Some(script) = self.window_script.as_mut() else {
            return;
        };
        let mut target = AppScriptTarget(&mut *self.app);
        #[cfg(not(test))]
        let turn = script.0.replay_due(now, &mut target);
        #[cfg(test)]
        let turn = script.replay_due(now, &mut target);
        if !turn.lines.is_empty() {
            let mut out = std::io::stdout().lock();
            for line in &turn.lines {
                writeln!(out, "{line}").ok();
            }
            out.flush().ok();
        }
        if turn.ran
            && let Some(w) = &mut self.win
        {
            w.request_redraw();
        }
    }
}

/// Whether a window drops `event`: while it replays a script, the system's pointer.
pub(in crate::window) fn drops(replaying: bool, event: &WindowEvent) -> bool {
    replaying && is_system_pointer(event)
}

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
