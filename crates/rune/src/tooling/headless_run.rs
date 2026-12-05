//! What a headless run was asked to do, for the app to read (`tooling::headless_run`).

use std::path::{Path, PathBuf};
use std::sync::RwLock;

use crate::edit::KeyEvent;

/// The headless run this process is rendering: its script, timing and output. One per run,
/// shared by every window, so a multi-window run reads the same timeline from each.
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct HeadlessRun {
    pub(crate) script: Option<PathBuf>,
    pub(crate) events: Vec<TimedEvent>,
    pub(crate) scale: f32,
    pub(crate) fps: f64,
    pub(crate) size: (f32, f32),
    pub(crate) start: f64,
    pub(crate) frames: usize,
    pub(crate) end: f64,
    pub(crate) desktop: Option<PathBuf>,
    pub(crate) windows: std::sync::Arc<std::sync::Mutex<Vec<WindowFrame>>>,
}

/// Where a `--desktop` run drew one window from time `t` on.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub struct WindowFrame {
    pub t: f64,
    pub key: String,
    /// x, y, width, height in output points (script coordinates).
    pub frame: [f32; 4],
    pub visible: bool,
    /// The key window, which script keys reach.
    pub focused: bool,
}

impl HeadlessRun {
    /// The `--desktop` backdrop, when the run composites every window over it.
    pub fn desktop(&self) -> Option<&Path> { self.desktop.as_deref() }

    /// A `--desktop` run's window frames so far: each window at the start, then one entry
    /// whenever one moves, resizes, shows, hides or takes keys. Empty otherwise.
    pub fn window_frames(&self) -> Vec<WindowFrame> { self.windows.lock().unwrap().clone() }

    /// Each window as it stands at time `t` in a `--desktop` run, in the order the app made them.
    pub fn windows_at(&self, t: f64) -> Vec<WindowFrame> {
        let frames = self.windows.lock().unwrap();
        let mut out: Vec<WindowFrame> = Vec::new();
        for f in frames.iter().filter(|f| f.t <= t + 1e-9) {
            match out.iter_mut().find(|o| o.key == f.key) {
                Some(o) => *o = f.clone(),
                None => out.push(f.clone()),
            }
        }
        out
    }

    /// The `--script` file.
    pub fn script(&self) -> Option<&Path> { self.script.as_deref() }

    /// The script's events in time order, expanded as Rune feeds them: a `tap` is a move, a
    /// down and an up; `type` is one key per character at its `every` interval.
    pub fn events(&self) -> &[TimedEvent] { &self.events }

    /// The script's `mark` events, in time order: (name, seconds).
    pub fn marks(&self) -> impl Iterator<Item = (&str, f64)> {
        self.events.iter().filter_map(|e| match &e.event { ScriptEvent::Mark(name) => Some((name.as_str(), e.t)), _ => None })
    }

    /// The time of the first mark called `name`.
    pub fn mark(&self, name: &str) -> Option<f64> { self.marks().find(|(n, _)| *n == name).map(|(_, t)| t) }

    /// The time of the script's last event (marks included), or 0 without one.
    pub fn script_end(&self) -> f64 { self.events.last().map_or(0.0, |e| e.t) }

    /// Device pixels per point (`--scale`, default 2).
    pub fn scale(&self) -> f32 { self.scale }

    /// Frames per virtual second (`--fps`, default 60).
    pub fn fps(&self) -> f64 { self.fps }

    /// The rendered window's viewport in points (`--size`, or the window's own size); the whole
    /// output with `--desktop`.
    pub fn size(&self) -> (f32, f32) { self.size }

    /// Seconds of virtual time at the first dumped frame (`--start`, marks resolved).
    pub fn start(&self) -> f64 { self.start }

    /// Frames written to `--video` or `--out` (0 for a `--snap` or `--tree` run).
    pub fn frames(&self) -> usize { self.frames }

    /// Seconds of virtual time at the last frame the run renders.
    pub fn end(&self) -> f64 { self.end }
}

/// A script event at its time in seconds.
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct TimedEvent {
    pub t: f64,
    pub event: ScriptEvent,
}

