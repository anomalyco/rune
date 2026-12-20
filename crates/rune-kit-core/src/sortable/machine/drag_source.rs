//! Read-only geometry adapter shared by eager [`SortableLayout`] and virtualized row snapshots.

use super::super::layout::{
    ResolvedDragTarget, SortableLayout, find_item_rect, resolve_drag_target_allowed,
    resolve_drag_target_with_drop_onto_allowed,
};
use super::super::measure::DropOntoFlags;
use super::super::types::SortableHitPolicy;

/// Read-only geometry adapter shared by eager [`SortableLayout`] and virtualized row snapshots.
pub(crate) trait DragSource {
    fn viewport_rect(&self) -> Option<[f32; 4]>;
    fn horizontal_bounds(&self) -> Option<[f32; 2]>;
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
        hit_policy: SortableHitPolicy,
    ) -> ResolvedDragTarget;
}

const _: Option<&dyn DragSource> = None;

pub(crate) struct LayoutDragSource<'a> {
    pub layout: &'a SortableLayout,
    pub drop_onto_flags: DropOntoFlags<'a>,
    pub allowed_groups: Option<&'a [bool]>,
}

impl DragSource for LayoutDragSource<'_> {
    fn viewport_rect(&self) -> Option<[f32; 4]> {
        self.layout.viewport_rect
    }

    fn horizontal_bounds(&self) -> Option<[f32; 2]> {
        self.layout.horizontal_bounds()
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
        hit_policy: SortableHitPolicy,
    ) -> ResolvedDragTarget {
        if check_drop_onto {
            resolve_drag_target_with_drop_onto_allowed(
                self.layout,
                from_group,
                from_index,
                item_id,
                dragged_ids,
                self.drop_onto_flags,
                pointer_y,
                hit_policy,
                self.allowed_groups,
            )
        } else {
            let (target, noop) = resolve_drag_target_allowed(
                self.layout,
                from_group,
                from_index,
                dragged_ids,
                pointer_y,
                hit_policy,
                self.allowed_groups,
            );
            ResolvedDragTarget::Gap { target, noop }
        }
    }
}
