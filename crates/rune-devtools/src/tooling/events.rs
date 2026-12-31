//! Script event IR, point resolution, file-step dispatch and runtime input injection.

use super::*;

#[path = "events/inspect_dispatch.rs"]
#[doc(hidden)] pub mod inspect_dispatch;
#[allow(unused_imports)]
#[doc(hidden)] pub use inspect_dispatch::*;

#[derive(Clone, Debug)]
#[doc(hidden)] pub enum Pos {
    Xy(f32, f32),
    Key(String),
    /// Relative to the last pointer-down position.
    Rel(f32, f32),
    /// Eased fraction `0.0..=1.0` from the last pointer-down position toward the centre of
    /// `key`'s shown part, measured when the drag starts and cached in `drag_target`.
    Toward(String, f32),
}

/// Pointer operation carried by [`Kind::PointerWith`] alongside explicit telemetry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PointerStep {
    Move,
    Down,
    Up,
    SecondaryDown,
    SecondaryUp,
    ButtonDown(crate::PointerButton),
    ButtonUp(crate::PointerButton),
}

impl PointerStep {
    /// Wraps this step in [`Kind::PointerWith`] when `telemetry` is present, or returns the plain
    /// [`Kind`] variant so ordinary mouse scripts stay unchanged.
    #[inline]
    #[doc(hidden)] pub fn into_kind(self, telemetry: Option<rune_el::el::PointerTelemetry>) -> Kind {
        if let Some(telemetry) = telemetry {
            return Kind::PointerWith { step: self, telemetry };
        }
        match self {
            Self::Move => Kind::Move,
            Self::Down => Kind::Down,
            Self::Up => Kind::Up,
            Self::SecondaryDown => Kind::SecondaryDown,
            Self::SecondaryUp => Kind::SecondaryUp,
            Self::ButtonDown(b) => Kind::ButtonDown(b),
            Self::ButtonUp(b) => Kind::ButtonUp(b),
        }
    }

    #[inline]
    fn public_action(self) -> PointerAction {
        match self {
            Self::Move => PointerAction::Move,
            Self::Down => PointerAction::Down,
            Self::Up => PointerAction::Up,
            Self::SecondaryDown => PointerAction::SecondaryDown,
            Self::SecondaryUp => PointerAction::SecondaryUp,
            Self::ButtonDown(b) => PointerAction::ButtonDown(b),
            Self::ButtonUp(b) => PointerAction::ButtonUp(b),
        }
    }
}

