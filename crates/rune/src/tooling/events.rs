//! Script event IR, point resolution, file-step dispatch and runtime input injection.

use super::*;

#[derive(Clone, Debug)]
pub(crate) enum Pos {
    Xy(f32, f32),
    Key(String),
    /// Relative to the last pointer-down position.
    Rel(f32, f32),
    /// Eased fraction `0.0..=1.0` from the last pointer-down position toward the centre of
    /// `key`'s shown part, measured when the drag starts and cached in `drag_target`.
    Toward(String, f32),
}

#[derive(Clone, Debug)]
pub(crate) enum Kind {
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
    Power(crate::PowerEvent),
    /// An OS clipboard change notification (`App::on_clipboard_change`).
    ClipboardChange,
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
    /// Answers the open user-presence request (`{"type": "user-presence", "status": …}`).
    UserPresence(crate::UserPresenceResult),
    Physical(crate::PhysicalInput),
    /// A registered global shortcut, delivered only to its handler.
    Shortcut(crate::Shortcut),
    Move,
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
    Paste(crate::ClipboardContent),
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
    /// A press that later `Rel` positions are relative to.
    pub(crate) fn is_down(&self) -> bool { matches!(self, Kind::Down | Kind::SecondaryDown | Kind::ButtonDown(_)) }
    pub(crate) fn is_up(&self) -> bool { matches!(self, Kind::Up | Kind::SecondaryUp | Kind::ButtonUp(_)) }
    /// Without a position it lands where the pointer is, not at the last press.
    pub(crate) fn at_pointer(&self) -> bool {
        matches!(self, Kind::Wheel(..) | Kind::Fling(..) | Kind::WheelEvent(_) | Kind::Magnify(_) | Kind::Rotate(_) | Kind::SmartMagnify)
    }

    /// Whether replaying this step in a live `--window-script` opens an arrival-time scope
    /// (`Tx::input_time()` and `RuntimeCore::input_clock()`), matching native host input events
    /// classified by `input::time::Kind::of`.
    #[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", feature = "hot", debug_assertions, test))), allow(dead_code))]
    pub(crate) fn stamps_input_time(&self) -> bool {
        match self {
            Kind::Move
            | Kind::PointerLeave
            | Kind::PointerMotion(..)
            | Kind::Down
            | Kind::Up
            | Kind::SecondaryDown
            | Kind::SecondaryUp
            | Kind::Key(..)
            | Kind::PhysicalKey(..)
            | Kind::KeyUp(_)
            | Kind::Paste(_)
            | Kind::Ime(_)
            | Kind::Wheel(..)
            | Kind::Fling(..)
            | Kind::Files(_)
            | Kind::WheelEvent(_)
            | Kind::Magnify(_)
            | Kind::Rotate(_)
            | Kind::SmartMagnify
            | Kind::ButtonDown(_)
            | Kind::ButtonUp(_) => true,
            Kind::Physical(ev) => !matches!(ev, crate::PhysicalInput::FocusLost),
            Kind::Mark(_)
            | Kind::SelectWindow(_)
            | Kind::AwaitKey { .. }
            | Kind::Focus(_)
            | Kind::FocusKey { .. }
            | Kind::Reopen
            | Kind::Power(_)
            | Kind::ClipboardChange
            | Kind::CloseRequest
            | Kind::QuitRequest(_)
            | Kind::OpenUrl(_)
            | Kind::OpenFiles(_)
            | Kind::Service { .. }
            | Kind::Prefer(_)
            | Kind::TextScale(_)
            | Kind::Menu(_)
            | Kind::PopupMenu(_)
            | Kind::FileDialog(_)
            | Kind::FileDialogFiles(_)
            | Kind::UserPresence(_)
            | Kind::Shortcut(_)
            | Kind::Resize(..) => false,
        }
    }
}

/// Native host presenter to dismiss after [`dispatch_inspect_one_event`] or
/// [`dispatch_inspect_events`] resolves a pending dialog or pop-up menu synthetically.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InspectDismiss { FileDialog, PopupMenu }

