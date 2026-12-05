//! Explicit state machine (`rune::machine::Effects`) driving [`SortableList`](super::SortableList):
//! `Idle -> Pressed -> PointerDragging -> Idle` for pointer drags with edge auto-scroll, and
//! `Idle -> KeyboardLifted -> Idle` (plus direct `Alt+Arrow` / assistive-action steps) with live
//! screen-reader announcements.

use std::time::Duration;

use rune::machine::Effects;

use super::announce::{
    format_cancel_announcement, format_direct_move_announcement, format_drop_announcement,
    format_kept_announcement, format_lift_announcement, format_move_preview_announcement,
};
use super::auto_scroll::{AutoScrollConfig, MAX_AUTO_SCROLL_DT, can_auto_scroll, compute_auto_scroll};
use super::labels::LabelsFn;
use super::layout::{
    KeyboardStep, ResolvedDragTarget, SortableLayout, find_item_rect, is_multi_move_noop,
    multi_gap_to_destination_index, resolve_drag_target_with_drop_onto, reveal_for_target,
    step_keyboard_target,
};

/// Points the pointer travels before a press on a sortable item becomes a drag.
const SLOP: f32 = 4.0;

/// How keyboard reordering behaves on focused items.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SortableKeyboardMode {
    /// `Space`/`Enter` enters lift-move-drop mode (`ArrowUp`/`ArrowDown`/`Home`/`End` to move,
    /// `Enter`/`Space` to drop, `Escape` to cancel), `Alt+ArrowUp`/`Alt+ArrowDown` moves
    /// immediately by one slot, and AccessKit exposes `"Move up"` / `"Move down"` custom actions.
    #[default]
    Standard,
    /// Leaves bare `Space`/`Enter` untouched for item activation; `Alt+ArrowUp`/`Alt+ArrowDown`
    /// and AccessKit `"Move up"` / `"Move down"` actions reorder items directly.
    AltArrowsOnly,
    /// Disables keyboard reordering (pointer drag only).
    Disabled,
}

/// A committed reorder within one list/group or across two groups.
///
/// `to_index` is the post-removal destination index in `to_group`, matching:
/// `let item = from.remove(mv.from_index); to.insert(mv.to_index, item);`
/// for both same-group and cross-group moves (including `to_index == 0` into an empty group and
/// `to_index == to.len()` when appending via a group header).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SortableMove {
    pub item_id: String,
    pub from_group: Option<String>,
    pub from_index: usize,
    pub to_group: Option<String>,
    pub to_index: usize,
}

impl SortableMove {
    /// Returns `true` when source and destination are identical.
    pub fn is_noop(&self) -> bool {
        self.from_group == self.to_group && self.from_index == self.to_index
    }
}

/// A committed single- or multi-item reorder within one list/group or across groups.
///
/// `item_ids` lists every moved item in its original list order. `to_index` is the
/// **post-group-removal** destination index in `to_group`: remove every id in `item_ids` from
/// its source group first, then splice them in order starting at `to_index`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct SortableMultiMove {
    /// Moved item ids in original list order.
    pub item_ids: Vec<String>,
    /// Target group id (`None` in a flat, ungrouped list).
    pub to_group: Option<String>,
    /// Post-group-removal destination index in `to_group`.
    pub to_index: usize,
}

/// A committed single- or multi-item pointer drop onto another item (for nesting or creating a new
/// group).
///
/// `item_ids` lists every dropped item in its original list order.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct SortableDropOnto {
    /// Dropped item ids in original list order.
    pub item_ids: Vec<String>,
    /// Id of the target item dropped onto.
    pub target_id: String,
    /// Group id containing `target_id` (`None` in a flat, ungrouped list).
    pub target_group: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DropOntoTarget {
    target_id: String,
    target_group: Option<String>,
}

/// High-level commit produced when a pointer drag finishes.
pub(crate) enum PointerCommit {
    None,
    Move(SortableMultiMove),
    DropOnto(SortableDropOnto),
}

/// Where an active pointer drag or keyboard lift will land if dropped now.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SortableTarget {
    /// Target group id (`None` in a flat, ungrouped list).
    pub group: Option<String>,
    /// Post-removal destination index in `group`.
    pub index: usize,
    /// Visual insertion gap in the current (pre-removal) layout of `group` (`0..=group_len`).
    pub gap: usize,
    /// `true` when targeting a group header (which appends to that group on drop).
    pub on_header: bool,
}

/// Which element a scroll-into-view effect asks to reveal.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SortableReveal {
    Item(String),
    Group(String),
}

