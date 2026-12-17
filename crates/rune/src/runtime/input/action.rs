//! The actions input and layout queue for the next frame's handlers, and how a frame runs them.
use super::*;
mod dispatch;
mod host_callbacks;
mod queue;

pub(in crate::runtime) use queue::action_path;
pub(crate) use queue::merge;
pub(in crate::runtime) use queue::{
    ActionQueue, ActionResult, ModifiersSnapshot, Queued, live_only_handler_for, nodes_local_only,
    order_drag_ends,
};
#[cfg(debug_assertions)]
use queue::{handler_name_for, stall_path};

/// Target verification policy carried by a queued [`Action::Paste`].
pub(in crate::runtime) enum PasteTarget {
    /// Untargeted paste (tests, scripts, and direct host pastes).
    Any,
    /// Targeted clipboard paste: dropped unless `RuntimeCore::paste_target()` still matches.
    Targeted(Option<String>),
    /// Android `InputConnection.commitContent`: dropped unless the originating non-secure
    /// `paste_target()` still matches and `accepts_commit_content()` still holds at delivery time.
    #[cfg(any(target_os = "android", test))]
    CommitContent(Option<String>),
}

pub(in crate::runtime) enum Action {
    WindowFocus(bool),
    Physical(
        crate::PhysicalInput,
        Option<physical_dispatch::Fallback>,
        Option<crate::Modifier>,
    ),
    FocusControl(String),
    /// The pointer entered a `focus_highlight` row (`Some`) or left every such row.
    HoverFocus(Option<String>),
    Dismiss(String),
    PointerMove(String, PointerEvent),
    /// `El::pointer_lock`: coalesced relative mouse delta `[dx, dy]` in points.
    PointerLockMotion(String, [f32; 2]),
    Hover(String),
    HoverChange(String, bool),
    /// `El::on_pressing_change`: passive press-ownership observer (path, pressing, press id).
    PressingChange(String, bool, u64),
    /// `El::on_selection_change`.
    SelectionChange(String, crate::SelectionChange),
    AtBottom(String, bool),
    ScrollSnap(String, Option<std::rc::Rc<str>>),
    GrowthSettled(String),
    AnimComplete {
        path: Option<String>,
        token: u64,
        finished: bool,
    },
    FarFromBottom(String, bool),
    NearTop(String, bool),
    VisibleRows(String, std::ops::Range<usize>),
    FullyVisibleRows(String, std::ops::Range<usize>),
    VisibleRowsDetail(String, crate::el::VisibleRows),
    Layout(String, [f32; 4]),
    ScreenLayout(String, [f32; 4]),
    /// `El::on_drawn_layout`; true when only a live value, scroll or animation moved it.
    DrawnLayout(String, [f32; 4], bool),
    /// `El::on_visible`: the element came on screen or left it.
    Visible(String, bool),
    /// `El::on_intersection`: the element crossed a configured ratio threshold.
    Intersection(String, crate::IntersectionEntry),
    Press(String, crate::PointerButton, bool, Option<PointerEvent>, u32), // true for a touch tap, consecutive press count
    DoublePress(String, bool, Option<PointerEvent>, u32),                 // true for a touch double tap, consecutive press count
    /// `El::on_middle_press`.
    MiddlePress(String, Option<PointerEvent>, u32),
    /// `El::on_press_with`: pointer-only modifier-chord press (path, down-time modifiers, touch tap, press point, press count).
    ModifiedPress(String, crate::Mods, bool, Option<PointerEvent>, u32),
    /// `El::on_any_press`: passive window-wide mouse button-down observer.
    AnyPress(String, crate::PointerButton, PointerEvent),
    /// A text's link, the button that clicked it, whether it was a touch tap, its pointer point, and consecutive press count.
    Link(String, usize, crate::PointerButton, bool, Option<PointerEvent>, u32),
    /// `El::on_link_secondary`: the text, its link, the press, whether a real pointer triggered it, and consecutive press count.
    LinkSecondary(String, usize, PointerEvent, bool, u32),
    /// `El::on_link_hover`: the text, hovered link id (or `None` on leave), hit line box
    /// `[left, top, width, height]` in window points, and whether any mouse button was held.
    LinkHover(String, Option<String>, Option<[f32; 4]>, bool),
    /// `El::on_hover_offset`: the text, hovered source byte offset (or `None` on leave), and
    /// whether any mouse button was held.
    TextHoverOffset(String, Option<usize>, bool),
    SecondaryPress(String, PointerEvent, u32),
    /// A same-frame outside secondary press that dismissed a menu modal on Windows and waits for
    /// the dismissal to commit and rebuild hit-testing before resolving what lies under it.
    SecondaryRepost {
        inner: Box<SecondaryRepost>,
    },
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
    /// `ime_commit`: secure-field IME commit routed as `Key::Text` (keeps `InputCause::ImeCommit`).
    Key {
        ev: KeyEvent,
        repeat: bool,
        stage: bool,
        ime_commit: bool,
    },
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
    FinishIme {
        reset_ime: bool,
    },
    /// One edit from an active platform soft-keyboard session, dropped unless `target` is current.
    KeyboardEdit {
        target: app_ime::KeyboardTarget,
        edit: app_ime::KeyboardEdit,
    },
    /// A platform soft-keyboard session closed; ends only `target`'s open composition.
    KeyboardClosed(app_ime::KeyboardTarget),
    Paste(crate::ClipboardContent, PasteTarget),
    /// A `Tx::read_clipboard` callback's id and what the clipboard held.
    ClipboardRead(u64, crate::ClipboardContent),
    /// A `Tx::read_primary_selection` callback's id and what PRIMARY held.
    PrimarySelectionRead(u64, Option<String>),
    /// A `Tx::clipboard_formats` callback's id and the advertised MIME types.
    ClipboardFormats(u64, Vec<String>),
    /// A `Tx::read_clipboard_format` callback's id and the raw format bytes.
    ClipboardFormatRead(u64, Option<Vec<u8>>),
    /// A `Tx::copy_then`, `Tx::copy_rich_then`, `Tx::copy_formats_then`, or
    /// `Tx::copy_image_then` callback and what came of the copy.
    CopyImageDone(crate::el::CopyImageFn, Result<(), crate::CopyImageError>),
    /// A `Tx::open_file`, `Tx::open_files`, `Tx::save_file`, `Tx::open_folder` or `Tx::open_folders` callback's id
    /// and the dialog's answer.
    FileDialog(u64, crate::file_dialog::DialogOutcome),
    /// A `Tx::share` callback and what the share sheet answered.
    Shared(crate::share::DoneFn, crate::ShareResult),
    /// A `Tx::request_user_presence` callback's id and outcome.
    UserPresence(u64, crate::UserPresenceResult),
    /// A `Tx::open_url_then` callback and what came of the open.
    UrlOpened(
        crate::open_url::OpenedFn,
        Result<(), crate::open_url::OpenUrlError>,
    ),
    /// A `Tx::capture_frame*` callback's id and captured pixels.
    FrameCaptured(
        u64,
        Result<crate::frame::capture::CapturedData, crate::CaptureError>,
    ),
    /// A `Tx::after_presented` or `OverlayHandle::after_presented` callback's id and outcome.
    AfterPresented(u64, crate::PresentedOutcome),
    /// A programmatic window frame request settled or was superseded mid-flight.
    FrameLanded(crate::FrameLanded),
    /// A `Tx::capture_subtree` callback's id and the captured pixels or error.
    SubtreeCapture(u64, Result<crate::Pixels, String>),
    Focus(String, f32, f32),
    /// A text field's menu: the field, the window point it opens at, the window point where a
    /// press asked for it (none from the keyboard), and whether it came from a touch long-press.
    FieldMenu(String, (f32, f32), Option<(f32, f32)>, bool),
    /// A native touch selection handle drag step queued by edge scroll for a focused text field.
    HandleDrag(f32, f32),
    /// An in-window text selection drag-and-drop commit (same-field or cross-field move/copy).
    TextDrag(Box<crate::runtime::selection::drag::TextDragDrop>),
    Blur,
    /// External host blur (web canvas/field blur), clearing `tab_start` and optionally firing `on_focus_exit`.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    HostBlur(Option<crate::FocusExit>),
    /// What assistive technology asked of an element (`a11y/actions.rs`).
    A11y(String, crate::a11y::actions::A11yAct),
}

