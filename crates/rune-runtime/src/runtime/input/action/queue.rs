//! Queued actions, drag-end ordering, transaction merging, and handler metadata.

use super::*;
use crate::time::Instant;

/// Outcome of running one queued [`Action`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ActionResult {
    /// Whether this window needs a view commit.
    #[doc(hidden)] pub ran: bool,
    /// Whether shared state `S` may have changed for peer windows/islands (false for
    /// `Tx::live_only`, `Tx::local_only`, `El::local_only`, and pure-local focus/hover/blur).
    #[doc(hidden)] pub shared: bool,
    /// Whether the handler called [`Tx::retained_only`](crate::Tx::retained_only), skipping a
    /// full root `view()` commit while preserving input cause for retained-region transitions.
    #[doc(hidden)] pub retained_only: bool,
    /// Whether `ran` came solely from a built-in focused-field edit with no callbacks or side-effecting `Tx` requests.
    #[doc(hidden)] pub pure_focused_edit: bool,
}

/// Whether node `i` in `nodes` (or its nearest ancestor setting `El::local_only`) is marked
/// local-only, or its `InputSpec` carries `local_only`.
#[track_caller]
#[doc(hidden)] pub fn nodes_local_only(nodes: &[Node], i: usize) -> bool {
    if let Some(local) = nodes[i].handlers.get().and_then(|h| h.local_only) {
        return local;
    }
    if nodes[i].input.as_ref().is_some_and(|inp| inp.local_only) {
        return true;
    }
    std::iter::successors(nodes[i].parent(), |&p| nodes[p].parent())
        .find_map(|k| nodes[k].handlers.get().and_then(|h| h.local_only))
        .unwrap_or(false)
}

/// Pre-commit `OldTreeView` counterpart of [`nodes_local_only`].
#[doc(hidden)] pub fn nodes_local_only_old(old: &types::OldTreeView<'_>, i: usize) -> bool {
    let Some(n) = old.old_node(i) else { return false };
    if let Some(local) = n.handlers.get().and_then(|h| h.local_only) {
        return local;
    }
    if n.input.as_ref().is_some_and(|inp| inp.local_only) {
        return true;
    }
    std::iter::successors(n.parent(), |&p| old.old_parent_of(p))
        .find_map(|k| old.old_node(k).and_then(|pn| pn.handlers.get()).and_then(|h| h.local_only))
        .unwrap_or(false)
}