/// Synthetic `drag_out` session carried across events (and across `Kind::SelectWindow` hops)
/// inside one `--inspect-socket` `input` batch when a `drag_out` source crosses its threshold or
/// an in-app drag hands off to `drag_out`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct SyntheticDragOut {
    source_path: String,
    item: crate::DragItem,
    end_sink: crate::drag_out::DragEnds,
    hovered_window: Option<String>,
    hovered_at: Option<(f32, f32)>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl SyntheticDragOut {
    pub(crate) fn capture(rt: &mut crate::runtime::RuntimeCore) -> Option<Self> {
        let start = rt.take_drag_out()?;
        Some(Self { source_path: start.path, item: start.item, end_sink: rt.drag_end_sink(), hovered_window: None, hovered_at: None })
    }
    pub(crate) fn hovered_window(&self) -> Option<&str> { self.hovered_window.as_deref() }
    pub(crate) fn hovered_at(&self) -> Option<(f32, f32)> { self.hovered_at }

    pub(crate) fn hover(&mut self, rt: &mut crate::runtime::RuntimeCore, window_key: &str, at: (f32, f32)) {
        if point_outside_viewport(rt, at) { self.leave_if_hovered(rt, window_key); return; }
        let (allowed, mods, paths, text) = (self.item.operations(), crate::Mods::default(), self.item.paths(), self.item.plain_text());
        match (!paths.is_empty(), text.is_some()) {
            (true, true) => rt.drag_files_and_text_with_selected(paths.to_vec(), Some(at), mods, allowed, None),
            (true, false) => rt.drag_files_with(paths.to_vec(), Some(at), mods, allowed),
            (false, true) => rt.drag_text_with(Some(at), mods, allowed),
            (false, false) => {}
        }
        self.hovered_window = Some(window_key.to_owned());
        self.hovered_at = Some(at);
    }

    pub(crate) fn leave_if_hovered(&mut self, rt: &mut crate::runtime::RuntimeCore, window_key: &str) -> bool {
        if self.hovered_window.as_deref() == Some(window_key) {
            rt.drag_files_leave();
            self.hovered_window = None;
            self.hovered_at = None;
            return true;
        }
        false
    }

    pub(crate) fn drop_at(mut self, rt: &mut crate::runtime::RuntimeCore, window_key: &str, at: (f32, f32)) {
        if point_outside_viewport(rt, at) {
            self.leave_if_hovered(rt, window_key);
            self.end_sink.borrow_mut().push((self.source_path, crate::DragOutcome::NotAccepted));
            return;
        }
        let (allowed, mods, paths, text) = (self.item.operations(), crate::Mods::default(), self.item.paths(), self.item.plain_text());
        let delivered = match (!paths.is_empty(), text) {
            (true, Some(t)) => { rt.drop_files_and_text_with(paths.to_vec(), t, Some(at), mods, allowed, None); true }
            (true, None) => { rt.drop_files_with(paths.to_vec(), Some(at), mods, allowed, None); true }
            (false, Some(t)) => { rt.drop_text_with(t, Some(at), mods, allowed, None); true }
            (false, None) => false,
        };
        self.hovered_window = None;
        self.hovered_at = None;
        let outcome = if delivered {
            match allowed.resolve(mods) {
                Some(crate::DragOperation::Move) => crate::DragOutcome::Moved,
                Some(crate::DragOperation::Link) => crate::DragOutcome::Linked,
                Some(_) => crate::DragOutcome::Copied,
                None => crate::DragOutcome::NotAccepted,
            }
        } else {
            crate::DragOutcome::NotAccepted
        };
        self.end_sink.borrow_mut().push((self.source_path, outcome));
    }

    pub(crate) fn finish_without_drop(mut self, leave_rt: Option<&mut crate::runtime::RuntimeCore>, outcome: crate::DragOutcome) {
        if let Some(rt) = leave_rt { rt.drag_files_leave(); }
        self.hovered_window = None;
        self.hovered_at = None;
        self.end_sink.borrow_mut().push((self.source_path, outcome));
    }
}

fn point_outside_viewport(rt: &crate::runtime::RuntimeCore, (x, y): (f32, f32)) -> bool {
    let (vw, vh) = rt.viewport;
    vw > 0.0 && vh > 0.0 && !(x >= 0.0 && y >= 0.0 && x < vw && y < vh)
}

