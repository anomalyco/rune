//! `--window-script FILE`: a real window replays a script's input on the wall clock (tooling).
//!
//! The same parsed events a headless `--script` run feeds, landed by the same `script_point` and
//! `script_input`, but timed from the window's first drawn frame and delivered between real
//! frames: an idle gap in the script is a window that really sleeps. While a script replays, the
//! system's pointer events are dropped, so a desktop the system cursor never reaches (a harness's
//! hidden desktop answers every move with a leave) still drives hover and the wheel. What it
//! cannot show is the system's message path: it starts where those messages would arrive.

use std::sync::atomic::{AtomicBool, Ordering};

use winit::event::WindowEvent;

use crate::runtime::{AppDriver, RuntimeCore};
use crate::time::Instant;

use super::tooling_hooks::{WindowScriptSession, WindowScriptTarget};

static CLAIMED: AtomicBool = AtomicBool::new(false);

/// Without `--window KEY`, the first window the app opens replays the script: true once per process.
#[doc(hidden)] pub fn claim_first() -> bool {
    !CLAIMED.swap(true, Ordering::SeqCst)
}

#[doc(hidden)] pub struct WindowScript(#[doc(hidden)] pub Box<dyn WindowScriptSession>);

impl WindowScript {
    /// The window drew its first frame at `at`; later calls change nothing.
    #[doc(hidden)] pub fn start(&mut self, at: Instant) {
        self.0.start(at);
    }

    /// When the loop should next turn for the script, or `None` once it ended.
    #[doc(hidden)] pub fn next_at(&self) -> Option<Instant> {
        self.0.next_at()
    }
}

/// Opens the `--window-script` configured in `args`, timed from `created`.
#[doc(hidden)] pub fn open(args: &crate::app::Args, created: Instant) -> Option<WindowScript> {
    super::tooling_hooks::open_window_script(args, created).map(WindowScript)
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
    #[doc(hidden)] pub fn replay_window_script(&mut self, now: Instant) {
        use std::io::Write as _;
        let Some(script) = self.window_script.as_mut() else {
            return;
        };
        let mut target = AppScriptTarget(&mut *self.app);
        let turn = script.0.replay_due(now, &mut target);
        if !turn.lines.is_empty() {
            let mut out = std::io::stdout().lock();
            for line in &turn.lines {
                writeln!(out, "{line}").ok();
            }
            out.flush().ok();
        }
        if turn.input {
            self.note_input(now);
        }
        if turn.ran
            && let Some(w) = &mut self.win
        {
            w.request_redraw();
        }
    }
}

/// Whether a window drops `event`: while it replays a script, the system's pointer.
#[doc(hidden)] pub fn drops(replaying: bool, event: &WindowEvent) -> bool {
    replaying && is_system_pointer(event)
}

/// Pointer input from the system, which a window replaying a script drops.
#[doc(hidden)] pub fn is_system_pointer(event: &WindowEvent) -> bool {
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