/// Tracks lost pointer releases while an item is held (`Pressed` or `PointerDragging`), mirroring
/// `crate::grip::Grip`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ReleaseGuard {
    heard: Option<[f32; 2]>,
    unheard: Option<[f32; 2]>,
}

impl ReleaseGuard {
    fn new(at: [f32; 2]) -> Self {
        Self { heard: Some(at), unheard: None }
    }

    fn drag_heard(&mut self, at: [f32; 2]) {
        self.heard = Some(at);
        self.unheard = None;
    }

    /// Returns `true` when a second distinct pointer move went unheard by the drag handler,
    /// proving the release was lost.
    fn observe(&mut self, at: [f32; 2]) -> bool {
        if self.heard == Some(at) {
            return false;
        }
        match self.unheard {
            Some(prev) if prev != at => true,
            _ => {
                self.unheard = Some(at);
                false
            }
        }
    }
}

/// Active phase of a [`SortableState`] machine. Each variant holds only the data valid in it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum SortablePhase {
    #[default]
    Idle,
    /// The primary button went down on an item and has not yet travelled past the drag slop.
    Pressed {
        item_id: String,
        item_label: String,
        from_group: Option<String>,
        from_index: usize,
        start_point: [f32; 2],
        grab_offset: [f32; 2],
    },
    /// Active pointer drag.
    PointerDragging {
        item_id: String,
        item_label: String,
        from_group: Option<String>,
        from_index: usize,
        start_point: [f32; 2],
        pointer: [f32; 2],
        grab_offset: [f32; 2],
        target: Option<SortableTarget>,
    },
    /// Active keyboard lift-move-drop session.
    KeyboardLifted {
        item_id: String,
        item_label: String,
        from_group: Option<String>,
        from_index: usize,
        target: SortableTarget,
    },
}

/// Inputs fed into [`SortableState::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum SortableEvent {
    PointerDown {
        item_id: String,
        item_label: String,
        group: Option<String>,
        index: usize,
        point: [f32; 2],
        grab_offset: [f32; 2],
    },
    PointerMove {
        point: [f32; 2],
        /// Seconds elapsed for edge auto-scroll (`0.0` skips scrolling while still arming the
        /// next repeat frame when inside an edge zone).
        dt_secs: f32,
        /// `true` when triggered by `Tx::drag_repeat_after` while the pointer is held still.
        repeat: bool,
    },
    PointerUp {
        cancelled: bool,
    },
    /// Pointer move observed by any item while held, for lost-release recovery.
    ObservePointer {
        point: [f32; 2],
    },
    /// Enter keyboard lift-move-drop mode for the focused item.
    KeyboardLift {
        item_id: String,
        item_label: String,
        group: Option<String>,
        index: usize,
    },
    /// Move the keyboard-lifted target slot (`ArrowUp`/`ArrowDown`/`Home`/`End`).
    KeyboardStep(KeyboardStep),
    /// Immediately move an item one step (`Alt+ArrowUp`/`Alt+ArrowDown` or AccessKit action).
    KeyboardDirectMove {
        item_id: String,
        item_label: String,
        group: Option<String>,
        index: usize,
        step: KeyboardStep,
    },
    /// Commit a keyboard-lifted reorder (`Enter`/`Space`).
    KeyboardCommit,
    /// Cancel any active pointer drag or keyboard lift (`Escape`, blur, or programmatic cancel).
    Cancel,
}

/// Side effects requested by [`SortableState::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum SortableEffect {
    /// Apply this move to the app's data model.
    Commit(SortableMove),
    /// Scroll the enclosing viewport instantly to vertical offset `y`.
    ScrollTo(f32),
    /// Schedule the next drag-repeat tick for smooth edge auto-scroll.
    DragRepeatAfter(Duration),
    /// Reveal an item or group during/after keyboard reordering.
    ScrollIntoView(SortableReveal),
    /// Keep keyboard focus on the moved item (`item_id`).
    Focus(String),
    /// Live ARIA announcement text (`Tx::announce(..., LiveRegion::Polite)`).
    Announce(String),
}

/// App-owned sortable list state (`SortableState::new()`), driven by an explicit state machine.
#[derive(Clone, Debug, PartialEq)]
pub struct SortableState {
    phase: SortablePhase,
    guard: ReleaseGuard,
    auto_scroll: AutoScrollConfig,
    cancel_x: Option<f32>,
    last_announcement: Option<String>,
    start_scroll_offset: f32,
    current_scroll_offset: f32,
    dragged_rect: Option<[f32; 4]>,
    auto_scroll_clock: Option<f64>,
    dragged_ids: Vec<String>,
    target_noop: bool,
    drop_onto: Option<DropOntoTarget>,
}