/// Clears active cross-window drag hover (both `AppDrag` and [`SyntheticDragOut`]) on the
/// outgoing window when `Kind::SelectWindow` switches targets mid-batch, preserving any globally
/// active drag session. Returns true when the outgoing window needs a redraw.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn leave_window_on_inspect_switch(
    rt: &mut crate::runtime::RuntimeCore,
    window_key: &str,
    active_drag_out: &mut Option<SyntheticDragOut>,
) -> bool {
    let mut dirty = active_drag_out.as_mut().is_some_and(|d| d.leave_if_hovered(rt, window_key));
    if crate::app_drag::is_globally_active() || rt.has_app_drag_hover() || rt.drag_edge_scroll_active() {
        rt.pointer_leave();
        dirty = true;
    }
    dirty
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn resolve_inspect_point(
    rt: &crate::runtime::RuntimeCore,
    ev: &Ev,
    window_key: &str,
    last_down: (f32, f32),
    drag_target: &mut Option<(f32, f32)>,
    active_drag_out: Option<&SyntheticDragOut>,
) -> Result<(f32, f32), String> {
    if ev.kind.is_up() && matches!(ev.pos, Pos::Rel(dx, dy) if dx == 0.0 && dy == 0.0) {
        if let Some(drag) = active_drag_out && drag.hovered_window() == Some(window_key) && let Some(pt) = drag.hovered_at() {
            return Ok(pt);
        }
        if crate::app_drag::is_globally_active() && !rt.owns_active_app_drag() && let Some(pt) = rt.pointer() {
            return Ok(pt);
        }
    }
    script_point(rt, ev, last_down, drag_target)
}

/// Dispatches one pointer, keyboard, or runtime input event to `rt`, routing `Move`, `Up`,
/// `PointerLeave`, and `Escape` through an active [`SyntheticDragOut`] when one is in flight, and
/// capturing any newly armed `drag_out_request`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch_inspect_runtime_event(
    rt: &mut crate::runtime::RuntimeCore,
    driver: &mut dyn crate::runtime::AppDriver,
    idx: usize,
    ev: &Ev,
    window_key: &str,
    last_down: &mut (f32, f32),
    drag_target: &mut Option<(f32, f32)>,
    active_drag_out: &mut Option<SyntheticDragOut>,
) -> Result<(), String> {
    if ev.kind.is_down() { *drag_target = None; }
    let at = resolve_inspect_point(rt, ev, window_key, *last_down, drag_target, active_drag_out.as_ref())
        .map_err(|why| format!("event {idx}: {why}"))?;
    if active_drag_out.is_some() {
        match &ev.kind {
            Kind::Move => { if let Some(d) = active_drag_out.as_mut() { d.hover(rt, window_key, at); } return Ok(()); }
            Kind::PointerLeave => {
                if let Some(d) = active_drag_out.as_mut() { d.leave_if_hovered(rt, window_key); }
                rt.pointer_leave();
                return Ok(());
            }
            Kind::Up => {
                if let Some(d) = active_drag_out.take() { d.drop_at(rt, window_key, at); }
                *drag_target = None;
                return Ok(());
            }
            Kind::Key(k, _) if k.key == Key::Escape => {
                if let Some(d) = active_drag_out.take() {
                    let leave = (d.hovered_window() == Some(window_key)).then_some(rt);
                    d.finish_without_drop(leave, crate::DragOutcome::Escaped);
                }
                return Ok(());
            }
            _ => {}
        }
    }
    if !script_input(rt, driver, &ev.kind, at) {
        return Err(format!("event {idx}: live inspect socket does not support input event {:?}", ev.kind));
    }
    if active_drag_out.is_none() && let Some(drag) = SyntheticDragOut::capture(rt) {
        *active_drag_out = Some(drag);
    }
    if ev.kind.is_down() { *last_down = at; }
    if ev.kind.is_up() { *drag_target = None; }
    Ok(())
}

