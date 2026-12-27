//! Read-only geometry adapter shared by eager [`SortableLayout`] and virtualized row snapshots.

use super::super::layout::{
    ResolvedDragTarget, SortableGroupLayout, SortableItemLayout, SortableLayout, find_item_rect,
    resolve_drag_target_allowed, resolve_drag_target_with_drop_onto_allowed,
};
use super::super::measure::DropOntoFlags;
use super::super::types::SortableHitPolicy;

#[inline]
fn transpose_rect(r: [f32; 4]) -> [f32; 4] {
    [r[1], r[0], r[3], r[2]]
}

fn transpose_layout(layout: &SortableLayout) -> SortableLayout {
    SortableLayout {
        groups: layout
            .groups
            .iter()
            .map(|g| SortableGroupLayout {
                id: g.id.clone(),
                label: g.label.clone(),
                header_rect: g.header_rect.map(transpose_rect),
                body_rect: g.body_rect.map(transpose_rect),
                collapsed: g.collapsed,
                items: g
                    .items
                    .iter()
                    .map(|it| SortableItemLayout {
                        id: it.id.clone(),
                        label: it.label.clone(),
                        rect: transpose_rect(it.rect),
                    })
                    .collect(),
            })
            .collect(),
        viewport_rect: layout.viewport_rect.map(transpose_rect),
        scroll_offset: layout.scroll_offset,
        max_scroll: layout.max_scroll,
    }
}

/// Read-only geometry adapter shared by eager [`SortableLayout`] and virtualized row snapshots.
pub(crate) trait DragSource {
    fn is_horizontal(&self) -> bool {
        false
    }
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
    pub horizontal: bool,
    pub scroll_x: f32,
}

impl DragSource for LayoutDragSource<'_> {
    fn is_horizontal(&self) -> bool {
        self.horizontal
    }

    fn viewport_rect(&self) -> Option<[f32; 4]> {
        self.layout.viewport_rect
    }

    fn horizontal_bounds(&self) -> Option<[f32; 2]> {
        self.layout.horizontal_bounds()
    }

    fn scroll_offset(&self) -> f32 {
        if self.horizontal { self.scroll_x } else { self.layout.scroll_offset }
    }

    fn max_scroll(&self) -> f32 {
        if self.horizontal { 0.0 } else { self.layout.max_scroll }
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
        let transposed = self.horizontal.then(|| transpose_layout(self.layout));
        let layout = transposed.as_ref().unwrap_or(self.layout);
        if check_drop_onto {
            resolve_drag_target_with_drop_onto_allowed(
                layout,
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
                layout,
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