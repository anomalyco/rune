//! O(cols + rows) uniform fixed-track `Display::Grid` fast path with `O(dirty)` incremental
//! validation and placement for steady-state mutations.
//!
//! Covers `GridAutoFlow::Row` auto-placed 1x1 grids whose columns are uniform fixed `Length(w)`
//! tracks and whose rows are either uniform fixed `Length(h)` tracks or implicit `auto` tracks
//! filled by uniform definite `Length(h)` items (such as virtualized 2D grids), with non-negative
//! fixed gaps and margins, `BorderBox` sizing, and no spans, explicit placements, `Display::None`,
//! or out-of-flow children.
//!
//! Skips staging `FastGridItem`s and `FastTrack` sizing sweeps while matching `run_track_sizing`
//! and `align_tracks` floating-point addition order bit-for-bit. When container geometry and child
//! slot order are unchanged and `<= MAX_UNIFORM_GRID_DIRTY` children mutated, validates and
//! re-places only the dirty children while keeping all untouched cells and overflow bounds
//! bit-exact.

#![forbid(unsafe_code)]

use taffy::CacheTree;
use taffy::geometry::{Line, Point, Rect, Size};
use taffy::style::{
    AlignContent, AlignItems, AvailableSpace, Contain, CoreStyle, GridAutoFlow, GridContainerStyle,
    GridItemStyle, JustifyItems, LengthPercentage, Overflow,
};
use taffy::style_helpers::TaffyZero;
use taffy::tree::{
    Baselines, Layout, LayoutGridContainer, LayoutInput, LayoutOutput, LayoutPartialTree, NodeId,
    OofCandidates, OofPositioningArea, RequestedAxis, RunMode, SizingMode, TraversePartialTree,
};
use taffy::util::MaybeMath;

use crate::scratch::compute_scrollable_overflow_contribution;
use crate::store::{
    ChildPlacementStyle, MAX_UNIFORM_GRID_DIRTY, OverflowEdges, UniformDirtyEvent,
    UniformDirtyState, UniformGridCache, UniformGridSig, align_uniform_item_axis,
    compute_uniform_track_offsets, fixed_track_length, inspect_uniform_explicit_axis,
    non_neg_length, rect_bits, uniform_track_sum, validate_uniform_child,
};
use crate::style::CompactStyle;
use crate::view::LayoutStoreView;

use super::MAX_FAST_GRID_TRACKS;