#[derive(Clone, Debug)]
#[doc(hidden)] pub enum Kind {
    /// A named time with no input effect.
    Mark(String),
    /// Switch the active headless script window to the open window keyed by this string.
    SelectWindow(String),
    /// Waits in headless `--script` up to `wait_s` seconds until an element with `key` exists,
    /// pumping zero-dt frames with the clock stopped.
    AwaitKey { key: String, wait_s: f64 },
    Focus(bool),
    /// Focus the element keyed `key` (as `Tx::focus(key, ring)`), showing its focus ring when `ring`.
    FocusKey { key: String, ring: bool },
    /// The app reopened (macOS: its Dock icon clicked).
    Reopen,
    /// A system power or session-lock transition (`App::on_power`).
    Power(rune_host::app::shell_hooks::PowerEvent),
    /// An OS clipboard change notification (`App::on_clipboard_change`).
    ClipboardChange,
    /// Seeds the in-memory clipboard (`{"clipboard": ...}` / `{"type": "clipboard", ...}`).
    Clipboard(rune_transfer::clipboard::ClipboardContent),
    /// A user-initiated close request (`App::on_close_request`).
    CloseRequest,
    /// An OS-initiated application quit request (`App::on_quit_request` /
    /// `App::on_quit_request_with_reason`); `None` defaults to `QuitReason::User` and maps to
    /// `ScriptEvent::QuitRequest`.
    QuitRequest(Option<crate::QuitReason>),
    /// A link the system opened with the app (`App::on_open_url`).
    OpenUrl(String),
    /// Files the system opened with the app (`App::on_open_files`).
    OpenFiles(Vec<PathBuf>),
    /// A macOS `NSServices` invocation (`App::on_service`).
    Service { message: String, input: crate::ServiceInput },
    /// Shared content delivered to `App::on_share`.
    Share(rune_host::app::shell_hooks::SharedContent),
    /// `{"prefer": {...}}`: updates host accessibility preferences mid-run across every open window.
    Prefer(PreferPrefs),
    /// `{"text_scale": <f32>}`: updates the host system text-size scale factor mid-run.
    TextScale(f32),
    Menu(String),
    /// Answers the open pop-up menu: an item's id, or `None` to dismiss it.
    PopupMenu(Option<String>),
    /// Answers the open file dialog: the chosen path, or `None` to cancel it.
    FileDialog(Option<PathBuf>),
    /// Answers the open file dialog with multiple chosen paths (`{"type": "file-dialog", "paths": [...]}`).
    FileDialogFiles(Vec<PathBuf>),
    /// Answers the open file dialog with chosen path(s) and checked checkbox IDs (`{"type": "file-dialog", ..., "checked": [...]}`).
    FileDialogChoice(rune_el::file_dialog::FileDialogChoice),
    /// Answers the open user-presence request (`{"type": "user-presence", "status": …}`).
    UserPresence(crate::UserPresenceResult),
    Physical(crate::PhysicalInput),
    /// A registered global shortcut, delivered only to its handler.
    Shortcut(rune_el::shortcuts::Shortcut),
    Move,
    /// A pointer move or button transition scoped with explicit W3C Pointer Events Level 3
    /// telemetry (such as synthetic stylus pressure, tilt, twist, or eraser state).
    PointerWith { step: PointerStep, telemetry: rune_el::el::PointerTelemetry },
    /// The pointer left the window (`{"type": "pointer-leave"}`).
    PointerLeave,
    /// Relative mouse motion while pointer lock is held (`{"type": "pointer-motion", "dx": …, "dy": …}`).
    PointerMotion(f32, f32),
    Down,
    Up,
    SecondaryDown,
    SecondaryUp,
    /// The key and whether it is an auto-repeat.
    Key(KeyEvent, bool),
    /// A key press with its physical code (`{"type": "key", "code": …}`), as a native host sends it.
    PhysicalKey(crate::PhysicalInput, KeyEvent, Option<char>),
    Paste(rune_transfer::clipboard::ClipboardContent),
    /// An input method's composition or commit.
    Ime(crate::Ime),
    /// A wheel delta (dx, dy) in points.
    Wheel(f32, f32),
    /// A release velocity (vx, vy) in points per second.
    Fling(f32, f32),
    /// A file drag from another app (`drag_files`, `drop_files`).
    Files(FileStep),
    /// `{"type": "wheel"}`: one delta with modifiers and a phase, at the pointer.
    WheelEvent(crate::WheelEvent),
    Magnify(crate::MagnifyEvent),
    Rotate(crate::RotateEvent),
    SmartMagnify,
    /// A button besides the primary and secondary (`"button": "middle"`).
    ButtonDown(crate::PointerButton),
    ButtonUp(crate::PointerButton),
    KeyUp(KeyEvent),
    /// A person dragging the window's corner, (dw, dh) from the size where (0, 0) started.
    Resize(f32, f32),
}