/// One input (or marker) a script feeds the app.
#[non_exhaustive]
#[derive(Clone, Debug)]
pub enum ScriptEvent {
    /// `{"type": "mark", "name": …}`: a named point in time with no input effect.
    Mark(String),
    /// A logical key; `repeat` is a held key's auto-repeat.
    Key { key: KeyEvent, repeat: bool },
    /// `{"type": "key-up"}`: a logical key's release.
    KeyUp(KeyEvent),
    Paste(String),
    /// `{"type": "ime", "preedit": ., "cursor": [a, b]}` or `{"type": "ime", "commit": .}`: what an input
    /// method composes or commits, as the platform's IME hands it over.
    Ime(crate::Ime),
    /// A paste with HTML or RTF beside the text (`{"paste": {"text": …, "html": …}}`).
    PasteContent(crate::ClipboardContent),
    /// A registered global shortcut chord. Only its handler runs; it never reaches `on_key`.
    Shortcut(crate::Shortcut),
    /// A hardware key or modifier change (`{"physical": …}`).
    Physical(crate::PhysicalInput),
    Pointer { action: PointerAction, at: ScriptPoint },
    /// `{"type": "pointer-motion", "dx": …, "dy": …}`: relative mouse motion while pointer lock
    /// is held (`El::pointer_lock`, `Runtime::pointer_motion`).
    ///
    /// ```
    /// # use rune::tooling::ScriptEvent;
    /// # let event = ScriptEvent::PointerMotion { dx: 40.0, dy: -2.5 };
    /// # assert!(
    /// // JSON script event: {"t": 0.2, "type": "pointer-motion", "dx": 40, "dy": -2.5}
    /// matches!(event, ScriptEvent::PointerMotion { dx, dy } if dx == 40.0 && dy == -2.5)
    /// # );
    /// ```
    PointerMotion { dx: f32, dy: f32 },
    /// The window gaining (true) or losing focus.
    Focus(bool),
    /// `{"focus_key": "KEY", "ring": true}`: focus the element keyed `KEY` (as `Tx::focus`),
    /// showing its focus ring when `ring` (defaults to `true`).
    FocusKey { key: String, ring: bool },
    /// `{"reopen": true}`: the app reopened, as a click on its macOS Dock icon does.
    Reopen,
    /// `{"power": "sleep" | "wake" | "dark-wake" | "lock" | "unlock" | "session-active" | "session-inactive"}`:
    /// a system power, screen-lock, or user-session event (`App::on_power`). `"wake"` accepts an
    /// optional `"user": false` for an automatic dark wake.
    Power(crate::PowerEvent),
    /// `{"close_request": true}`: a user-initiated close request (`App::on_close_request`).
    ///
    /// ```
    /// # use rune::tooling::ScriptEvent;
    /// # let event = ScriptEvent::CloseRequest;
    /// # assert!(
    /// // JSON script event: {"t": 0.1, "close_request": true}
    /// matches!(event, ScriptEvent::CloseRequest)
    /// # );
    /// ```
    CloseRequest,
    /// `{"quit_request": true}`: an application-level quit request (`App::on_quit_request`).
    ///
    /// ```
    /// # use rune::tooling::ScriptEvent;
    /// # let event = ScriptEvent::QuitRequest;
    /// # assert!(
    /// // JSON script event: {"t": 0.1, "quit_request": true}
    /// matches!(event, ScriptEvent::QuitRequest)
    /// # );
    /// ```
    QuitRequest,
    /// `{"quit_request": "user" | "session_end" | "unknown"}` (or `{"quit_request": true, "reason": …}`):
    /// an application-level quit request with an explicit [`QuitReason`](crate::QuitReason)
    /// (`App::on_quit_request` / `App::on_quit_request_with_reason`).
    ///
    /// ```
    /// # use rune::QuitReason;
    /// # use rune::tooling::ScriptEvent;
    /// # let event = ScriptEvent::QuitRequestWithReason(QuitReason::SessionEnd);
    /// # assert!(
    /// // JSON script event: {"t": 0.1, "quit_request": "session_end"}
    /// matches!(event, ScriptEvent::QuitRequestWithReason(QuitReason::SessionEnd))
    /// # );
    /// ```
    QuitRequestWithReason(crate::QuitReason),
    /// `{"open_url": …}`: a link the system opened with the app (`App::on_open_url`).
    OpenUrl(String),
    /// `{"open_files": […]}`: files the system opened with the app (`App::on_open_files`).
    ///
    /// ```
    /// # use std::path::PathBuf;
    /// # use rune::tooling::ScriptEvent;
    /// # let event = ScriptEvent::OpenFiles(vec![PathBuf::from("a.torrent"), PathBuf::from("b.torrent")]);
    /// # assert!(
    /// // JSON script event: {"t": 0.1, "open_files": ["a.torrent", "b.torrent"]}
    /// matches!(event, ScriptEvent::OpenFiles(ref paths) if paths.len() == 2)
    /// # );
    /// ```
    OpenFiles(Vec<std::path::PathBuf>),
    /// `{"type": "resize", "dw": …, "dh": …, "dur": …}`: a person resizing the window, one step
    /// a frame, (dw, dh) points from its size when the resize began.
    Resize { dw: f32, dh: f32 },
    /// A native menu item fired by name.
    Menu(String),
    /// A pop-up menu's picked item id, or None when the script dismisses it.
    PopupMenu(Option<String>),
    /// `{"type": "file-dialog", "path": …}`: the file chosen in the open file dialog, or None
    /// for `{"type": "file-dialog-cancel"}`.
    FileDialog(Option<std::path::PathBuf>),
    /// `{"type": "file-dialog", "paths": […]}`: the files chosen in a multi-file open dialog.
    ///
    /// ```
    /// # use std::path::PathBuf;
    /// # use rune::tooling::ScriptEvent;
    /// # let event = ScriptEvent::FileDialogFiles(vec![PathBuf::from("/a.csv"), PathBuf::from("/b.csv")]);
    /// # assert!(
    /// // JSON script event: {"t": 0.2, "type": "file-dialog", "paths": ["/a.csv", "/b.csv"]}
    /// matches!(event, ScriptEvent::FileDialogFiles(ref paths) if paths.len() == 2)
    /// # );
    /// ```
    FileDialogFiles(Vec<std::path::PathBuf>),
    /// `{"drag_files": …}`: a file drag from another app moved over the window.
    DragFiles { paths: Vec<std::path::PathBuf>, at: ScriptPoint },
    /// `{"drop_files": …}`: files dropped on the window.
    DropFiles { paths: Vec<std::path::PathBuf>, at: ScriptPoint },
    /// `{"drag_files": "leave"}`: the file drag left the window.
    DragFilesLeave,
    /// `{"key": …, "wait_s": …}`: wait in headless `--script` up to `wait_s` seconds for an
    /// element with `key` to exist before playing the keyed event that follows.
    AwaitKey { key: String, wait_s: f64 },
    /// `{"window": "KEY"}` (or `{"type": "window", "key": "KEY"}`): switch the active headless
    /// script window to the open window keyed `KEY`.
    Window(String),
}

