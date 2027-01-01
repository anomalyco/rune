//! The actions input and layout queue for the next frame's handlers, and how a frame runs them.
use super::*;
#[cfg(feature = "text-edit")]
mod burst;
#[cfg(all(feature = "text-edit", any(test, feature = "test-helpers")))]
#[doc(hidden)]
pub use burst::run_with_burst_guard_for_test;
#[doc(hidden)] pub mod dispatch;
#[doc(hidden)] pub mod host_callbacks;
#[doc(hidden)] pub mod meta;
#[doc(hidden)] pub mod queue;

#[doc(hidden)] pub use queue::action_path;
#[doc(hidden)] pub use queue::merge;
#[doc(hidden)] pub use queue::{
    ActionQueue, ActionResult, ModifiersSnapshot, Queued, live_only_handler_for, nodes_local_only, nodes_local_only_old,
    order_drag_ends,
};
#[cfg(debug_assertions)]
use queue::{handler_name_for, stall_path};

/// Target verification policy carried by a queued [`Action::Paste`].
#[doc(hidden)] pub enum PasteTarget {
    /// Untargeted paste (tests, scripts, and direct host pastes).
    Any,
    /// Targeted clipboard paste: dropped unless `RuntimeCore::paste_target()` still matches.
    Targeted(Option<String>),
    /// Android `InputConnection.commitContent`: dropped unless the originating non-secure
    /// `paste_target()` still matches and `accepts_commit_content()` still holds at delivery time.
    #[cfg(any(target_os = "android", any(test, feature = "test-helpers")))]
    CommitContent(Option<String>),
}