/// Dispatches one parsed `--inspect-socket` event (dialogs, pop-up/native menus, or runtime
/// pointer/keyboard input) into a single window without requiring OS focus.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch_inspect_one_event(
    rt: &mut crate::runtime::RuntimeCore,
    driver: &mut dyn crate::runtime::AppDriver,
    idx: usize,
    ev: &Ev,
    window_key: &str,
    last_down: &mut (f32, f32),
    drag_target: &mut Option<(f32, f32)>,
    active_drag_out: &mut Option<SyntheticDragOut>,
    mut fire_menu: impl FnMut(&str) -> Result<(), crate::MenuError>,
    mut on_dismiss: impl FnMut(InspectDismiss),
) -> Result<(), String> {
    match &ev.kind {
        Kind::FileDialog(path) => {
            rt.resolve_file_dialog(path.clone()).map_err(|e| format!("event {idx}: file dialog: {e}"))?;
            on_dismiss(InspectDismiss::FileDialog);
            Ok(())
        }
        Kind::FileDialogFiles(paths) => {
            rt.resolve_file_dialog_files(Some(paths.clone())).map_err(|e| format!("event {idx}: file dialog: {e}"))?;
            on_dismiss(InspectDismiss::FileDialog);
            Ok(())
        }
        Kind::PopupMenu(picked) => {
            rt.resolve_popup(driver, picked.as_deref()).map_err(|e| format!("event {idx}: pop-up menu: {e}"))?;
            on_dismiss(InspectDismiss::PopupMenu);
            Ok(())
        }
        Kind::Menu(item) => fire_menu(item).map_err(|e| format!("event {idx}: menu: {e}")),
        _ => dispatch_inspect_runtime_event(rt, driver, idx, ev, window_key, last_down, drag_target, active_drag_out),
    }
}

/// Outcome of dispatching an `--inspect-socket` `input` batch across one or more windows.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", feature = "hot", debug_assertions, test))), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct InspectInputOutcome {
    pub(crate) dispatched: usize,
    pub(crate) final_idx: usize,
    pub(crate) final_key: String,
    pub(crate) touched: Vec<usize>,
}

/// Multi-window view used by [`dispatch_inspect_window_batch`] so live native hosts and unit tests
/// share cross-window `Kind::SelectWindow`, `AppDrag`, and [`SyntheticDragOut`] dispatch.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", feature = "hot", debug_assertions, test))), allow(dead_code))]
pub(crate) trait InspectWindowSet {
    fn find_window(&self, key: &str) -> Option<usize>;
    fn window_key(&self, idx: usize) -> &str;
    fn available_keys(&self) -> Vec<String>;
    fn with_window_rt<R>(&mut self, idx: usize, f: impl FnOnce(&mut crate::runtime::RuntimeCore) -> R) -> R;
    fn dispatch_one(&mut self, idx: usize, event_idx: usize, ev: &Ev, active_drag_out: &mut Option<SyntheticDragOut>) -> Result<(), String>;
}

/// Cancels any global `AppDrag` session started during a batch that aborted with an error,
/// scheduling its `Cancelled` end callback on the source window's next frame.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn cancel_batch_app_drag(prior: Option<crate::app_drag::AppDragId>) {
    if crate::app_drag::global_id() != prior
        && let Some(active) = crate::app_drag::take_global()
    {
        crate::app_drag::push_pending_end(
            active.source_window,
            active.id,
            crate::app_drag::PayloadDragOutcome::Cancelled,
        );
    }
}

