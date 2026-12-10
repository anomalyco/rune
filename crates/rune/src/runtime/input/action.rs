//! The actions input and layout queue for the next frame's handlers, and how a frame runs them.
use super::*;
mod host_callbacks;
mod queue;

#[cfg(debug_assertions)]
pub(in crate::runtime) use queue::action_path;
pub(crate) use queue::merge;
pub(in crate::runtime) use queue::{ActionQueue, ActionResult, Queued, live_only_handler, nodes_local_only, order_drag_ends};
#[cfg(debug_assertions)]
use queue::{handler_name, stall_path};

pub(in crate::runtime) enum Action {
    WindowFocus(bool),
    Physical(crate::PhysicalInput, Option<physical_dispatch::Fallback>, Option<crate::Modifier>),
    FocusControl(String),
    /// The pointer entered a `focus_highlight` row (`Some`) or left every such row.
    HoverFocus(Option<String>),
    Dismiss(String),
    PointerMove(String, PointerEvent),
    /// `El::pointer_lock`: coalesced relative mouse delta `[dx, dy]` in points.
    PointerLockMotion(String, [f32; 2]),
    Hover(String),
    HoverChange(String, bool),
    /// `El::on_selection_change`.
    SelectionChange(String, crate::SelectionChange),
    AtBottom(String, bool),
    ScrollSnap(String, Option<std::rc::Rc<str>>),
    GrowthSettled(String),
    AnimComplete { path: Option<String>, token: u64, finished: bool },
    FarFromBottom(String, bool),
    VisibleRows(String, std::ops::Range<usize>),
    Layout(String, [f32; 4]),
    ScreenLayout(String, [f32; 4]),
    /// `El::on_drawn_layout`; true when only a live value, scroll or animation moved it.
    DrawnLayout(String, [f32; 4], bool),
    /// `El::on_visible`: the element came on screen or left it.
    Visible(String, bool),
    /// `El::on_intersection`: the element crossed a configured ratio threshold.
    Intersection(String, crate::IntersectionEntry),
    Press(String, crate::PointerButton, bool, Option<PointerEvent>), // true for a touch tap
    DoublePress(String, bool, Option<PointerEvent>), // true for a touch double tap
    /// `El::on_middle_press`.
    MiddlePress(String, Option<PointerEvent>),
    /// `El::on_any_press`: passive window-wide mouse button-down observer.
    AnyPress(String, crate::PointerButton, PointerEvent),
    /// A text's link and the button that clicked it (the primary or the middle).
    Link(String, usize, crate::PointerButton),
    /// `El::on_link_secondary`: the text, its link and the press.
    LinkSecondary(String, usize, PointerEvent),
    /// `El::on_link_hover`: the text, hovered link id (or `None` on leave), hit line box
    /// `[left, top, width, height]` in window points, and whether any mouse button was held.
    LinkHover(String, Option<String>, Option<[f32; 4]>, bool),
    SecondaryPress(String, PointerEvent),
    /// A same-frame outside secondary press that dismissed a menu modal on Windows and waits for
    /// the dismissal to commit and rebuild hit-testing before resolving what lies under it.
    SecondaryRepost { inner: Box<SecondaryRepost> },
    Drag(String, Drag, crate::PointerButton),
    /// A held press's drag hearing the pointer again (`Tx::drag_repeat_after`).
    DragRepeat(String, Drag, crate::PointerButton),
    DragStart(String),
    DragEnd(String, crate::DragOutcome),
    /// A phase of an `El::on_edge_drag` swipe (`runtime/input/edge_drag.rs`).
    EdgeDrag(String, Drag),
    LongPress(String, PointerEvent),
    LongPressDrag(String, Drag),
    /// A file drag from another app moved, left, or dropped (`drop_dispatch`).
    Files(drop_dispatch::FileEvent),
    /// An in-app typed payload drag started, hovered, dropped, or ended (`app_drag`).
    AppDrag(Box<app_drag::AppDragAction>),
    /// `stage`: a playground step pressed it, for the stage (`Play::press`).
    Key { ev: KeyEvent, repeat: bool, stage: bool },
    KeyUp(KeyEvent),
    Keymap(keymap::KeymapAction),
    /// A wheel delta at window point (x, y) for the `on_wheel` handlers at the pointer,
    /// innermost first, with the gesture's own axis policy: whether the platform reported its
    /// phases (`runtime/input/gesture.rs`).
    Wheel(Box<WheelAction>),
    /// A non-modal scrim's `El::wheel_dismiss_below` dismissal on an outside wheel.
    ScrimWheelDismiss(String),
    /// An outside wheel that dismissed a modal (`El::modal_wheel_outside`) or non-modal scrim
    /// (`El::wheel_dismiss_below`) and waits for the dismissal to commit and rebuild hit-testing
    /// before routing to what lies under it.
    WheelRepost(Box<WheelRepost>),
    Gesture(Vec<String>, gesture_dispatch::Gesture),
    Touch(touch_input::RawTouchAction),
    GestureArena(super::arena::GestureArenaAction),
    Ime(Ime),
    /// Follow-up platform selector commands (such as `("insertText:", "()", "moveBackward:")`
    /// in macOS `DefaultKeyBinding.dict`) queued after an `Ime::Commit` in the same `keyDown:`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    EditCommands(crate::edit::KeyCommands),
    /// An open composition becomes text. `reset_ime` tells the platform IME to drop its copy
    /// (true when the host ended composition; false when the IME itself called `finishComposingText`).
    FinishIme { reset_ime: bool },
    /// One edit from an active platform soft-keyboard session, dropped unless `target` is current.
    KeyboardEdit { target: app_ime::KeyboardTarget, edit: app_ime::KeyboardEdit },
    /// A platform soft-keyboard session closed; ends only `target`'s open composition.
    KeyboardClosed(app_ime::KeyboardTarget),
    Paste(crate::ClipboardContent, Option<Option<String>>),
    /// A `Tx::read_clipboard` callback's id and what the clipboard held.
    ClipboardRead(u64, crate::ClipboardContent),
    /// A `Tx::read_primary_selection` callback's id and what PRIMARY held.
    PrimarySelectionRead(u64, Option<String>),
    /// A `Tx::clipboard_formats` callback's id and the advertised MIME types.
    ClipboardFormats(u64, Vec<String>),
    /// A `Tx::read_clipboard_format` callback's id and the raw format bytes.
    ClipboardFormatRead(u64, Option<Vec<u8>>),
    /// A `Tx::copy_image_then` callback's id and what came of the copy.
    CopyImageDone(u64, Result<(), crate::CopyImageError>),
    /// A `Tx::open_file`, `Tx::open_files`, `Tx::save_file` or `Tx::open_folder` callback's id
    /// and the dialog's answer.
    FileDialog(u64, crate::file_dialog::DialogOutcome),
    /// A `Tx::share` callback and what the share sheet answered.
    Shared(crate::share::DoneFn, crate::ShareResult),
    /// A `Tx::request_user_presence` callback's id and outcome.
    UserPresence(u64, crate::UserPresenceResult),
    /// A `Tx::open_url_then` callback and what came of the open.
    UrlOpened(crate::open_url::OpenedFn, Result<(), crate::open_url::OpenUrlError>),
    /// A `Tx::capture_frame*` callback's id and captured pixels.
    FrameCaptured(u64, Result<crate::frame::capture::CapturedData, crate::CaptureError>),
    /// A `Tx::after_presented` or `OverlayHandle::after_presented` callback's id and outcome.
    AfterPresented(u64, crate::PresentedOutcome),
    /// A programmatic window frame request settled or was superseded mid-flight.
    FrameLanded(crate::FrameLanded),
    /// A `Tx::capture_subtree` callback's id and the captured pixels or error.
    SubtreeCapture(u64, Result<crate::Pixels, String>),
    Focus(String, f32, f32),
    /// A text field's menu: the field, the window point it opens at, and the window point where a
    /// press asked for it (none from the keyboard).
    FieldMenu(String, (f32, f32), Option<(f32, f32)>),
    /// A native touch selection handle drag step queued by edge scroll for a focused text field.
    HandleDrag(f32, f32),
    Blur,
    /// What assistive technology asked of an element (`a11y/actions.rs`).
    A11y(String, crate::a11y::actions::A11yAct),
}

