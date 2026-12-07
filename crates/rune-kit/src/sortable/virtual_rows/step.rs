//! Virtual flat-list state-machine transitions for [`SortableState`], avoiding `O(count)`
//! [`SortableLayout`](super::super::SortableLayout) allocations while preserving identical phase
//! invariants, edge auto-scroll, drop-onto, multi-drag, and ARIA announcement semantics.

use rune::machine::Effects;

use super::super::announce::{
    format_cancel_announcement, format_flat_direct_move, format_flat_drop, format_flat_kept,
    format_flat_lift, format_flat_move_preview,
};
use super::super::auto_scroll::{can_auto_scroll, compute_auto_scroll};
use super::super::labels::LabelsFn;
use super::super::layout::{ResolvedDragTarget, destination_index_to_gap};
use super::super::machine::{SLOP, SortableState};
use super::super::types::{
    DropOntoTarget, PointerCommit, ReleaseGuard, SortableDropOnto, SortableEffect, SortableMove,
    SortableMultiMove, SortablePhase, SortableTarget,
};
use super::measure::VirtualDragSnapshot;

impl SortableState {
    pub(crate) fn observe_pointer_virtual(&mut self, point: [f32; 2]) {
        if self.is_held() && self.guard.observe(point) {
            self.phase = SortablePhase::Idle;
            self.guard = ReleaseGuard::default();
            self.reset_drag_tracking();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn pointer_down_virtual(
        &mut self,
        item_id: String,
        item_label: String,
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
        self.dragged_ids = vec![item_id.clone()];
        self.target_noop = true;
        self.drop_onto = None;
        self.phase = SortablePhase::Pressed {
            item_id,
            item_label,
            from_group: None,
            from_index: index,
            start_point: point,
            grab_offset,
        };
    }

    fn update_pointer_drag_target_virtual(
        &mut self,
        point: [f32; 2],
        repeat: bool,
        snap: VirtualDragSnapshot,
        resolve: impl FnOnce(usize, &str, &[String], f32) -> ResolvedDragTarget,
    ) -> bool {
        let SortablePhase::PointerDragging {
            item_id,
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
        self.current_scroll_offset = snap.scroll_offset;
        if self.dragged_rect.is_none_or(|r| r[3] <= 0.0) {
            self.dragged_rect = snap.dragged_rect;
        }
        let dx = point[0] - start_point[0];
        if self.cancel_x.is_some_and(|max| dx.abs() > max) {
            self.target_noop = true;
            self.drop_onto = None;
            *target = None;
            self.auto_scroll_clock = None;
            return false;
        }
        match resolve(*from_index, item_id, &self.dragged_ids, point[1]) {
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

    pub(crate) fn refresh_pointer_target_virtual(
        &mut self,
        point: [f32; 2],
        snap: VirtualDragSnapshot,
        resolve: impl FnOnce(usize, &str, &[String], f32) -> ResolvedDragTarget,
    ) {
        if point[0].is_finite() && point[1].is_finite() {
            let _ = self.update_pointer_drag_target_virtual(point, false, snap, resolve);
        }
    }

    pub(crate) fn resolve_gap_only_virtual(
        &mut self,
        point_y: f32,
        resolve_gap: impl FnOnce(usize, &str, &[String], f32) -> ResolvedDragTarget,
    ) {
        if let SortablePhase::PointerDragging { item_id, from_index, target, .. } = &mut self.phase
        {
            match resolve_gap(*from_index, item_id, &self.dragged_ids, point_y) {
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

    pub(crate) fn step_pointer_move_virtual(
        &mut self,
        point: [f32; 2],
        dt_secs: f32,
        repeat: bool,
        snap: VirtualDragSnapshot,
        resolve: impl FnOnce(usize, &str, &[String], f32) -> ResolvedDragTarget,
    ) -> Effects<SortableEffect> {
        if !point[0].is_finite() || !point[1].is_finite() {
            return Effects::none();
        }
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
                self.dragged_rect = snap.dragged_rect;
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

        if !self.update_pointer_drag_target_virtual(point, repeat, snap, resolve) {
            return Effects::none();
        }

        let Some(viewport_rect) = snap.viewport_rect else {
            return Effects::none();
        };

        if !dt_secs.is_finite() || dt_secs <= 0.0 {
            if can_auto_scroll(
                &self.auto_scroll,
                point[1],
                viewport_rect,
                snap.scroll_offset,
                snap.max_scroll,
            ) {
                return Effects::one(SortableEffect::DragRepeatAfter(self.auto_scroll.interval));
            }
            return Effects::none();
        }

        if let Some(step) = compute_auto_scroll(
            &self.auto_scroll,
            point[1],
            viewport_rect,
            snap.scroll_offset,
            snap.max_scroll,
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

    pub(crate) fn commit_pointer_up_virtual(
        &mut self,
        cancelled: bool,
        multi_resolved: Option<(usize, bool)>,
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
            let (to_index, is_noop) = multi_resolved.unwrap_or((target.index, true));
            if is_noop {
                return (Effects::none(), PointerCommit::None);
            }
            let multi = SortableMultiMove { item_ids: dragged_ids, to_group: None, to_index };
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
        let msg = format_flat_lift(&item_label, index, count, labels);
        self.last_announcement = Some(msg.clone());
        self.phase = SortablePhase::KeyboardLifted {
            item_id,
            item_label,
            from_group: None,
            from_index: index,
            target,
        };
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
        let SortablePhase::KeyboardLifted { item_label, from_index, target, .. } = &mut self.phase
        else {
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
        let msg = format_flat_move_preview(item_label, clamped, count, labels);
        self.last_announcement = Some(msg.clone());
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
        let msg = format_flat_direct_move(&item_label, clamped, count, labels);
        self.last_announcement = Some(msg.clone());
        Some((
            SortableMove {
                item_id,
                from_group: None,
                from_index: index,
                to_group: None,
                to_index: clamped,
            },
            msg,
        ))
    }

    pub(crate) fn keyboard_commit_virtual(
        &mut self,
        count: usize,
        labels: Option<&LabelsFn>,
    ) -> Option<(String, Option<SortableMove>, String)> {
        self.reset_drag_tracking();
        let prev = std::mem::replace(&mut self.phase, SortablePhase::Idle);
        let SortablePhase::KeyboardLifted { item_id, item_label, from_group, from_index, target } =
            prev
        else {
            return None;
        };
        let mv = SortableMove {
            item_id: item_id.clone(),
            from_group,
            from_index,
            to_group: target.group,
            to_index: target.index,
        };
        if mv.is_noop() {
            let msg = format_flat_kept(&item_label, target.index, count, labels);
            self.last_announcement = Some(msg.clone());
            Some((item_id, None, msg))
        } else {
            let msg = format_flat_drop(&item_label, target.index, count, labels);
            self.last_announcement = Some(msg.clone());
            Some((item_id, Some(mv), msg))
        }
    }

    pub(crate) fn keyboard_cancel_virtual(
        &mut self,
        labels: Option<&LabelsFn>,
    ) -> Option<(String, String)> {
        self.guard = ReleaseGuard::default();
        self.reset_drag_tracking();
        let prev = std::mem::replace(&mut self.phase, SortablePhase::Idle);
        match prev {
            SortablePhase::KeyboardLifted { item_id, item_label, .. } => {
                let msg = format_cancel_announcement(&item_label, labels);
                self.last_announcement = Some(msg.clone());
                Some((item_id, msg))
            }
            SortablePhase::Pressed { .. }
            | SortablePhase::PointerDragging { .. }
            | SortablePhase::Idle => None,
        }
    }
}
