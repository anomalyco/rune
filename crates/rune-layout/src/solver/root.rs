//! Root viewport setup and iterative `Display::None` / `PerformHiddenLayout` subtree clearing.

use crate::geom::{AvailableSpace, Line, MaybeMath, MaybeResolve, Point, ResolveOrZero, Size};
use crate::store::{LayoutStore, SlotId};
use crate::types::{
    BoxSizing, Layout, LayoutInput, LayoutOutput, Overflow, RequestedAxis, RunMode, SizingMode,
};

use super::aspect::{
    container_aspect_override, finite_non_neg, finite_opt, finite_or_zero, finite_rect,
    finite_rect_non_neg, finite_size_non_neg, finite_size_opt, finite_sum_axes,
    sanitize_available_space, sanitize_min_max,
};

/// Builds the root node's [`LayoutInput`] from viewport `available_space`.
pub(crate) fn root_layout_input(
    store: &LayoutStore,
    root: SlotId,
    available_space: Size<AvailableSpace>,
) -> LayoutInput {
    let style = &store.styles[root.0 as usize];
    let available_space = available_space.map(sanitize_available_space);
    let parent_size = finite_size_opt(available_space.map(AvailableSpace::into_option));
    let padding = finite_rect_non_neg(style.padding().resolve_or_zero(parent_size.width));
    let border = finite_rect_non_neg(style.border().resolve_or_zero(parent_size.width));
    let pb_sum = finite_sum_axes(finite_rect_non_neg(padding + border));
    let adj = if style.box_sizing() == BoxSizing::ContentBox { pb_sum } else { Size::ZERO };
    let ov = container_aspect_override(style, parent_size, Size::NONE, SizingMode::InherentSize);
    let raw_size = ov.map_or_else(|| style.size(), |o| o.size);
    let ratio = ov.map_or_else(
        || style.aspect_ratio().filter(|&r| r.is_finite() && r > 0.0),
        |o| o.aspect_ratio,
    );
    let (min_size, max_size) = sanitize_min_max(
        style.min_size().maybe_resolve(parent_size).map(finite_opt).maybe_apply_aspect_ratio(ratio).maybe_add(adj),
        style.max_size().maybe_resolve(parent_size).map(finite_opt).maybe_apply_aspect_ratio(ratio).maybe_add(adj),
    );
    let style_size = finite_size_opt(
        raw_size
            .maybe_resolve(parent_size)
            .map(finite_opt)
            .maybe_apply_aspect_ratio(ratio)
            .maybe_add(adj),
    )
    .maybe_clamp(min_size, max_size)
    .maybe_max(pb_sum);
    let margin = finite_rect(style.margin().resolve_or_zero(parent_size.width));
    let margin_w = finite_or_zero(margin.horizontal_axis_sum());
    let margin_h = finite_or_zero(margin.vertical_axis_sum());
    let avail = Size {
        width: sanitize_available_space(available_space.width.maybe_sub(margin_w).maybe_max(0.0)),
        height: sanitize_available_space(available_space.height.maybe_sub(margin_h).maybe_max(0.0)),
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
    let parent_w = finite_opt(available_space.width.into_option());
    let style = &store.styles[idx];
    let padding = finite_rect_non_neg(style.padding().resolve_or_zero(parent_w));
    let border = finite_rect_non_neg(style.border().resolve_or_zero(parent_w));
    let margin = finite_rect(style.margin().resolve_or_zero(parent_w));
    let overflow = style.overflow();
    let sw = finite_non_neg(style.scrollbar_width());
    let scrollbar_size = Size {
        width: if overflow.y == Overflow::Scroll { sw } else { 0.0 },
        height: if overflow.x == Overflow::Scroll { sw } else { 0.0 },
    };
    store.set_box_layout(
        idx,
        &Layout {
            order: 0,
            location: Point::ZERO,
            size: finite_size_non_neg(out.size),
            scrollable_overflow_rect: finite_rect(out.scrollable_overflow_rect),
            scrollbar_size,
            border,
            padding,
            margin,
        },
    );
}

/// Iteratively clears `BoxLayout` across the entire subtree rooted at `slot` in `O(1)` OS stack.
pub(crate) fn clear_hidden_subtree(store: &mut LayoutStore, root: SlotId) -> LayoutOutput {
    if store.scratch.baseline_probe_depth != 0 { return LayoutOutput::HIDDEN; }
    let root_idx = root.0 as usize;
    if store.meta[root_idx].is_hidden_cleared() {
        store.caches[root_idx]
            .clear(&mut store.cache_overflow[root_idx], &mut store.cache_overflows);
        return LayoutOutput::HIDDEN;
    }
    let base = store.scratch.hidden_stack.len();
    store.scratch.hidden_stack.push(root.0);
    while store.scratch.hidden_stack.len() > base {
        let s = store.scratch.hidden_stack.pop().expect("len > base");
        let idx = s as usize;
        if store.meta[idx].is_hidden_cleared() {
            store.caches[idx].clear(&mut store.cache_overflow[idx], &mut store.cache_overflows);
            continue;
        }
        store.clear_box_layout(idx);
        store.caches[idx].clear(&mut store.cache_overflow[idx], &mut store.cache_overflows);
        if store.styles[idx].is_hidden() {
            store.set_hidden_cleared(idx);
        }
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