impl Kind {
    /// Whether this event is a pointer move (plain or carrying explicit telemetry).
    #[doc(hidden)] pub fn is_move(&self) -> bool {
        matches!(self, Kind::Move | Kind::PointerWith { step: PointerStep::Move, .. })
    }
    /// A press that later `Rel` positions are relative to.
    #[doc(hidden)] pub fn is_down(&self) -> bool {
        matches!(
            self,
            Kind::Down
                | Kind::SecondaryDown
                | Kind::ButtonDown(_)
                | Kind::PointerWith {
                    step: PointerStep::Down | PointerStep::SecondaryDown | PointerStep::ButtonDown(_),
                    ..
                }
        )
    }
    #[doc(hidden)] pub fn is_up(&self) -> bool {
        matches!(
            self,
            Kind::Up
                | Kind::SecondaryUp
                | Kind::ButtonUp(_)
                | Kind::PointerWith {
                    step: PointerStep::Up | PointerStep::SecondaryUp | PointerStep::ButtonUp(_),
                    ..
                }
        )
    }
    /// Without a position it lands where the pointer is, not at the last press.
    #[doc(hidden)] pub fn at_pointer(&self) -> bool {
        matches!(self, Kind::Wheel(..) | Kind::Fling(..) | Kind::WheelEvent(_) | Kind::Magnify(_) | Kind::Rotate(_) | Kind::SmartMagnify)
    }

    /// Whether replaying this step in a live `--window-script` opens an arrival-time scope
    /// (`Tx::input_time()` and `RuntimeCore::input_clock()`), matching native host input events
    /// classified by `input::time::Kind::of`.
    #[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
    #[doc(hidden)] pub fn stamps_input_time(&self) -> bool {
        match self {
            Kind::Move | Kind::PointerWith { .. } | Kind::PointerLeave | Kind::PointerMotion(..) | Kind::Down | Kind::Up
            | Kind::SecondaryDown | Kind::SecondaryUp | Kind::Key(..) | Kind::PhysicalKey(..)
            | Kind::KeyUp(_) | Kind::Paste(_) | Kind::Ime(_) | Kind::Wheel(..) | Kind::Fling(..)
            | Kind::Files(_) | Kind::WheelEvent(_) | Kind::Magnify(_) | Kind::Rotate(_)
            | Kind::SmartMagnify | Kind::ButtonDown(_) | Kind::ButtonUp(_) => true,
            Kind::Physical(ev) => !matches!(ev, crate::PhysicalInput::FocusLost),
            Kind::Mark(_) | Kind::SelectWindow(_) | Kind::AwaitKey { .. } | Kind::Focus(_)
            | Kind::FocusKey { .. } | Kind::Reopen | Kind::Power(_) | Kind::ClipboardChange | Kind::Clipboard(_)
            | Kind::CloseRequest | Kind::QuitRequest(_) | Kind::OpenUrl(_) | Kind::OpenFiles(_)
            | Kind::Service { .. } | Kind::Share(_) | Kind::Prefer(_) | Kind::TextScale(_) | Kind::Menu(_)
            | Kind::PopupMenu(_) | Kind::FileDialog(_) | Kind::FileDialogFiles(_) | Kind::FileDialogChoice(_)
            | Kind::UserPresence(_) | Kind::Shortcut(_) | Kind::Resize(..) => false,
        }
    }
}

fn point_outside_viewport(rt: &crate::runtime::RuntimeCore, (x, y): (f32, f32)) -> bool {
    let (vw, vh) = rt.viewport;
    vw > 0.0 && vh > 0.0 && !(x >= 0.0 && y >= 0.0 && x < vw && y < vh)
}

fn dispatch_pointer_step(
    core: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
    step: PointerStep,
    (x, y): (f32, f32),
) {
    match step {
        PointerStep::Move => {
            if point_outside_viewport(core, (x, y))
                && !core.pointer_captured()
                && !crate::app_drag::is_globally_active()
            {
                core.pointer_leave();
            } else {
                core.pointer_move(app, x, y);
            }
        }
        PointerStep::Down => core.pointer_down(app, x, y),
        PointerStep::Up => core.pointer_up(app, x, y),
        PointerStep::SecondaryDown => core.secondary_down(x, y),
        PointerStep::SecondaryUp => core.secondary_up(app, x, y),
        PointerStep::ButtonDown(b) => core.button_down(app, x, y, b),
        PointerStep::ButtonUp(b) => core.button_up(app, x, y, b),
    }
}

/// Shared script input translation for both headless (`headless.rs`) and virtual-desktop
/// (`virtual_desktop`) hosts. `(x, y)` is in view points; scroll/wheel/fling deltas are in
/// window points and divided by `core.zoom()`, matching the desktop window host. Returns false
/// for orchestration-only kinds (`Mark`, `Reopen`, `OpenUrl`, `Shortcut`, `Menu`, `PopupMenu`,
/// `FileDialog`, `Resize`).
#[doc(hidden)] pub fn script_input(
    core: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
    kind: &Kind,
    at: (f32, f32),
) -> bool {
    script_input_at(core, app, kind, at, None)
}