impl RuntimeCore {
    #[inline] #[track_caller] #[doc(hidden)] pub fn is_node_local_only(&self, i: usize) -> bool {
        let n = self.tree.node(i);
        n.handlers.get().and_then(|h| h.local_only).unwrap_or_else(|| {
            n.input.as_ref().is_some_and(|inp| inp.local_only)
                || std::iter::successors(n.parent(), |&p| self.tree.parent_of(p))
                    .find_map(|k| self.tree.node(k).handlers.get().and_then(|h| h.local_only))
                    .unwrap_or(false)
        })
    }

    #[doc(hidden)] pub fn path_local_only(&self, path: &str) -> bool {
        if let Some(i) = self
            .node_index(path)
            .or_else(|| self.tree.find_path(path, |_| true))
        {
            return self.is_node_local_only(i);
        }
        self.commit.virtual_inputs.get(path).is_some_and(|inp| inp.local_only)
            || self.commit.virtual_focus.as_deref().is_some_and(|vf| vf.path == path && self.virtual_focus_local_only(vf, vf.local_only))
    }

    #[doc(hidden)] pub fn focused_input_local_only(&self) -> bool {
        match self.focused_index() {
            Some(i) => self.is_node_local_only(i),
            None => self.focused_input().is_some_and(|inp| inp.local_only),
        }
    }

    /// Whether `action` targets a single element marked `El::local_only(true)`.
    #[doc(hidden)] pub fn action_local_only(&self, action: &Action) -> bool {
        match action {
            Action::WindowFocus(_) => {
                let root = self.app_root();
                self.tree.get_node(root).is_some() && self.is_node_local_only(root)
            }
            Action::PointerMove(p, _)
            | Action::PointerLockMotion(p, _)
            | Action::AtBottom(p, _)
            | Action::FarFromBottom(p, _)
            | Action::NearTop(p, _)
            | Action::VisibleRows(p, _)
            | Action::FullyVisibleRows(p, _)
            | Action::VisibleRowsDetail(p, _)
            | Action::Layout(p, _)
            | Action::ScreenLayout(p, _)
            | Action::DrawnLayout(p, ..)
            | Action::Visible(p, _)
            | Action::Intersection(p, _)
            | Action::Hover(p)
            | Action::HoverChange(p, _)
            | Action::LinkHover(p, ..)
            | Action::TextHoverOffset(p, ..)
            | Action::ScrimWheelDismiss(p)
            | Action::Drag(p, ..)
            | Action::DragRepeat(p, ..)
            | Action::DragStart(p)
            | Action::DragEnd(p, _)
            | Action::LongPress(p, _)
            | Action::LongPressDrag(p, _)
            | Action::EdgeDrag(p, _)
            | Action::ScrollSnap(p, _)
            | Action::GrowthSettled(p)
            | Action::AnimComplete { path: Some(p), .. }
            | Action::AnyPress(p, ..)
            | Action::SelectionChange(p, _) => self.path_local_only(p.as_str()),
            Action::Dismiss(p)
            | Action::Press(p, ..)
            | Action::DoublePress(p, ..)
            | Action::MiddlePress(p, ..)
            | Action::ModifiedPress(p, ..)
            | Action::Link(p, ..)
            | Action::LinkSecondary(p, ..)
            | Action::SecondaryPress(p, ..)
            | Action::Focus(p, ..)
            | Action::FieldMenu(p, ..)
            | Action::A11y(p, _) => self.path_local_only(p),
            Action::PressingChange(p, _, id) => {
                self.path_local_only(self.pointer.pressing_path_for(*id).unwrap_or(p.as_str()))
            }
            Action::GestureArena(ev) => self.path_local_only(&ev.path),
            Action::HandleDrag(..) => self.focused_input_local_only(),
            Action::TextDrag(d) => {
                self.path_local_only(&d.source_path) && self.path_local_only(&d.target_path)
            }
            _ => false,
        }
    }
}

/// Held modifiers and extended modifier/lock state captured for a queued action before a
/// later modifier transition in the same frame batch overwrites live state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ModifiersSnapshot {
    #[doc(hidden)] pub mods: crate::Mods,
    #[doc(hidden)] pub key_modifier_state: crate::KeyModifierState,
}

/// A queued action and when the input that queued it arrived (`Tx::input_time`): the arrival
/// time its host dispatched the input under (`input_time::scope`), none for what layout,
/// timers, updates and polls queue.
#[doc(hidden)] pub struct Queued {
    #[doc(hidden)] pub action: Action,
    #[doc(hidden)] pub at: Option<Instant>,
    #[doc(hidden)] pub input: bool,
    #[doc(hidden)] pub space_suppressed: bool,
    #[doc(hidden)] pub press_activation: Option<crate::PressActivation>,
    #[doc(hidden)] pub a11y_fence: Option<crate::runtime::semantic::QueuedActionFence>,
    #[doc(hidden)] pub mods_snapshot: Option<ModifiersSnapshot>,
}

impl Queued {
    /// Stamps `action` with the input arrival time currently in scope, if any.
    #[doc(hidden)] pub fn new(action: Action) -> Self {
        let at = crate::input::time::current();
        let input = action.is_user_input_by_default() || at.is_some();
        Self {
            action,
            at,
            input,
            space_suppressed: false,
            press_activation: None,
            a11y_fence: None,
            mods_snapshot: None,
        }
    }
}

/// The actions waiting for the next frame, in order, each with its input's arrival time.
#[derive(Default)]
#[doc(hidden)] pub struct ActionQueue {
    items: Vec<Queued>,
    /// Number of leading entries spliced in by resolved paste replies since the last drain, so
    /// multiple replies in one turn preserve strict FIFO order ahead of later queued actions.
    paste_resolved_len: usize,
}