#[doc(hidden)] pub enum Action {
    WindowFocus(bool),
    Physical(
        crate::PhysicalInput,
        Option<physical_dispatch::Fallback>,
        Option<crate::Modifier>,
    ),
    FocusControl(String),
    /// The pointer entered a `focus_highlight` row (`Some`) or left every such row.
    HoverFocus(Option<types::NodePath>),
    Dismiss(String),
    PointerMove(types::NodePath, PointerEvent),
    /// `El::pointer_lock`: coalesced relative mouse delta `[dx, dy]` in points.
    PointerLockMotion(types::NodePath, [f32; 2]),
    Hover(types::NodePath),
    HoverChange(types::NodePath, bool),
    /// `El::on_pressing_change`: passive press-ownership observer (path, pressing, press id).
    PressingChange(types::NodePath, bool, u64),
    /// `El::on_selection_change`.
    SelectionChange(types::NodePath, crate::SelectionChange),
    AtBottom(types::NodePath, bool),
    ScrollSnap(types::NodePath, Option<std::rc::Rc<str>>),
    GrowthSettled(types::NodePath),
    AnimComplete {
        path: Option<types::NodePath>,
        token: u64,
        finished: bool,
    },
    /// `El::on_sequence_end`: a one-shot `El::sequence` on `(path, id)` finished.
    SequenceEnd(types::NodePath, NodeId),
    FarFromBottom(types::NodePath, bool),
    NearTop(types::NodePath, bool),
    VisibleRows(types::NodePath, std::ops::Range<usize>),
    FullyVisibleRows(types::NodePath, std::ops::Range<usize>),
    VisibleRowsDetail(types::NodePath, crate::el::VisibleRows),
    Layout(types::NodePath, [f32; 4]),
    ScreenLayout(types::NodePath, [f32; 4]),
    /// `El::on_layout_bounds*`: laid-out rect and per-axis layout bounds.
    LayoutBounds(types::NodePath, [f32; 4], crate::el::layout_watch::LayoutBounds),
    /// `El::on_drawn_layout`; true when only a live value, scroll or animation moved it.
    DrawnLayout(types::NodePath, [f32; 4], bool),
    /// `El::on_visible`: the element came on screen or left it.
    Visible(types::NodePath, bool),
    /// `El::on_visible`: a previously visible element left the observer set (removed, exiting,
    /// undrawn, or lost its handler), carrying its latest handler to report `false`.
    VisibleGone(types::NodePath, crate::el::WindowFocusFn),
    /// `El::on_intersection`: the element crossed a configured ratio threshold.
    Intersection(types::NodePath, crate::IntersectionEntry),
    Press(String, crate::PointerButton, bool, Option<PointerEvent>, u32), // true for a touch tap, consecutive press count
    DoublePress(String, bool, Option<PointerEvent>, u32),                 // true for a touch double tap, consecutive press count
    /// `El::on_middle_press`.
    MiddlePress(String, Option<PointerEvent>, u32),
    /// `El::on_press_with`: pointer-only modifier-chord press (path, down-time modifiers, touch tap, press point, press count).
    ModifiedPress(String, crate::Mods, bool, Option<PointerEvent>, u32),
    /// `El::on_any_press`: passive window-wide mouse button-down observer.
    AnyPress(types::NodePath, crate::PointerButton, PointerEvent),
    /// `El::on_press_within`: container button-down observer queued after focus moves.
    PressWithin(types::NodePath, crate::PointerButton),
    /// A text's link, the button that clicked it, whether it was a touch tap, its pointer point, and consecutive press count.
    Link(String, usize, crate::PointerButton, bool, Option<PointerEvent>, u32),
    /// `El::on_link_secondary`: the text, its link, the press, whether a real pointer triggered it, and consecutive press count.
    LinkSecondary(String, usize, PointerEvent, bool, u32),
    /// `El::on_link_hover`: the text, hovered link id (or `None` on leave), hit line box
    /// `[left, top, width, height]` in window points, and whether any mouse button was held.
    LinkHover(types::NodePath, Option<String>, Option<[f32; 4]>, bool),
    /// `El::on_hover_offset`: the text, hovered source byte offset (or `None` on leave), and
    /// whether any mouse button was held.
    TextHoverOffset(types::NodePath, Option<usize>, bool),
    SecondaryPress(String, PointerEvent, u32),
    /// An outside primary press that dismissed a modal with `El::modal_primary_repost(true)` and
    /// waits for dismissal to commit and rebuild hit-testing before replaying to what lies beneath.
    PrimaryRepost(Box<PrimaryRepost>),
    /// A same-frame outside secondary press that dismissed a menu modal on Windows and waits for
    /// the dismissal to commit and rebuild hit-testing before resolving what lies under it.
    SecondaryRepost {
        inner: Box<SecondaryRepost>,
    },
    Drag(types::NodePath, Drag, crate::PointerButton),
    /// A held press's drag hearing the pointer again (`Tx::drag_repeat_after`).
    DragRepeat(types::NodePath, Drag, crate::PointerButton),
    DragStart(types::NodePath),
    DragAction(types::NodePath, Option<crate::DragOperation>),
    DragEnd(types::NodePath, crate::DragOutcome),
    /// A phase of an `El::on_edge_drag` swipe (`runtime/input/edge_drag.rs`).
    EdgeDrag(types::NodePath, Drag),
    /// Trailing `bool` is `true` when fired from a held keyboard/remote activation key.
    LongPress(types::NodePath, PointerEvent, bool),
    LongPressDrag(types::NodePath, Drag),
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
    ScrimWheelDismiss(types::NodePath),
    /// An outside wheel that dismissed a modal (`El::modal_wheel_outside`) or non-modal scrim
    /// (`El::wheel_dismiss_below`) and waits for the dismissal to commit and rebuild hit-testing
    /// before routing to what lies under it.
    WheelRepost(Box<WheelRepost>),
    Gesture(Vec<types::NodePath>, gesture_dispatch::Gesture),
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
    ClipboardFormatRead(u64, Result<Vec<u8>, crate::ClipboardReadError>),
    /// A `Tx::read_drop_format` callback and its bounded payload result.
    DropFormatRead(crate::el::drop::DropReadFn, Result<Vec<u8>, crate::el::DropReadError>),
    /// A `Tx::copy_then`, `Tx::copy_rich_then`, `Tx::copy_formats_then`, or
    /// `Tx::copy_image_then` callback and what came of the copy.
    CopyImageDone(crate::el::CopyImageFn, Result<(), crate::CopyImageError>),
    /// A `Tx::open_file`, `Tx::open_files`, `Tx::save_file`, `Tx::open_folder` or `Tx::open_folders` callback's id
    /// and the dialog's answer.
    FileDialog(u64, crate::file_dialog::DialogOutcome),
    /// A `Tx::share` callback and what the share sheet answered.
    Shared(crate::share::DoneFn, crate::ShareResult),
    /// A `Tx::open_auth` callback and its outcome.
    AuthSession(rune_el::auth_session::DoneFn, rune_el::auth_session::AuthResult),
    /// A `Tx::request_user_presence` callback's id and outcome.
    UserPresence(u64, crate::UserPresenceResult),
    /// A `Tx::pay` callback's id and outcome.
    Payment(u64, crate::PaymentResult),
    /// A `Tx::open_url_then` callback and what came of the open.
    UrlOpened(
        crate::open_url::OpenedFn,
        Result<(), crate::open_url::OpenUrlError>,
    ),
    /// A `Tx::open_paths_with_then` or `Tx::open_with` callback and what came of the launch.
    OpenWithDone(
        crate::open_path::OpenWithFn,
        Result<(), crate::open_path::OpenPathError>,
    ),
    /// A `Tx::trash_paths` callback and what came of moving the paths to Trash or Recycle Bin.
    Trashed(crate::open_path::TrashDoneFn, Result<(), crate::TrashError>),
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
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    HostBlur(Option<crate::FocusExit>),
    /// What assistive technology asked of an element (`a11y/actions.rs`).
    A11y(String, crate::runtime::semantic::A11yAct),
}