impl Default for SortableState {
    fn default() -> Self {
        Self::new()
    }
}

impl SortableState {
    /// Creates an idle [`SortableState`] with default display-frame-paced edge auto-scroll.
    pub fn new() -> Self {
        Self {
            phase: SortablePhase::Idle,
            guard: ReleaseGuard::default(),
            auto_scroll: AutoScrollConfig::default(),
            cancel_x: None,
            last_announcement: None,
            start_scroll_offset: 0.0,
            current_scroll_offset: 0.0,
            dragged_rect: None,
            auto_scroll_clock: None,
            dragged_ids: Vec::new(),
            target_noop: false,
            drop_onto: None,
        }
    }

    /// Configures edge auto-scroll during pointer drags.
    pub fn auto_scroll(mut self, config: AutoScrollConfig) -> Self {
        self.auto_scroll = config;
        self
    }

    /// Cancels a pointer drop while the pointer is farther than `max_dx` points horizontally from
    /// where the press began. Negative values clamp to `0.0`.
    pub fn cancel_outside_x(mut self, max_dx: f32) -> Self {
        self.cancel_x = Some(if max_dx.is_finite() { max_dx.max(0.0) } else { 0.0 });
        self
    }

    /// Current auto-scroll configuration.
    pub fn auto_scroll_config(&self) -> &AutoScrollConfig {
        &self.auto_scroll
    }

    /// Current state-machine phase.
    pub fn phase(&self) -> &SortablePhase {
        &self.phase
    }

    /// Whether a pointer drag or keyboard lift is currently active.
    pub fn is_active(&self) -> bool {
        matches!(self.phase, SortablePhase::PointerDragging { .. } | SortablePhase::KeyboardLifted { .. })
    }

    /// Whether a pointer button is currently held (`Pressed` or `PointerDragging`).
    pub fn is_held(&self) -> bool {
        matches!(self.phase, SortablePhase::Pressed { .. } | SortablePhase::PointerDragging { .. })
    }

    /// The id of the item currently being dragged or keyboard-lifted, if any.
    pub fn dragging_id(&self) -> Option<&str> {
        match &self.phase {
            SortablePhase::PointerDragging { item_id, .. }
            | SortablePhase::KeyboardLifted { item_id, .. } => Some(item_id),
            SortablePhase::Idle | SortablePhase::Pressed { .. } => None,
        }
    }

    /// Ordered ids of all items currently being dragged or keyboard-lifted.
    ///
    /// Empty while idle or before a pointer press crosses drag slop. During a single-item drag or
    /// keyboard lift this contains one id matching [`Self::dragging_id`]; during a multi-item
    /// pointer drag it lists every carried item in list order.
    pub fn dragging_ids(&self) -> &[String] {
        match &self.phase {
            SortablePhase::PointerDragging { item_id, .. }
            | SortablePhase::KeyboardLifted { item_id, .. } => {
                if self.dragged_ids.is_empty() {
                    std::slice::from_ref(item_id)
                } else {
                    &self.dragged_ids
                }
            }
            SortablePhase::Idle | SortablePhase::Pressed { .. } => &[],
        }
    }

    pub(crate) fn is_dragging(&self, id: &str) -> bool {
        self.dragging_ids().iter().any(|d| d == id)
    }

    pub(crate) fn is_target_noop(&self) -> bool {
        match &self.phase {
            SortablePhase::PointerDragging { target: Some(_), .. }
            | SortablePhase::KeyboardLifted { .. } => self.target_noop,
            _ => true,
        }
    }

    /// Attaches the ordered selection carried by the current [`SortablePhase::Pressed`] item.
    pub(crate) fn set_pressed_drag_ids(&mut self, ids: &[String]) {
        if let SortablePhase::Pressed { item_id, .. } = &self.phase
            && ids.len() > 1
            && ids.iter().any(|id| id == item_id)
        {
            self.dragged_ids = ids.to_vec();
        }
    }

    /// The id of the item currently lifted via keyboard mode, if any.
    pub fn keyboard_lifted_id(&self) -> Option<&str> {
        match &self.phase {
            SortablePhase::KeyboardLifted { item_id, .. } => Some(item_id),
            _ => None,
        }
    }

