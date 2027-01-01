//! Queued actions, drag-end ordering, and transaction merging.

use super::*;
use crate::time::Instant;

#[doc(hidden)] pub use super::meta::{
    action_path, handler_name, handler_name_for, live_only_handler, live_only_handler_for,
};
#[cfg(debug_assertions)]
#[doc(hidden)] pub use super::meta::stall_path;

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
            | Action::LayoutBounds(p, ..)
            | Action::DrawnLayout(p, ..)
            | Action::Visible(p, _) | Action::VisibleGone(p, _)
            | Action::Intersection(p, _)
            | Action::Hover(p)
            | Action::HoverChange(p, _)
            | Action::LinkHover(p, ..)
            | Action::TextHoverOffset(p, ..)
            | Action::ScrimWheelDismiss(p)
            | Action::Drag(p, ..)
            | Action::DragRepeat(p, ..)
            | Action::DragStart(p)
            | Action::DragAction(p, _)
            | Action::DragEnd(p, _)
            | Action::LongPress(p, ..)
            | Action::LongPressDrag(p, _)
            | Action::EdgeDrag(p, _)
            | Action::ScrollSnap(p, _)
            | Action::GrowthSettled(p)
            | Action::AnimComplete { path: Some(p), .. }
            | Action::SequenceEnd(p, _)
            | Action::AnyPress(p, ..)
            | Action::PressWithin(p, ..)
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
            | Action::LayoutBounds(..)
            | Action::DrawnLayout(..)
            | Action::Visible(..) | Action::VisibleGone(..)
            | Action::Intersection(..)
            | Action::VisibleRows(..)
            | Action::FullyVisibleRows(..)
            | Action::VisibleRowsDetail(..)
            | Action::AtBottom(..)
            | Action::ScrollSnap(..)
            | Action::GrowthSettled(..)
            | Action::AnimComplete { .. }
            | Action::SequenceEnd(..)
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
            | Action::DropFormatRead(..)
            | Action::CopyImageDone(..)
            | Action::Shared(..)
            | Action::AuthSession(..)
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
            | Action::PressWithin(..)
            | Action::Link(..)
            | Action::LinkSecondary(..)
            | Action::LinkHover(..)
            | Action::TextHoverOffset(..)
            | Action::SecondaryPress(..)
            | Action::PrimaryRepost(_)
            | Action::SecondaryRepost { .. }
            | Action::Drag(..)
            | Action::DragRepeat(..)
            | Action::DragStart(_)
            | Action::DragAction(..)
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
            | Action::Payment(..)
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
    /// Attaches a same-frame primary release position to the most recent pending
    /// [`Action::PrimaryRepost`] that has not yet seen its release.
    #[doc(hidden)] pub fn attach_primary_repost_up(&mut self, up: (f32, f32)) -> bool {
        for q in self.items.iter_mut().rev() {
            if let Action::PrimaryRepost(repost) = &mut q.action {
                if repost.up.is_none() {
                    repost.up = Some(up);
                    return true;
                }
                break;
            }
        }
        false
    }
    /// Marks only an outstanding (not yet followed by its matching key-up) queued Space or Enter
    /// key-down as superseded by a subsequent pointer or touch press, preserving any
    /// already-completed down/up pair queued ahead of an independent click in the same frame.
    #[doc(hidden)] pub fn suppress_queued_space(&mut self) {
        let (mut space_done, mut enter_done) = (false, false);
        for q in self.items.iter_mut().rev() {
            match &q.action {
                Action::Physical(crate::PhysicalInput::FocusLost, _, _) => break,
                Action::KeyUp(ev) => {
                    if matches!(&ev.key, crate::Key::Text(t) if t == " ") { space_done = true; }
                    if ev.key == crate::Key::Enter { enter_done = true; }
                }
                Action::Physical(crate::PhysicalInput::Key { key, pressed: false, .. }, fb, _) => {
                    let lk = fb.as_ref().and_then(|f| f.key()).map(|ev| &ev.key);
                    if *key == crate::PhysicalKeyCode::Space || matches!(lk, Some(crate::Key::Text(t)) if t == " ") {
                        space_done = true;
                    }
                    if matches!(*key, crate::PhysicalKeyCode::Enter | crate::PhysicalKeyCode::NumpadEnter)
                        || matches!(lk, Some(crate::Key::Enter))
                    {
                        enter_done = true;
                    }
                }
                Action::Key { ev, repeat: false, .. } if ev.mods == crate::Mods::default() => {
                    if (!space_done && matches!(&ev.key, crate::Key::Text(t) if t == " "))
                        || (!enter_done && ev.key == crate::Key::Enter)
                    {
                        q.space_suppressed = true;
                    }
                }
                Action::Physical(crate::PhysicalInput::Key { pressed: true, repeat: false, .. }, fb, _) => {
                    if let Some(ev) = fb.as_ref().and_then(|f| f.key()).filter(|ev| ev.mods == crate::Mods::default())
                        && ((!space_done && matches!(&ev.key, crate::Key::Text(t) if t == " "))
                            || (!enter_done && ev.key == crate::Key::Enter))
                    {
                        q.space_suppressed = true;
                    }
                }
                _ => {}
            }
            if space_done && enter_done {
                break;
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
    #[inline] #[doc(hidden)] pub fn from_vec(items: Vec<Queued>) -> Self { Self { items, paste_resolved_len: 0 } }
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

#[doc(hidden)] pub fn merge(tx: &mut Tx, mut one: Tx) {
    if let Some(one) = one.cold.take()
        && (tx.cold.is_some() || one.trace.is_some() || !one.is_clean_for_text_coalesce())
    {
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