impl Action {
    /// Whether `self` counts as user input (`CommitWhy::INPUT`, `Tx::input_waiting`) when queued
    /// without a host arrival timestamp. Exhaustive (no `_` wildcard) so adding any `Action`
    /// variant requires an explicit classification at compile time.
    #[doc(hidden)] pub fn is_user_input_by_default(&self) -> bool {
        match self {
            Action::Layout(..)
            | Action::ScreenLayout(..)
            | Action::DrawnLayout(..)
            | Action::Visible(..)
            | Action::Intersection(..)
            | Action::VisibleRows(..)
            | Action::FullyVisibleRows(..)
            | Action::VisibleRowsDetail(..)
            | Action::AtBottom(..)
            | Action::ScrollSnap(..)
            | Action::GrowthSettled(..)
            | Action::AnimComplete { .. }
            | Action::FarFromBottom(..)
            | Action::NearTop(..)
            | Action::SelectionChange(..)
            | Action::WindowFocus(_)
            | Action::FinishIme { reset_ime: true }
            | Action::KeyboardClosed(_)
            | Action::ClipboardRead(..)
            | Action::PrimarySelectionRead(..)
            | Action::ClipboardFormats(..)
            | Action::ClipboardFormatRead(..)
            | Action::CopyImageDone(..)
            | Action::Shared(..)
            | Action::UrlOpened(..)
            | Action::OpenWithDone(..)
            | Action::Trashed(..)
            | Action::FrameCaptured(..)
            | Action::AfterPresented(..)
            | Action::FrameLanded(_)
            | Action::SubtreeCapture(..) => false,
            Action::Physical(ev, _, _) => !matches!(ev, crate::PhysicalInput::FocusLost),
            Action::FocusControl(_)
            | Action::HoverFocus(_)
            | Action::Dismiss(_)
            | Action::PointerMove(..)
            | Action::PointerLockMotion(..)
            | Action::Hover(_)
            | Action::HoverChange(..)
            | Action::PressingChange(..)
            | Action::Press(..)
            | Action::DoublePress(..)
            | Action::MiddlePress(..)
            | Action::ModifiedPress(..)
            | Action::AnyPress(..)
            | Action::Link(..)
            | Action::LinkSecondary(..)
            | Action::LinkHover(..)
            | Action::TextHoverOffset(..)
            | Action::SecondaryPress(..)
            | Action::SecondaryRepost { .. }
            | Action::Drag(..)
            | Action::DragRepeat(..)
            | Action::DragStart(_)
            | Action::DragEnd(..)
            | Action::LongPress(..)
            | Action::LongPressDrag(..)
            | Action::EdgeDrag(..)
            | Action::Files(_)
            | Action::AppDrag(_)
            | Action::Key { .. }
            | Action::KeyUp(_)
            | Action::Keymap(_)
            | Action::Wheel(_)
            | Action::ScrimWheelDismiss(_)
            | Action::WheelRepost(_)
            | Action::Gesture(..)
            | Action::Touch(..)
            | Action::GestureArena(..)
            | Action::Ime(_)
            | Action::EditCommands(_)
            | Action::FinishIme { reset_ime: false }
            | Action::KeyboardEdit { .. }
            | Action::Paste(..)
            | Action::FileDialog(..)
            | Action::UserPresence(..)
            | Action::Focus(..)
            | Action::FieldMenu(..)
            | Action::HandleDrag(..)
            | Action::TextDrag(..)
            | Action::Blur
            | Action::HostBlur(_)
            | Action::A11y(..) => true,
        }
    }
}