#[cfg(test)]
thread_local! {
    static UNIFORM_GRID_HITS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
    static UNIFORM_GRID_INCREMENTAL_HITS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
    static UNIFORM_GRID_CACHE_HITS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
    static UNIFORM_GRID_CHILD_COMPUTES: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
    static UNIFORM_GRID_VALIDATED_CHILDREN: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn uniform_grid_hits() -> u64 {
    UNIFORM_GRID_HITS.with(core::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn uniform_grid_incremental_hits() -> u64 {
    UNIFORM_GRID_INCREMENTAL_HITS.with(core::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn uniform_grid_cache_hits() -> u64 {
    UNIFORM_GRID_CACHE_HITS.with(core::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn uniform_grid_child_computes() -> u64 {
    UNIFORM_GRID_CHILD_COMPUTES.with(core::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn uniform_grid_validated_children() -> u64 {
    UNIFORM_GRID_VALIDATED_CHILDREN.with(core::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn reset_uniform_grid_hits() {
    UNIFORM_GRID_HITS.with(|c| c.set(0));
    UNIFORM_GRID_INCREMENTAL_HITS.with(|c| c.set(0));
    UNIFORM_GRID_CACHE_HITS.with(|c| c.set(0));
    UNIFORM_GRID_CHILD_COMPUTES.with(|c| c.set(0));
    UNIFORM_GRID_VALIDATED_CHILDREN.with(|c| c.set(0));
}

pub(super) struct UniformGridCtx {
    pub(super) inputs: LayoutInput,
    pub(super) col_base: usize,
    pub(super) contain: Contain,
    pub(super) padding: Rect<f32>,
    pub(super) border: Rect<f32>,
    pub(super) padding_border_size: Size<f32>,
    pub(super) min_size: Size<Option<f32>>,
    pub(super) max_size: Size<Option<f32>>,
    pub(super) preferred_size: Size<Option<f32>>,
    pub(super) scrollbar_gutter: Point<f32>,
    pub(super) is_scroll_container: bool,
    pub(super) content_box_inset: Rect<f32>,
    pub(super) align_content: AlignContent,
    pub(super) justify_content: AlignContent,
    pub(super) align_items: AlignItems,
    pub(super) justify_items: JustifyItems,
    pub(super) inner_min_size: Size<Option<f32>>,
    pub(super) inner_node_size: Size<Option<f32>>,
    pub(super) flow: GridAutoFlow,
    pub(super) gap: Size<LengthPercentage>,
}

#[derive(Clone, Copy)]
enum UniformRowSpec {
    Fixed { explicit_rows: usize, row_h: f32 },
    AutoFromItems,
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn build_uniform_sig(
    ctx: &UniformGridCtx,
    cols: usize,
    rows: usize,
    child_count: usize,
    col_w: f32,
    row_h: f32,
    col_gap: f32,
    row_gap: f32,
    rows_are_auto: bool,
) -> UniformGridSig {
    UniformGridSig {
        cols,
        rows,
        child_count,
        col_w: col_w.to_bits(),
        row_h: row_h.to_bits(),
        col_gap: col_gap.to_bits(),
        row_gap: row_gap.to_bits(),
        rows_are_auto,
        known_w: ctx.inputs.known_dimensions.width.map(f32::to_bits),
        known_h: ctx.inputs.known_dimensions.height.map(f32::to_bits),
        preferred_w: ctx.preferred_size.width.map(f32::to_bits),
        preferred_h: ctx.preferred_size.height.map(f32::to_bits),
        min_w: ctx.min_size.width.map(f32::to_bits),
        min_h: ctx.min_size.height.map(f32::to_bits),
        max_w: ctx.max_size.width.map(f32::to_bits),
        max_h: ctx.max_size.height.map(f32::to_bits),
        inner_min_h: ctx.inner_min_size.height.map(f32::to_bits),
        inner_node_h: ctx.inner_node_size.height.map(f32::to_bits),
        padding: rect_bits(ctx.padding),
        border: rect_bits(ctx.border),
        padding_border_size: [
            ctx.padding_border_size.width.to_bits(),
            ctx.padding_border_size.height.to_bits(),
        ],
        content_box_inset: rect_bits(ctx.content_box_inset),
        scrollbar_gutter: [
            ctx.scrollbar_gutter.x.to_bits(),
            ctx.scrollbar_gutter.y.to_bits(),
        ],
        is_scroll_container: ctx.is_scroll_container,
        contain: ctx.contain,
        align_content: ctx.align_content,
        justify_content: ctx.justify_content,
        align_items: ctx.align_items,
        justify_items: ctx.justify_items,
    }
}

#[inline]
fn validate_child_counted<S: CoreStyle + GridItemStyle>(
    cs: &S,
    align_items: AlignItems,
) -> Option<f32> {
    #[cfg(test)]
    UNIFORM_GRID_VALIDATED_CHILDREN.with(|c| c.set(c.get().wrapping_add(1)));
    validate_uniform_child(cs, align_items)
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn place_uniform_child<F>(
    view: &mut LayoutStoreView<'_, F>,
    ctx: &UniformGridCtx,
    order: usize,
    child: NodeId,
    col_left: f32,
    col_right: f32,
    row_top: f32,
    row_bottom: f32,
) -> (f32, f32, Rect<f32>, OofCandidates)
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let area_size = Size {
        width: col_right - col_left,
        height: row_bottom - row_top,
    };
    let ps = {
        let cs = view.get_grid_child_style(child);
        ChildPlacementStyle::extract(&cs, area_size, ctx.justify_items, ctx.align_items)
    };
    let area_minus_m = Size {
        width: (area_size.width - ps.margin.left - ps.margin.right).max(0.0),
        height: (area_size.height - ps.margin.top - ps.margin.bottom).max(0.0),
    };
    let child_input = LayoutInput {
        known_dimensions: Size {
            width: Some(ps.item_w),
            height: Some(ps.item_h),
        },
        known_dimensions_are_definite: Size {
            width: true,
            height: true,
        },
        parent_size: area_size.map(Some),
        available_space: area_minus_m.map(AvailableSpace::Definite),
        sizing_mode: SizingMode::InherentSize,
        axis: RequestedAxis::Both,
        run_mode: RunMode::PerformLayout,
        vertical_margins_are_collapsible: Line::FALSE,
    };
    let mut layout_output = if let Some(cached) = view.cache_get(child, &child_input) {
        #[cfg(test)]
        UNIFORM_GRID_CACHE_HITS.with(|c| c.set(c.get().wrapping_add(1)));
        cached
    } else {
        #[cfg(test)]
        UNIFORM_GRID_CHILD_COMPUTES.with(|c| c.set(c.get().wrapping_add(1)));
        view.compute_child_layout(child, child_input)
    };

    let x = align_uniform_item_axis(
        Line {
            start: col_left,
            end: col_right,
        },
        ps.align_h,
        ps.item_w,
        ps.position,
        ps.inset_h,
        ps.margin.horizontal_components(),
    );
    let y = align_uniform_item_axis(
        Line {
            start: row_top,
            end: row_bottom,
        },
        ps.align_v,
        ps.item_h,
        ps.position,
        ps.inset_v,
        ps.margin.vertical_components(),
    );

    let scrollbar_size = Size {
        width: if ps.overflow.y == Overflow::Scroll {
            ps.scrollbar_width
        } else {
            0.0
        },
        height: if ps.overflow.x == Overflow::Scroll {
            ps.scrollbar_width
        } else {
            0.0
        },
    };
    let mut item_cands = layout_output.oof_candidates.take();
    if !item_cands.is_empty() {
        item_cands.translate(Point { x, y });
    }
    view.set_unrounded_layout(
        child,
        &Layout {
            order: order as u32,
            location: Point { x, y },
            size: Size {
                width: ps.item_w,
                height: ps.item_h,
            },
            scrollable_overflow_rect: layout_output.scrollable_overflow_rect,
            scrollbar_size,
            padding: ps.padding,
            border: ps.border,
            margin: ps.margin,
        },
    );
    let contrib = compute_scrollable_overflow_contribution(
        Point {
            x: x - ctx.border.left,
            y: y - ctx.border.top,
        },
        Size {
            width: ps.item_w,
            height: ps.item_h,
        },
        layout_output.scrollable_overflow_rect,
        ps.overflow,
        ps.contain,
        ctx.is_scroll_container,
    );
    (y, ps.item_h, contrib, item_cands)
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn finish_uniform_output<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    ctx: &UniformGridCtx,
    container_border_box: Size<f32>,
    mut item_overflow_rect: Rect<f32>,
    first_y: f32,
    first_h: f32,
    oof_candidates: OofCandidates,
) -> LayoutOutput
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let abs_inset = ctx.border
        + Rect {
            left: 0.0,
            right: ctx.scrollbar_gutter.x,
            top: 0.0,
            bottom: ctx.scrollbar_gutter.y,
        };
    let oof_positioning_area = Some(OofPositioningArea {
        size: container_border_box - abs_inset.sum_axes(),
        offset: Point {
            x: abs_inset.left,
            y: abs_inset.top,
        },
    });
    if ctx.is_scroll_container {
        item_overflow_rect.right += ctx.padding.right;
        item_overflow_rect.bottom += ctx.padding.bottom;
    }
    let grid_baseline = if ctx.contain.suppresses_baseline() {
        None
    } else {
        Some(first_y + first_h)
    };
    if !view.store.grid_infos.is_empty() {
        view.store.grid_infos.remove(&u64::from(node));
    }
    #[cfg(test)]
    UNIFORM_GRID_HITS.with(|c| c.set(c.get().wrapping_add(1)));

    let mut output = LayoutOutput::from_sizes_and_baselines(
        container_border_box,
        item_overflow_rect,
        Baselines::from_first(grid_baseline),
    );
    output.oof_candidates = oof_candidates;
    output.oof_positioning_area = oof_positioning_area;
    output
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn compute_uniform_size_output(
    ctx: &UniformGridCtx,
    cols: usize,
    rows: usize,
    col_w: f32,
    row_h: f32,
    col_gap: f32,
    row_gap: f32,
    rows_are_auto: bool,
) -> Option<(f32, f32, Size<f32>, Option<LayoutOutput>)> {
    let initial_col_sum = uniform_track_sum(cols, col_w, col_gap);
    if ctx.inputs.run_mode == RunMode::ComputeSize && ctx.inputs.axis == RequestedAxis::Horizontal {
        #[cfg(test)]
        UNIFORM_GRID_HITS.with(|c| c.set(c.get().wrapping_add(1)));
        let width = (initial_col_sum + ctx.content_box_inset.horizontal_axis_sum())
            .maybe_clamp(ctx.min_size.width, ctx.max_size.width)
            .max(ctx.padding_border_size.width);
        return Some((
            initial_col_sum,
            0.0,
            Size::ZERO,
            Some(LayoutOutput::from_outer_size(Size { width, height: 0.0 })),
        ));
    }

    let initial_row_sum = uniform_track_sum(rows, row_h, row_gap);
    if rows_are_auto && ctx.align_content == AlignContent::STRETCH {
        let free = if let Some(avail) = ctx.inner_node_size.height {
            avail - initial_row_sum
        } else {
            ctx.inner_min_size
                .height
                .map_or(0.0, |s| s - initial_row_sum)
        };
        if free > 0.0 {
            return None;
        }
    }

    let resolved_style_size = ctx.inputs.known_dimensions.or(ctx.preferred_size);
    let container_border_box = Size {
        width: resolved_style_size
            .width
            .unwrap_or_else(|| initial_col_sum + ctx.content_box_inset.horizontal_axis_sum())
            .maybe_clamp(ctx.min_size.width, ctx.max_size.width)
            .max(ctx.padding_border_size.width),
        height: resolved_style_size
            .height
            .unwrap_or_else(|| initial_row_sum + ctx.content_box_inset.vertical_axis_sum())
            .maybe_clamp(ctx.min_size.height, ctx.max_size.height)
            .max(ctx.padding_border_size.height),
    };
    if ctx.inputs.run_mode == RunMode::ComputeSize {
        #[cfg(test)]
        UNIFORM_GRID_HITS.with(|c| c.set(c.get().wrapping_add(1)));
        return Some((
            initial_col_sum,
            initial_row_sum,
            container_border_box,
            Some(LayoutOutput::from_outer_size(container_border_box)),
        ));
    }
    Some((initial_col_sum, initial_row_sum, container_border_box, None))
}

enum IncrementalOutcome {
    Done(LayoutOutput),
    NonUniform,
    FallbackFull,
}

#[allow(clippy::too_many_arguments)]
fn try_incremental_uniform_grid<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    ctx: &UniformGridCtx,
    cols: usize,
    rows: usize,
    child_count: usize,
    col_w: f32,
    col_gap: f32,
    row_gap: f32,
    row_spec: UniformRowSpec,
) -> IncrementalOutcome
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let node_key = u64::from(node);
    let Some(cached_ref) = view.store.uniform_grids.get(&node_key) else {
        return IncrementalOutcome::FallbackFull;
    };
    let (expected_auto, expected_row_h) = match row_spec {
        UniformRowSpec::Fixed { row_h, .. } => (false, row_h.to_bits()),
        UniformRowSpec::AutoFromItems => (true, cached_ref.sig.row_h),
    };
    if cached_ref.sig.cols != cols
        || cached_ref.sig.rows != rows
        || cached_ref.sig.child_count != child_count
        || cached_ref.sig.col_w != col_w.to_bits()
        || cached_ref.sig.col_gap != col_gap.to_bits()
        || cached_ref.sig.row_gap != row_gap.to_bits()
        || cached_ref.sig.rows_are_auto != expected_auto
        || cached_ref.sig.row_h != expected_row_h
        || cached_ref.sig.align_items != ctx.align_items
    {
        return IncrementalOutcome::FallbackFull;
    }
    let Some(dirty_slice) = cached_ref.dirty.dirty_slice() else {
        return IncrementalOutcome::FallbackFull;
    };
    let dirty_len = dirty_slice.len();
    let mut dirty_indices = [0u32; MAX_UNIFORM_GRID_DIRTY];
    dirty_indices[..dirty_len].copy_from_slice(dirty_slice);
    let row_h = f32::from_bits(cached_ref.sig.row_h);
    let rows_are_auto = cached_ref.sig.rows_are_auto;
    if ctx.inputs.run_mode == RunMode::PerformLayout
        && cached_ref.sig
            != build_uniform_sig(
                ctx,
                cols,
                rows,
                child_count,
                col_w,
                row_h,
                col_gap,
                row_gap,
                rows_are_auto,
            )
    {
        return IncrementalOutcome::FallbackFull;
    }

    for &ord in &dirty_indices[..dirty_len] {
        let order = ord as usize;
        if order >= child_count {
            return IncrementalOutcome::FallbackFull;
        }
        let child = view.get_child_id(node, order);
        let cs = view.get_grid_child_style(child);
        let Some(eff_h) = validate_child_counted(&cs, ctx.align_items) else {
            return IncrementalOutcome::NonUniform;
        };
        if rows_are_auto && eff_h.to_bits() != row_h.to_bits() {
            return if child_count == 1 {
                IncrementalOutcome::FallbackFull
            } else {
                IncrementalOutcome::NonUniform
            };
        }
    }

    if ctx.inputs.run_mode == RunMode::ComputeSize {
        let Some((_, _, _, Some(out))) = compute_uniform_size_output(
            ctx,
            cols,
            rows,
            col_w,
            row_h,
            col_gap,
            row_gap,
            rows_are_auto,
        ) else {
            return IncrementalOutcome::NonUniform;
        };
        #[cfg(test)]
        UNIFORM_GRID_INCREMENTAL_HITS.with(|c| c.set(c.get().wrapping_add(1)));
        return IncrementalOutcome::Done(out);
    }

    debug_assert!(!view.in_whole_rows_col);
    let Some(mut cached) = view.store.uniform_grids.remove(&node_key) else {
        return IncrementalOutcome::FallbackFull;
    };
    let mut dirty_contribs = [(0u32, Rect::ZERO); MAX_UNIFORM_GRID_DIRTY];
    for (slot_idx, &ord) in dirty_indices[..dirty_len].iter().enumerate() {
        let order = ord as usize;
        let col_left = cached.col_offsets[order % cols];
        let row_top = cached.row_offsets[order / cols];
        let child = view.get_child_id(node, order);
        let (y, item_h, contrib, item_cands) = place_uniform_child(
            view,
            ctx,
            order,
            child,
            col_left,
            col_left + col_w,
            row_top,
            row_top + row_h,
        );
        if !item_cands.is_empty() {
            return IncrementalOutcome::NonUniform;
        }
        if order == 0 {
            cached.first_y = y;
            cached.first_h = item_h;
        }
        dirty_contribs[slot_idx] = (ord, contrib);
    }
    if !cached
        .overflow
        .apply_incremental(&dirty_contribs[..dirty_len])
    {
        return IncrementalOutcome::FallbackFull;
    }
    cached.dirty.step(UniformDirtyEvent::Solved);
    let out = finish_uniform_output(
        view,
        node,
        ctx,
        cached.container_border_box,
        cached.overflow.rect,
        cached.first_y,
        cached.first_h,
        OofCandidates::new(),
    );
    view.store.uniform_grids.insert(node_key, cached);
    #[cfg(test)]
    UNIFORM_GRID_INCREMENTAL_HITS.with(|c| c.set(c.get().wrapping_add(1)));
    IncrementalOutcome::Done(out)
}

pub(super) fn try_compute_uniform_grid<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    ctx: &UniformGridCtx,
) -> Option<LayoutOutput>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let out = try_compute_uniform_grid_inner(view, node, ctx);
    if out.is_none() && !view.store.uniform_grids.is_empty() {
        view.store.uniform_grids.remove(&u64::from(node));
    }
    out
}

fn try_compute_uniform_grid_inner<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    ctx: &UniformGridCtx,
) -> Option<LayoutOutput>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let _ = ctx.col_base;
    if ctx.flow != GridAutoFlow::Row {
        return None;
    }
    let col_gap = non_neg_length(ctx.gap.width.into_raw())?;
    let row_gap = non_neg_length(ctx.gap.height.into_raw())?;
    let child_count = view.child_count(node);
    if child_count == 0 {
        return None;
    }

    let (cols, col_w, row_spec) = {
        let style = &view.store.slots[u64::from(node) as usize].style;
        let (explicit_cols, col_w) =
            inspect_uniform_explicit_axis(style, true, MAX_FAST_GRID_TRACKS)?;
        let col_w = col_w?;
        if explicit_cols == 0 || explicit_cols > MAX_FAST_GRID_TRACKS {
            return None;
        }
        let (explicit_rows, explicit_row_h) =
            inspect_uniform_explicit_axis(style, false, MAX_FAST_GRID_TRACKS)?;
        let total_rows = explicit_rows.max(child_count.div_ceil(explicit_cols));
        if total_rows > MAX_FAST_GRID_TRACKS {
            return None;
        }
        let row_spec = if explicit_rows > 0 {
            let row_h = explicit_row_h?;
            if total_rows > explicit_rows {
                let auto_it = style.grid_auto_rows();
                if auto_it.len() == 0 {
                    return None;
                }
                for t in auto_it {
                    if fixed_track_length(t)?.to_bits() != row_h.to_bits() {
                        return None;
                    }
                }
            }
            UniformRowSpec::Fixed {
                explicit_rows,
                row_h,
            }
        } else {
            let auto_it = style.grid_auto_rows();
            if auto_it.len() == 0 {
                UniformRowSpec::AutoFromItems
            } else {
                let mut auto_h: Option<f32> = None;
                for t in auto_it {
                    let v = fixed_track_length(t)?;
                    match auto_h {
                        Some(prev) if prev.to_bits() != v.to_bits() => return None,
                        None => auto_h = Some(v),
                        _ => {}
                    }
                }
                UniformRowSpec::Fixed {
                    explicit_rows: 0,
                    row_h: auto_h?,
                }
            }
        };
        (explicit_cols, col_w, row_spec)
    };

    let explicit_rows = match row_spec {
        UniformRowSpec::Fixed { explicit_rows, .. } => explicit_rows,
        UniformRowSpec::AutoFromItems => 0,
    };
    let rows = explicit_rows.max(child_count.div_ceil(cols));

    if !view.store.uniform_grids.is_empty() {
        match try_incremental_uniform_grid(
            view,
            node,
            ctx,
            cols,
            rows,
            child_count,
            col_w,
            col_gap,
            row_gap,
            row_spec,
        ) {
            IncrementalOutcome::Done(out) => return Some(out),
            IncrementalOutcome::NonUniform => return None,
            IncrementalOutcome::FallbackFull => {}
        }
    }

    let mut auto_row_h: Option<f32> = None;
    for order in 0..child_count {
        let child = view.get_child_id(node, order);
        let cs = view.get_grid_child_style(child);
        let eff_h = validate_child_counted(&cs, ctx.align_items)?;
        if matches!(row_spec, UniformRowSpec::AutoFromItems) {
            match auto_row_h {
                Some(prev) if prev.to_bits() != eff_h.to_bits() => return None,
                None => auto_row_h = Some(eff_h),
                _ => {}
            }
        }
    }

    let (row_h, rows_are_auto) = match row_spec {
        UniformRowSpec::Fixed { row_h, .. } => (row_h, false),
        UniformRowSpec::AutoFromItems => (auto_row_h?, true),
    };

    let (initial_col_sum, initial_row_sum, container_border_box, early_out) =
        compute_uniform_size_output(
            ctx,
            cols,
            rows,
            col_w,
            row_h,
            col_gap,
            row_gap,
            rows_are_auto,
        )?;
    if let Some(out) = early_out {
        return Some(out);
    }

    debug_assert!(!view.in_whole_rows_col);
    let container_content_box = Size {
        width: (container_border_box.width - ctx.content_box_inset.horizontal_axis_sum()).max(0.0),
        height: (container_border_box.height - ctx.content_box_inset.vertical_axis_sum()).max(0.0),
    };

    let col_offsets = compute_uniform_track_offsets(
        cols,
        col_w,
        col_gap,
        container_content_box.width - initial_col_sum,
        ctx.justify_content,
        ctx.padding.left + ctx.border.left,
    );
    let row_offsets = compute_uniform_track_offsets(
        rows,
        row_h,
        row_gap,
        container_content_box.height - initial_row_sum,
        ctx.align_content,
        ctx.padding.top + ctx.border.top,
    );

    let mut overflow = OverflowEdges::new();
    let mut oof_candidates = OofCandidates::new();
    let mut first_y = 0.0f32;
    let mut first_h = 0.0f32;

    let mut order = 0usize;
    for &row_top in &row_offsets {
        if order >= child_count {
            break;
        }
        let row_bottom = row_top + row_h;
        for &col_left in &col_offsets {
            if order >= child_count {
                break;
            }
            let child = view.get_child_id(node, order);
            let (y, item_h, contrib, mut item_cands) = place_uniform_child(
                view,
                ctx,
                order,
                child,
                col_left,
                col_left + col_w,
                row_top,
                row_bottom,
            );
            if order == 0 {
                first_y = y;
                first_h = item_h;
            }
            if !item_cands.is_empty() {
                oof_candidates.append(&mut item_cands);
            }
            overflow.push_full(order as u32, contrib);
            order += 1;
        }
    }

    let node_key = u64::from(node);
    if oof_candidates.is_empty() && overflow.finite {
        let sig = build_uniform_sig(
            ctx,
            cols,
            rows,
            child_count,
            col_w,
            row_h,
            col_gap,
            row_gap,
            rows_are_auto,
        );
        view.store.uniform_grids.insert(
            node_key,
            UniformGridCache {
                sig,
                container_border_box,
                col_offsets,
                row_offsets,
                first_y,
                first_h,
                overflow,
                dirty: UniformDirtyState::Clean,
            },
        );
    } else if !view.store.uniform_grids.is_empty() {
        view.store.uniform_grids.remove(&node_key);
    }

    Some(finish_uniform_output(
        view,
        node,
        ctx,
        container_border_box,
        overflow.rect,
        first_y,
        first_h,
        oof_candidates,
    ))
}

#[cfg(test)]
#[path = "uniform_tests.rs"]
mod uniform_tests;

#[cfg(test)]
#[path = "uniform_odirty_tests.rs"]
mod uniform_odirty_tests;
