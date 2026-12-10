//! Explicit state machine (`rune::machine::Effects`) driving [`SortableList`](super::SortableList):
//! `Idle -> Pressed -> PointerDragging -> Idle` for pointer drags with edge auto-scroll, and
//! `Idle -> KeyboardLifted -> Idle` (plus direct `Alt+Arrow` / assistive-action steps) with live
//! screen-reader announcements.

use rune::machine::Effects;

use super::announce::format_lift_announcement;
use super::auto_scroll::{AutoScrollConfig, MAX_AUTO_SCROLL_DT, can_auto_scroll, compute_auto_scroll};
use super::labels::LabelsFn;
use super::layout::{
    ResolvedDragTarget, SortableLayout, find_item_rect, is_multi_move_noop, multi_gap_to_destination_index,
    resolve_drag_target, resolve_drag_target_with_drop_onto,
};
pub(crate) use super::types::PointerCommit;
use super::types::{DropOntoTarget, ReleaseGuard};
pub use super::types::{
    SortableDropOnto, SortableEffect, SortableEvent, SortableKeyboardMode, SortableMove, SortableMultiMove,
    SortablePhase, SortableReveal, SortableTarget,
};

/// Points the pointer travels before a press on a sortable item becomes a drag.
pub(super) const SLOP: f32 = 4.0;

/// Read-only geometry adapter shared by eager [`SortableLayout`] and virtualized row snapshots.
pub(crate) trait DragSource {
    fn viewport_rect(&self) -> Option<[f32; 4]>;
    fn scroll_offset(&self) -> f32;
    fn max_scroll(&self) -> f32;
    fn dragged_rect(&self, from_group: Option<&str>, from_index: usize, item_id: &str) -> Option<[f32; 4]>;
    fn resolve_target(
        &self,
        from_group: Option<&str>,
        from_index: usize,
        item_id: &str,
        dragged_ids: &[String],
        pointer_y: f32,
        check_drop_onto: bool,
    ) -> ResolvedDragTarget;
}

pub(crate) struct LayoutDragSource<'a> {
    pub layout: &'a SortableLayout,
    pub drop_onto_flags: &'a [Vec<bool>],
}

impl DragSource for LayoutDragSource<'_> {
    fn viewport_rect(&self) -> Option<[f32; 4]> {
        self.layout.viewport_rect
    }

    fn scroll_offset(&self) -> f32 {
        self.layout.scroll_offset
    }

    fn max_scroll(&self) -> f32 {
        self.layout.max_scroll
    }

    fn dragged_rect(&self, from_group: Option<&str>, from_index: usize, item_id: &str) -> Option<[f32; 4]> {
        find_item_rect(self.layout, from_group, from_index, item_id)
    }

    fn resolve_target(
        &self,
        from_group: Option<&str>,
        from_index: usize,
        item_id: &str,
        dragged_ids: &[String],
        pointer_y: f32,
        check_drop_onto: bool,
    ) -> ResolvedDragTarget {
        if check_drop_onto {
            resolve_drag_target_with_drop_onto(
                self.layout,
                from_group,
                from_index,
                item_id,
                dragged_ids,
                self.drop_onto_flags,
                pointer_y,
            )
        } else {
            let (target, noop) = resolve_drag_target(self.layout, from_group, from_index, dragged_ids, pointer_y);
            ResolvedDragTarget::Gap { target, noop }
        }
    }
}

/// App-owned sortable list state (`SortableState::new()`), driven by an explicit state machine.
#[derive(Debug, PartialEq)]
pub struct SortableState {
    pub(super) phase: SortablePhase,
    pub(super) guard: ReleaseGuard,
    pub(super) auto_scroll: AutoScrollConfig,
    pub(super) cancel_x: Option<f32>,
    pub(super) last_announcement: Option<String>,
    pub(super) start_scroll_offset: f32,
    pub(super) current_scroll_offset: f32,
    pub(super) dragged_rect: Option<[f32; 4]>,
    pub(super) auto_scroll_clock: Option<f64>,
    pub(super) dragged_ids: Vec<String>,
    pub(super) target_noop: bool,
    pub(super) drop_onto: Option<DropOntoTarget>,
}