/// Like [`script_input`], seeding `WheelEvent::time` from `t` (in script seconds) on headless
/// runtimes (`core.wall_start.is_none()`) when the step carries no explicit `"time"` override.
/// Live windows (`core.wall_start.is_some()`, including `--window-script`) stamp from
/// `RuntimeCore::input_clock()` inside their `input::time::scope` so `WheelEvent::time` stays on
/// `Tx::clock()`'s epoch without startup-offset skew.
#[doc(hidden)] pub fn script_input_at(
    core: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
    kind: &Kind,
    (x, y): (f32, f32),
    t: Option<f64>,
) -> bool {
    let seed_time = if core.wall_start.is_none() { t.filter(|s| s.is_finite()) } else { None };
    match kind {
        Kind::Focus(focused) => { core.window_focus(app, *focused); }
        Kind::FocusKey { key, ring } => core.script_focus_key(key.clone(), *ring),
        Kind::Move => dispatch_pointer_step(core, app, PointerStep::Move, (x, y)),
        Kind::PointerWith { step, telemetry } => {
            core.with_pointer_telemetry(*telemetry, |core| {
                dispatch_pointer_step(core, app, *step, (x, y));
            });
        }
        Kind::PointerLeave => core.pointer_leave(),
        Kind::PointerMotion(dx, dy) => core.pointer_motion(*dx, *dy),
        Kind::Down => core.pointer_down(app, x, y),
        Kind::Up => core.pointer_up(app, x, y),
        Kind::SecondaryDown => core.secondary_down(x, y),
        Kind::SecondaryUp => core.secondary_up(app, x, y),
        Kind::Key(k, false) => core.key(k.clone()),
        Kind::Key(k, true) => core.repeat_key(k.clone()),
        Kind::Physical(event) => core.physical_input(event.clone()),
        Kind::Clipboard(content) => seed_script_clipboard(core, None, content),
        Kind::Paste(content) => core.paste_content(content.clone()),
        Kind::Ime(ime) => core.ime(ime.clone()),
        Kind::Wheel(dx, dy) => { let z = core.zoom(); wheel(core, (x, y), *dx / z, *dy / z, seed_time); }
        Kind::Fling(vx, vy) => { let z = core.zoom(); fling(core, (x, y), *vx / z, *vy / z); }
        Kind::Files(step) => file_input(core, step, (x, y)),
        Kind::WheelEvent(ev) => {
            let (z, mut ev) = (core.zoom(), ev.at(x, y));
            ev.dx /= z; ev.dy /= z; ev.unrouted_dy = ev.unrouted_dy.map(|dy| dy / z); ev.time = ev.time.or(seed_time);
            core.wheel_event(ev);
        }
        Kind::Magnify(ev) => core.magnify_event(ev.at(x, y)),
        Kind::Rotate(ev) => core.rotate_event(ev.at(x, y)),
        Kind::SmartMagnify => core.smart_magnify(x, y),
        Kind::ButtonDown(b) => core.button_down(app, x, y, *b),
        Kind::ButtonUp(b) => core.button_up(app, x, y, *b),
        Kind::KeyUp(k) => { core.key_up(app, k.clone()); }
        Kind::PhysicalKey(event, k, base) => core.physical_key_input(app, event.clone(), k.clone(), *base),
        Kind::Prefer(prefs) => prefs.apply_to(core),
        Kind::TextScale(scale) => { core.set_system_text_scale(*scale); }
        Kind::Mark(_) | Kind::SelectWindow(_) | Kind::AwaitKey { .. } | Kind::Reopen | Kind::Power(_) | Kind::ClipboardChange | Kind::CloseRequest | Kind::QuitRequest(_) | Kind::OpenUrl(_) | Kind::OpenFiles(_) | Kind::Service { .. } | Kind::Share(_) | Kind::Menu(_) | Kind::PopupMenu(_)
        | Kind::FileDialog(_) | Kind::FileDialogFiles(_) | Kind::FileDialogChoice(_) | Kind::UserPresence(_) | Kind::Shortcut(_) | Kind::Resize(..) => return false,
    }
    true
}