    /// Where the active drag or keyboard lift would land if dropped now.
    ///
    /// Returns `None` while targeting directly onto an item (see [`Self::drop_onto_target`]).
    pub fn target(&self) -> Option<&SortableTarget> {
        match &self.phase {
            SortablePhase::PointerDragging { target, .. } => target.as_ref(),
            SortablePhase::KeyboardLifted { target, .. } => Some(target),
            SortablePhase::Idle | SortablePhase::Pressed { .. } => None,
        }
    }

    /// Id of the item currently targeted for a drop-onto during an active pointer drag, if any.
    ///
    /// Returns `Some(target_id)` while the pointer sits in the middle 50% band of an item with
    /// drop-onto enabled (via [`SortableList::allow_drop_onto`](super::SortableList::allow_drop_onto)
    /// or [`SortableItem::allow_drop_onto`](super::SortableItem::allow_drop_onto)) that is not
    /// itself in [`Self::dragging_ids`]. Mutually exclusive with [`Self::target`]: while this is
    /// `Some`, `target()` is `None`, the insertion bar is hidden, and sibling `Lift` shifts stay
    /// at `0.0`. Always `None` during keyboard reordering.
    pub fn drop_onto_target(&self) -> Option<&str> {
        match &self.phase {
            SortablePhase::PointerDragging { .. } => {
                self.drop_onto.as_ref().map(|d| d.target_id.as_str())
            }
            SortablePhase::Idle
            | SortablePhase::Pressed { .. }
            | SortablePhase::KeyboardLifted { .. } => None,
        }
    }

    pub(crate) fn is_drop_onto_target(&self, group: Option<&str>, item_id: &str) -> bool {
        matches!(self.phase, SortablePhase::PointerDragging { .. })
            && self
                .drop_onto
                .as_ref()
                .is_some_and(|d| d.target_group.as_deref() == group && d.target_id == item_id)
    }

    /// Pointer travel `[dx, dy]` from the press point while pointer-dragging.
    pub fn pointer_delta(&self) -> Option<[f32; 2]> {
        match &self.phase {
            SortablePhase::PointerDragging { start_point, pointer, .. } => {
                Some([pointer[0] - start_point[0], pointer[1] - start_point[1]])
            }
            _ => None,
        }
    }

    /// Measured `[x, y, w, h]` rect of the item being pointer-dragged (as captured when the drag
    /// began), or `None` when not pointer-dragging.
    pub fn dragged_rect(&self) -> Option<[f32; 4]> {
        matches!(self.phase, SortablePhase::PointerDragging { .. }).then_some(self.dragged_rect).flatten()
    }

    /// Vertical offset in points that keeps the lifted item glued to the pointer along the list
    /// axis (including scroll compensation as the viewport auto-scrolls), or `None` when not
    /// pointer-dragging.
    pub fn lift_offset(&self) -> Option<f32> {
        let SortablePhase::PointerDragging { start_point, pointer, .. } = &self.phase else {
            return None;
        };
        let dy = (pointer[1] - start_point[1]) + (self.current_scroll_offset - self.start_scroll_offset);
        Some(if dy.is_finite() { dy } else { 0.0 })
    }

    /// Top-left window position `[x, y]` for the floating ghost copy at the pointer's grab offset,
    /// or `None` when not pointer-dragging.
    pub fn ghost_position(&self) -> Option<[f32; 2]> {
        let SortablePhase::PointerDragging { pointer, grab_offset, .. } = &self.phase else {
            return None;
        };
        let x = pointer[0] - grab_offset[0];
        let y = pointer[1] - grab_offset[1];
        Some([if x.is_finite() { x } else { 0.0 }, if y.is_finite() { y } else { 0.0 }])
    }