impl ActionQueue {
    /// Queues `action` stamped with the input being dispatched now, if any.
    #[doc(hidden)] pub fn push(&mut self, action: Action) {
        self.push_press(action, None);
    }
    /// Queues `action` carrying its originating mouse press's [`crate::PressActivation`] verdict.
    #[doc(hidden)] pub fn push_press(
        &mut self,
        action: Action,
        press_activation: Option<crate::PressActivation>,
    ) {
        // A host can dispatch input without a timestamp. Layout, observer, and async query-reply
        // callbacks don't become input unless queued inside an active host input scope.
        let at = crate::input::time::current();
        let input = action.is_user_input_by_default() || at.is_some();
        self.items.push(Queued {
            action,
            at,
            input,
            space_suppressed: false,
            press_activation,
            a11y_fence: None,
            mods_snapshot: None,
        });
    }
    /// Queues an accessibility action tagged with its execution-time staleness fence.
    #[doc(hidden)] pub fn push_a11y(
        &mut self,
        action: Action,
        fence: crate::runtime::semantic::QueuedActionFence,
    ) {
        let at = crate::input::time::current();
        let input = action.is_user_input_by_default() || at.is_some();
        self.items.push(Queued {
            action,
            at,
            input,
            space_suppressed: false,
            press_activation: None,
            a11y_fence: Some(fence),
            mods_snapshot: None,
        });
    }
    /// Marks only an outstanding (not yet followed by Space key-up) queued Space key-down as
    /// superseded by a subsequent pointer or touch press, preserving any already-completed
    /// `Space-down -> Space-up` pair queued ahead of an independent click in the same frame.
    #[doc(hidden)] pub fn suppress_queued_space(&mut self) {
        for q in self.items.iter_mut().rev() {
            let is_space_up = match &q.action {
                Action::KeyUp(ev) => matches!(&ev.key, crate::Key::Text(t) if t == " "),
                Action::Physical(crate::PhysicalInput::Key { key, pressed: false, .. }, fb, _) => {
                    *key == crate::PhysicalKeyCode::Space
                        || fb.as_ref().and_then(|f| f.key()).is_some_and(|ev| matches!(&ev.key, crate::Key::Text(t) if t == " "))
                }
                Action::Physical(crate::PhysicalInput::FocusLost, _, _) => true,
                _ => false,
            };
            if is_space_up {
                break;
            }
            let is_space_down = match &q.action {
                Action::Key { ev, repeat: false, .. } => {
                    ev.mods == crate::Mods::default() && matches!(&ev.key, crate::Key::Text(t) if t == " ")
                }
                Action::Physical(crate::PhysicalInput::Key { pressed: true, repeat: false, .. }, fb, _) => {
                    fb.as_ref().and_then(|f| f.key()).is_some_and(|ev| {
                        ev.mods == crate::Mods::default() && matches!(&ev.key, crate::Key::Text(t) if t == " ")
                    })
                }
                _ => false,
            };
            if is_space_down {
                q.space_suppressed = true;
            }
        }
    }
    /// Captures `(mods, key_modifier_state)` on every queued action that has not yet been
    /// stamped, preserving arrival-time modifier state ahead of a subsequent transition.
    #[doc(hidden)] pub fn snapshot_modifiers(
        &mut self,
        mods: crate::Mods,
        key_modifier_state: crate::KeyModifierState,
    ) {
        let snap = ModifiersSnapshot {
            mods,
            key_modifier_state,
        };
        for q in &mut self.items {
            q.mods_snapshot.get_or_insert(snap);
        }
    }
    /// A stationary pointer was re-hit after layout; no pointer event asked for that hover.
    #[doc(hidden)] pub fn observe_since(&mut self, start: usize) {
        for q in &mut self.items[start..] {
            q.input = false;
        }
    }
    /// Queues an action again with its own stamp.
    #[doc(hidden)] pub fn push_queued(&mut self, queued: Queued) {
        self.items.push(queued);
    }
    /// Puts `queued` ahead of everything queued.
    #[doc(hidden)] pub fn prepend(&mut self, queued: Vec<Queued>) {
        let added = queued.len();
        self.items.splice(0..0, queued);
        self.paste_resolved_len = self
            .paste_resolved_len
            .saturating_add(added)
            .min(self.items.len());
    }
    /// Splices resolved paste replies and their buffered keystrokes ahead of later queued actions
    /// while preserving strict FIFO order across multiple paste replies in the same turn.
    #[doc(hidden)] pub fn insert_paste_resolved(&mut self, queued: Vec<Queued>) {
        if queued.is_empty() {
            return;
        }
        let at = self.paste_resolved_len.min(self.items.len());
        let added = queued.len();
        self.items.splice(at..at, queued);
        self.paste_resolved_len = at + added;
    }
    /// Converts this queue into a `VecDeque` without copying elements.
    #[doc(hidden)] pub fn into_deque(self) -> std::collections::VecDeque<Queued> {
        std::collections::VecDeque::from(self.items)
    }
    #[inline] #[doc(hidden)] pub fn capacity(&self) -> usize { self.items.capacity() }
    #[inline] #[doc(hidden)] pub fn from_empty_vec(mut items: Vec<Queued>) -> Self { items.clear(); Self { items, paste_resolved_len: 0 } }
    #[inline] #[doc(hidden)] pub fn into_vec(self) -> Vec<Queued> { self.items }
    #[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub fn items_ptr(&self) -> *const Queued { self.items.as_ptr() }
    #[doc(hidden)] pub fn iter(
        &self,
    ) -> impl DoubleEndedIterator<Item = &Action> + ExactSizeIterator {
        self.items.iter().map(|q| &q.action)
    }
    #[doc(hidden)] pub fn last_mut(&mut self) -> Option<&mut Action> {
        self.items.last_mut().map(|q| &mut q.action)
    }
    #[doc(hidden)] pub fn last_queued_mut(&mut self) -> Option<&mut Queued> {
        self.items.last_mut()
    }
    /// Whether any of them is the user's input, as the commit's `INPUT` cause counts it: a host
    /// (or headless `Runtime`) may dispatch input without an arrival timestamp.
    #[doc(hidden)] pub fn has_input(&self) -> bool {
        self.items.iter().any(|q| q.input)
    }
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.items.len()
    }
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    #[doc(hidden)] pub fn retain(&mut self, mut keep: impl FnMut(&Action) -> bool) {
        self.items.retain(|q| keep(&q.action));
        self.paste_resolved_len = self.paste_resolved_len.min(self.items.len());
    }
    #[doc(hidden)] pub fn retain_mut(&mut self, mut keep: impl FnMut(&mut Action) -> bool) {
        self.items.retain_mut(|q| keep(&mut q.action));
        self.paste_resolved_len = self.paste_resolved_len.min(self.items.len());
    }
    #[doc(hidden)] pub fn retain_queued(&mut self, keep: impl FnMut(&Queued) -> bool) {
        self.items.retain(keep);
        self.paste_resolved_len = self.paste_resolved_len.min(self.items.len());
    }
    #[doc(hidden)] pub fn remove(&mut self, index: usize) -> Action {
        self.remove_queued(index).action
    }
    #[doc(hidden)] pub fn remove_queued(&mut self, index: usize) -> Queued {
        if index < self.paste_resolved_len {
            self.paste_resolved_len -= 1;
        }
        self.items.remove(index)
    }
    #[doc(hidden)] pub fn split_off(&mut self, at: usize) -> Vec<Queued> {
        self.paste_resolved_len = self.paste_resolved_len.min(at);
        self.items.split_off(at)
    }

    /// Updates pending `Action::PressingChange` entries whose held press shifted paths during a commit.
    #[doc(hidden)] pub fn rebind_pressing_change(&mut self, id: u64, next: &types::NodePath) {
        for q in &mut self.items {
            if let Action::PressingChange(path, _, qid) = &mut q.action
                && *qid == id
            {
                *path = next.clone();
            }
        }
    }

    /// Records a same-frame middle-button release on the latest pending `Gesture::Button` so
    /// deferred autoscroll fallback sees the release point if every `on_button` handler declines.
    #[doc(hidden)] pub fn note_middle_button_up(&mut self, x: f32, y: f32) {
        for q in self.items.iter_mut().rev() {
            if let Action::Gesture(
                _,
                gesture_dispatch::Gesture::Button {
                    button: crate::PointerButton::Middle,
                    released,
                    ..
                },
            ) = &mut q.action
                && released.is_none()
            {
                *released = Some((x, y));
                return;
            }
        }
    }
}

