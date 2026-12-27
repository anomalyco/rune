//! Pure data types (modes, events, targets, moves, phases, effects) for
//! [`SortableState`](super::SortableState).

use super::layout::KeyboardStep;

/// Primary layout and reorder axis of an eager [`SortableList`](super::SortableList).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SortableAxis {
    /// Items stack top-to-bottom and reorder vertically (the default).
    #[default]
    Vertical,
    /// Items sit left-to-right in a row and reorder horizontally (for example, page or tab
    /// strips). Applies to eager flat and grouped lists; [`SortableList::virtual_rows`](super::SortableList::virtual_rows)
    /// remains vertical.
    Horizontal,
}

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
    /// Leaves bare `Space`/`Enter` and non-handle child inputs untouched; bare
    /// `ArrowUp`/`ArrowDown` (no modifiers) on the focused handle/item, `Alt+ArrowUp`/`Alt+ArrowDown`,
    /// and AccessKit `"Move up"` / `"Move down"` actions reorder items directly by one slot.
    DirectArrows,
    /// Disables keyboard reordering (pointer drag only).
    Disabled,
}

/// Default layer opacity used by [`SortableLiftStyle::Flat`].
pub const DEFAULT_FLAT_LIFT_OPACITY: f32 = 0.72;

/// Visual surface treatment of the pointer-dragged item in
/// [`SortableDragPresentation::Lift`](super::SortableDragPresentation::Lift).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub enum SortableLiftStyle {
    /// Opaque elevated surface (`over(layer_02, bg_base)`) with `elevation.raised` shadow
    /// (the default).
    #[default]
    Elevated,
    /// Omits the elevated surface fill and shadow, dimming the item uniformly via
    /// `layer_opacity(opacity)`.
    Flat {
        /// Layer opacity (`0.0..=1.0`, default [`DEFAULT_FLAT_LIFT_OPACITY`]).
        opacity: f32,
    },
}

impl SortableLiftStyle {
    /// Creates [`Self::Flat`] with [`DEFAULT_FLAT_LIFT_OPACITY`] (`0.72`).
    pub const fn flat() -> Self {
        Self::Flat { opacity: DEFAULT_FLAT_LIFT_OPACITY }
    }

    /// Creates [`Self::Flat`] with custom `opacity`, clamped to `0.0..=1.0` (non-finite values
    /// fall back to [`DEFAULT_FLAT_LIFT_OPACITY`]).
    pub fn flat_with(opacity: f32) -> Self {
        let alpha = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { DEFAULT_FLAT_LIFT_OPACITY };
        Self::Flat { opacity: alpha }
    }

    pub(crate) fn flat_alpha(self) -> Option<f32> {
        match self {
            Self::Elevated => None,
            Self::Flat { opacity } => Some(if opacity.is_finite() {
                opacity.clamp(0.0, 1.0)
            } else {
                DEFAULT_FLAT_LIFT_OPACITY
            }),
        }
    }
}

/// Pointer vertical hit-testing policy controlling when an active pointer drag crosses from one
/// insertion gap to the next across a target item.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub enum SortableHitPolicy {
    /// Triggers once the pointer crosses each target item's vertical midpoint
    /// (`top + height * 0.5`).
    #[default]
    Midpoint,
    /// Triggers once the pointer crosses `band` points (clamped to `0.0..=(height * 0.5)`) past
    /// the target item's approached edge: `top + clamped` when approaching from above, and
    /// `bottom - clamped` when approaching from below.
    ///
    /// Negative or non-finite values sanitize to `0.0`, triggering immediately upon crossing the
    /// target item's approached edge. Useful for mixed-height lists where dragging a short item
    /// past a tall item should not require travelling halfway through the tall item.
    EdgeBand(f32),
}

impl SortableHitPolicy {
    /// Sanitizes non-finite or negative edge-band distances to `0.0`.
    #[inline]
    pub(crate) fn sanitize(self) -> Self {
        match self {
            Self::Midpoint => Self::Midpoint,
            Self::EdgeBand(band) => Self::EdgeBand(if !band.is_finite() || band <= 0.0 { 0.0 } else { band }),
        }
    }
}

/// Horizontal cancel policy controlling how far the pointer may drift horizontally before an
/// active pointer drag clears its drop target and cancels on release.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum SortableCancelXPolicy {
    /// Cancels while `(pointer_x - start_point_x).abs() > max_dx`, measuring symmetrically around
    /// the press point (the default [`SortableState::cancel_outside_x`](super::SortableState::cancel_outside_x)
    /// behaviour).
    StartDelta(f32),
    /// Cancels while `pointer_x` lies outside `[left - margin, right + margin]` of the list or
    /// scroll viewport's visible horizontal bounds. Prefer this with edge-aligned drag handles
    /// ([`SortableItem::with_handle`](super::SortableItem::with_handle)) so dragging across the
    /// list width never cancels prematurely while leaving either container edge cancels
    /// symmetrically.
    ContainerBounds(f32),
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
pub(super) struct DropOntoTarget {
    pub target_id: String,
    pub target_group: Option<String>,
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
pub(super) struct ReleaseGuard {
    heard: Option<[f32; 2]>,
    unheard: Option<[f32; 2]>,
}

impl ReleaseGuard {
    pub(super) fn new(at: [f32; 2]) -> Self {
        Self { heard: Some(at), unheard: None }
    }

    pub(super) fn drag_heard(&mut self, at: [f32; 2]) {
        self.heard = Some(at);
        self.unheard = None;
    }

    /// Returns `true` when a second distinct pointer move went unheard by the drag handler,
    /// proving the release was lost.
    pub(super) fn observe(&mut self, at: [f32; 2]) -> bool {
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

/// Active phase of a [`SortableState`](super::SortableState) machine. Each variant holds only the
/// data valid in it.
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

/// Inputs fed into [`SortableState::step`](super::SortableState::step).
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

/// Side effects requested by [`SortableState::step`](super::SortableState::step).
#[derive(Clone, Debug, PartialEq)]
pub enum SortableEffect {
    /// Apply this move to the app's data model.
    Commit(SortableMove),
    /// Scroll the enclosing viewport instantly to vertical offset `y`.
    ScrollTo(f32),
    /// Schedule the next drag-repeat tick for smooth edge auto-scroll.
    DragRepeatAfter(std::time::Duration),
    /// Reveal an item or group during/after keyboard reordering.
    ScrollIntoView(SortableReveal),
    /// Keep keyboard focus on the moved item (`item_id`).
    Focus(String),
    /// Live ARIA announcement text (`Tx::announce(..., LiveRegion::Polite)`).
    Announce(String),
}
