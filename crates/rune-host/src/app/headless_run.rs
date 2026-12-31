//! What a headless run was asked to do, for the app to read (`tooling::headless_run`).

use std::path::{Path, PathBuf};
use std::sync::RwLock;
#[cfg(not(any(test, feature = "test-hooks")))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::edit::KeyEvent;

/// The headless run this process is rendering: its script, timing and output. One per run,
/// shared by every window, so a multi-window run reads the same timeline from each.
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct HeadlessRun {
    #[doc(hidden)] pub script: Option<PathBuf>,
    #[doc(hidden)] pub events: Vec<TimedEvent>,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub fps: f64,
    #[doc(hidden)] pub size: (f32, f32),
    #[doc(hidden)] pub start: f64,
    #[doc(hidden)] pub frames: usize,
    #[doc(hidden)] pub end: f64,
    #[doc(hidden)] pub desktop: Option<PathBuf>,
    #[doc(hidden)] pub windows: std::sync::Arc<std::sync::Mutex<Vec<WindowFrame>>>,
}

impl HeadlessRun {
    #[doc(hidden)]
    pub fn from_parts(
        script: Option<PathBuf>,
        events: Vec<TimedEvent>,
        scale: f32,
        fps: f64,
        size: (f32, f32),
        start: f64,
        frames: usize,
        end: f64,
        desktop: Option<PathBuf>,
        windows: std::sync::Arc<std::sync::Mutex<Vec<WindowFrame>>>,
    ) -> Self {
        Self { script, events, scale, fps, size, start, frames, end, desktop, windows }
    }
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

impl WindowFrame {
    #[doc(hidden)]
    pub const fn from_parts(t: f64, key: String, frame: [f32; 4], visible: bool, focused: bool) -> Self {
        Self { t, key, frame, visible, focused }
    }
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
    /// down, and an up; `type` is one character key per `every` interval delivered to the
    /// currently focused element (focus the target first with `tap` or `focus_key`).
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

impl TimedEvent {
    #[doc(hidden)]
    pub const fn from_parts(t: f64, event: ScriptEvent) -> Self {
        Self { t, event }
    }
}

/// One input (or marker) a script feeds the app.
#[non_exhaustive]
#[derive(Clone, Debug)]
pub enum ScriptEvent {
    /// `{"type": "mark", "name": …}`: a named point in time with no input effect.
    Mark(String),
    /// A logical key delivered to the currently focused element; `repeat` is a held key's
    /// auto-repeat.
    ///
    /// Produced by `{"type": "key", ...}` (use `"cmd": true` for cross-platform primary
    /// shortcuts — Command on macOS/iOS, Control on Linux/Windows — and `"ctrl": true` only for
    /// physical Control) and by `{"type": "type", "text": ...}` (which types into the currently
    /// focused element and ignores any `"key"` target; focus first with `"tap"` or `"focus_key"`).
    Key { key: KeyEvent, repeat: bool },
    /// `{"type": "key-up"}`: a logical key's release.
    KeyUp(KeyEvent),
    Paste(String),
    /// `{"type": "ime", "preedit": ., "cursor": [a, b]}` or `{"type": "ime", "commit": .}`: what an input
    /// method composes or commits, as the platform's IME hands it over.
    Ime(crate::Ime),
    /// A paste with HTML, RTF, image, or custom MIME formats beside the text (`{"paste": {"text": …, "html": …, "formats": …}}`).
    PasteContent(rune_transfer::clipboard::ClipboardContent),
    /// `{"clipboard": ...}` or `{"type": "clipboard", ...}`: seeds the in-memory clipboard for subsequent app-driven clipboard reads.
    Clipboard(rune_transfer::clipboard::ClipboardContent),
    /// A registered global shortcut chord. Only its handler runs; it never reaches `on_key`.
    Shortcut(rune_el::shortcuts::Shortcut),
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
    /// `{"type": "pointer-leave"}`: the pointer left the window, clearing hover without cancelling
    /// an active cross-window drag.
    PointerLeave,
    /// The window gaining (true) or losing focus.
    Focus(bool),
    /// `{"focus_key": "KEY", "ring": true}`: focus the element keyed `KEY` (as `Tx::focus`),
    /// showing its focus ring when `ring` (defaults to `true`).
    FocusKey { key: String, ring: bool },
    /// `{"reopen": true}`: the app reopened, as a click on its macOS Dock icon does.
    Reopen,
    /// `{"power": "sleep" | "wake" | "dark-wake" | "lock" | "unlock" | "session-active" | "session-inactive"}`:
    /// a system power/lock event (`App::on_power`); `"wake"` takes optional `"user": false`.
    Power(super::shell_hooks::PowerEvent),
    /// `{"clipboard_change": true}`: OS clipboard changed (`App::on_clipboard_change`).
    ClipboardChange,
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
    /// `{"service": {"message": …, …}}`: a service invocation delivered to `App::on_service`.
    Service { message: String, input: crate::ServiceInput },
    /// `{"share": …}`: shared content delivered to `App::on_share`.
    Share(super::shell_hooks::SharedContent),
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
    /// `{"type": "file-dialog", "path" | "paths": …, "checked": […]}`: chosen path(s) and checked
    /// dialog checkbox IDs.
    FileDialogChoice(rune_el::file_dialog::FileDialogChoice),
    /// `{"type": "user-presence", "status": …}` (or `"user-presence-cancel"`): answers the open user-presence prompt.
    UserPresence(rune_el::user_presence::UserPresenceResult),
    /// `{"drag_files": …}`: a file drag from another app moved over the window.
    DragFiles { paths: Vec<std::path::PathBuf>, at: ScriptPoint },
    /// `{"drop_files": …}`: files dropped on the window.
    DropFiles { paths: Vec<std::path::PathBuf>, at: ScriptPoint },
    /// `{"drag_files": "leave"}`: the file drag left the window.
    DragFilesLeave,
    /// `{"type": "wait", "key": …, "wait_s": …}` (or `"wait_s"` on any keyed step, including
    /// the default tap `{"key": …, "wait_s": …}`): wait in headless `--script` up to `wait_s`
    /// seconds for an element with `key` to exist. `"type": "wait"` only waits; `"wait_s"` on
    /// another keyed step waits and then plays that step.
    AwaitKey { key: String, wait_s: f64 },
    /// `{"window": "KEY"}` (or `{"type": "window", "key": "KEY"}`): switch the active headless
    /// script window to the open window keyed `KEY`.
    Window(String),
    /// `{"prefer": {"reduce_motion"?: bool, "reduce_transparency"?: bool, "increase_contrast"?: bool}}`:
    /// host accessibility preference overrides applied mid-run.
    Prefer { reduce_motion: Option<bool>, reduce_transparency: Option<bool>, increase_contrast: Option<bool> },
    /// `{"text_scale": <f32>}`: host system text-size scale factor applied mid-run (clamped to `0.25..=5.0`).
    TextScale(f32),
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

#[doc(hidden)] pub static RUN: RwLock<Option<&'static HeadlessRun>> = RwLock::new(None);

rune_core::tls::thread_local! {
    // Active thread-local `headless_run` slot for fallible `try_run*` calls so consecutive and
    // parallel tests never latch or overwrite the process-wide `RUN`.
    static SCOPED_RUN: std::cell::Cell<Option<Option<&'static HeadlessRun>>> = const { std::cell::Cell::new(None) };
}

/// Scopes [`headless_run`] updates to the current thread and restores the previous slot on drop
/// (including during unwind).
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))), allow(dead_code))]
#[must_use = "hold the guard for the duration of the scoped headless run"]
#[doc(hidden)] pub struct ScopedRunGuard {
    #[doc(hidden)] pub prev: Option<Option<&'static HeadlessRun>>,
}