impl Extend<Action> for ActionQueue {
    fn extend<I: IntoIterator<Item = Action>>(&mut self, actions: I) {
        for action in actions {
            self.push(action);
        }
    }
}

impl Extend<Queued> for ActionQueue {
    fn extend<I: IntoIterator<Item = Queued>>(&mut self, queued: I) {
        self.items.extend(queued);
    }
}

impl FromIterator<Queued> for ActionQueue {
    fn from_iter<I: IntoIterator<Item = Queued>>(queued: I) -> Self {
        Self {
            items: queued.into_iter().collect(),
            paste_resolved_len: 0,
        }
    }
}

impl IntoIterator for ActionQueue {
    type Item = Queued;
    type IntoIter = std::vec::IntoIter<Queued>;
    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter()
    }
}

/// The handler an event goes to, when its `Tx::live_only` can keep the event from committing.
/// Events Rune does its own work for (focus, editing, pastes, file drops) always commit.
#[allow(dead_code)]
#[doc(hidden)] pub fn live_only_handler(action: &Action) -> Option<&'static str> {
    live_only_handler_for(action, false)
}

/// Like [`live_only_handler`], additionally returning `Some("on_ime")` when `app_ime` marks an
/// IME action as targeting [`App::on_ime`](crate::App::on_ime) rather than a focused text field.
#[doc(hidden)] pub fn live_only_handler_for(action: &Action, app_ime: bool) -> Option<&'static str> {
    Some(match action {
        Action::WindowFocus(_) => "on_window_focus",
        Action::AnimComplete { .. } => "on_anim_complete",
        Action::DrawnLayout(..) => "on_drawn_layout_tx",
        Action::Visible(..) => "on_visible",
        Action::Intersection(..) => "on_intersection",
        Action::Layout(..) => "on_layout_tx",
        Action::ScreenLayout(..) => "on_screen_layout",
        Action::PointerMove(..) => "on_pointer_move_local",
        Action::PointerLockMotion(..) => "pointer_lock",
        Action::Hover(_) => "on_hover",
        Action::HoverChange(..) => "on_hover_change",
        Action::PressingChange(..) => "on_pressing_change",
        Action::SelectionChange(..) => "on_selection_change",
        Action::Press(..) => "on_press",
        Action::DoublePress(..) => "on_double_press",
        Action::MiddlePress(..) => "on_middle_press",
        Action::ModifiedPress(..) => "on_press_with",
        Action::AnyPress(..) => "on_any_press",
        Action::Link(..) => "on_link",
        Action::LinkSecondary(..) => "on_link_secondary",
        Action::LinkHover(..) => "on_link_hover",
        Action::TextHoverOffset(..) => "on_hover_offset",
        Action::SecondaryPress(..) => "on_secondary_press",
        Action::Drag(..) | Action::DragRepeat(..) => "on_drag",
        Action::DragStart(_) => "on_drag_start",
        Action::DragEnd(..) => "on_drag_end",
        Action::LongPress(..) => "on_long_press",
        Action::LongPressDrag(..) => "on_long_press_drag",
        Action::EdgeDrag(..) => "on_edge_drag",
        Action::Key { .. }
        | Action::Keymap(crate::runtime::input::keymap::KeymapAction::Replay { .. }) => "on_key",
        Action::Keymap(crate::runtime::input::keymap::KeymapAction::Dispatch(_)) => "on_action",
        Action::KeyUp(_) => "on_key_up",
        Action::Wheel(_)
        | Action::WheelRepost(_)
        | Action::Gesture(_, gesture_dispatch::Gesture::TouchWheel(_)) => "on_wheel",
        Action::Gesture(_, gesture_dispatch::Gesture::Magnify(_)) => "on_magnify",
        Action::Gesture(_, gesture_dispatch::Gesture::Rotate(_)) => "on_rotate",
        Action::Gesture(_, gesture_dispatch::Gesture::SmartMagnify(..)) => "on_smart_magnify",
        Action::Gesture(_, gesture_dispatch::Gesture::Button { .. }) => "on_button",
        Action::Touch(..) => "on_touch",
        Action::GestureArena(..) => "on_gesture_arena",
        Action::A11y(_, crate::runtime::semantic::A11yAct::Delegate(_)) => "on_a11y_action",
        Action::A11y(_, crate::runtime::semantic::A11yAct::DelegateText(_)) => "on_a11y_text_action",
        Action::A11y(_, crate::runtime::semantic::A11yAct::CustomAction(_)) => "a11y_action",
        Action::AppDrag(ev)
            if matches!(
                **ev,
                app_drag::AppDragAction::HoverMove { .. } | app_drag::AppDragAction::HoverLeave
            ) =>
        {
            "on_payload_hover"
        }
        Action::Ime(_) | Action::FinishIme { .. } if app_ime => "on_ime",
        Action::KeyboardEdit {
            target: app_ime::KeyboardTarget::App { .. },
            edit: app_ime::KeyboardEdit::Ime(_) | app_ime::KeyboardEdit::FinishComposition,
        }
        | Action::KeyboardClosed(app_ime::KeyboardTarget::App { .. }) => "on_ime",
        _ => return None,
    })
}

