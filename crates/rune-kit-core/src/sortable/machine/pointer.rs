//! Pointer-drag half of the sortable state machine: target resolution, edge auto-scroll and drops.

use rune::machine::Effects;

use super::super::auto_scroll::{can_auto_scroll, compute_auto_scroll};
use super::super::layout::{ResolvedDragTarget, SortableLayout, is_multi_move_noop, multi_gap_to_destination_index};
use super::super::measure::{DropOntoCsr, DropOntoFlags};
use super::super::types::{DropOntoTarget, ReleaseGuard};
use super::{
    DragSource, LayoutDragSource, PointerCommit, SLOP, SortableDropOnto, SortableEffect, SortableMove,
    SortableMultiMove, SortablePhase, SortableState, SortableTarget,
};

impl SortableState {
    fn clear_target_if_outside_x(&mut self, pointer_x: f32, bounds_x: Option<[f32; 2]>) -> bool {
        if !self.is_outside_cancel_x(pointer_x, bounds_x) {
            return false;
        }
        if let SortablePhase::PointerDragging { target, .. } = &mut self.phase {
            self.target_noop = true;
            self.drop_onto = None;
            *target = None;
            self.auto_scroll_clock = None;
        }
        true
    }

    /// Updates the active pointer drag's landing target (gap or drop-onto) at `point`.
    /// Returns `true` while dragging inside the configured horizontal cancel policy.
    #[inline(never)]
    fn update_pointer_drag_target(&mut self, point: [f32; 2], repeat: bool, src: &dyn DragSource) -> bool {
        {
            let SortablePhase::PointerDragging { item_id, from_group, from_index, pointer, .. } = &mut self.phase
            else {
                return false;
            };
            if !repeat {
                self.guard.drag_heard(point);
            }
            *pointer = point;
            let scroll_offset = src.scroll_offset();
            if scroll_offset.is_finite() {
                self.current_scroll_offset = scroll_offset;
            }
            if self.dragged_rect.is_none_or(|r| if src.is_horizontal() { r[2] <= 0.0 } else { r[3] <= 0.0 }) {
                self.dragged_rect = src.dragged_rect(from_group.as_deref(), *from_index, item_id);
            }
        }
        if !src.is_horizontal() && self.clear_target_if_outside_x(point[0], src.horizontal_bounds()) {
            return false;
        }
        let hit_policy = self.hit_policy;
        let SortablePhase::PointerDragging { item_id, from_group, from_index, target, .. } = &mut self.phase else {
            unreachable!("phase checked above");
        };
        match src.resolve_target(
            from_group.as_deref(),
            *from_index,
            item_id,
            &self.dragged_ids,
            if src.is_horizontal() { point[0] } else { point[1] },
            true,
            hit_policy,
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

    /// Promotes an armed `Pressed` phase straight into `PointerDragging` (used when
    /// `SortableList::long_press_lift` fires after the long-press hold completes).
    pub(crate) fn lift_pressed_immediately(&mut self) -> bool {
        let SortablePhase::Pressed { item_id, item_label, from_group, from_index, start_point, grab_offset } =
            &self.phase
        else {
            return false;
        };
        if !start_point[0].is_finite() || !start_point[1].is_finite() {
            return false;
        }
        self.phase = SortablePhase::PointerDragging {
            item_id: item_id.clone(),
            item_label: item_label.clone(),
            from_group: from_group.clone(),
            from_index: *from_index,
            start_point: *start_point,
            pointer: *start_point,
            grab_offset: *grab_offset,
            target: None,
        };
        true
    }

    /// Re-resolves the active pointer drag's landing target right before committing on `Phase::Up`.
    pub(crate) fn refresh_pointer_target(&mut self, point: [f32; 2], src: &dyn DragSource) {
        if point[0].is_finite() && point[1].is_finite() {
            let _within_x = self.update_pointer_drag_target(point, false, src);
        } else {
            self.clear_target_if_outside_x(point[0], src.horizontal_bounds());
        }
    }

    /// Re-resolves the active pointer drag's landing target and scroll offset after the scroll
    /// container moves beneath a stationary pointer, without resetting [`ReleaseGuard`].
    pub(crate) fn refresh_pointer_target_on_scroll(&mut self, src: &dyn DragSource) -> Option<[f32; 2]> {
        let point = self.pointer_drag_point()?;
        if !point[0].is_finite() || !point[1].is_finite() {
            return None;
        }
        let _within_x = self.update_pointer_drag_target(point, true, src);
        Some(point)
    }

    pub(in crate::sortable) fn take_drop_onto_candidate(&mut self) -> Option<DropOntoTarget> {
        self.drop_onto.take()
    }

    pub(in crate::sortable) fn restore_drop_onto_candidate(&mut self, candidate: DropOntoTarget) {
        if let SortablePhase::PointerDragging { target, .. } = &mut self.phase {
            self.target_noop = true;
            self.drop_onto = Some(candidate);
            *target = None;
        }
    }

    /// Falls back to gap / group-header target resolution after `can_drop_onto` rejects an item.
    #[inline(never)]
    pub(crate) fn resolve_gap_only(&mut self, point_y: f32, src: &dyn DragSource) {
        let hit_policy = self.hit_policy;
        if let SortablePhase::PointerDragging { item_id, from_group, from_index, target, .. } = &mut self.phase {
            match src.resolve_target(
                from_group.as_deref(),
                *from_index,
                item_id,
                &self.dragged_ids,
                point_y,
                false,
                hit_policy,
            ) {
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

    #[inline(never)]
    pub(crate) fn step_pointer_drag_move(
        &mut self,
        point: [f32; 2],
        dt_secs: f32,
        repeat: bool,
        src: &dyn DragSource,
    ) -> Effects<SortableEffect> {
        if !point[0].is_finite() || !point[1].is_finite() {
            self.clear_target_if_outside_x(point[0], src.horizontal_bounds());
            return Effects::none();
        }
        if let SortablePhase::Pressed { item_id, item_label, from_group, from_index, start_point, grab_offset } =
            &mut self.phase
        {
            if !start_point[0].is_finite() || !start_point[1].is_finite() {
                return Effects::none();
            }
            self.guard.drag_heard(point);
            let dx = f64::from(point[0]) - f64::from(start_point[0]);
            let dy = f64::from(point[1]) - f64::from(start_point[1]);
            if dx.hypot(dy) < f64::from(SLOP) {
                return Effects::none();
            }
            if self.dragged_rect.is_none_or(|r| if src.is_horizontal() { r[2] <= 0.0 } else { r[3] <= 0.0 }) {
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

        if src.is_horizontal() {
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
        if drop_onto_flags.is_empty() {
            return self.step_pointer_move_with_drop_onto_flags(
                point,
                dt_secs,
                repeat,
                layout,
                DropOntoFlags::EMPTY,
            );
        }
        let csr = DropOntoCsr::from_nested(drop_onto_flags);
        self.step_pointer_move_with_drop_onto_flags(point, dt_secs, repeat, layout, csr.as_flags())
    }

    pub(crate) fn step_pointer_move_with_drop_onto_flags(
        &mut self,
        point: [f32; 2],
        dt_secs: f32,
        repeat: bool,
        layout: &SortableLayout,
        drop_onto_flags: DropOntoFlags<'_>,
    ) -> Effects<SortableEffect> {
        self.step_pointer_drag_move(
            point,
            dt_secs,
            repeat,
            &LayoutDragSource { layout, drop_onto_flags, allowed_groups: None, horizontal: false, scroll_x: 0.0 },
        )
    }

    #[inline(never)]
    pub(crate) fn finish_pointer_up(
        &mut self,
        cancelled: bool,
        resolve_multi: &mut dyn FnMut(&SortableTarget, &[String]) -> (usize, bool),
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
        self.finish_pointer_up(cancelled, &mut |target, dragged_ids| {
            let to_index = multi_gap_to_destination_index(layout, target.group.as_deref(), target.gap, dragged_ids);
            (to_index, is_multi_move_noop(layout, target.group.as_deref(), to_index, dragged_ids))
        })
    }
}