#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks"))), allow(dead_code))]
impl ScopedRunGuard {
    #[doc(hidden)] pub fn enter() -> Self {
        let prev = SCOPED_RUN.with(|slot| slot.replace(Some(None)));
        Self { prev }
    }

    /// Returns the [`HeadlessRun`] published inside this guard's active scope, if any.
    #[doc(hidden)] pub fn report(&self) -> Option<&'static HeadlessRun> {
        SCOPED_RUN.with(std::cell::Cell::get).flatten()
    }
}

impl Drop for ScopedRunGuard {
    fn drop(&mut self) {
        SCOPED_RUN.with(|slot| slot.set(self.prev));
    }
}

/// Whether the current thread is inside a scoped fallible `try_run*` headless call rather than a
/// process-level headless invocation.
#[cfg_attr(
    any(target_arch = "wasm32", test, feature = "test-hooks", not(any(feature = "tooling", all(debug_assertions, feature = "devtools")))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn is_scoped() -> bool {
    SCOPED_RUN.with(std::cell::Cell::get).is_some()
}

/// The headless run this process is rendering, or None in a window. Set before the app's
/// state is created, so `init`, `setup`, views and handlers can read it; a `run_windows`
/// factory runs too early to see it.
///
/// Fallible `try_run*` entry points scope this slot to the call and restore the previous value on
/// return; use [`crate::App::try_run_report`], [`crate::try_run_windows_with_report`], or
/// [`crate::try_run_windows_with_args_report`] to inspect the completed report after a run returns.
pub fn headless_run() -> Option<&'static HeadlessRun> {
    if let Some(scoped) = SCOPED_RUN.with(std::cell::Cell::get) {
        return scoped;
    }
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(turn_run) = TEST_TURN_RUN.with(std::cell::Cell::get) {
        return turn_run;
    }
    *RUN.read().unwrap_or_else(|e| e.into_inner())
}