    /// Vertical displacement in points for the item at `(group, index)` during a
    /// [`SortableDragPresentation::Lift`](super::SortableDragPresentation::Lift) pointer drag.
    ///
    /// The dragged item itself receives [`Self::lift_offset`]; neighbouring items between the
    /// starting slot and [`Self::target`] shift by the dragged item's height plus `gap` to open
    /// the landing slot cleanly (including for mixed-height items and cross-group drags). Returns
    /// `0.0` when idle, keyboard-lifted, targeting onto an item ([`Self::drop_onto_target`]), or
    /// cancelled outside [`Self::cancel_outside_x`].
    pub fn item_shift(&self, group: Option<&str>, index: usize, gap: f32) -> f32 {
        let SortablePhase::PointerDragging { from_group, from_index, target, .. } = &self.phase
        else {
            return 0.0;
        };
        if group == from_group.as_deref() && index == *from_index {
            return self.lift_offset().unwrap_or(0.0);
        }
        if self.dragged_ids.len() > 1 {
            return 0.0;
        }
        let Some(target) = target else {
            return 0.0;
        };
        let dragged_h = self.dragged_rect.map_or(0.0, |r| r[3]);
        if !dragged_h.is_finite() || dragged_h <= 0.0 {
            return 0.0;
        }
        let pitch = dragged_h + if gap.is_finite() { gap.max(0.0) } else { 0.0 };

        if target.group == *from_group {
            if target.on_header || group != from_group.as_deref() {
                return 0.0;
            }
            if *from_index < target.index && *from_index < index && index <= target.index {
                -pitch
            } else if target.index < *from_index && target.index <= index && index < *from_index {
                pitch
            } else {
                0.0
            }
        } else if group == from_group.as_deref() && index > *from_index {
            -pitch
        } else if !target.on_header && group == target.group.as_deref() && index >= target.index {
            pitch
        } else {
            0.0
        }
    }

    /// The most recent ARIA announcement text emitted by the state machine.
    pub fn announcement(&self) -> Option<&str> {
        self.last_announcement.as_deref()
    }

    /// Cancels any active pointer drag or keyboard lift.
    pub fn cancel(&mut self) -> Effects<SortableEffect> {
        self.step(SortableEvent::Cancel, &SortableLayout::default())
    }

    /// Returns whether `pointer_x` is outside [`Self::cancel_outside_x`] for the active drag.
    pub(crate) fn is_outside_cancel_x(&self, pointer_x: f32) -> bool {
        let Some(max) = self.cancel_x else {
            return false;
        };
        let start_x = match &self.phase {
            SortablePhase::Pressed { start_point, .. }
            | SortablePhase::PointerDragging { start_point, .. } => start_point[0],
            _ => return false,
        };
        (pointer_x - start_x).abs() > max
    }

    /// Computes elapsed seconds since the previous auto-scroll frame sample on `clock_secs`.
    ///
    /// - When `in_edge_zone` is `false`, clears the clock and returns `0.0`.
    /// - On the first sample entering an edge zone (`None -> Some(clock_secs)`), returns `0.0` so
    ///   zero scroll occurs at `dt == 0` while arming the next display frame.
    /// - On subsequent frames (`clock_secs > prev`), advances the clock and returns the elapsed
    ///   delta clamped to `MAX_AUTO_SCROLL_DT.max(interval)`.
    /// - On duplicate same-frame events (`clock_secs <= prev`), returns `0.0` so auto-scroll is
    ///   strictly display-frame paced rather than pointer-event-rate driven.
    pub(crate) fn step_auto_scroll_clock(&mut self, clock_secs: f64, in_edge_zone: bool) -> f32 {
        if !in_edge_zone || !clock_secs.is_finite() {
            self.auto_scroll_clock = None;
            return 0.0;
        }
        match self.auto_scroll_clock {
            None => {
                self.auto_scroll_clock = Some(clock_secs);
                0.0
            }
            Some(prev) => {
                let raw = clock_secs - prev;
                if raw <= 0.0 {
                    return 0.0;
                }
                self.auto_scroll_clock = Some(clock_secs);
                let cap = MAX_AUTO_SCROLL_DT.max(self.auto_scroll.interval.as_secs_f32());
                (raw as f32).clamp(0.0, cap)
            }
        }
    }

    fn reset_drag_tracking(&mut self) {
        self.start_scroll_offset = 0.0;
        self.current_scroll_offset = 0.0;
        self.dragged_rect = None;
        self.auto_scroll_clock = None;
        self.dragged_ids.clear();
        self.target_noop = false;
        self.drop_onto = None;
    }

    /// Advances the state machine by one event against the current measured `layout`, returning
    /// the effects the caller should carry out.
    pub fn step(&mut self, event: SortableEvent, layout: &SortableLayout) -> Effects<SortableEffect> {
        self.step_with_labels(event, layout, None)
    }