#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerAction {
    Move,
    Down,
    Up,
    SecondaryDown,
    SecondaryUp,
    /// A wheel or trackpad delta in points.
    Scroll(f32),
    /// A trackpad release velocity in points per second.
    Fling(f32),
    /// A wheel or trackpad delta (dx, dy) in points with a horizontal part.
    ScrollXy(f32, f32),
    /// A release velocity (vx, vy) in points per second with a horizontal part.
    FlingXy(f32, f32),
    /// `{"type": "wheel"}`: one wheel delta with its modifiers and phase.
    Wheel(crate::WheelEvent),
    /// `{"type": "magnify"}`: a trackpad pinch.
    Magnify(crate::MagnifyEvent),
    /// `{"type": "rotate"}`: a two-finger rotation.
    Rotate(crate::RotateEvent),
    /// `{"type": "smart-magnify"}`: a two-finger double tap.
    SmartMagnify,
    /// A press of a button besides the primary and secondary (`"button": "middle"`).
    ButtonDown(crate::PointerButton),
    ButtonUp(crate::PointerButton),
}

/// Where a pointer event lands, as the script wrote it.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub enum ScriptPoint {
    /// Points from the window's top-left.
    At(f32, f32),
    /// The centre of the shown part of the element with this key (or path suffix), found when the
    /// event runs: its box inside its ancestors' clips and the window. No part shown is an error.
    Element(String),
    /// An offset from the last pointer-down position (drags, the release of a tap).
    FromDown(f32, f32),
    /// Along a drag toward the centre of the shown part of the element with this key, measured
    /// when the drag starts.
    Toward(String),
}

static RUN: RwLock<Option<&'static HeadlessRun>> = RwLock::new(None);

thread_local! {
    // Active thread-local `headless_run` slot for fallible `try_run*` calls so consecutive and
    // parallel tests never latch or overwrite the process-wide `RUN`.
    static SCOPED_RUN: std::cell::Cell<Option<Option<&'static HeadlessRun>>> = const { std::cell::Cell::new(None) };
    #[cfg(test)]
    static LAST_SCOPED_RUN: std::cell::Cell<Option<&'static HeadlessRun>> = const { std::cell::Cell::new(None) };
}

/// Scopes [`headless_run`] updates to the current thread and restores the previous slot on drop
/// (including during unwind).
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", debug_assertions))), allow(dead_code))]
#[must_use = "hold the guard for the duration of the scoped headless run"]
pub(crate) struct ScopedRunGuard {
    prev: Option<Option<&'static HeadlessRun>>,
}

#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", debug_assertions))), allow(dead_code))]
impl ScopedRunGuard {
    pub(crate) fn enter() -> Self {
        #[cfg(test)]
        LAST_SCOPED_RUN.with(|last| last.set(None));
        let prev = SCOPED_RUN.with(|slot| slot.replace(Some(None)));
        Self { prev }
    }
}