/// Makes `run` the current headless run (thread-local inside a scoped `try_run*` or unit-test
/// `test_turn()`, process-wide otherwise). Each run leaks its small description so earlier
/// references stay valid; a process renders one run, or a few in tests.
#[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn publish(run: HeadlessRun) {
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
        return;
    }
    #[cfg(any(test, feature = "test-hooks"))]
    {
        assert!(
            TEST_TURN_HELD.with(std::cell::Cell::get),
            "headless runs share the process-wide tooling::headless_run(); take tooling::headless_run::test_turn() before starting one in a test",
        );
        TEST_TURN_RUN.with(|slot| slot.set(Some(Some(leaked))));
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    {
        *RUN.write().unwrap_or_else(|e| e.into_inner()) = Some(leaked);
    }
}

#[cfg(any(test, feature = "test-hooks"))]
rune_core::tls::thread_local! {
    #[doc(hidden)] pub static TEST_TURN_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TEST_TURN_RUN: std::cell::Cell<Option<Option<&'static HeadlessRun>>> =
        const { std::cell::Cell::new(None) };
}

/// Scopes [`headless_run`] to the current test thread and restores the previous slot on drop so
/// headless unit tests run in parallel without contending on a process-wide mutex.
#[cfg(any(test, feature = "test-hooks"))]
#[must_use = "hold the returned TestTurn for the duration of the headless test"]
#[doc(hidden)] pub struct TestTurn {
    prev_held: bool,
    prev_run: Option<Option<&'static HeadlessRun>>,
}

#[cfg(any(test, feature = "test-hooks"))]
impl Drop for TestTurn {
    fn drop(&mut self) {
        TEST_TURN_RUN.with(|slot| slot.set(self.prev_run));
        TEST_TURN_HELD.with(|held| held.set(self.prev_held));
    }
}

/// Isolates unit tests that start a headless run or replace [`headless_run`] on the current thread.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn test_turn() -> TestTurn {
    let prev_held = TEST_TURN_HELD.with(|held| held.replace(true));
    let prev_run = TEST_TURN_RUN.with(|slot| slot.replace(Some(None)));
    TestTurn { prev_held, prev_run }
}

#[cfg(not(any(test, feature = "test-hooks")))]
static HEADLESS_RUNTIME: AtomicBool = AtomicBool::new(false);
// Per test thread, so tests that start headless runs don't change what other tests see.
#[cfg(any(test, feature = "test-hooks"))]
rune_core::tls::thread_local!(static HEADLESS_RUNTIME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
// Thread-local scope for fallible `try_run*` headless runs across all builds (including
// integration tests and downstream `cargo test`, where `cfg!(test)` inside `rune` is false).
rune_core::tls::thread_local!(static SCOPED_HEADLESS_RUNTIME: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) });
// Count of active `HeadlessRuntimeGuard` instances across all threads so worker threads calling
// standalone `open_path` / `reveal_path` during a scoped `try_run*` stay suppressed without
// weakening thread-local `headless_runtime_noted()` isolation.
static ACTIVE_SCOPED_HEADLESS: AtomicUsize = AtomicUsize::new(0);

/// Scopes headless runtime and headless audio flags to the current thread, restoring both on drop
/// (including during unwind) without latching the process-wide atomics.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
#[must_use = "hold the guard for the duration of the scoped headless run"]
#[doc(hidden)] pub struct HeadlessRuntimeGuard {
    prev_runtime: Option<bool>,
    prev_core: Option<bool>,
    #[cfg(feature = "media")]
    prev_audio: Option<bool>,
    #[cfg(not(target_arch = "wasm32"))]
    prev_popup_viewport: Option<(f32, f32, f32)>,
    #[cfg(not(target_arch = "wasm32"))]
    prev_popup_snapshots: Vec<HeadlessPopupSnapshot>,
}