/// Boxed payload for [`Action::SecondaryRepost`].
pub(in crate::runtime) struct SecondaryRepost {
    pub(in crate::runtime) modal: String,
    pub(in crate::runtime) outer: Option<String>,
    pub(in crate::runtime) down: (f32, f32),
    pub(in crate::runtime) up: (f32, f32),
    pub(in crate::runtime) is_scrim: bool,
    pub(in crate::runtime) touch: bool,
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
    Modal {
        modal: String,
        outer: Option<String>,
    },
    Scrim {
        scrim: String,
        outer: Option<String>,
    },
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
    d.frame_id = one.frame_id;
    (d.data, d.data_xy, d.data_rect) = if d.phase == Phase::Down {
        (0.0, [0.0; 2], [0.0; 4])
    } else {
        saved
    };
    f(app.states(), d, one);
    (d.data, d.data_xy, d.data_rect)
}

impl RuntimeCore {
    fn mark_wasm_own_pills(&self, content: &mut crate::ClipboardContent) {
        if cfg!(target_arch = "wasm32")
            && !self.edit.has_clipboard()
            && content
                .html()
                .is_some_and(|h| self.edit.has_pill_copy_matching(content.text(), h))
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
        mods_snapshot: Option<ModifiersSnapshot>,
        tx: &mut Tx,
    ) -> ActionResult {
        #[cfg(debug_assertions)]
        let (name, path, at) = {
            let app_ime = self.action_targets_app_ime(app, &action);
            (
                handler_name_for(&action, app_ime),
                stall_path(&action).map(str::to_owned),
                self.handler_location(&action),
            )
        };
        let stall = crate::runtime::tooling_hooks::Stall::start();
        let timed = self
            .interaction_note(&action)
            .map(|note| (note, crate::time::now()));
        #[cfg(debug_assertions)]
        let checks = self.frame.live_checks();
        let res = self.dispatch_action(app, action, press_activation, mods_snapshot, tx);
        if res.ran
            && let Some((note, started)) = timed
        {
            self.interaction_ran(note, started);
        }
        #[cfg(debug_assertions)]
        if res.ran && checks == self.frame.live_checks() && name.starts_with("on_") {
            self.commit.watch.meter.handler(name, path.as_deref(), at);
        }
        #[cfg(debug_assertions)]
        stall.end(|| match path {
            Some(path) => (
                crate::runtime::tooling_hooks::handler_site(name, &path),
                format!("`{name}` on {path:?}"),
            ),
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
            Action::FullyVisibleRows(p, _) => sites(p)?.fully_visible_rows,
            Action::VisibleRowsDetail(p, _) => sites(p)?.visible_rows_detail,
            _ => None,
        }
    }

    fn dispatch_action(
        &mut self,
        app: &mut dyn AppDriver,
        action: Action,
        press_activation: Option<crate::PressActivation>,
        mods_snapshot: Option<ModifiersSnapshot>,
        tx: &mut Tx,
    ) -> ActionResult {
        // A caret key or a press reads the field's layout where it lands: shape waiting
        // paragraphs only on the action's target subtree or focused node. Typing at the caret
        // needs none, and unrelated off-target `by_line` blocks stay on background `fill_text`.
        if reads_text_layout(&action)
            && (!self.paint.text_rows.is_empty()
                || self
                    .tree
                    .fresh_input_indices()
                    .is_none_or(|ix| !ix.inputs.is_empty()))
        {
            self.fill_text_near_for(&action);
        }
        let saved_mods = mods_snapshot.map(|snap| {
            (
                std::mem::replace(&mut self.kbd.held_mods, snap.mods),
                std::mem::replace(&mut self.kbd.key_modifier_state, snap.key_modifier_state),
            )
        });
        let mut one = self.transaction(app);
        one.press_activation = press_activation;
        let app_ime = self.action_targets_app_ime(app, &action);
        // Debug builds name the element too, for the stale-view warning.
        #[cfg(debug_assertions)]
        let live_label = live_only_handler_for(&action, app_ime).map(|h| match action_path(&action) {
            Some(path) => format!("{h} on {path:?}"),
            None => h.to_owned(),
        });
        #[cfg(not(debug_assertions))]
        let live_label = live_only_handler_for(&action, app_ime);
        let element_local = self.action_local_only(&action);
        let is_physical = matches!(action, Action::Physical(..));
        let panic_el = self
            .panic_recovery_enabled()
            .then(|| action_path(&action).map(str::to_owned))
            .flatten();
        let _panic_loc = self
            .panic_recovery_enabled()
            .then(|| panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled()));
        let caught = if self.panic_recovery_enabled() {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.dispatch_action_inner(app, action, &mut one)
            }))
        } else {
            Ok(self.dispatch_action_inner(app, action, &mut one))
        };
        if let Some((held_mods, key_modifier_state)) = saved_mods {
            self.kbd.held_mods = held_mods;
            self.kbd.key_modifier_state = key_modifier_state;
        }
        let ran = match caught {
            Ok(ran) => ran,
            Err(payload) => {
                drop(one);
                self.handle_caught_panic_in(
                    app,
                    panic_recovery::PanicPhase::Handler,
                    panic_el.as_deref(),
                    payload,
                );
                return ActionResult {
                    ran: true,
                    shared: true,
                    retained_only: false,
                };
            }
        };
        let live_only = std::mem::take(&mut one.live_only);
        let retained_only = one.take_cold(|cold| &mut cold.retained_only);
        let local_only = std::mem::take(&mut one.local_only) || element_local;
        if ran && !live_only && retained_only {
            let tokens = one
                .cold()
                .map_or(&[][..], |c| c.retained_invalidations.as_slice());
            let all_owned_here =
                !tokens.is_empty() && tokens.iter().all(|t| self.commit.retained.owns_token(t));
            merge(tx, one);
            if all_owned_here {
                return ActionResult {
                    ran: false,
                    shared: !local_only,
                    retained_only: true,
                };
            }
            return ActionResult {
                ran: true,
                shared: !local_only,
                retained_only: false,
            };
        }
        if is_physical {
            if live_only {
                // A handler that asks for no commit cannot change another handler's animation.
                one.strip_live_only_motion();
            }
            merge(tx, one);
            if ran && live_only {
                return ActionResult {
                    ran: self.skip_view("a key handler"),
                    shared: false,
                    retained_only: false,
                };
            }
            return ActionResult {
                ran,
                shared: ran && !local_only,
                retained_only: false,
            };
        }
        if live_only && live_label.is_some() {
            // A handler that asks for no commit cannot change another handler's animation.
            one.strip_live_only_motion();
        }
        merge(tx, one);
        if ran
            && live_only
            && let Some(label) = live_label
        {
            return ActionResult {
                ran: self.skip_view(label),
                shared: false,
                retained_only: false,
            };
        }
        ActionResult {
            ran,
            shared: ran && !local_only,
            retained_only: false,
        }
    }
}