/// Where a script event lands, in view points: a point over the view's zoom, the centre of the
/// shown part of an element found when the event runs (`RuntimeCore::find_shown`: an element no
/// part of which is shown is an error, not an event sent to a point nothing is drawn at), the
/// pointer for a wheel-like event without a point of its own, or an offset from the last press.
/// The headless host and `--window-script` both land events here.
#[doc(hidden)] pub fn script_point(
    rt: &RuntimeCore,
    e: &Ev,
    last_down: (f32, f32),
    drag_target: &mut Option<(f32, f32)>,
) -> Result<(f32, f32), String> {
    Ok(match &e.pos {
        // A script's points are the window's; the view's are over its zoom.
        Pos::Xy(x, y) => (*x / rt.zoom(), *y / rt.zoom()),
        Pos::Key(key) => rt.find_shown(key)?,
        Pos::Rel(_, _) if e.kind.at_pointer() => rt.pointer().unwrap_or((0.0, 0.0)),
        Pos::Rel(dx, dy) => (last_down.0 + dx, last_down.1 + dy),
        Pos::Toward(key, f) => {
            let target = match *drag_target { Some(t) => t, None => *drag_target.insert(rt.find_shown(key)?) };
            (last_down.0 + (target.0 - last_down.0) * *f, last_down.1 + (target.1 - last_down.1) * *f)
        }
    })
}

/// The `--window-script` file's events, parsed as `--script` parses its own. An unreadable or
/// unparsable file ends the process before any window opens.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub fn read_window_script(args: &Args) -> Option<Vec<Ev>> {
    try_read_window_script(args).unwrap_or_else(|e| die(&e))
}

#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
fn read_json_file(path: &std::path::Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| path_err(path, &e))?;
    rune_json::parse_owned(&text).map_err(|e| path_err(path, &e))
}

/// `path: e`, built off the hot path only when the file can't be read or parsed.
#[cfg_attr(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")), allow(dead_code))]
#[cold]
#[inline(never)]
fn path_err(path: &std::path::Path, e: &dyn std::fmt::Display) -> String {
    format!("{}: {e}", path.display())
}

/// Fallible counterpart of [`read_window_script`].
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub fn try_read_window_script(args: &Args) -> Result<Option<Vec<Ev>>, String> {
    args.window_script.as_deref().map(|p| try_load_script(&read_json_file(p)?)).transpose()
}

/// The canvas input of a script (`canvas_input.rs`) at window point (x, y); false for any
/// other kind.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn canvas_input(
    core: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
    kind: &Kind,
    (x, y): (f32, f32),
) -> bool {
    match kind {
        Kind::WheelEvent(_) | Kind::Magnify(_) | Kind::Rotate(_) | Kind::SmartMagnify
        | Kind::ButtonDown(_) | Kind::ButtonUp(_) | Kind::KeyUp(_) | Kind::PhysicalKey(..) => {
            script_input(core, app, kind, (x, y))
        }
        _ => false,
    }
}

#[derive(Clone, Debug)]
#[doc(hidden)] pub enum FileStep {
    Hover(Vec<PathBuf>),
    Drop(Vec<PathBuf>),
    Leave,
}

/// A scripted wheel delta: vertical-only ones take the plain vertical path, unless an
/// `on_wheel` handler may take them.
#[doc(hidden)] pub fn wheel(rt: &mut RuntimeCore, (x, y): (f32, f32), dx: f32, dy: f32, time: Option<f64>) {
    if dx == 0.0 && !rt.hears_wheel() {
        rt.wheel(x, y, dy);
    } else if let Some(t) = time {
        if dx != 0.0 || dy != 0.0 {
            rt.wheel_event(crate::WheelEvent::new(dx, dy).at(x, y).time(Some(t)));
        }
    } else {
        rt.wheel_xy(x, y, dx, dy);
    }
}

#[doc(hidden)] pub fn script_phase(e: &Value) -> Result<crate::GesturePhase, String> {
    match e["phase"].as_str().unwrap_or("moved") {
        "began" => Ok(crate::GesturePhase::Began),
        "moved" => Ok(crate::GesturePhase::Moved),
        "ended" => Ok(crate::GesturePhase::Ended),
        other => Err(format!("unknown gesture phase {other}; use began, moved or ended")),
    }
}

/// A scripted release velocity: vertical-only ones take the plain vertical path.
#[doc(hidden)] pub fn fling(rt: &mut RuntimeCore, (x, y): (f32, f32), vx: f32, vy: f32) {
    if vx == 0.0 { rt.fling(x, y, vy) } else { rt.fling_xy(x, y, vx, vy) }
}

#[derive(Clone, Debug)]
#[doc(hidden)] pub struct Ev {
    pub t: f64,
    pub kind: Kind,
    pub pos: Pos,
}