impl Drop for ScopedRunGuard {
    fn drop(&mut self) {
        SCOPED_RUN.with(|slot| slot.set(self.prev));
    }
}

/// The last [`HeadlessRun`] published inside a scoped `try_run*` call on this thread, for unit
/// tests that inspect recorded desktop frames after `try_run_windows_with_args` returns.
#[cfg(test)]
pub(crate) fn last_scoped() -> Option<&'static HeadlessRun> {
    LAST_SCOPED_RUN.with(std::cell::Cell::get)
}

/// The headless run this process is rendering, or None in a window. Set before the app's
/// state is created, so `init`, `setup`, views and handlers can read it; a `run_windows`
/// factory runs too early to see it.
pub fn headless_run() -> Option<&'static HeadlessRun> {
    if let Some(scoped) = SCOPED_RUN.with(std::cell::Cell::get) {
        return scoped;
    }
    *RUN.read().unwrap_or_else(|e| e.into_inner())
}

/// Makes `run` the current headless run (thread-local inside a scoped `try_run*`, process-wide
/// otherwise). Each run leaks its small description so earlier references stay valid; a process
/// renders one run, or a few in tests.
pub(crate) fn publish(run: HeadlessRun) {
    let leaked: &'static HeadlessRun = Box::leak(Box::new(run));
    let scoped = SCOPED_RUN.with(|slot| {
        if slot.get().is_some() {
            slot.set(Some(Some(leaked)));
            true
        } else {
            false
        }
    });
    if scoped {
        #[cfg(test)]
        LAST_SCOPED_RUN.with(|last| last.set(Some(leaked)));
        return;
    }
    #[cfg(test)]
    assert!(
        TEST_TURN_HELD.with(std::cell::Cell::get),
        "headless runs share the process-wide tooling::headless_run(); take tooling::headless_run::test_turn() before starting one in a test",
    );
    *RUN.write().unwrap_or_else(|e| e.into_inner()) = Some(leaked);
}

#[cfg(test)]
static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
thread_local! {
    static TEST_TURN_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Holds the process-wide headless-run turn for a unit test and restores `RUN` on drop.
#[cfg(test)]
#[must_use = "hold the returned TestTurn for the duration of the headless test"]
pub(crate) struct TestTurn {
    prev: Option<&'static HeadlessRun>,
    _guard: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for TestTurn {
    fn drop(&mut self) {
        *RUN.write().unwrap_or_else(|e| e.into_inner()) = self.prev;
        LAST_SCOPED_RUN.with(|last| last.set(None));
        TEST_TURN_HELD.with(|held| held.set(false));
    }
}

/// Serializes unit tests that start a headless run or replace [`headless_run`].
#[cfg(test)]
pub(crate) fn test_turn() -> TestTurn {
    let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    TEST_TURN_HELD.with(|held| held.set(true));
    TestTurn { prev: headless_run(), _guard: guard }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_run(scale: f32, fps: f64, size: (f32, f32)) -> HeadlessRun {
        HeadlessRun {
            script: None,
            events: Vec::new(),
            scale,
            fps,
            size,
            start: 0.0,
            frames: 0,
            end: 0.0,
            desktop: None,
            windows: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    #[test]
    fn publish_replaces_current_run_while_earlier_references_stay_valid() {
        let _turn = test_turn();
        publish(sample_run(1.0, 30.0, (320.0, 200.0)));
        let first: &'static HeadlessRun = headless_run().expect("first run published");
        assert_eq!((first.scale(), first.fps(), first.size()), (1.0, 30.0, (320.0, 200.0)));

        publish(sample_run(2.0, 60.0, (640.0, 480.0)));
        let second: &'static HeadlessRun = headless_run().expect("second run published");
        assert_eq!((second.scale(), second.fps(), second.size()), (2.0, 60.0, (640.0, 480.0)));
        assert_eq!((first.scale(), first.fps(), first.size()), (1.0, 30.0, (320.0, 200.0)));
    }

    #[test]
    #[should_panic(expected = "test_turn()")]
    fn publish_without_test_turn_panics() {
        publish(sample_run(1.0, 60.0, (100.0, 100.0)));
    }

    #[test]
    fn test_turn_restores_previous_run_and_releases_on_drop() {
        let before = {
            let turn = test_turn();
            let before = headless_run();
            publish(sample_run(3.0, 120.0, (100.0, 50.0)));
            assert_eq!(headless_run().unwrap().scale(), 3.0);
            drop(turn);
            before
        };
        assert!(!TEST_TURN_HELD.with(std::cell::Cell::get));
        let _turn = test_turn();
        assert_eq!(headless_run().map(|r| r as *const _), before.map(|r| r as *const _));
    }
}