#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
impl HeadlessRuntimeGuard {
    #[doc(hidden)] pub fn enter() -> Self {
        let prev_runtime = SCOPED_HEADLESS_RUNTIME.with(|slot| slot.replace(Some(true)));
        let prev_core = rune_core::headless::swap_headless_for_thread(Some(true));
        rune_core::headless::enter_scoped_headless();
        #[cfg(feature = "media")]
        let prev_audio = crate::audio::swap_headless_audio_for_thread(Some(true));
        #[cfg(not(target_arch = "wasm32"))]
        let prev_popup_viewport = HEADLESS_POPUP_VIEWPORT.with(|slot| slot.replace(None));
        #[cfg(not(target_arch = "wasm32"))]
        let prev_popup_snapshots = HEADLESS_POPUP_SNAPSHOTS.with(|slot| std::mem::take(&mut *slot.borrow_mut()));
        ACTIVE_SCOPED_HEADLESS.fetch_add(1, Ordering::Relaxed);
        Self {
            prev_runtime,
            prev_core,
            #[cfg(feature = "media")]
            prev_audio,
            #[cfg(not(target_arch = "wasm32"))]
            prev_popup_viewport,
            #[cfg(not(target_arch = "wasm32"))]
            prev_popup_snapshots,
        }
    }
}

impl Drop for HeadlessRuntimeGuard {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            HEADLESS_POPUP_VIEWPORT.with(|slot| slot.set(self.prev_popup_viewport));
            let prev = std::mem::take(&mut self.prev_popup_snapshots);
            HEADLESS_POPUP_SNAPSHOTS.with(|slot| *slot.borrow_mut() = prev);
        }
        #[cfg(feature = "media")]
        crate::audio::set_headless_audio_for_thread(self.prev_audio);
        rune_core::headless::set_headless_for_thread(self.prev_core);
        rune_core::headless::exit_scoped_headless();
        SCOPED_HEADLESS_RUNTIME.with(|slot| slot.set(self.prev_runtime));
        ACTIVE_SCOPED_HEADLESS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Called by Rune's headless entry points (a scripted or snapshot run, the HTML export,
/// `App::headless_runtime`) before the app's state is made: from then on
/// `Credentials::system` is the in-memory store. Never called for a window, an overlay or an
/// app's own `Runtime::new`.
#[doc(hidden)] pub fn note_headless_runtime() {
    if SCOPED_HEADLESS_RUNTIME.with(std::cell::Cell::get) == Some(true) {
        return;
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    {
        HEADLESS_RUNTIME.store(true, Ordering::Relaxed);
        rune_core::headless::set_headless(true);
        #[cfg(feature = "media")]
        crate::audio::set_headless_audio(true);
    }
    #[cfg(any(test, feature = "test-hooks"))]
    {
        HEADLESS_RUNTIME.with(|h| h.set(true));
        rune_core::headless::set_headless_for_thread(Some(true));
        #[cfg(feature = "media")]
        crate::audio::set_headless_audio_for_thread(Some(true));
    }
}

/// Whether [`note_headless_runtime`] ran (or a scoped headless run is active on this thread).
#[doc(hidden)] pub fn headless_runtime_noted() -> bool {
    if let Some(scoped) = SCOPED_HEADLESS_RUNTIME.with(std::cell::Cell::get) {
        return scoped;
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    { HEADLESS_RUNTIME.load(Ordering::Relaxed) }
    #[cfg(any(test, feature = "test-hooks"))]
    { HEADLESS_RUNTIME.with(std::cell::Cell::get) }
}

/// Whether any thread currently holds a [`HeadlessRuntimeGuard`] (scoped headless `try_run*`).
#[doc(hidden)] pub fn any_scoped_headless_active() -> bool {
    ACTIVE_SCOPED_HEADLESS.load(Ordering::Relaxed) > 0
}

mod popup;
#[cfg(not(target_arch = "wasm32"))]
use popup::{HEADLESS_POPUP_SNAPSHOTS, HEADLESS_POPUP_VIEWPORT};
#[doc(hidden)] pub use popup::*;