impl Clone for SortableState {
    fn clone(&self) -> Self {
        Self {
            phase: self.phase.clone(),
            guard: self.guard,
            auto_scroll: self.auto_scroll,
            cancel_x: self.cancel_x,
            last_announcement: self.last_announcement.clone(),
            start_scroll_offset: self.start_scroll_offset,
            current_scroll_offset: self.current_scroll_offset,
            dragged_rect: self.dragged_rect,
            auto_scroll_clock: self.auto_scroll_clock,
            dragged_ids: self.dragged_ids.clone(),
            target_noop: self.target_noop,
            drop_onto: self.drop_onto.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.phase.clone_from(&source.phase);
        self.guard = source.guard;
        self.auto_scroll = source.auto_scroll;
        self.cancel_x = source.cancel_x;
        match (&mut self.last_announcement, &source.last_announcement) {
            (Some(dst), Some(src)) => {
                dst.clone_from(src);
                if dst.capacity() > 1024 && dst.len() < 256 {
                    dst.shrink_to(1024);
                }
            }
            (_, Some(src)) => self.last_announcement = Some(src.clone()),
            (dst, None) => *dst = None,
        }
        self.start_scroll_offset = source.start_scroll_offset;
        self.current_scroll_offset = source.current_scroll_offset;
        self.dragged_rect = source.dragged_rect;
        self.auto_scroll_clock = source.auto_scroll_clock;
        self.dragged_ids.clone_from(&source.dragged_ids);
        self.target_noop = source.target_noop;
        match (&mut self.drop_onto, &source.drop_onto) {
            (Some(dst), Some(src)) => {
                dst.target_id.clone_from(&src.target_id);
                dst.target_group.clone_from(&src.target_group);
            }
            (_, Some(src)) => self.drop_onto = Some(src.clone()),
            (dst, None) => *dst = None,
        }
    }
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

    /// Makes `id` the only dragged id, keeping `dragged_ids`' allocation across drags.
    fn set_single_dragged_id(&mut self, id: &str) {
        self.dragged_ids.clear();
        self.dragged_ids.push(id.to_owned());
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
            SortablePhase::PointerDragging { .. } => self.drop_onto.as_ref().map(|d| d.target_id.as_str()),
            SortablePhase::Idle | SortablePhase::Pressed { .. } | SortablePhase::KeyboardLifted { .. } => None,
        }
    }