#[doc(hidden)] pub fn action_path(action: &Action) -> Option<&str> {
    match action {
        Action::PointerMove(path, _)
        | Action::PointerLockMotion(path, _)
        | Action::DrawnLayout(path, ..)
        | Action::Layout(path, _)
        | Action::ScreenLayout(path, _)
        | Action::Hover(path)
        | Action::HoverChange(path, _)
        | Action::LinkHover(path, ..)
        | Action::TextHoverOffset(path, ..)
        | Action::Visible(path, _)
        | Action::Intersection(path, _)
        | Action::PressingChange(path, ..)
        | Action::Drag(path, ..)
        | Action::DragRepeat(path, ..)
        | Action::DragStart(path)
        | Action::DragEnd(path, _)
        | Action::LongPress(path, _)
        | Action::LongPressDrag(path, _)
        | Action::EdgeDrag(path, _)
        | Action::AnyPress(path, ..)
        | Action::SelectionChange(path, _) => Some(path.as_str()),
        Action::Press(path, ..)
        | Action::DoublePress(path, ..)
        | Action::MiddlePress(path, ..)
        | Action::ModifiedPress(path, ..)
        | Action::Link(path, ..)
        | Action::LinkSecondary(path, ..)
        | Action::SecondaryPress(path, ..) => Some(path),
        Action::Wheel(w) => w
            .chain
            .as_deref()
            .and_then(|c| c.first())
            .map(types::NodePath::as_str),
        Action::Gesture(chain, _) => chain.first().map(types::NodePath::as_str),
        Action::AnimComplete { path, .. } => path.as_deref(),
        Action::Touch(ev) => ev.path(),
        Action::GestureArena(ev) => Some(&ev.path),
        _ => None,
    }
}