/// Dispatches an `--inspect-socket` `input` event sequence across live windows, supporting
/// mid-gesture `Kind::SelectWindow` switches while preserving cross-window `AppDrag` and
/// [`SyntheticDragOut`] state.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", feature = "hot", debug_assertions, test))), allow(dead_code))]
pub(crate) fn dispatch_inspect_window_batch<W: InspectWindowSet>(
    windows: &mut W,
    initial_idx: usize,
    events: &[Ev],
) -> Result<InspectInputOutcome, (String, Vec<usize>)> {
    let prior_app_drag = crate::app_drag::global_id();
    let (mut cur_idx, mut cur_key) = (initial_idx, windows.window_key(initial_idx).to_owned());
    let (mut dispatched, mut touched, mut active_drag_out) = (0usize, Vec::new(), None);
    let mark = |t: &mut Vec<usize>, i: usize| { if !t.contains(&i) { t.push(i); } };
    let mut err: Option<String> = None;
    for (idx, ev) in events.iter().enumerate() {
        match &ev.kind {
            Kind::Mark(_) | Kind::AwaitKey { .. } => continue,
            Kind::SelectWindow(target) => {
                let Some(next_idx) = windows.find_window(target) else {
                    err = Some(format!("event {idx}: window {target:?} not found (open: {})", windows.available_keys().join(", ")));
                    break;
                };
                if next_idx != cur_idx {
                    if windows.with_window_rt(cur_idx, |rt| leave_window_on_inspect_switch(rt, &cur_key, &mut active_drag_out)) {
                        mark(&mut touched, cur_idx);
                    }
                    cur_idx = next_idx;
                    cur_key = windows.window_key(cur_idx).to_owned();
                }
                continue;
            }
            _ => {}
        }
        if let Err(msg) = windows.dispatch_one(cur_idx, idx, ev, &mut active_drag_out) {
            mark(&mut touched, cur_idx);
            err = Some(msg);
            break;
        }
        mark(&mut touched, cur_idx);
        dispatched += 1;
    }
    if let Some(drag) = active_drag_out.take() {
        if let Some(h_idx) = drag.hovered_window().and_then(|k| windows.find_window(k)) {
            windows.with_window_rt(h_idx, |rt| drag.finish_without_drop(Some(rt), crate::DragOutcome::Cancelled));
            mark(&mut touched, h_idx);
        } else {
            drag.finish_without_drop(None, crate::DragOutcome::Cancelled);
        }
    }
    if err.is_some() {
        cancel_batch_app_drag(prior_app_drag);
    }
    match err {
        Some(msg) => Err((msg, touched)),
        None => Ok(InspectInputOutcome { dispatched, final_idx: cur_idx, final_key: cur_key, touched }),
    }
}

/// Single-window `--inspect-socket` event batch dispatcher.
#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch_inspect_events(
    rt: &mut crate::runtime::RuntimeCore,
    driver: &mut dyn crate::runtime::AppDriver,
    events: &[Ev],
    window_key: &str,
    last_down: &mut (f32, f32),
    drag_target: &mut Option<(f32, f32)>,
    mut fire_menu: impl FnMut(&str) -> Result<(), crate::MenuError>,
    mut on_dismiss: impl FnMut(InspectDismiss),
) -> Result<usize, String> {
    let prior_app_drag = crate::app_drag::global_id();
    let (mut dispatched, mut active_drag_out, mut res) = (0usize, None, Ok(()));
    for (idx, ev) in events.iter().enumerate() {
        match &ev.kind {
            Kind::Mark(_) | Kind::AwaitKey { .. } => continue,
            Kind::SelectWindow(target) => {
                if target != window_key {
                    res = Err(format!("event {idx}: window {target:?} not found (open: {window_key})"));
                    break;
                }
                continue;
            }
            _ => {}
        }
        if let Err(err) = dispatch_inspect_one_event(rt, driver, idx, ev, window_key, last_down, drag_target, &mut active_drag_out, &mut fire_menu, &mut on_dismiss) {
            res = Err(err);
            break;
        }
        dispatched += 1;
    }
    if let Some(drag) = active_drag_out.take() {
        let leave = (drag.hovered_window() == Some(window_key)).then_some(rt);
        drag.finish_without_drop(leave, crate::DragOutcome::Cancelled);
    }
    if res.is_err() {
        cancel_batch_app_drag(prior_app_drag);
    }
    res.map(|()| dispatched)
}

