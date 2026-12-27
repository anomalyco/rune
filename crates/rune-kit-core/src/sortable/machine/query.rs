//! Read-only accessors and presentation geometry of [`SortableState`].

use super::{
    AutoScrollConfig, SortableCancelXPolicy, SortableHitPolicy, SortablePhase, SortableState, SortableTarget,
};

impl SortableState {
    /// Current auto-scroll configuration.
    pub fn auto_scroll_config(&self) -> &AutoScrollConfig {
        &self.auto_scroll
    }

    /// Current horizontal cancel policy, if configured.
    pub fn cancel_x_policy(&self) -> Option<SortableCancelXPolicy> {
        self.cancel_x
    }

    /// Current vertical pointer hit-testing policy.
    pub fn current_hit_policy(&self) -> SortableHitPolicy {
        self.hit_policy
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
            SortablePhase::PointerDragging { item_id, .. } | SortablePhase::KeyboardLifted { item_id, .. } => {
                Some(item_id)
            }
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
            SortablePhase::PointerDragging { item_id, .. } | SortablePhase::KeyboardLifted { item_id, .. } => {
                if self.dragged_ids.is_empty() { std::slice::from_ref(item_id) } else { &self.dragged_ids }
            }
            SortablePhase::Idle | SortablePhase::Pressed { .. } => &[],
        }
    }

    pub(crate) fn is_dragging(&self, id: &str) -> bool {
        self.dragging_ids().iter().any(|d| d == id)
    }

    /// Returns the source group and ordered carried item ids for any held or active drag/lift
    /// (including `Pressed` before crossing slop), or `None` while `Idle`.
    pub(crate) fn held_source_and_ids(&self) -> Option<(Option<String>, Vec<String>)> {
        match &self.phase {
            SortablePhase::Pressed { item_id, from_group, .. }
            | SortablePhase::PointerDragging { item_id, from_group, .. }
            | SortablePhase::KeyboardLifted { item_id, from_group, .. } => {
                let ids = if self.dragged_ids.is_empty() { vec![item_id.clone()] } else { self.dragged_ids.clone() };
                Some((from_group.clone(), ids))
            }
            SortablePhase::Idle => None,
        }
    }

    pub(crate) fn is_target_noop(&self) -> bool {
        match &self.phase {
            SortablePhase::PointerDragging { target: Some(_), .. } | SortablePhase::KeyboardLifted { .. } => {
                self.target_noop
            }
            _ => true,
        }
    }

    /// Attaches the ordered selection carried by the current [`SortablePhase::Pressed`] item.
    pub(crate) fn set_pressed_drag_ids(&mut self, ids: &[String]) {
        if let SortablePhase::Pressed { item_id, .. } = &self.phase
            && ids.len() > 1
            && ids.iter().any(|id| id == item_id)
        {
            // Reuses the existing buffer and its Strings instead of allocating a fresh Vec.
            ids.clone_into(&mut self.dragged_ids);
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
    /// drop-onto enabled (via [`SortableList::allow_drop_onto`](super::super::SortableList::allow_drop_onto)
    /// or [`SortableItem::allow_drop_onto`](super::super::SortableItem::allow_drop_onto)) that is not
    /// itself in [`Self::dragging_ids`]. Mutually exclusive with [`Self::target`]: while this is
    /// `Some`, `target()` is `None`, the insertion bar is hidden, and sibling `Lift` shifts stay
    /// at `0.0`. Always `None` during keyboard reordering.
    pub fn drop_onto_target(&self) -> Option<&str> {
        match &self.phase {
            SortablePhase::PointerDragging { .. } => self.drop_onto.as_ref().map(|d| d.target_id.as_str()),
            SortablePhase::Idle | SortablePhase::Pressed { .. } | SortablePhase::KeyboardLifted { .. } => None,
        }
    }

    pub(crate) fn is_drop_onto_target(&self, group: Option<&str>, item_id: &str) -> bool {
        matches!(self.phase, SortablePhase::PointerDragging { .. })
            && self.drop_onto.as_ref().is_some_and(|d| d.target_group.as_deref() == group && d.target_id == item_id)
    }

    /// Current window-space pointer coordinate while pointer-dragging, if any.
    pub(crate) fn pointer_drag_point(&self) -> Option<[f32; 2]> {
        match &self.phase {
            SortablePhase::PointerDragging { pointer, .. } => Some(*pointer),
            _ => None,
        }
    }

    /// Scroll offset recorded at the latest pointer drag update.
    pub(crate) fn current_scroll_offset(&self) -> f32 {
        self.current_scroll_offset
    }

    /// Scroll offset captured when the current pointer drag began.
    pub(crate) fn start_scroll_offset(&self) -> f32 {
        self.start_scroll_offset
    }

    /// Full ghost positioning anchor (raw top-left, pointer, grab offset, locked column x).
    pub(crate) fn ghost_anchor(&self) -> Option<super::super::ghost::GhostAnchor> {
        let SortablePhase::PointerDragging { pointer, grab_offset, .. } = &self.phase else {
            return None;
        };
        let raw = self.ghost_position()?;
        Some(super::super::ghost::GhostAnchor {
            raw,
            pointer: *pointer,
            grab_offset: *grab_offset,
            locked_x: self.ghost_locked_x(),
        })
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

    /// Locked horizontal window origin `x` for the floating ghost when horizontal axis lock is
    /// enabled: the dragged item's left edge, falling back to `start_point[0] - grab_offset[0]`.
    pub(crate) fn ghost_locked_x(&self) -> Option<f32> {
        let SortablePhase::PointerDragging { start_point, grab_offset, .. } = &self.phase else {
            return None;
        };
        let x = self
            .dragged_rect
            .filter(|r| r[0].is_finite() && r[2].is_finite() && r[2] > 0.0)
            .map(|r| r[0])
            .unwrap_or(start_point[0] - grab_offset[0]);
        Some(if x.is_finite() { x } else { 0.0 })
    }

    /// Vertical displacement in points for the item at `(group, index)` during a
    /// [`SortableDragPresentation::Lift`](super::super::SortableDragPresentation::Lift) pointer drag.
    ///
    /// The dragged item itself receives [`Self::lift_offset`]; neighbouring items between the
    /// starting slot and [`Self::target`] shift by the dragged item's height plus `gap` to open
    /// the landing slot cleanly (including for mixed-height items and cross-group drags). Returns
    /// `0.0` when idle, keyboard-lifted, targeting onto an item ([`Self::drop_onto_target`]), or
    /// cancelled outside [`Self::cancel_outside_x`].
    pub fn item_shift(&self, group: Option<&str>, index: usize, gap: f32) -> f32 {
        self.item_shift_axis(group, index, gap, false)
    }

    pub(crate) fn item_shift_axis(&self, group: Option<&str>, index: usize, gap: f32, horizontal: bool) -> f32 {
        let SortablePhase::PointerDragging { from_group, from_index, start_point, pointer, target, .. } = &self.phase else {
            return 0.0;
        };
        if group == from_group.as_deref() && index == *from_index {
            let axis = usize::from(!horizontal);
            let d = (pointer[axis] - start_point[axis]) + (self.current_scroll_offset - self.start_scroll_offset);
            return if d.is_finite() { d } else { 0.0 };
        }
        if self.dragged_ids.len() > 1 {
            return 0.0;
        }
        let Some(target) = target else {
            return 0.0;
        };
        let dragged_h = self.dragged_rect.map_or(0.0, |r| if horizontal { r[2] } else { r[3] });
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
}