/// Boxed payload for [`Action::PrimaryRepost`].
#[doc(hidden)] pub struct PrimaryRepost {
    #[doc(hidden)] pub modal: String,
    #[doc(hidden)] pub outer: Option<String>,
    #[doc(hidden)] pub anchor: Option<String>,
    #[doc(hidden)] pub down: (f32, f32),
    #[doc(hidden)] pub up: Option<(f32, f32)>,
    #[doc(hidden)] pub touch: bool,
}

/// Boxed payload for [`Action::SecondaryRepost`].
#[doc(hidden)] pub struct SecondaryRepost {
    #[doc(hidden)] pub modal: String,
    #[doc(hidden)] pub outer: Option<String>,
    #[doc(hidden)] pub down: (f32, f32),
    #[doc(hidden)] pub up: (f32, f32),
    #[doc(hidden)] pub is_scrim: bool,
    #[doc(hidden)] pub touch: bool,
}

/// Boxed payload for [`Action::Wheel`].
#[doc(hidden)] pub struct WheelAction {
    #[doc(hidden)] pub gesture: crate::machine::Attempt,
    #[doc(hidden)] pub chain: Option<Vec<types::NodePath>>,
    #[doc(hidden)] pub ev: crate::WheelEvent,
    #[doc(hidden)] pub phased: bool,
    #[doc(hidden)] pub sub_detent: bool,
}

// `Drag` and `DragRepeat` sit inline (`NodePath` + `Drag` + `PointerButton`, 188 B payload);
// `Files`, `AppDrag`, `Wheel`, `WheelRepost`, and `SecondaryRepost` are boxed/packed so `Action`
// never regresses above 192 B.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Action>() <= 192);

/// What an outside wheel dismissed before [`WheelRepost`] routes to what lies beneath.
#[doc(hidden)] pub enum WheelRepostTarget {
    Modal {
        modal: types::NodePath,
        outer: Option<types::NodePath>,
    },
    Scrim {
        scrim: types::NodePath,
        outer: Option<types::NodePath>,
    },
}