impl Ev {
    /// The event as apps read it through `headless_run`.
    #[doc(hidden)] pub fn public(&self) -> TimedEvent {
        let at = || match &self.pos {
            Pos::Xy(x, y) => ScriptPoint::At(*x, *y),
            Pos::Key(key) => ScriptPoint::Element(key.clone()),
            Pos::Rel(dx, dy) => ScriptPoint::FromDown(*dx, *dy),
            Pos::Toward(key, _) => ScriptPoint::Toward(key.clone()),
        };
        let pointer = |action| ScriptEvent::Pointer { action, at: at() };
        let event = match &self.kind {
            Kind::Mark(name) => ScriptEvent::Mark(name.clone()),
            Kind::SelectWindow(key) => ScriptEvent::Window(key.clone()),
            Kind::AwaitKey { key, wait_s } => ScriptEvent::AwaitKey { key: key.clone(), wait_s: *wait_s },
            Kind::Focus(focused) => ScriptEvent::Focus(*focused),
            Kind::FocusKey { key, ring } => ScriptEvent::FocusKey { key: key.clone(), ring: *ring },
            Kind::Reopen => ScriptEvent::Reopen,
            Kind::Power(event) => ScriptEvent::Power(*event),
            Kind::ClipboardChange => ScriptEvent::ClipboardChange,
            Kind::Clipboard(content) => ScriptEvent::Clipboard(content.clone()),
            Kind::CloseRequest => ScriptEvent::CloseRequest,
            Kind::QuitRequest(None) => ScriptEvent::QuitRequest,
            Kind::QuitRequest(Some(reason)) => ScriptEvent::QuitRequestWithReason(*reason),
            Kind::OpenUrl(url) => ScriptEvent::OpenUrl(url.clone()),
            Kind::OpenFiles(paths) => ScriptEvent::OpenFiles(paths.clone()),
            Kind::Service { message, input } => ScriptEvent::Service { message: message.clone(), input: input.clone() },
            Kind::Share(content) => ScriptEvent::Share(content.clone()),
            Kind::Prefer(p) => ScriptEvent::Prefer { reduce_motion: p.reduce_motion, reduce_transparency: p.reduce_transparency, increase_contrast: p.increase_contrast },
            Kind::TextScale(scale) => ScriptEvent::TextScale(*scale),
            Kind::Menu(item) => ScriptEvent::Menu(item.clone()),
            Kind::PopupMenu(picked) => ScriptEvent::PopupMenu(picked.clone()),
            Kind::FileDialog(path) => ScriptEvent::FileDialog(path.clone()),
            Kind::FileDialogFiles(paths) => ScriptEvent::FileDialogFiles(paths.clone()),
            Kind::FileDialogChoice(choice) => ScriptEvent::FileDialogChoice(choice.clone()),
            Kind::UserPresence(res) => ScriptEvent::UserPresence(res.clone()),
            Kind::Physical(input) => ScriptEvent::Physical(input.clone()),
            Kind::Shortcut(chord) => ScriptEvent::Shortcut(chord.clone()),
            Kind::Move => pointer(PointerAction::Move),
            Kind::PointerWith { step, .. } => pointer(step.public_action()),
            Kind::PointerLeave => ScriptEvent::PointerLeave,
            Kind::PointerMotion(dx, dy) => ScriptEvent::PointerMotion { dx: *dx, dy: *dy },
            Kind::Down => pointer(PointerAction::Down),
            Kind::Up => pointer(PointerAction::Up),
            Kind::SecondaryDown => pointer(PointerAction::SecondaryDown),
            Kind::SecondaryUp => pointer(PointerAction::SecondaryUp),
            Kind::Key(key, repeat) => ScriptEvent::Key { key: key.clone(), repeat: *repeat },
            Kind::PhysicalKey(event, key, _) => ScriptEvent::Key {
                key: key.clone(), repeat: matches!(event, crate::PhysicalInput::Key { repeat: true, .. }),
            },
            Kind::Paste(content) if content.is_rich() => ScriptEvent::PasteContent(content.clone()),
            Kind::Paste(content) => ScriptEvent::Paste(content.text().to_owned()),
            Kind::Ime(ime) => ScriptEvent::Ime(ime.clone()),
            Kind::Wheel(0.0, dy) => pointer(PointerAction::Scroll(*dy)),
            Kind::Wheel(dx, dy) => pointer(PointerAction::ScrollXy(*dx, *dy)),
            Kind::Fling(0.0, v) => pointer(PointerAction::Fling(*v)),
            Kind::Fling(vx, vy) => pointer(PointerAction::FlingXy(*vx, *vy)),
            Kind::Files(FileStep::Hover(paths)) => ScriptEvent::DragFiles { paths: paths.clone(), at: at() },
            Kind::Files(FileStep::Drop(paths)) => ScriptEvent::DropFiles { paths: paths.clone(), at: at() },
            Kind::Files(FileStep::Leave) => ScriptEvent::DragFilesLeave,
            Kind::WheelEvent(ev) => pointer(PointerAction::Wheel(*ev)),
            Kind::Magnify(ev) => pointer(PointerAction::Magnify(*ev)),
            Kind::Rotate(ev) => pointer(PointerAction::Rotate(*ev)),
            Kind::SmartMagnify => pointer(PointerAction::SmartMagnify),
            Kind::ButtonDown(b) => pointer(PointerAction::ButtonDown(*b)),
            Kind::ButtonUp(b) => pointer(PointerAction::ButtonUp(*b)),
            Kind::KeyUp(key) => ScriptEvent::KeyUp(key.clone()),
            Kind::Resize(dw, dh) => ScriptEvent::Resize { dw: *dw, dh: *dh },
        };
        TimedEvent::from_parts(self.t, event)
    }
}