/// Shared script input translation for both headless (`headless.rs`) and virtual-desktop
/// (`virtual_desktop`) hosts. `(x, y)` is in view points; scroll/wheel/fling deltas are in
/// window points and divided by `core.zoom()`, matching the desktop window host. Returns false
/// for orchestration-only kinds (`Mark`, `Reopen`, `OpenUrl`, `Shortcut`, `Menu`, `PopupMenu`,
/// `FileDialog`, `Resize`).
pub(crate) fn script_input(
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
pub(crate) fn script_input_at(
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
        Kind::Move => {
            if point_outside_viewport(core, (x, y))
                && !core.pointer_captured()
                && !crate::app_drag::is_globally_active()
            {
                core.pointer_leave();
            } else {
                core.pointer_move(app, x, y);
            }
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
        Kind::Paste(content) => core.paste_content(content.clone()),
        Kind::Ime(ime) => core.ime(ime.clone()),
        Kind::Wheel(dx, dy) => { let z = core.zoom(); wheel(core, (x, y), *dx / z, *dy / z, seed_time); }
        Kind::Fling(vx, vy) => { let z = core.zoom(); fling(core, (x, y), *vx / z, *vy / z); }
        Kind::Files(step) => file_input(core, step, (x, y)),
        Kind::WheelEvent(ev) => {
            let z = core.zoom();
            let mut ev = ev.at(x, y);
            ev.dx /= z;
            ev.dy /= z;
            ev.unrouted_dy = ev.unrouted_dy.map(|dy| dy / z);
            ev.time = ev.time.or(seed_time);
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
        Kind::Mark(_) | Kind::SelectWindow(_) | Kind::AwaitKey { .. } | Kind::Reopen | Kind::Power(_) | Kind::ClipboardChange | Kind::CloseRequest | Kind::QuitRequest(_) | Kind::OpenUrl(_) | Kind::OpenFiles(_) | Kind::Service { .. } | Kind::Menu(_) | Kind::PopupMenu(_)
        | Kind::FileDialog(_) | Kind::FileDialogFiles(_) | Kind::UserPresence(_) | Kind::Shortcut(_) | Kind::Resize(..) => return false,
    }
    true
}

/// Where a script event lands, in view points: a point over the view's zoom, the centre of the
/// shown part of an element found when the event runs (`RuntimeCore::find_shown`: an element no
/// part of which is shown is an error, not an event sent to a point nothing is drawn at), the
/// pointer for a wheel-like event without a point of its own, or an offset from the last press.
/// The headless host and `--window-script` both land events here.
pub(crate) fn script_point(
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
            let target = match *drag_target {
                Some(target) => target,
                None => {
                    let measured = rt.find_shown(key)?;
                    *drag_target = Some(measured);
                    measured
                }
            };
            (last_down.0 + (target.0 - last_down.0) * *f, last_down.1 + (target.1 - last_down.1) * *f)
        }
    })
}

/// The `--window-script` file's events, parsed as `--script` parses its own. An unreadable or
/// unparsable file ends the process before any window opens.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", feature = "hot", debug_assertions, test))), allow(dead_code))]
pub(crate) fn read_window_script(args: &Args) -> Option<Vec<Ev>> {
    try_read_window_script(args).unwrap_or_else(|e| die(&e))
}

/// Fallible counterpart of [`read_window_script`].
#[cfg_attr(not(any(feature = "tooling", feature = "hot", debug_assertions, test)), allow(dead_code))]
pub(crate) fn try_read_window_script(args: &Args) -> Result<Option<Vec<Ev>>, String> {
    args.window_script.as_ref().map(|path| {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let value: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        try_load_script(&value)
    }).transpose()
}