/// An outside wheel waiting for a dismissal to commit before routing to what lies under it.
#[doc(hidden)] pub struct WheelRepost {
    #[doc(hidden)] pub target: WheelRepostTarget,
    #[doc(hidden)] pub gesture: crate::machine::Attempt,
    #[doc(hidden)] pub ev: crate::WheelEvent,
    #[doc(hidden)] pub phased: bool,
    #[doc(hidden)] pub sub_detent: bool,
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
    #[doc(hidden)] pub fn run_action(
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
        let _wd_phase = crate::runtime::watchdog::enter_phase(crate::runtime::watchdog::UiPhase::Handler);
        let stall = crate::runtime::tooling_hooks::Stall::start();
        let timed = self
            .interaction_note(&action)
            .map(|note| (note, crate::time::now()));
        #[cfg(debug_assertions)]
        let checks = self.frame.live_checks();
        let res = self.dispatch_action(app, action, press_activation, mods_snapshot, tx);
        if res.ran {
            self.commit.note_state_mutated();
            if let Some((note, started)) = timed {
                self.interaction_ran(note, started);
            }
        } else if res.retained_only {
            self.commit.note_retained_state_mutated();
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
            && (self.tree.has_released_text_layouts
                || !self.paint.text_rows.is_empty()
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
        self.kbd.pure_focused_edit = false;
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
        let pure_edit = std::mem::take(&mut self.kbd.pure_focused_edit);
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
                    pure_focused_edit: false,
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
                    pure_focused_edit: false,
                };
            }
            return ActionResult {
                ran: true,
                shared: !local_only,
                retained_only: false,
                pure_focused_edit: false,
            };
        }
        let pure_focused_edit = ran && !live_only && pure_edit && one.is_clean_for_text_coalesce();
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
                    pure_focused_edit: false,
                };
            }
            return ActionResult {
                ran,
                shared: ran && !local_only,
                retained_only: false,
                pure_focused_edit,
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
                pure_focused_edit: false,
            };
        }
        ActionResult {
            ran,
            shared: ran && !local_only,
            retained_only: false,
            pure_focused_edit,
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

/// Classification of a queued action for coalescing pre-route commits across consecutive pure
/// focused-field text edits. Physical events are distinct so they can be excluded whenever
/// `App::on_modifiers` is mounted.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextActionKind {
    None,
    TextKey,
    PhysicalTextKey,
    ImeCommit,
    KeyUp,
    PhysicalKeyUp,
}

fn is_plain_text_key(ev: &KeyEvent, ext_mod: bool) -> bool {
    !ext_mod
        && !ev.mods.cmd
        && !ev.mods.ctrl
        && !ev.mods.alt
        && !ev.mods.logo
        && matches!(&ev.key, crate::Key::Text(s) if !s.is_empty() && !s.contains(['\r', '\n']))
}

pub(crate) fn classify_text_action(action: &Action, ext_mod: bool) -> TextActionKind {
    match action {
        Action::Key { ev, stage: false, .. } if is_plain_text_key(ev, ext_mod) => {
            TextActionKind::TextKey
        }
        Action::Ime(crate::Ime::Commit(s)) if !s.is_empty() && !s.contains(['\r', '\n']) => {
            TextActionKind::ImeCommit
        }
        Action::Physical(
            crate::PhysicalInput::Key { key, mods, pressed: true, .. },
            Some(fb),
            None,
        ) if !physical::is_modifier_key(*key)
            && !mods.cmd
            && !mods.ctrl
            && !mods.alt
            && !mods.logo
            && !fb.has_commands()
            && fb.key().is_some_and(|ev| is_plain_text_key(ev, ext_mod)) =>
        {
            TextActionKind::PhysicalTextKey
        }
        Action::KeyUp(ev) if !matches!(ev.key, crate::Key::Modifier { .. }) => {
            TextActionKind::KeyUp
        }
        Action::Physical(crate::PhysicalInput::Key { key, pressed: false, .. }, fb, None)
            if !physical::is_modifier_key(*key)
                && fb
                    .as_ref()
                    .and_then(physical::Fallback::key)
                    .is_none_or(|ev| !matches!(ev.key, crate::Key::Modifier { .. })) =>
        {
            TextActionKind::PhysicalKeyUp
        }
        _ => TextActionKind::None,
    }
}

/// Snapshot proving that the committed tree and focus target have remained unchanged since the
/// start of a deferred pure focused-field text-edit burst on an [`El::coalesce_edits`] field.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DeferredTextEdit {
    commits: u64,
    commit_gen: u64,
    focus_gen: u64,
    composition_gen: u64,
    key_route_stable: bool,
    physical_key_stable: bool,
    key_up_quiet: bool,
    physical_key_up_quiet: bool,
}

impl DeferredTextEdit {
    #[inline]
    pub(crate) fn matches(self, rt: &RuntimeCore) -> bool {
        self.commits == rt.commit.commits
            && self.commit_gen == rt.commit.commit_gen
            && self.focus_gen == rt.kbd.focus_gen
            && self.composition_gen == rt.edit.composition_gen
    }