    pub(crate) fn step_with_labels(
        &mut self,
        event: SortableEvent,
        layout: &SortableLayout,
        labels: Option<&LabelsFn>,
    ) -> Effects<SortableEffect> {
        match event {
            SortableEvent::PointerDown { item_id, item_label, group, index, point, grab_offset } => {
                self.guard = ReleaseGuard::new(point);
                self.start_scroll_offset = layout.scroll_offset;
                self.current_scroll_offset = layout.scroll_offset;
                self.dragged_rect = find_item_rect(layout, group.as_deref(), index, &item_id);
                self.auto_scroll_clock = None;
                self.dragged_ids = vec![item_id.clone()];
                self.target_noop = true;
                self.drop_onto = None;
                self.phase = SortablePhase::Pressed {
                    item_id,
                    item_label,
                    from_group: group,
                    from_index: index,
                    start_point: point,
                    grab_offset,
                };
                Effects::none()
            }

            SortableEvent::PointerMove { point, dt_secs, repeat } => {
                self.step_pointer_move(point, dt_secs, repeat, layout)
            }

            SortableEvent::PointerUp { cancelled } => self.commit_pointer_up(cancelled, layout).0,

            SortableEvent::ObservePointer { point } => {
                let lost = self.is_held() && self.guard.observe(point);
                if lost {
                    self.phase = SortablePhase::Idle;
                    self.guard = ReleaseGuard::default();
                    self.reset_drag_tracking();
                }
                Effects::none()
            }

            SortableEvent::KeyboardLift { item_id, item_label, group, index } => {
                self.reset_drag_tracking();
                self.dragged_ids = vec![item_id.clone()];
                self.target_noop = true;
                let target = SortableTarget {
                    group: group.clone(),
                    index,
                    gap: index,
                    on_header: false,
                };
                let msg = format_lift_announcement(
                    &item_label,
                    &target,
                    layout,
                    group.as_deref(),
                    labels,
                );
                self.last_announcement = Some(msg.clone());
                self.phase = SortablePhase::KeyboardLifted {
                    item_id,
                    item_label,
                    from_group: group,
                    from_index: index,
                    target,
                };
                Effects::one(SortableEffect::Announce(msg))
            }

            SortableEvent::KeyboardStep(step) => self.step_keyboard_move(step, layout, labels),

            SortableEvent::KeyboardDirectMove { item_id, item_label, group, index, step } => {
                self.step_keyboard_direct(item_id, item_label, group, index, step, layout, labels)
            }

            SortableEvent::KeyboardCommit => self.step_keyboard_commit(layout, labels),

            SortableEvent::Cancel => self.step_cancel(labels),
        }
    }

    fn step_pointer_move(
        &mut self,
        point: [f32; 2],
        dt_secs: f32,
        repeat: bool,
        layout: &SortableLayout,
    ) -> Effects<SortableEffect> {
        self.step_pointer_move_with_drop_onto(point, dt_secs, repeat, layout, &[])
    }

    /// Updates the active pointer drag's landing target (gap or drop-onto) at `point`.
    /// Returns `true` while dragging inside `cancel_outside_x`.
    fn update_pointer_drag_target(
        &mut self,
        point: [f32; 2],
        repeat: bool,
        layout: &SortableLayout,
        drop_onto_flags: &[Vec<bool>],
    ) -> bool {
        let SortablePhase::PointerDragging {
            item_id,
            from_group,
            from_index,
            start_point,
            pointer,
            target,
            ..
        } = &mut self.phase
        else {
            return false;
        };
        if !repeat {
            self.guard.drag_heard(point);
        }
        *pointer = point;
        self.current_scroll_offset = layout.scroll_offset;
        if self.dragged_rect.is_none_or(|r| r[3] <= 0.0) {
            self.dragged_rect = find_item_rect(layout, from_group.as_deref(), *from_index, item_id);
        }
        let dx = point[0] - start_point[0];
        if self.cancel_x.is_some_and(|max| dx.abs() > max) {
            self.target_noop = true;
            self.drop_onto = None;
            *target = None;
            self.auto_scroll_clock = None;
            return false;
        }
        match resolve_drag_target_with_drop_onto(
            layout,
            from_group.as_deref(),
            *from_index,
            item_id,
            &self.dragged_ids,
            drop_onto_flags,
            point[1],
        ) {
            ResolvedDragTarget::OntoItem { target_id, target_group } => {
                self.target_noop = true;
                self.drop_onto = Some(DropOntoTarget { target_id, target_group });
                *target = None;
            }
            ResolvedDragTarget::Gap { target: resolved, noop } => {
                self.target_noop = noop;
                self.drop_onto = None;
                *target = resolved;
            }
        }
        true
    }

    /// Re-resolves the active pointer drag's landing target right before committing on `Phase::Up`.
    pub(crate) fn refresh_pointer_target(
        &mut self,
        point: [f32; 2],
        layout: &SortableLayout,
        drop_onto_flags: &[Vec<bool>],
    ) {
        if point[0].is_finite() && point[1].is_finite() {
            let _ = self.update_pointer_drag_target(point, false, layout, drop_onto_flags);
        }
    }