/// The canvas input of a script (`canvas_input.rs`) at window point (x, y); false for any
/// other kind.
#[cfg(test)]
pub(crate) fn canvas_input(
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
pub(crate) enum FileStep {
    Hover(Vec<PathBuf>),
    Drop(Vec<PathBuf>),
    Leave,
}

/// A scripted wheel delta: vertical-only ones take the plain vertical path, unless an
/// `on_wheel` handler may take them.
pub(crate) fn wheel(rt: &mut RuntimeCore, (x, y): (f32, f32), dx: f32, dy: f32, time: Option<f64>) {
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

pub(super) fn script_phase(e: &Value) -> Result<crate::GesturePhase, String> {
    match e["phase"].as_str().unwrap_or("moved") {
        "began" => Ok(crate::GesturePhase::Began),
        "moved" => Ok(crate::GesturePhase::Moved),
        "ended" => Ok(crate::GesturePhase::Ended),
        other => Err(format!("unknown gesture phase {other}; use began, moved or ended")),
    }
}

/// A scripted release velocity: vertical-only ones take the plain vertical path.
pub(crate) fn fling(rt: &mut RuntimeCore, (x, y): (f32, f32), vx: f32, vy: f32) {
    if vx == 0.0 { rt.fling(x, y, vy) } else { rt.fling_xy(x, y, vx, vy) }
}

#[derive(Clone, Debug)]
pub(crate) struct Ev {
    pub t: f64,
    pub kind: Kind,
    pub pos: Pos,
}

impl Ev {
    /// The event as apps read it through `headless_run`.
    pub(crate) fn public(&self) -> TimedEvent {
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
            Kind::CloseRequest => ScriptEvent::CloseRequest,
            Kind::QuitRequest(None) => ScriptEvent::QuitRequest,
            Kind::QuitRequest(Some(reason)) => ScriptEvent::QuitRequestWithReason(*reason),
            Kind::OpenUrl(url) => ScriptEvent::OpenUrl(url.clone()),
            Kind::OpenFiles(paths) => ScriptEvent::OpenFiles(paths.clone()),
            Kind::Service { message, input } => ScriptEvent::Service { message: message.clone(), input: input.clone() },
            Kind::Prefer(p) => ScriptEvent::Prefer {
                reduce_motion: p.reduce_motion,
                reduce_transparency: p.reduce_transparency,
                increase_contrast: p.increase_contrast,
            },
            Kind::TextScale(scale) => ScriptEvent::TextScale(*scale),
            Kind::Menu(item) => ScriptEvent::Menu(item.clone()),
            Kind::PopupMenu(picked) => ScriptEvent::PopupMenu(picked.clone()),
            Kind::FileDialog(path) => ScriptEvent::FileDialog(path.clone()),
            Kind::FileDialogFiles(paths) => ScriptEvent::FileDialogFiles(paths.clone()),
            Kind::UserPresence(res) => ScriptEvent::UserPresence(res.clone()),
            Kind::Physical(input) => ScriptEvent::Physical(input.clone()),
            Kind::Shortcut(chord) => ScriptEvent::Shortcut(chord.clone()),
            Kind::Move => pointer(PointerAction::Move),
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
        TimedEvent { t: self.t, event }
    }
}

#[cfg_attr(not(any(feature = "tooling", debug_assertions)), allow(dead_code))]
pub(crate) fn try_read_script(args: &Args) -> Result<Option<Value>, String> {
    args.script.as_ref().map(|path| {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }).transpose()
}

#[cfg(test)]
pub(crate) fn load_script(script: &Value) -> Vec<Ev> {
    try_load_script(script).unwrap_or_else(|e| panic!("invalid test script: {e}"))
}

pub(crate) fn try_load_script(script: &Value) -> Result<Vec<Ev>, String> {
    let list = match script { Value::Object(o) => o.get("events").cloned().unwrap_or_else(|| json!([])), v => v.clone() };
    try_parse_script(list)
}

/// Feeds a script's file drag step to `rt`, at `at` in window points.
pub(crate) fn file_input(core: &mut crate::runtime::RuntimeCore, step: &FileStep, at: (f32, f32)) {
    match step {
        FileStep::Hover(paths) => core.drag_files(paths.clone(), Some(at)),
        FileStep::Drop(paths) => core.drop_files(paths.clone(), Some(at)),
        FileStep::Leave => core.drag_files_leave(),
    }
}

/// Forwards a scripted input event into `--keys` / `--pointer` [`crate::input::keycaps::Overlay`].
pub(super) fn feed_keycap_overlay(
    ov: &mut crate::input::keycaps::Overlay,
    e: &Ev,
    x: f32,
    y: f32,
) {
    match &e.kind {
        Kind::Key(key, _) | Kind::PhysicalKey(_, key, _) => ov.key(e.t, key),
        Kind::Shortcut(chord) => ov.chord(e.t, chord),
        &Kind::Physical(crate::PhysicalInput::Key { key, mods, pressed: true, .. }) => {
            if let Ok(chord) = crate::Shortcut::from_physical_key(key, mods) {
                ov.chord(e.t, &chord);
            }
        }
        Kind::Down => ov.press(e.t, x, y),
        _ => {}
    }
}