#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn try_read_script(args: &Args) -> Result<Option<Value>, String> {
    args.script.as_deref().map(read_json_file).transpose()
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn load_script(script: &Value) -> Vec<Ev> {
    try_load_script(script).unwrap_or_else(|e| panic!("invalid test script: {e}"))
}

#[doc(hidden)] pub fn try_load_script(script: &Value) -> Result<Vec<Ev>, String> {
    let list = if script.is_object() { script.get("events").cloned().unwrap_or_else(|| json!([])) } else { script.clone() };
    try_parse_script(list)
}

/// Seeds `rt`'s in-memory clipboard with `content` as an untrusted multi-format offer,
/// attaching `board` (or a fresh memory clipboard) only when `!rt.has_memory_clipboard()`.
#[doc(hidden)] pub fn seed_script_clipboard(
    rt: &mut crate::runtime::RuntimeCore,
    board: Option<&rune_transfer::clipboard::MemoryClipboard>,
    content: &rune_transfer::clipboard::ClipboardContent,
) {
    let target = if let Some(existing) = rt.memory_clipboard().cloned() {
        existing
    } else {
        let next = board.cloned().unwrap_or_else(rune_transfer::clipboard::memory);
        rt.use_clipboard(&next);
        next
    };
    rune_runtime::runtime::host_hooks::register_clipboard();
    target.set_offer(rune_transfer::clipboard::ClipboardOffer::from_content(&content.clone().untrusted()));
}

/// Feeds a script's file drag step to `rt`, at `at` in window points.
#[doc(hidden)] pub fn file_input(core: &mut crate::runtime::RuntimeCore, step: &FileStep, at: (f32, f32)) {
    match step {
        FileStep::Hover(paths) => core.drag_files(paths.clone(), Some(at)),
        FileStep::Drop(paths) => core.drop_files(paths.clone(), Some(at)),
        FileStep::Leave => core.drag_files_leave(),
    }
}

/// Forwards a scripted input event into `--keys` / `--pointer` [`crate::input::keycaps::Overlay`].
#[doc(hidden)] pub fn feed_keycap_overlay(ov: &mut crate::input::keycaps::Overlay, e: &Ev, x: f32, y: f32) {
    match &e.kind {
        Kind::Key(key, _) | Kind::PhysicalKey(_, key, _) => ov.key(e.t, key),
        Kind::Shortcut(chord) => ov.chord(e.t, chord),
        &Kind::Physical(crate::PhysicalInput::Key { key, mods, pressed: true, .. }) => {
            if let Ok(chord) = rune_el::shortcuts::Shortcut::from_physical_key(key, mods) { ov.chord(e.t, &chord); }
        }
        Kind::Down | Kind::PointerWith { step: PointerStep::Down, .. } => ov.press(e.t, x, y),
        _ => {}
    }
}
