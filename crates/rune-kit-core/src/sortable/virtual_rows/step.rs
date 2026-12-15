//! Virtual flat-list keyboard transitions and [`DragSource`] adapter for [`SortableState`],
//! avoiding `O(count)` [`SortableLayout`](super::super::SortableLayout) allocations while sharing
//! pointer drag, auto-scroll, drop-onto, and commit transitions with [`super::super::machine`].

use super::super::announce::{AnnounceKind, format_announcement, format_cancel_announcement};
use super::super::labels::LabelsFn;
use super::super::layout::{ResolvedDragTarget, destination_index_to_gap, intersect_x_bounds, rect_x_bounds};
use super::super::machine::{DragSource, SortableState};
use super::super::types::{ReleaseGuard, SortableHitPolicy, SortableMove, SortablePhase, SortableTarget};
use super::measure::{VirtualDragSnapshot, VirtualMeasure};

pub(super) struct VirtualDragSource<'a> {
    pub snap: VirtualDragSnapshot,
    pub vm: &'a VirtualMeasure,
    pub allowed: bool,
}

impl DragSource for VirtualDragSource<'_> {
    fn viewport_rect(&self) -> Option<[f32; 4]> {
        self.snap.viewport_rect
    }

    fn horizontal_bounds(&self) -> Option<[f32; 2]> {
        let list_x = self
            .snap
            .list_rect
            .and_then(rect_x_bounds)
            .or_else(|| rect_x_bounds(self.vm.body_rect().get()));
        let vp_x = self.snap.viewport_rect.and_then(rect_x_bounds);
        intersect_x_bounds(list_x, vp_x)
    }

    fn scroll_offset(&self) -> f32 {
        self.snap.scroll_offset
    }

    fn max_scroll(&self) -> f32 {
        self.snap.max_scroll
    }

    fn dragged_rect(&self, _: Option<&str>, _: usize, _: &str) -> Option<[f32; 4]> {
        self.snap.dragged_rect
    }

    fn resolve_target(
        &self,
        _: Option<&str>,
        from_index: usize,
        item_id: &str,
        dragged_ids: &[String],
        pointer_y: f32,
        check_drop_onto: bool,
        hit_policy: SortableHitPolicy,
    ) -> ResolvedDragTarget {
        if !self.allowed {
            return ResolvedDragTarget::Gap { target: None, noop: true };
        }
        self.vm.resolve_drag_target(
            from_index,
            item_id,
            dragged_ids,
            self.snap.viewport_rect,
            pointer_y,
            check_drop_onto,
            hit_policy,
        )
    }
}

impl SortableState {
    pub(crate) fn keyboard_lift_virtual(
        &mut self,
        item_id: String,
        item_label: String,
        index: usize,
        count: usize,
        labels: Option<&LabelsFn>,
    ) -> String {
        self.reset_drag_tracking();
        self.dragged_ids = vec![item_id.clone()];
        self.target_noop = true;
        let target = SortableTarget { group: None, index, gap: index, on_header: false };
        let msg = format_announcement(AnnounceKind::Lift, &item_label, None, index + 1, count.max(1), labels);
        self.last_announcement.get_or_insert_with(String::new).clone_from(&msg);
        self.phase = SortablePhase::KeyboardLifted { item_id, item_label, from_group: None, from_index: index, target };
        msg
    }

    pub(crate) fn keyboard_step_virtual(
        &mut self,
        next_index: usize,
        count: usize,
        labels: Option<&LabelsFn>,
    ) -> Option<(SortableTarget, String)> {
        if count == 0 {
            return None;
        }
        let SortablePhase::KeyboardLifted { item_label, from_index, target, .. } = &mut self.phase else {
            return None;
        };
        let clamped = next_index.min(count - 1);
        let gap = destination_index_to_gap(None, *from_index, None, clamped, count);
        let next = SortableTarget { group: None, index: clamped, gap, on_header: false };
        if next == *target {
            return None;
        }
        self.target_noop = clamped == *from_index;
        *target = next.clone();
        let msg = format_announcement(AnnounceKind::MovePreview, item_label, None, clamped + 1, count.max(1), labels);
        self.last_announcement.get_or_insert_with(String::new).clone_from(&msg);
        Some((next, msg))
    }

    pub(crate) fn keyboard_direct_virtual(
        &mut self,
        item_id: String,
        item_label: String,
        index: usize,
        next_index: usize,
        count: usize,
        labels: Option<&LabelsFn>,
    ) -> Option<(SortableMove, String)> {
        if count == 0 {
            return None;
        }
        let clamped = next_index.min(count - 1);
        if clamped == index {
            return None;
        }
        self.reset_drag_tracking();
        self.phase = SortablePhase::Idle;
        let msg = format_announcement(AnnounceKind::DirectMove, &item_label, None, clamped + 1, count.max(1), labels);
        self.last_announcement = Some(msg.clone());
        Some((SortableMove { item_id, from_group: None, from_index: index, to_group: None, to_index: clamped }, msg))
    }

    pub(crate) fn keyboard_commit_virtual(
        &mut self,
        count: usize,
        labels: Option<&LabelsFn>,
    ) -> Option<(String, Option<SortableMove>, String)> {
        self.reset_drag_tracking();
        let prev = std::mem::replace(&mut self.phase, SortablePhase::Idle);
        let SortablePhase::KeyboardLifted { item_id, item_label, from_group, from_index, target } = prev else {
            return None;
        };
        let mv = SortableMove {
            item_id: item_id.clone(),
            from_group,
            from_index,
            to_group: target.group,
            to_index: target.index,
        };
        let noop = mv.is_noop();
        let kind = if noop { AnnounceKind::Kept } else { AnnounceKind::Drop };
        let msg = format_announcement(kind, &item_label, None, target.index + 1, count.max(1), labels);
        self.last_announcement = Some(msg.clone());
        Some((item_id, (!noop).then_some(mv), msg))
    }

    pub(crate) fn keyboard_cancel_virtual(&mut self, labels: Option<&LabelsFn>) -> Option<(String, String)> {
        self.guard = ReleaseGuard::default();
        self.reset_drag_tracking();
        let prev = std::mem::replace(&mut self.phase, SortablePhase::Idle);
        match prev {
            SortablePhase::KeyboardLifted { item_id, item_label, .. } => {
                let msg = format_cancel_announcement(&item_label, labels);
                self.last_announcement = Some(msg.clone());
                Some((item_id, msg))
            }
            SortablePhase::Pressed { .. } | SortablePhase::PointerDragging { .. } | SortablePhase::Idle => None,
        }
    }
}