/// Boxed payload for [`Action::SecondaryRepost`].
pub(in crate::runtime) struct SecondaryRepost {
    pub(in crate::runtime) modal: String,
    pub(in crate::runtime) outer: Option<String>,
    pub(in crate::runtime) down: (f32, f32),
    pub(in crate::runtime) up: (f32, f32),
}

/// Boxed payload for [`Action::Wheel`].
pub(in crate::runtime) struct WheelAction {
    pub(in crate::runtime) gesture: crate::machine::Attempt,
    pub(in crate::runtime) chain: Option<Vec<String>>,
    pub(in crate::runtime) ev: crate::WheelEvent,
    pub(in crate::runtime) phased: bool,
}

// `Drag` / `DragRepeat` still sit inline (200 B); `Files`, `AppDrag`, `Wheel`, `WheelRepost`,
// and `SecondaryRepost` are boxed/packed so `Action` never regresses above 208 B.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Action>() <= 208);

/// What an outside wheel dismissed before [`WheelRepost`] routes to what lies beneath.
pub(in crate::runtime) enum WheelRepostTarget {
    Modal { modal: String, outer: Option<String> },
    Scrim { scrim: String, outer: Option<String> },
}

/// An outside wheel waiting for a dismissal to commit before routing to what lies under it.
pub(in crate::runtime) struct WheelRepost {
    pub(in crate::runtime) target: WheelRepostTarget,
    pub(in crate::runtime) gesture: crate::machine::Attempt,
    pub(in crate::runtime) ev: crate::WheelEvent,
    pub(in crate::runtime) phased: bool,
}