/// The handler an action runs, for the stall warning.
#[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
#[doc(hidden)] pub fn handler_name(action: &Action) -> &'static str {
    handler_name_for(action, false)
}

/// Like [`handler_name`], additionally naming [`App::on_ime`](crate::App::on_ime) when `app_ime`
/// marks an IME action as targeting the app rather than a focused text field.
#[cfg_attr(not(any(debug_assertions, any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub fn handler_name_for(action: &Action, app_ime: bool) -> &'static str {
    live_only_handler_for(action, app_ime).unwrap_or(match action {
        Action::Physical(..) => "on_key",
        Action::FocusControl(_) | Action::HoverFocus(_) | Action::Focus(..) | Action::Blur | Action::HostBlur(_) => {
            "a focus change"
        }
        Action::Dismiss(_) | Action::ScrimWheelDismiss(_) => "a modal's dismiss",
        Action::SecondaryRepost { .. } => "a modal's secondary repost",
        Action::AtBottom(..) => "on_at_bottom",
        Action::ScrollSnap(..) => "on_scroll_snap",
        Action::GrowthSettled(..) => "on_growth_settled",
        Action::FarFromBottom(..) => "on_far_from_bottom",
        Action::NearTop(..) => "on_near_top",
        Action::VisibleRows(..) => "on_visible_rows",
        Action::FullyVisibleRows(..) => "on_fully_visible_rows",
        Action::VisibleRowsDetail(..) => "on_visible_rows_detail",
        Action::Files(_) => "on_drop_files",
        Action::AppDrag(_) => "on_payload_drop",
        Action::Ime(_)
        | Action::EditCommands(_)
        | Action::FinishIme { .. }
        | Action::KeyboardEdit { .. }
        | Action::KeyboardClosed(_) => "a text input's edit",
        Action::Paste(..) => "on_paste",
        Action::ClipboardRead(..) => "a `read_clipboard` callback",
        Action::PrimarySelectionRead(..) => "a `read_primary_selection` callback",
        Action::ClipboardFormats(..) => "a `clipboard_formats` callback",
        Action::ClipboardFormatRead(..) => "a `read_clipboard_format` callback",
        Action::CopyImageDone(..) => "a `copy_image_then` callback",
        Action::FileDialog(..) => "a file dialog callback",
        Action::Shared(..) => "a `share` callback",
        Action::UserPresence(..) => "a `request_user_presence` callback",
        Action::UrlOpened(..) => "an `open_url_then` callback",
        Action::OpenWithDone(..) => "an `open_paths_with` callback",
        Action::Trashed(..) => "a `trash_paths` callback",
        Action::FrameCaptured(..) => "a `capture_frame` callback",
        Action::AfterPresented(..) => "an `after_presented` callback",
        Action::FrameLanded(_) => "an `on_frame_landed` callback",
        Action::SubtreeCapture(..) => "a `capture_subtree` callback",
        Action::FieldMenu(..) => "a field menu",
        Action::HandleDrag(..) => "a selection handle drag",
        Action::TextDrag(..) => "a text selection drag",
        Action::A11y(..) => "an accessibility action",
        Action::WindowFocus(_)
        | Action::DrawnLayout(..)
        | Action::Visible(..)
        | Action::Intersection(..)
        | Action::Layout(..)
        | Action::ScreenLayout(..)
        | Action::PointerMove(..)
        | Action::PointerLockMotion(..)
        | Action::Hover(_)
        | Action::HoverChange(..)
        | Action::PressingChange(..)
        | Action::SelectionChange(..)
        | Action::Press(..)
        | Action::DoublePress(..)
        | Action::MiddlePress(..)
        | Action::ModifiedPress(..)
        | Action::AnimComplete { .. }
        | Action::AnyPress(..)
        | Action::Link(..)
        | Action::LinkSecondary(..)
        | Action::LinkHover(..)
        | Action::TextHoverOffset(..)
        | Action::SecondaryPress(..)
        | Action::Drag(..)
        | Action::DragRepeat(..)
        | Action::DragStart(_)
        | Action::DragEnd(..)
        | Action::LongPress(..)
        | Action::LongPressDrag(..)
        | Action::EdgeDrag(..)
        | Action::Key { .. }
        | Action::KeyUp(_)
        | Action::Keymap(_)
        | Action::Wheel(_)
        | Action::WheelRepost(_)
        | Action::Gesture(..)
        | Action::Touch(..)
        | Action::GestureArena(..) => "a handler",
    })
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn stall_path(action: &Action) -> Option<&str> {
    match action {
        Action::AtBottom(path, _)
        | Action::FarFromBottom(path, _)
        | Action::NearTop(path, _)
        | Action::VisibleRows(path, _)
        | Action::FullyVisibleRows(path, _)
        | Action::VisibleRowsDetail(path, _)
        | Action::Layout(path, _)
        | Action::ScreenLayout(path, _)
        | Action::ScrimWheelDismiss(path)
        | Action::ScrollSnap(path, _)
        | Action::GrowthSettled(path) => Some(path.as_str()),
        Action::Dismiss(path)
        | Action::Focus(path, ..)
        | Action::FocusControl(path) => Some(path),
        _ => action_path(action),
    }
}