    pub(crate) fn step_pointer_move_with_drop_onto(
        &mut self,
        point: [f32; 2],
        dt_secs: f32,
        repeat: bool,
        layout: &SortableLayout,
        drop_onto_flags: &[Vec<bool>],
    ) -> Effects<SortableEffect> {
        if !point[0].is_finite() || !point[1].is_finite() {
            return Effects::none();
        }

        // Promote Pressed -> PointerDragging once past slop.
        if let SortablePhase::Pressed {
            item_id,
            item_label,
            from_group,
            from_index,
            start_point,
            grab_offset,
        } = &mut self.phase
        {
            self.guard.drag_heard(point);
            let dx = point[0] - start_point[0];
            let dy = point[1] - start_point[1];
            if dx.hypot(dy) < SLOP {
                return Effects::none();
            }
            if self.dragged_rect.is_none_or(|r| r[3] <= 0.0) {
                self.dragged_rect = find_item_rect(layout, from_group.as_deref(), *from_index, item_id);
            }
            self.phase = SortablePhase::PointerDragging {
                item_id: item_id.clone(),
                item_label: item_label.clone(),
                from_group: from_group.clone(),
                from_index: *from_index,
                start_point: *start_point,
                pointer: point,
                grab_offset: *grab_offset,
                target: None,
            };
        }

        if !self.update_pointer_drag_target(point, repeat, layout, drop_onto_flags) {
            return Effects::none();
        }

        let Some(viewport_rect) = layout.viewport_rect else {
            return Effects::none();
        };

        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            if can_auto_scroll(
                &self.auto_scroll,
                point[1],
                viewport_rect,
                layout.scroll_offset,
                layout.max_scroll,
            ) {
                return Effects::one(SortableEffect::DragRepeatAfter(self.auto_scroll.interval));
            }
            return Effects::none();
        }

        if let Some(step) = compute_auto_scroll(
            &self.auto_scroll,
            point[1],
            viewport_rect,
            layout.scroll_offset,
            layout.max_scroll,
            dt_secs,
        ) {
            self.current_scroll_offset = step.next_offset;
            return Effects::two(
                SortableEffect::ScrollTo(step.next_offset),
                SortableEffect::DragRepeatAfter(step.repeat_after),
            );
        }