fn invoke_drag(
    app: &mut dyn AppDriver,
    d: &mut Drag,
    saved: (f32, [f32; 2], [f32; 4]),
    f: impl FnOnce(crate::states::States<'_>, &mut Drag, &mut Tx),
    one: &mut Tx,
) -> (f32, [f32; 2], [f32; 4]) {
    if d.phase == Phase::Move {
        one.commit = one.commit.instant();
    }
    (d.data, d.data_xy, d.data_rect) = if d.phase == Phase::Down { (0.0, [0.0; 2], [0.0; 4]) } else { saved };
    f(app.states(), d, one);
    (d.data, d.data_xy, d.data_rect)
}

impl RuntimeCore {
    fn mark_wasm_own_pills(&self, content: &mut crate::ClipboardContent) {
        if cfg!(target_arch = "wasm32")
            && !self.edit.has_clipboard()
            && content.html().is_some_and(|h| self.edit.has_pill_copy_matching(content.text(), h))
        {
            content.mark_own_pills();
        }
    }

    /// Runs `action`'s handlers; debug builds warn when they block the main thread.
    pub(in crate::runtime) fn run_action(
        &mut self,
        app: &mut dyn AppDriver,
        action: Action,
        press_activation: Option<crate::PressActivation>,
        tx: &mut Tx,
    ) -> ActionResult {
        #[cfg(debug_assertions)]
        let (name, path, at) = (handler_name(&action), stall_path(&action).map(str::to_owned), self.handler_location(&action));
        let stall = crate::tooling::perf_warn::Stall::start();
        let timed = self.interaction_note(&action).map(|note| (note, crate::time::now()));
        #[cfg(debug_assertions)]
        let checks = self.frame.live_checks();
        let res = self.dispatch_action(app, action, press_activation, tx);
        if res.ran && let Some((note, started)) = timed { self.interaction_ran(note, started); }
        #[cfg(debug_assertions)]
        if res.ran && checks == self.frame.live_checks() && name.starts_with("on_") {
            self.commit.watch.meter.handler(name, path.as_deref(), at);
        }
        #[cfg(debug_assertions)]
        stall.end(|| match path {
            Some(path) => (crate::tooling::perf_warn::handler_site(name, &path), format!("`{name}` on {path:?}")),
            None => (name.to_owned(), format!("`{name}`")),
        });
        #[cfg(not(debug_assertions))]
        stall.end(|| unreachable!());
        res
    }

    /// Where the app set the handler `action` runs, for the commit warnings.
    #[cfg(debug_assertions)]
    fn handler_location(&self, action: &Action) -> Option<&'static std::panic::Location<'static>> {
        let sites = |path: &str| self.node(path).map(|n| n.handlers.sites);
        match action {
            Action::Hover(p) => sites(p)?.hover,
            Action::HoverChange(p, _) => sites(p)?.hover_change,
            Action::PointerMove(p, _) => sites(p)?.pointer_move,
            Action::PointerLockMotion(p, _) => sites(p)?.pointer_lock,
            Action::Layout(p, _) => sites(p)?.layout,
            Action::DrawnLayout(p, ..) => sites(p)?.drawn_layout,
            Action::VisibleRows(p, _) => sites(p)?.visible_rows,
            _ => None,
        }
    }

    fn dispatch_action(
        &mut self,
        app: &mut dyn AppDriver,
        action: Action,
        press_activation: Option<crate::PressActivation>,
        tx: &mut Tx,
    ) -> ActionResult {
        // A caret key or a press reads the field's layout where it lands: a long paste's
        // paragraphs still waiting there are shaped first. Typing at the caret needs none.
        if !self.paint.text_rows.is_empty() && reads_text_layout(&action) { self.fill_text_near(); }
        let mut one = self.transaction(app);
        one.press_activation = press_activation;
        // Debug builds name the element too, for the stale-view warning.
        #[cfg(debug_assertions)]
        let live_label = live_only_handler(&action).map(|h| match action_path(&action) {
            Some(path) => format!("{h} on {path:?}"),
            None => h.to_owned(),
        });
        #[cfg(not(debug_assertions))]
        let live_label = live_only_handler(&action);
        let element_local = self.action_local_only(&action);
        let is_physical = matches!(action, Action::Physical(..));
        let ran = if self.panic_recovery_enabled() {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.dispatch_action_inner(app, action, &mut one)
            })) {
                Ok(ran) => ran,
                Err(payload) => {
                    drop(one);
                    self.handle_caught_panic(app, panic_recovery::PanicPhase::Handler, payload);
                    return ActionResult { ran: true, shared: true, retained_only: false };
                }
            }
        } else {
            self.dispatch_action_inner(app, action, &mut one)
        };
        let live_only = std::mem::take(&mut one.live_only);
        let retained_only = one.take_cold(|cold| &mut cold.retained_only);
        let local_only = std::mem::take(&mut one.local_only) || element_local;
        if ran && retained_only {
            let tokens = one.cold().map_or(&[][..], |c| c.retained_invalidations.as_slice());
            let all_owned_here = !tokens.is_empty()
                && tokens.iter().all(|t| self.commit.retained.owns_token(t));
            merge(tx, one);
            if all_owned_here {
                return ActionResult { ran: false, shared: !local_only, retained_only: true };
            }
            return ActionResult { ran: true, shared: !local_only, retained_only: false };
        }
        if is_physical {
            merge(tx, one);
            if ran && live_only {
                return ActionResult { ran: self.skip_view("a key handler"), shared: false, retained_only: false };
            }
            return ActionResult { ran, shared: ran && !local_only, retained_only: false };
        }
        if live_only && live_label.is_some() {
            // A handler that asks for no commit cannot change another handler's animation.
            one.commit = Commit::Animate;
            one.motion = None;
            one.follow_edge = false;
            one.color_motion = None;
        }
        merge(tx, one);
        if ran && live_only && let Some(label) = live_label {
            return ActionResult { ran: self.skip_view(label), shared: false, retained_only: false };
        }
        ActionResult { ran, shared: ran && !local_only, retained_only: false }
    }

    fn dispatch_action_inner(&mut self, app: &mut dyn AppDriver, action: Action, one: &mut Tx) -> bool {
        macro_rules! node_tx {
            ($path:expr, $field:ident $(, $arg:expr)*) => {{
                let Some(f) = self.node(&$path).and_then(|n| n.handlers.$field.clone()) else { return false };
                f(app.states(), $($arg,)* one);
                true
            }};
        }
        macro_rules! edit_cb {
            ($take:ident, $id:expr, $arg:expr) => {{
                let Some(f) = self.edit.$take($id) else { return false };
                f(app.states(), $arg, one);
                true
            }};
        }
        let repeat = matches!(action, Action::DragRepeat(..));
        match action {
            Action::WindowFocus(focused) => {
                let mut cues_changed = false;
                if !focused {
                    self.kbd.clear_held();
                    self.cancel_pending_pastes();
                    cues_changed = self.kbd.access_keys.clear_transient();
                    if cues_changed { self.commit.dirty = true; }
                }
                let Some(f) = self.tree.nodes.get(self.app_root()).and_then(|n| n.handlers.on_window_focus.clone()) else { return cues_changed };
                f(app.states(), focused, one);
                true
            }
            Action::Physical(event, fallback, logical_modifier) => {
                // The window lost key focus (an internal focus move also notifies handlers).
                if matches!(event, crate::PhysicalInput::FocusLost) {
                    self.kbd.clear_held();
                    self.cancel_pending_pastes();
                }
                self.dispatch_physical(app, event, fallback, logical_modifier, one)
            }
            Action::FocusControl(path) => {
                self.set_focus(app, Some(path), false);
                one.local_only = true;
                true
            }
            Action::HoverFocus(path) => match path {
                Some(path) => {
                    self.set_focus(app, Some(path), false);
                    self.kbd.focus.step(focus_machine::FocusEvent::Hover(true));
                    one.commit = one.commit.instant();
                    one.local_only = true;
                    true
                }
                None => {
                    let lit = self.kbd.focus.hovered();
                    self.kbd.focus.step(focus_machine::FocusEvent::Hover(false));
                    one.local_only = true;
                    lit
                }
            },
            Action::Dismiss(path) => {
                let Some(f) = self.node(&path).and_then(|n| n.handlers.modal.as_ref().and_then(|m| m.dismiss.clone())) else { return false };
                self.set_focus(app, None, self.kbd.focus.keyboard());
                f(app.states(), one);
                true
            }
            Action::ScrimWheelDismiss(path) => node_tx!(path, on_press),
            Action::PointerMove(path, point) => node_tx!(path, on_pointer_move, point),
            Action::PointerLockMotion(path, delta) => {
                let Some(i) = self.live_index(&path).filter(|&i| self.allowed(i) && !self.node_disabled(i)) else { return false };
                let Some(f) = self.tree.nodes[i].handlers.pointer_lock.clone() else { return false };
                f(app.states(), delta, one);
                true
            }
            Action::AtBottom(path, at) => {
                self.node(&path).and_then(|n| n.handlers.on_at_bottom.clone()).is_some_and(|f| f(app.states(), at))
            }
            Action::ScrollSnap(path, key) => {
                self.node(&path).and_then(|n| n.handlers.on_scroll_snap.clone()).is_some_and(|f| f(app.states(), key.as_deref()))
            }
            Action::GrowthSettled(path) => node_tx!(path, on_growth_settled),
            Action::AnimComplete { path, token, finished } => self.run_anim_complete(app, path, token, finished, one),
            Action::FarFromBottom(path, far) => {
                self.node(&path).and_then(|n| n.handlers.on_far_from_bottom.clone()).is_some_and(|(_, _, f)| f(app.states(), far))
            }
            Action::VisibleRows(path, range) => {
                self.node(&path).and_then(|n| n.handlers.on_visible_rows.clone()).is_some_and(|f| f(app.states(), range))
            }
            Action::Layout(path, rect) => node_tx!(path, on_layout, rect),
            Action::ScreenLayout(path, rect) => node_tx!(path, on_screen_layout, rect),
            Action::DrawnLayout(path, rect, _) => node_tx!(path, on_drawn_layout, rect),
            Action::Visible(path, on) => node_tx!(path, on_visible, on),
            Action::Intersection(path, entry) => {
                let Some(f) = self.node(&path).and_then(|n| n.handlers.on_intersection.as_ref().map(|o| o.handler.clone())) else { return false };
                f(app.states(), entry, one);
                true
            }
            Action::Hover(path) => node_tx!(path, on_hover),
            Action::HoverChange(path, inside) => {
                let gone = self.pointer.take_hover_gone(&path);
                // A leave still reaches an element on its way out.
                let exiting = || (!inside).then(|| self.tree.find_path(&path, |_| true)).flatten().and_then(|i| self.tree.nodes[i].handlers.on_hover_change.clone());
                let Some(f) = self.node(&path).and_then(|n| n.handlers.on_hover_change.clone()).or(gone).or_else(exiting) else { return false };
                f(app.states(), inside, one);
                true
            }
            Action::SelectionChange(path, change) => {
                let Some(f) = self.node(&path).and_then(|n| n.handlers.on_selection_change.clone()) else { return false };
                f(app.states(), &change, one);
                if let Some(cold) = one.cold.as_deref_mut() { cold.select_from_change = cold.select.is_some(); }
                true
            }
            Action::Press(path, button, touch, point) => {
                let Some(f) = self.node(&path).and_then(|n| n.handlers.on_press.clone()) else { return false };
                log_event!(self, "press {path}");
                one.button = button;
                one.touch_tap = touch;
                one.press_point = point.map(Box::new);
                f(app.states(), one);
                true
            }
            Action::DoublePress(path, touch, point) => {
                let Some(f) = self.node(&path).and_then(|n| n.handlers.on_double_press.clone()) else { return false };
                log_event!(self, "double press {path}");
                one.touch_tap = touch;
                one.press_point = point.map(Box::new);
                f(app.states(), one);
                true
            }
            Action::MiddlePress(path, point) => {
                let Some(f) = self.node(&path).and_then(|n| n.handlers.on_middle_press.clone()) else { return false };
                log_event!(self, "middle press {path}");
                one.button = crate::PointerButton::Middle;
                one.press_point = point.map(Box::new);
                f(app.states(), one);
                true
            }
            Action::AnyPress(path, button, point) => {
                let Some(i) = self.live_index(&path).filter(|&i| self.allowed(i)) else { return false };
                let Some(f) = self.tree.nodes[i].handlers.on_any_press.clone() else { return false };
                log_event!(self, "any press {path}");
                one.button = button;
                f(app.states(), button, point, one);
                true
            }
            Action::Link(path, k, button) => { one.button = button; self.press_link(app, &path, k, one) }
            Action::LinkSecondary(path, k, point) => self.secondary_press_link_or_menu(app, &path, k, point, one),
            Action::LinkHover(path, url, rect, pressing) => {
                one.pressing = pressing;
                self.dispatch_link_hover(app, &path, url.as_deref(), rect, one)
            }
            Action::SecondaryPress(path, point) => {
                let Some(n) = self.node(&path).filter(|n| !self.is_exiting(n.id)) else { return false };
                if let Some(f) = n.handlers.on_secondary_press.clone() {
                    log_event!(self, "secondary press {path}");
                    f(app.states(), point, one);
                    true
                } else {
                    self.open_image_menu_at(app, &path, point.window_x, point.window_y)
                }
            }
            Action::SecondaryRepost { inner } => {
                let SecondaryRepost { modal, outer, down, up } = *inner;
                self.run_secondary_repost(app, &modal, outer.as_deref(), down, up, one)
            }
            Action::Drag(path, mut d, button) | Action::DragRepeat(path, mut d, button) => {
                let gone = (d.phase == Phase::Up).then(|| self.pointer.take_drag_gone(&path)).flatten();
                let Some(f) = gone
                    .or_else(|| self.node(&path).and_then(|n| n.handlers.on_drag.clone()))
                    .or_else(|| {
                        self.pointer
                            .press_held()
                            .filter(|h| h.path == path && self.virtual_drag_alive(&path))
                            .and_then(|h| h.drag_handler.clone())
                    })
                    .or_else(|| (d.phase == Phase::Move).then(|| self.pointer.peek_drag_gone(&path)).flatten())
                else { return false };
                one.button = button;
                one.drag_repeat = repeat;
                let saved = (self.pointer.drag_data(), self.pointer.drag_data_xy(), self.pointer.drag_data_rect());
                let (data, data_xy, data_rect) = invoke_drag(app, &mut d, saved, |s, d, tx| f(s, d, tx), one);
                self.pointer.set_drag_data(data);
                self.pointer.set_drag_data_xy(data_xy);
                self.pointer.set_drag_data_rect(data_rect);
                if let Some(after) = one.take_cold(|cold| &mut cold.drag_repeat_after) {
                    self.arm_press_repeat(&path, after);
                }
                if d.phase != Phase::Move { log_event!(self, "drag {:?} {path}", d.phase); }
                true
            }
            Action::EdgeDrag(path, mut d) => {
                let gone = (d.phase == Phase::Up && d.cancelled)
                    .then(|| self.pointer.touch.take_edge_gone(&path))
                    .flatten();
                let Some(f) = gone.or_else(|| {
                    let edge = d.edge?;
                    self.node(&path).and_then(|n| {
                        n.handlers.edge_drags.as_deref().and_then(|e| e.get(edge)).map(|(_, f)| f.clone())
                    })
                }) else { return false };
                let saved = (self.pointer.touch.edge_data, self.pointer.touch.edge_data_xy, self.pointer.touch.edge_data_rect);
                (self.pointer.touch.edge_data, self.pointer.touch.edge_data_xy, self.pointer.touch.edge_data_rect) =
                    invoke_drag(app, &mut d, saved, |s, d, tx| f(s, d, tx), one);
                if d.phase != Phase::Move { log_event!(self, "edge drag {:?} {path}", d.phase); }
                true
            }
            Action::LongPress(path, point) => self.run_long_press(app, path, point, one),
            Action::LongPressDrag(path, d) => self.run_long_press_drag(app, path, d, one),
            Action::DragStart(path) => {
                let fallback = self.pointer.app_drag.take_handoff_drag_start(&path);
                let Some(f) = self.node(&path).and_then(|n| n.handlers.on_drag_start.clone()).or(fallback) else { return false };
                f(app.states(), one);
                true
            }
            Action::DragEnd(path, outcome) => {
                log_event!(self, "drag-end {outcome:?} {path}");
                let fallback = self.pointer.app_drag.take_handoff_drag_end(&path);
                let Some(f) = self.node(&path).and_then(|n| n.handlers.on_drag_end.clone()).or(fallback) else { return false };
                f(app.states(), outcome, one);
                true
            }
            Action::Files(event) => self.run_files(app, event, one),
            Action::AppDrag(event) => self.run_app_drag(app, *event, one),
            Action::Key { ev, repeat, stage } => {
                if self.kbd.held_gate(None, Some(&ev.key), repeat) {
                    self.kbd.note_key_consumed(false);
                    return false;
                }
                if !matches!(ev.key, crate::Key::Modifier { .. }) { self.note_key_down(app, None, Some(&ev.key), repeat); }
                let outcome = if stage { self.route_stage_key(app, &ev, one) } else { self.route_key(app, &ev, repeat, one) };
                self.kbd.note_key_consumed(outcome.consumed());
                outcome.commits()
            }
            Action::KeyUp(ev) => self.route_key_up(app, &ev, one),
            Action::Keymap(act) => self.run_keymap_action(app, act, one),
            Action::Wheel(wheel) => {
                let WheelAction { gesture, chain, ev, phased } = *wheel;
                self.run_wheel(app, gesture, chain, ev, phased, one)
            }
            Action::WheelRepost(repost) => self.run_wheel_repost(app, *repost, one),
            Action::Gesture(chain, gesture) => self.run_gesture(app, chain, gesture, one),
            Action::Touch(ev) => self.run_raw_touch(app, ev, one),
            Action::GestureArena(ev) => self.run_gesture_arena(app, ev, one),
            Action::Ime(ev) => self.run_ime(app, ev, one),
            Action::EditCommands(commands) => {
                let outcome = self.route_commands_only(app, &commands, one);
                self.kbd.note_key_consumed(outcome.consumed());
                outcome.commits()
            }
            Action::FinishIme { reset_ime } => self.finish_ime(app, one, reset_ime),
            Action::KeyboardEdit { target, edit } => self.run_keyboard_edit(app, target, edit, one),
            Action::KeyboardClosed(target) => self.run_keyboard_closed(app, target, one),
            Action::Paste(mut content, target) => {
                if target.is_some_and(|target| target != self.paste_target()) { return false; }
                let hook = self.focused_input().and_then(|i| i.paste.clone());
                self.mark_wasm_own_pills(&mut content);
                let own_pills = content.has_own_pills();
                let into_field = |mut state: crate::states::States<'_>, access: &crate::el::EditFn, tx: &mut Tx| {
                    if hook.is_some_and(|hook| hook(state.reborrow(), &content, tx)) { return EditOutcome::default(); }
                    let Some(edit) = access(state) else { return EditOutcome::default(); };
                    // A rich field keeps the paste's formatting. The HTML was sanitised when it
                    // was read, and `from_html` keeps only its own safe subset anyway.
                    if let Some(html) = content.html() && edit.is_rich() && !edit.is_secure() {
                        return if own_pills { edit.paste_html_with_pills(html, content.text()) } else { edit.paste_html(html, content.text()) };
                    }
                    if !content.has_plain() { return EditOutcome::default(); }
                    edit.paste(content.text())
                };
                if !self.focused_input_read_only() && self.with_focused_state(app, into_field, one) {
                    log_event!(self, "paste field");
                    true
                } else if let Some(f) = self.app_paste_handler() && (f.call)(app.states(), &content, one) {
                    log_event!(self, "paste window");
                    true
                } else { false }
            }
            Action::ClipboardRead(id, mut content) => {
                self.mark_wasm_own_pills(&mut content);
                edit_cb!(take_clipboard_read, id, &content)
            }
            Action::PrimarySelectionRead(id, text) => edit_cb!(take_primary_read, id, text),
            Action::ClipboardFormats(id, formats) => edit_cb!(take_clipboard_formats_read, id, formats),
            Action::ClipboardFormatRead(id, data) => edit_cb!(take_clipboard_format_read, id, data),
            Action::FileDialog(id, result) => self.run_file_dialog(app, id, result, one),
            Action::UserPresence(id, result) => self.run_user_presence(app, id, result, one),
            Action::SubtreeCapture(id, result) => self.run_subtree_capture(app, id, result, one),
            Action::CopyImageDone(id, result) => edit_cb!(take_copy_image_callback, id, result),
            Action::Shared(f, result) => { f(app.states(), result, one); true }
            Action::UrlOpened(f, result) => { f(app.states(), result, one); true }
            Action::FrameCaptured(id, result) => self.run_frame_capture(app, id, result, one),
            Action::AfterPresented(id, outcome) => self.run_after_presented(app, id, outcome, one),
            Action::FrameLanded(landed) => { if !app.has_on_frame_landed() { return false; } app.on_frame_landed(landed, one); true }
            Action::Focus(path, x, y) => self.focus_input(app, path, x, y, one),
            Action::FieldMenu(path, at, local) => self.field_menu(app, path, at, local, one),
            Action::HandleDrag(x, y) => self.drag_field_handle_view(app, x, y),
            Action::Blur => {
                if self.kbd.focus.path().is_none() { return false; }
                self.set_focus(app, None, self.kbd.focus.keyboard());
                one.local_only = true;
                true
            }
            Action::A11y(path, act) => self.run_a11y(app, path, act, one),
        }
    }
}

/// Whether `action` reads a text's layout away from its caret: caret movement, a press or a
/// drag. Text typed, deleted or composed at the caret doesn't.
fn reads_text_layout(action: &Action) -> bool {
    use crate::Key;
    match action {
        Action::Key { ev, .. } | Action::KeyboardEdit { edit: app_ime::KeyboardEdit::Key(ev), .. } => match &ev.key {
            Key::Text(_) | Key::Backspace | Key::Delete => ev.mods.cmd || ev.mods.ctrl || ev.mods.alt,
            Key::Modifier { .. } => false,
            _ => true,
        },
        Action::Physical(_, Some(fb), _) if fb.has_commands() => true,
        Action::EditCommands(_) => true,
        Action::Press(..) | Action::DoublePress(..) | Action::MiddlePress(..) | Action::SecondaryPress(..) | Action::SecondaryRepost { .. } | Action::LongPress(..) | Action::LongPressDrag(..) | Action::Drag(..) | Action::DragStart(..) => true,
        _ => false,
    }
}

#[cfg(test)]
#[path = "action_merge_tests.rs"]
mod merge_tests;
#[cfg(test)]
#[path = "action_tests.rs"]
mod tests;