#[doc(hidden)] pub fn merge(tx: &mut Tx, mut one: Tx) {
    if let Some(one) = one.cold.take() {
        tx.cold_mut().merge(*one);
    }
    tx.wakes.extend(one.wakes);
    tx.request_poll |= one.request_poll;
    tx.blur |= one.blur;
    tx.commit = tx.commit.merge(one.commit);
    tx.follow_edge |= one.follow_edge;
    tx.asked_motion |= one.asked_motion;
    tx.motion = one.motion.or(tx.motion);
    tx.color_motion = one.color_motion.or(tx.color_motion);
    if one.pointer_mode_set.is_some() {
        tx.pointer_mode_set = one.pointer_mode_set;
    }
}

/// Slots the ends hosts reported since the last frame into this frame's actions. One OS drag
/// runs at a time and hosts report ends in order, so each belongs to the oldest open drag: it
/// runs before any later drag's start, and after its own start when both are queued.
#[doc(hidden)] pub fn order_drag_ends(
    queue: ActionQueue,
    ended: Vec<(String, crate::DragOutcome)>,
    open: &mut usize,
) -> ActionQueue {
    if ended.is_empty() {
        for a in queue.iter() { match a { Action::DragStart(_) => *open += 1, Action::DragEnd(..) => *open = open.saturating_sub(1), _ => {} } }
        return ActionQueue { items: queue.items, paste_resolved_len: 0 };
    }
    let mut ended = ended.into_iter().map(|(path, outcome)| Queued {
        action: Action::DragEnd(path.into(), outcome),
        at: None,
        input: true,
        space_suppressed: false,
        press_activation: None,
        a11y_fence: None,
        mods_snapshot: None,
    });
    let mut out = Vec::with_capacity(queue.len() + ended.len());
    for queued in queue {
        match &queued.action {
            Action::DragStart(_) => {
                while *open > 0
                    && let Some(end) = ended.next()
                {
                    out.push(end);
                    *open -= 1;
                }
                *open += 1;
            }
            Action::DragEnd(..) => *open = open.saturating_sub(1),
            _ => {}
        }
        out.push(queued);
    }
    for end in ended {
        *open = open.saturating_sub(1);
        out.push(end);
    }
    ActionQueue {
        items: out,
        paste_resolved_len: 0,
    }
}
