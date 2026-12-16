//! Root viewport setup and iterative `Display::None` / `PerformHiddenLayout` subtree clearing.

use crate::geom::{AvailableSpace, Line, MaybeMath, MaybeResolve, Point, ResolveOrZero, Size};
use crate::store::{LayoutStore, SlotId};
use crate::types::{
    BoxSizing, Layout, LayoutInput, LayoutOutput, Overflow, RequestedAxis, RunMode, SizingMode,
};

use super::aspect::container_aspect_override;

/// Builds the root node's [`LayoutInput`] from viewport `available_space`.
pub(crate) fn root_layout_input(
    store: &LayoutStore,
    root: SlotId,
    available_space: Size<AvailableSpace>,
) -> LayoutInput {
    let style = &store.styles[root.0 as usize];
    let known_dimensions = available_space.map(AvailableSpace::into_option);
    let parent_size = known_dimensions;
    let padding = style.padding().resolve_or_zero(parent_size.width);
    let border = style.border().resolve_or_zero(parent_size.width);
    let pb_sum = (padding + border).sum_axes();
    let adj = if style.box_sizing() == BoxSizing::ContentBox { pb_sum } else { Size::ZERO };
    let ov = container_aspect_override(style, parent_size, Size::NONE, SizingMode::InherentSize);
    let raw_size = ov.map_or_else(|| style.size(), |o| o.size);
    let ratio = ov.map_or_else(|| style.aspect_ratio(), |o| o.aspect_ratio);
    let min_size = style.min_size().maybe_resolve(parent_size).maybe_apply_aspect_ratio(ratio).maybe_add(adj);
    let max_size = style.max_size().maybe_resolve(parent_size).maybe_apply_aspect_ratio(ratio).maybe_add(adj);
    let style_size = raw_size
        .maybe_resolve(parent_size)
        .maybe_apply_aspect_ratio(ratio)
        .maybe_add(adj)
        .maybe_clamp(min_size, max_size)
        .maybe_max(pb_sum);
    let margin = style.margin().resolve_or_zero(parent_size.width);
    let avail = Size {
        width: available_space.width.maybe_sub(margin.horizontal_axis_sum()).maybe_max(0.0),
        height: available_space.height.maybe_sub(margin.vertical_axis_sum()).maybe_max(0.0),
    };
    let root_known = style_size;
    LayoutInput {
        run_mode: RunMode::PerformLayout,
        sizing_mode: SizingMode::InherentSize,
        axis: RequestedAxis::Both,
        known_dimensions: root_known,
        known_dimensions_are_definite: Size {
            width: root_known.width.is_some(),
            height: root_known.height.is_some(),
        },
        parent_size,
        available_space: avail,
        vertical_margins_are_collapsible: Line::FALSE,
    }
}

/// Writes the resolved layout onto the root slot after `solve_root` completes.
pub(crate) fn commit_root_layout(
    store: &mut LayoutStore,
    root: SlotId,
    available_space: Size<AvailableSpace>,
    out: &LayoutOutput,
) {
    let idx = root.0 as usize;
    let parent_w = available_space.width.into_option();
    let style = &store.styles[idx];
    let padding = style.padding().resolve_or_zero(parent_w);
    let border = style.border().resolve_or_zero(parent_w);
    let margin = style.margin().resolve_or_zero(parent_w);
    let overflow = style.overflow();
    let sw = style.scrollbar_width();
    let scrollbar_size = Size {
        width: if overflow.y == Overflow::Scroll { sw } else { 0.0 },
        height: if overflow.x == Overflow::Scroll { sw } else { 0.0 },
    };
    store.set_box_layout(
        idx,
        &Layout {
            order: 0,
            location: Point::ZERO,
            size: out.size,
            scrollable_overflow_rect: out.scrollable_overflow_rect,
            scrollbar_size,
            border,
            padding,
            margin,
        },
    );
}

/// Iteratively clears `BoxLayout` across the entire subtree rooted at `slot` in `O(1)` OS stack.
pub(crate) fn clear_hidden_subtree(store: &mut LayoutStore, root: SlotId) -> LayoutOutput {
    let base = store.scratch.hidden_stack.len();
    store.scratch.hidden_stack.push(root.0);
    while store.scratch.hidden_stack.len() > base {
        let s = store.scratch.hidden_stack.pop().expect("len > base");
        let idx = s as usize;
        store.clear_box_layout(idx);
        store.caches[idx].clear(&mut store.cache_overflow[idx], &mut store.cache_overflows);
        let m = store.meta[idx];
        let start = m.child_start as usize;
        let end = start + m.child_len() as usize;
        store.scratch.hidden_stack.reserve(end - start);
        for &child in &store.curr_children[start..end] {
            store.scratch.hidden_stack.push(child);
        }
    }
    LayoutOutput::HIDDEN
}