        Effects::none()
    }

    pub(crate) fn commit_pointer_up(
        &mut self,
        cancelled: bool,
        layout: &SortableLayout,
    ) -> (Effects<SortableEffect>, PointerCommit) {
        self.guard = ReleaseGuard::default();
        let dragged_ids = std::mem::take(&mut self.dragged_ids);
        let drop_onto = self.drop_onto.take();
        self.reset_drag_tracking();
        let prev = std::mem::replace(&mut self.phase, SortablePhase::Idle);
        let SortablePhase::PointerDragging { item_id, from_group, from_index, target, .. } = prev
        else {
            return (Effects::none(), PointerCommit::None);
        };
        if cancelled {
            return (Effects::none(), PointerCommit::None);
        }
        if let Some(onto) = drop_onto {
            let item_ids = if dragged_ids.is_empty() { vec![item_id] } else { dragged_ids };
            return (
                Effects::none(),
                PointerCommit::DropOnto(SortableDropOnto {
                    item_ids,
                    target_id: onto.target_id,
                    target_group: onto.target_group,
                }),
            );
        }
        let Some(target) = target else {
            return (Effects::none(), PointerCommit::None);
        };
        if dragged_ids.len() > 1 {
            let to_index = multi_gap_to_destination_index(
                layout,
                target.group.as_deref(),
                target.gap,
                &dragged_ids,
            );
            if is_multi_move_noop(layout, target.group.as_deref(), to_index, &dragged_ids) {
                return (Effects::none(), PointerCommit::None);
            }
            let multi = SortableMultiMove {
                item_ids: dragged_ids,
                to_group: target.group,
                to_index,
            };
            return (Effects::none(), PointerCommit::Move(multi));
        }
        let mv = SortableMove {
            item_id,
            from_group,
            from_index,
            to_group: target.group,
            to_index: target.index,
        };
        if mv.is_noop() {
            (Effects::none(), PointerCommit::None)
        } else {
            let multi = SortableMultiMove {
                item_ids: vec![mv.item_id.clone()],
                to_group: mv.to_group.clone(),
                to_index: mv.to_index,
            };
            (Effects::one(SortableEffect::Commit(mv)), PointerCommit::Move(multi))
        }
    }

    fn step_keyboard_move(
        &mut self,
        step: KeyboardStep,
        layout: &SortableLayout,
        labels: Option<&LabelsFn>,
    ) -> Effects<SortableEffect> {
        let SortablePhase::KeyboardLifted {
            item_label,
            from_group,
            from_index,
            target,
            ..
        } = &mut self.phase
        else {
            return Effects::none();
        };

        let Some(next) = step_keyboard_target(layout, from_group.as_deref(), *from_index, target, step) else {
            return Effects::none();
        };
        if next == *target {
            return Effects::none();
        }
        self.target_noop = next.group == *from_group && next.index == *from_index;
        *target = next.clone();

        let msg = format_move_preview_announcement(
            item_label,
            &next,
            layout,
            from_group.as_deref(),
            labels,
        );
        self.last_announcement = Some(msg.clone());
        let mut effects = Effects::one(SortableEffect::Announce(msg));
        if let Some(reveal) = reveal_for_target(&next, layout) {
            effects.push(SortableEffect::ScrollIntoView(reveal));
        }
        effects
    }

    #[allow(clippy::too_many_arguments)]
    fn step_keyboard_direct(
        &mut self,
        item_id: String,
        item_label: String,
        group: Option<String>,
        index: usize,
        step: KeyboardStep,
        layout: &SortableLayout,
        labels: Option<&LabelsFn>,
    ) -> Effects<SortableEffect> {
        let current = SortableTarget {
            group: group.clone(),
            index,
            gap: index,
            on_header: false,
        };
        let Some(next) = step_keyboard_target(layout, group.as_deref(), index, &current, step) else {
            return Effects::none();
        };
        let mv = SortableMove {
            item_id: item_id.clone(),
            from_group: group.clone(),
            from_index: index,
            to_group: next.group.clone(),
            to_index: next.index,
        };
        if mv.is_noop() {
            return Effects::none();
        }
        self.reset_drag_tracking();
        self.phase = SortablePhase::Idle;
        let msg = format_direct_move_announcement(
            &item_label,
            &next,
            layout,
            group.as_deref(),
            labels,
        );
        self.last_announcement = Some(msg.clone());
        let mut effects = Effects::one(SortableEffect::Commit(mv));
        effects.push(SortableEffect::Focus(item_id.clone()));
        effects.push(SortableEffect::ScrollIntoView(SortableReveal::Item(item_id)));
        effects.push(SortableEffect::Announce(msg));
        effects
    }

    fn step_keyboard_commit(
        &mut self,
        layout: &SortableLayout,
        labels: Option<&LabelsFn>,
    ) -> Effects<SortableEffect> {
        self.reset_drag_tracking();
        let prev = std::mem::replace(&mut self.phase, SortablePhase::Idle);
        let SortablePhase::KeyboardLifted {
            item_id,
            item_label,
            from_group,
            from_index,
            target,
        } = prev
        else {
            return Effects::none();
        };

        let mv = SortableMove {
            item_id: item_id.clone(),
            from_group: from_group.clone(),
            from_index,
            to_group: target.group.clone(),
            to_index: target.index,
        };
        if mv.is_noop() {
            let msg = format_kept_announcement(
                &item_label,
                &target,
                layout,
                from_group.as_deref(),
                labels,
            );
            self.last_announcement = Some(msg.clone());
            return Effects::one(SortableEffect::Announce(msg));
        }

        let msg = format_drop_announcement(
            &item_label,
            &target,
            layout,
            from_group.as_deref(),
            labels,
        );
        self.last_announcement = Some(msg.clone());
        let mut effects = Effects::one(SortableEffect::Commit(mv));
        effects.push(SortableEffect::Focus(item_id.clone()));
        effects.push(SortableEffect::ScrollIntoView(SortableReveal::Item(item_id)));
        effects.push(SortableEffect::Announce(msg));
        effects
    }

    fn step_cancel(&mut self, labels: Option<&LabelsFn>) -> Effects<SortableEffect> {
        self.guard = ReleaseGuard::default();
        self.reset_drag_tracking();
        let prev = std::mem::replace(&mut self.phase, SortablePhase::Idle);
        match prev {
            SortablePhase::KeyboardLifted { item_label, .. } => {
                let msg = format_cancel_announcement(&item_label, labels);
                self.last_announcement = Some(msg.clone());
                Effects::one(SortableEffect::Announce(msg))
            }
            SortablePhase::Pressed { .. } | SortablePhase::PointerDragging { .. } | SortablePhase::Idle => {
                Effects::none()
            }
        }
    }
}