    #[inline]
    pub(crate) fn allows(self, kind: TextActionKind) -> bool {
        match kind {
            TextActionKind::TextKey => self.key_route_stable,
            TextActionKind::PhysicalTextKey => self.physical_key_stable,
            TextActionKind::ImeCommit => true,
            TextActionKind::KeyUp => self.key_up_quiet,
            TextActionKind::PhysicalKeyUp => self.physical_key_up_quiet,
            TextActionKind::None => false,
        }
    }
}

impl RuntimeCore {
    #[cfg(feature = "text-edit")]
    fn deferred_text_edit_token(&self, app: &dyn AppDriver) -> Option<DeferredTextEdit> {
        if self.edit.caret_watch
            || self.edit.ime_empty_preedit
            || self.kbd.focus_request.is_some()
            || self.kbd.pending_focus_step.is_some()
            || self.kbd.armed_space.is_held()
            || self.app_ime_composing(app)
            || app.playground_typing()
        {
            return None;
        }
        let i = self.focused_index()?;
        if self.is_node_read_only(i) || self.node_disabled(i) {
            return None;
        }
        let input = self.tree.node(i).input.as_deref()?;
        if !input.coalesce_edits || input.access.is_none() || input.edit.is_composing() {
            return None;
        }
        let len = self.tree.live_len();
        let has_preview = std::iter::successors(Some(i).filter(|&k| self.tree.is_alive(k)), |&j| {
            crate::runtime::commit::portal::portal_owner_index(&self.tree, j)
                .or_else(|| self.tree.get_node(j)?.parent())
                .filter(|&p| self.tree.is_alive(p))
        })
        .take(len)
        .any(|j| self.tree.node(j).focus.key_preview.is_some());
        let key_route_stable = !has_preview
            && input.key.is_none()
            && self.tree.node(i).focus.physical.is_none()
            && !app.has_on_key_capture()
            && !self.kbd.keymap.is_routing_active()
            && self.active_key_layer().is_none()
            && self.find_menu_shortcut(false).is_none()
            && !self.has_menu_bar_key()
            && !self.kbd.access_keys.show_cues();
        let no_on_mods = !app.has_on_mods();
        let key_up_quiet = key_route_stable
            && !self.tree.has_key_up
            && !self.kbd.has_on_key_up_capture
            && !app.has_on_key_up_capture();
        Some(DeferredTextEdit {
            commits: self.commit.commits,
            commit_gen: self.commit.commit_gen,
            focus_gen: self.kbd.focus_gen,
            composition_gen: self.edit.composition_gen,
            key_route_stable,
            physical_key_stable: key_route_stable && no_on_mods,
            key_up_quiet,
            physical_key_up_quiet: key_up_quiet && no_on_mods,
        })
    }

    #[cfg(not(feature = "text-edit"))]
    fn deferred_text_edit_token(&self, _app: &dyn AppDriver) -> Option<DeferredTextEdit> {
        None
    }

    pub(crate) fn next_deferred_text_edit(
        &self,
        app: &dyn AppDriver,
        prev: Option<DeferredTextEdit>,
        kind: TextActionKind,
        had_non_deferred_ran: bool,
        res: ActionResult,
        tx: &Tx,
    ) -> Option<DeferredTextEdit> {
        if had_non_deferred_ran
            || res.retained_only
            || self.commit.dirty
            || tx.cold().is_some_and(|c| c.select.is_some())
            || self.kbd.armed_space.is_held()
            || self.kbd.focus_request.is_some()
            || self.kbd.pending_focus_step.is_some()
        {
            return None;
        }
        if matches!(kind, TextActionKind::KeyUp | TextActionKind::PhysicalKeyUp) {
            return (!res.ran)
                .then_some(prev)
                .flatten()
                .filter(|t| t.matches(self) && t.allows(kind));
        }
        if !res.pure_focused_edit
            || !matches!(
                kind,
                TextActionKind::TextKey | TextActionKind::PhysicalTextKey | TextActionKind::ImeCommit
            )
        {
            return None;
        }
        let token = prev
            .filter(|t| t.matches(self))
            .or_else(|| self.deferred_text_edit_token(app))?;
        token.allows(kind).then_some(token)
    }
}