fn key_reads_text_layout(ev: &KeyEvent) -> bool {
    use crate::Key;
    match &ev.key {
        Key::Text(_) | Key::Backspace | Key::Delete => ev.mods.cmd || ev.mods.ctrl || ev.mods.alt,
        Key::Modifier { .. } => false,
        _ => true,
    }
}

/// Whether `action` reads a text's layout away from its caret: caret movement, a press, focus,
/// field menu, handle drag, or text drag. Text typed, deleted or composed at the caret doesn't.
fn reads_text_layout(action: &Action) -> bool {
    match action {
        Action::Key { ev, .. }
        | Action::KeyboardEdit {
            edit: app_ime::KeyboardEdit::Key(ev),
            ..
        } => key_reads_text_layout(ev),
        Action::Physical(crate::PhysicalInput::Key { pressed: true, .. }, Some(fb), _)
            if fb.has_commands() || fb.key().is_some_and(key_reads_text_layout) =>
        {
            true
        }
        Action::EditCommands(_)
        | Action::Focus(..)
        | Action::FieldMenu(..)
        | Action::HandleDrag(..)
        | Action::Press(..)
        | Action::DoublePress(..)
        | Action::MiddlePress(..)
        | Action::ModifiedPress(..)
        | Action::SecondaryPress(..)
        | Action::LongPress(..)
        | Action::LongPressDrag(..)
        | Action::Drag(..)
        | Action::DragStart(..)
        | Action::TextDrag(..) => true,
        _ => false,
    }
}

#[cfg(test)]
#[path = "action_merge_tests.rs"]
mod merge_tests;
#[cfg(test)]
#[path = "action_tests.rs"]
mod tests;