    pub(crate) fn is_drop_onto_target(&self, group: Option<&str>, item_id: &str) -> bool {
        matches!(self.phase, SortablePhase::PointerDragging { .. })
            && self.drop_onto.as_ref().is_some_and(|d| d.target_group.as_deref() == group && d.target_id == item_id)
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
        let SortablePhase::PointerDragging { from_group, from_index, target, .. } = &self.phase else {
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

    pub(super) fn set_announcement(&mut self, msg: &str) {
        let buf = self.last_announcement.get_or_insert_with(String::new);
        buf.clear();
        buf.push_str(msg);
        if buf.capacity() > 1024 && buf.len() < 256 {
            buf.shrink_to(1024);
        }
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
            SortablePhase::Pressed { start_point, .. } | SortablePhase::PointerDragging { start_point, .. } => {
                start_point[0]
            }
            _ => return false,
        };
        (pointer_x - start_x).abs() > max
    }

    /// Computes elapsed seconds since the previous auto-scroll frame sample on `clock_secs`.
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

    pub(super) fn reset_drag_tracking(&mut self) {
        self.start_scroll_offset = 0.0;
        self.current_scroll_offset = 0.0;
        self.dragged_rect = None;
        self.auto_scroll_clock = None;
        self.dragged_ids.clear();
        self.target_noop = false;
        self.drop_onto = None;
    }

    /// Recovers back to [`SortablePhase::Idle`] if two distinct pointer moves go unheard while held.
    pub(crate) fn observe_pointer(&mut self, point: [f32; 2]) {
        if self.is_held() && self.guard.observe(point) {
            self.phase = SortablePhase::Idle;
            self.guard = ReleaseGuard::default();
            self.reset_drag_tracking();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_pointer_down(
        &mut self,
        item_id: String,
        item_label: String,
        group: Option<String>,
        index: usize,
        point: [f32; 2],
        grab_offset: [f32; 2],
        item_rect: Option<[f32; 4]>,
        scroll_offset: f32,
    ) {
        self.guard = ReleaseGuard::new(point);
        self.start_scroll_offset = scroll_offset;
        self.current_scroll_offset = scroll_offset;
        self.dragged_rect = item_rect;
        self.auto_scroll_clock = None;
        self.set_single_dragged_id(&item_id);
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
                let rect = find_item_rect(layout, group.as_deref(), index, &item_id);
                self.begin_pointer_down(
                    item_id,
                    item_label,
                    group,
                    index,
                    point,
                    grab_offset,
                    rect,
                    layout.scroll_offset,
                );
                Effects::none()
            }

            SortableEvent::PointerMove { point, dt_secs, repeat } => {
                self.step_pointer_move_with_drop_onto(point, dt_secs, repeat, layout, &[])
            }

            SortableEvent::PointerUp { cancelled } => self.commit_pointer_up(cancelled, layout).0,

            SortableEvent::ObservePointer { point } => {
                self.observe_pointer(point);
                Effects::none()
            }

            SortableEvent::KeyboardLift { item_id, item_label, group, index } => {
                self.reset_drag_tracking();
                self.set_single_dragged_id(&item_id);
                self.target_noop = true;
                let target = SortableTarget { group: group.clone(), index, gap: index, on_header: false };
                let msg = format_lift_announcement(&item_label, &target, layout, group.as_deref(), labels);
                self.set_announcement(&msg);
                self.phase =
                    SortablePhase::KeyboardLifted { item_id, item_label, from_group: group, from_index: index, target };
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

    /// Updates the active pointer drag's landing target (gap or drop-onto) at `point`.
    /// Returns `true` while dragging inside `cancel_outside_x`.
    fn update_pointer_drag_target(&mut self, point: [f32; 2], repeat: bool, src: &impl DragSource) -> bool {
        let SortablePhase::PointerDragging { item_id, from_group, from_index, start_point, pointer, target, .. } =
            &mut self.phase
        else {
            return false;
        };
        if !repeat {
            self.guard.drag_heard(point);
        }
        *pointer = point;
        self.current_scroll_offset = src.scroll_offset();
        if self.dragged_rect.is_none_or(|r| r[3] <= 0.0) {
            self.dragged_rect = src.dragged_rect(from_group.as_deref(), *from_index, item_id);
        }
        let dx = point[0] - start_point[0];
        if self.cancel_x.is_some_and(|max| dx.abs() > max) {
            self.target_noop = true;
            self.drop_onto = None;
            *target = None;
            self.auto_scroll_clock = None;
            return false;
        }
        match src.resolve_target(from_group.as_deref(), *from_index, item_id, &self.dragged_ids, point[1], true) {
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
    pub(crate) fn refresh_pointer_target(&mut self, point: [f32; 2], src: &impl DragSource) {
        if point[0].is_finite() && point[1].is_finite() {
            let _within_x = self.update_pointer_drag_target(point, false, src);
        }
    }

    pub(super) fn take_drop_onto_candidate(&mut self) -> Option<DropOntoTarget> {
        self.drop_onto.take()
    }

    pub(super) fn restore_drop_onto_candidate(&mut self, candidate: DropOntoTarget) {
        if let SortablePhase::PointerDragging { target, .. } = &mut self.phase {
            self.target_noop = true;
            self.drop_onto = Some(candidate);
            *target = None;
        }
    }

    /// Falls back to gap / group-header target resolution after `can_drop_onto` rejects an item.
    pub(crate) fn resolve_gap_only(&mut self, point_y: f32, src: &impl DragSource) {
        if let SortablePhase::PointerDragging { item_id, from_group, from_index, target, .. } = &mut self.phase {
            match src.resolve_target(from_group.as_deref(), *from_index, item_id, &self.dragged_ids, point_y, false) {
                ResolvedDragTarget::Gap { target: resolved, noop } => {
                    self.target_noop = noop;
                    self.drop_onto = None;
                    *target = resolved;
                }
                ResolvedDragTarget::OntoItem { target_id, target_group } => {
                    self.target_noop = true;
                    self.drop_onto = Some(DropOntoTarget { target_id, target_group });
                    *target = None;
                }
            }
        }
    }

    pub(crate) fn step_pointer_drag_move(
        &mut self,
        point: [f32; 2],
        dt_secs: f32,
        repeat: bool,
        src: &impl DragSource,
    ) -> Effects<SortableEffect> {
        if !point[0].is_finite() || !point[1].is_finite() {
            return Effects::none();
        }
        if let SortablePhase::Pressed { item_id, item_label, from_group, from_index, start_point, grab_offset } =
            &mut self.phase
        {
            self.guard.drag_heard(point);
            let dx = point[0] - start_point[0];
            let dy = point[1] - start_point[1];
            if dx.hypot(dy) < SLOP {
                return Effects::none();
            }
            if self.dragged_rect.is_none_or(|r| r[3] <= 0.0) {
                self.dragged_rect = src.dragged_rect(from_group.as_deref(), *from_index, item_id);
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

        if !self.update_pointer_drag_target(point, repeat, src) {
            return Effects::none();
        }

        let Some(viewport_rect) = src.viewport_rect() else {
            return Effects::none();
        };
        let scroll_offset = src.scroll_offset();
        let max_scroll = src.max_scroll();

        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            if can_auto_scroll(&self.auto_scroll, point[1], viewport_rect, scroll_offset, max_scroll) {
                return Effects::one(SortableEffect::DragRepeatAfter(self.auto_scroll.interval));
            }
            return Effects::none();
        }

        if let Some(step) =
            compute_auto_scroll(&self.auto_scroll, point[1], viewport_rect, scroll_offset, max_scroll, dt_secs)
        {
            self.current_scroll_offset = step.next_offset;
            return Effects::two(
                SortableEffect::ScrollTo(step.next_offset),
                SortableEffect::DragRepeatAfter(step.repeat_after),
            );
        }

        Effects::none()
    }

    pub(crate) fn step_pointer_move_with_drop_onto(
        &mut self,
        point: [f32; 2],
        dt_secs: f32,
        repeat: bool,
        layout: &SortableLayout,
        drop_onto_flags: &[Vec<bool>],
    ) -> Effects<SortableEffect> {
        self.step_pointer_drag_move(point, dt_secs, repeat, &LayoutDragSource { layout, drop_onto_flags })
    }

    pub(crate) fn finish_pointer_up(
        &mut self,
        cancelled: bool,
        resolve_multi: impl FnOnce(&SortableTarget, &[String]) -> (usize, bool),
    ) -> (Effects<SortableEffect>, PointerCommit) {
        self.guard = ReleaseGuard::default();
        let dragged_ids = std::mem::take(&mut self.dragged_ids);
        let drop_onto = self.drop_onto.take();
        self.reset_drag_tracking();
        let prev = std::mem::replace(&mut self.phase, SortablePhase::Idle);
        let SortablePhase::PointerDragging { item_id, from_group, from_index, target, .. } = prev else {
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
            let (to_index, is_noop) = resolve_multi(&target, &dragged_ids);
            if is_noop {
                return (Effects::none(), PointerCommit::None);
            }
            let multi = SortableMultiMove { item_ids: dragged_ids, to_group: target.group, to_index };
            return (Effects::none(), PointerCommit::Move(multi));
        }
        let mv = SortableMove { item_id, from_group, from_index, to_group: target.group, to_index: target.index };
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

    pub(crate) fn commit_pointer_up(
        &mut self,
        cancelled: bool,
        layout: &SortableLayout,
    ) -> (Effects<SortableEffect>, PointerCommit) {
        self.finish_pointer_up(cancelled, |target, dragged_ids| {
            let to_index = multi_gap_to_destination_index(layout, target.group.as_deref(), target.gap, dragged_ids);
            (to_index, is_multi_move_noop(layout, target.group.as_deref(), to_index, dragged_ids))
        })
    }
}
