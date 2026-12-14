//! Zero-allocation scratch-backed fast-path for regular 1x1 CSS Grids.
//!
//! Covers uniform/explicit-track LTR grids (`length`, definite `percent`, `minmax(length|auto, fr)`,
//! and `auto` tracks with pure auto-flow or explicit 1x1 placement) using
//! [`crate::scratch::SolverScratch`], falling back cleanly to `taffy::compute_grid_layout` for
//! exotic CSS Grid features or when `DetailedGridInfo` is required.

#![forbid(unsafe_code)]

mod place;
mod track;

use taffy::geometry::{AbstractAxis, Line, Point, Rect, Size};
use taffy::style::{
    AlignItemsKeyword, AvailableSpace, BoxGenerationMode, BoxSizing, CheapCloneStr, CompactLength,
    CoreStyle, Direction, GenericGridTemplateComponent, GenericRepetition, GridAutoFlow,
    GridContainerStyle, GridItemStyle, GridPlacement, LengthPercentage, MaxTrackSizingFunction,
    MinTrackSizingFunction, Overflow, RepetitionCount, TrackSizingFunction,
};
use taffy::style_helpers::TaffyZero;
use taffy::tree::{
    Baselines, LayoutGridContainer, LayoutInput, LayoutOutput, NodeId, OofCandidates,
    OofPositioningArea, RequestedAxis, RunMode, SizingMode, TraversePartialTree,
};
use taffy::util::{MaybeMath, MaybeResolve, ResolveOrZero};

use crate::scratch::{FastGridItem, FastTrack, SizeAxisExt, no_calc};
use crate::style::CompactStyle;
use crate::view::LayoutStoreView;
use place::align_and_position_item;
use track::{align_tracks, min_content_contribution, run_track_sizing};

const MAX_FAST_GRID_TRACKS: usize = 10_000;

#[derive(Clone, Copy)]
enum SimplePlace {
    Auto,
    Definite(u32),
}

#[inline(always)]
fn parse_simple_placement<S: CheapCloneStr>(line: Line<GridPlacement<S>>) -> Option<SimplePlace> {
    match (line.start, line.end) {
        (GridPlacement::Auto, GridPlacement::Auto)
        | (GridPlacement::Auto, GridPlacement::Span(1))
        | (GridPlacement::Span(1), GridPlacement::Auto) => Some(SimplePlace::Auto),
        (GridPlacement::Line(s), GridPlacement::Auto)
        | (GridPlacement::Line(s), GridPlacement::Span(1))
            if s.as_i16() > 0 =>
        {
            Some(SimplePlace::Definite((s.as_i16() - 1) as u32))
        }
        (GridPlacement::Line(s), GridPlacement::Line(e))
            if s.as_i16() > 0 && e.as_i16() == s.as_i16() + 1 =>
        {
            Some(SimplePlace::Definite((s.as_i16() - 1) as u32))
        }
        _ => None,
    }
}

#[inline(always)]
fn track_is_fast(t: TrackSizingFunction, definite_axis: bool) -> bool {
    let min_ok = match t.min.into_raw().tag() {
        CompactLength::LENGTH_TAG | CompactLength::AUTO_TAG => true,
        CompactLength::PERCENT_TAG => definite_axis,
        _ => false,
    };
    let max_ok = match t.max.into_raw().tag() {
        CompactLength::LENGTH_TAG | CompactLength::AUTO_TAG | CompactLength::FR_TAG => true,
        CompactLength::PERCENT_TAG => definite_axis,
        _ => false,
    };
    min_ok && max_ok
}

#[inline(always)]
fn gap_is_fast(gap: LengthPercentage, definite_axis: bool) -> bool {
    match gap.into_raw().tag() {
        CompactLength::LENGTH_TAG => true,
        CompactLength::PERCENT_TAG => definite_axis,
        _ => false,
    }
}

fn expand_explicit_axis<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    is_col: bool,
    definite_axis: bool,
    gap: LengthPercentage,
) -> Option<usize>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    {
        let style = view.get_grid_container_style(node);
        let auto_ok = if is_col {
            style.grid_auto_columns().all(|t| track_is_fast(t, definite_axis))
        } else {
            style.grid_auto_rows().all(|t| track_is_fast(t, definite_axis))
        };
        if !auto_ok {
            return None;
        }
    }
    let tracks_vec = if is_col {
        &mut view.store.scratch.grid_cols
    } else {
        &mut view.store.scratch.grid_rows
    };
    tracks_vec.push(FastTrack::gutter(LengthPercentage::ZERO));
    let comp_count = {
        let style = view.get_grid_container_style(node);
        let list = if is_col {
            style.grid_template_columns()
        } else {
            style.grid_template_rows()
        };
        list.map_or(0, |it| it.len())
    };
    let mut explicit = 0usize;
    for comp_i in 0..comp_count {
        let mut single_track: Option<TrackSizingFunction> = None;
        let mut rep_count = 0usize;
        let mut rep_len = 0usize;
        {
            let style = view.get_grid_container_style(node);
            let comp = if is_col {
                style.grid_template_columns().unwrap().nth(comp_i).unwrap()
            } else {
                style.grid_template_rows().unwrap().nth(comp_i).unwrap()
            };
            match comp {
                GenericGridTemplateComponent::Single(t) => {
                    if !track_is_fast(t, definite_axis) {
                        return None;
                    }
                    single_track = Some(t);
                }
                GenericGridTemplateComponent::Repeat(rep) => {
                    let RepetitionCount::Count(n) = rep.count() else {
                        return None;
                    };
                    if rep.lines_names().any(|mut names| names.next().is_some())
                        || !rep.tracks().all(|t| track_is_fast(t, definite_axis))
                    {
                        return None;
                    }
                    rep_count = n as usize;
                    rep_len = rep.tracks().len();
                }
            }
        }
        if let Some(t) = single_track {
            if explicit >= MAX_FAST_GRID_TRACKS {
                return None;
            }
            let tracks_vec = if is_col {
                &mut view.store.scratch.grid_cols
            } else {
                &mut view.store.scratch.grid_rows
            };
            if explicit > 0 {
                tracks_vec.push(FastTrack::gutter(gap));
            }
            tracks_vec.push(FastTrack::track(t.min, t.max));
            explicit += 1;
        } else {
            if explicit.saturating_add(rep_count.saturating_mul(rep_len)) > MAX_FAST_GRID_TRACKS {
                return None;
            }
            for _ in 0..rep_count {
                for ti in 0..rep_len {
                    let t = {
                        let style = view.get_grid_container_style(node);
                        let comp = if is_col {
                            style.grid_template_columns().unwrap().nth(comp_i).unwrap()
                        } else {
                            style.grid_template_rows().unwrap().nth(comp_i).unwrap()
                        };
                        let GenericGridTemplateComponent::Repeat(rep) = comp else {
                            unreachable!()
                        };
                        rep.tracks().nth(ti).unwrap()
                    };
                    let tracks_vec = if is_col {
                        &mut view.store.scratch.grid_cols
                    } else {
                        &mut view.store.scratch.grid_rows
                    };
                    if explicit > 0 {
                        tracks_vec.push(FastTrack::gutter(gap));
                    }
                    tracks_vec.push(FastTrack::track(t.min, t.max));
                    explicit += 1;
                }
            }
        }
    }
    Some(explicit)
}

/// Attempts to compute CSS Grid layout for `node` using `view.store.scratch` with zero heap
/// allocations on warm resizes. Returns `None` for exotic grids so the caller falls back to
/// `taffy::compute_grid_layout`.
pub(crate) fn try_compute_grid_layout<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    inputs: LayoutInput,
) -> Option<LayoutOutput>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let col_base = view.store.scratch.grid_cols.len();
    let row_base = view.store.scratch.grid_rows.len();
    let item_base = view.store.scratch.grid_items.len();
    let occ_base = view.store.scratch.grid_occ.len();
    let out = try_compute_grid_inner(view, node, inputs, col_base, row_base, item_base, occ_base);
    view.store.scratch.note_grid_peaks();
    view.store.scratch.grid_cols.truncate(col_base);
    view.store.scratch.grid_rows.truncate(row_base);
    view.store.scratch.grid_items.truncate(item_base);
    view.store.scratch.grid_occ.truncate(occ_base);
    out
}

#[allow(clippy::too_many_arguments)]
fn try_compute_grid_inner<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    inputs: LayoutInput,
    col_base: usize,
    row_base: usize,
    item_base: usize,
    occ_base: usize,
) -> Option<LayoutOutput>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let LayoutInput { known_dimensions, parent_size, available_space, run_mode, .. } = inputs;

    let (
        contain, padding, border, padding_border_size, min_size, max_size, preferred_size,
        scrollbar_gutter, is_scroll_container, content_box_inset, align_content, justify_content,
        align_items, justify_items, available_grid_space, outer_node_size, inner_min_size,
        inner_max_size, mut inner_node_size, flow, gap,
    ) = {
        let style = view.get_grid_container_style(node);
        if style.direction() != Direction::Ltr
            || style.grid_template_area_row_count() > 0
            || style.grid_template_area_column_count() > 0
            || style.grid_template_areas().is_some_and(|it| it.into_iter().next().is_some())
            || style
                .grid_template_column_names()
                .is_some_and(|mut it| it.any(|mut names| names.next().is_some()))
            || style
                .grid_template_row_names()
                .is_some_and(|mut it| it.any(|mut names| names.next().is_some()))
        {
            return None;
        }
        let flow = style.grid_auto_flow();
        if flow.is_dense() {
            return None;
        }
        let contain = style.contain();
        let aspect_ratio = style.aspect_ratio();
        let padding = style.padding().resolve_or_zero(parent_size.width, no_calc);
        let border = style.border().resolve_or_zero(parent_size.width, no_calc);
        let padding_border = padding + border;
        let padding_border_size = padding_border.sum_axes();
        let box_adj =
            if style.box_sizing() == BoxSizing::ContentBox { padding_border_size } else { Size::ZERO };

        let min_size = style.min_size().maybe_resolve(parent_size, no_calc).maybe_apply_aspect_ratio(aspect_ratio).maybe_add(box_adj);
        let max_size = style.max_size().maybe_resolve(parent_size, no_calc).maybe_apply_aspect_ratio(aspect_ratio).maybe_add(box_adj);
        let preferred_size = if inputs.sizing_mode == SizingMode::InherentSize {
            style.size().maybe_resolve(parent_size, no_calc).maybe_apply_aspect_ratio(aspect_ratio).maybe_add(box_adj)
        } else {
            Size::NONE
        };
        let overflow = style.overflow();
        let scrollbar_gutter = overflow.transpose().map(|o| match o {
            Overflow::Scroll => style.scrollbar_width(),
            _ => 0.0,
        });
        let is_scroll_container = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
        let mut content_box_inset = padding_border;
        content_box_inset.bottom += scrollbar_gutter.y;
        content_box_inset.right += scrollbar_gutter.x;

        let align_content = style.grid_align_content(AbstractAxis::Block);
        let justify_content = style.grid_align_content(AbstractAxis::Inline);
        let align_items = style.align_items();
        let justify_items = style.justify_items();
        let constrained_avail = known_dimensions
            .or(preferred_size)
            .map(|sz| sz.map(AvailableSpace::Definite))
            .unwrap_or(available_space)
            .maybe_clamp(min_size, max_size)
            .maybe_max(padding_border_size);
        let available_grid_space = Size {
            width: constrained_avail.width.map_definite_value(|s| s - content_box_inset.horizontal_axis_sum()),
            height: constrained_avail.height.map_definite_value(|s| s - content_box_inset.vertical_axis_sum()),
        };
        let outer_node_size = known_dimensions.or(preferred_size).maybe_clamp(min_size, max_size).maybe_max(padding_border_size);
        let inner_min_size = min_size.maybe_sub(content_box_inset.sum_axes());
        let inner_max_size = max_size.maybe_sub(content_box_inset.sum_axes());
        let inner_node_size = Size {
            width: outer_node_size.width.map(|s| s - content_box_inset.horizontal_axis_sum()),
            height: outer_node_size.height.map(|s| s - content_box_inset.vertical_axis_sum()),
        };
        let gap = style.gap();
        if !gap_is_fast(gap.width, outer_node_size.width.is_some())
            || !gap_is_fast(gap.height, outer_node_size.height.is_some())
        {
            return None;
        }
        (
            contain, padding, border, padding_border_size, min_size, max_size, preferred_size,
            scrollbar_gutter, is_scroll_container, content_box_inset, align_content, justify_content,
            align_items, justify_items, available_grid_space, outer_node_size, inner_min_size,
            inner_max_size, inner_node_size, flow, gap,
        )
    };

    if run_mode == RunMode::ComputeSize {
        if let Size { width: Some(width), height: Some(height) } = outer_node_size {
            return Some(LayoutOutput::from_outer_size(Size { width, height }));
        }
        if inputs.axis == RequestedAxis::Horizontal
            && let Some(width) = outer_node_size.width
        {
            return Some(LayoutOutput::from_outer_size(Size { width, height: 0.0 }));
        }
    }

    let explicit_cols = expand_explicit_axis(view, node, true, outer_node_size.width.is_some(), gap.width)?;
    let explicit_rows = expand_explicit_axis(view, node, false, outer_node_size.height.is_some(), gap.height)?;

    let child_count = view.child_count(node);
    view.store.scratch.grid_items.reserve(child_count);
    let mut all_auto = true;
    let mut all_definite = true;
    let mut max_def_col = 0usize;
    let mut max_def_row = 0usize;

    for order in 0..child_count {
        let child = view.get_child_id(node, order);
        let item = {
            let cs = view.get_grid_child_style(child);
            if cs.box_generation_mode() == BoxGenerationMode::None
                || cs.position().is_out_of_flow()
                || cs.aspect_ratio().is_some()
                || cs.is_replaced()
                || cs.is_compressible_replaced()
            {
                return None;
            }
            let size = cs.size();
            if size.width.is_sizing_keyword() || size.height.is_sizing_keyword() {
                return None;
            }
            let item_dir = cs.direction();
            let justify_self = cs.justify_self().unwrap_or(justify_items).resolve_self_relative(item_dir, Direction::Ltr, true);
            let align_self = cs.align_self().unwrap_or(align_items).resolve_self_relative(item_dir, Direction::Ltr, false);
            if align_self.keyword == AlignItemsKeyword::Baseline {
                return None;
            }
            let col_p = parse_simple_placement(cs.grid_column())?;
            let row_p = parse_simple_placement(cs.grid_row())?;
            let (col_idx, row_idx) = match (col_p, row_p) {
                (SimplePlace::Auto, SimplePlace::Auto) => {
                    all_definite = false;
                    (0u32, 0u32)
                }
                (SimplePlace::Definite(c), SimplePlace::Definite(r)) => {
                    all_auto = false;
                    max_def_col = max_def_col.max(c as usize);
                    max_def_row = max_def_row.max(r as usize);
                    (c, r)
                }
                _ => return None,
            };
            FastGridItem {
                node: child,
                order: order as u32,
                col_track: col_idx,
                row_track: row_idx,
                size,
                min_size: cs.min_size(),
                max_size: cs.max_size(),
                padding: cs.padding(),
                border: cs.border(),
                margin: cs.margin(),
                overflow: cs.overflow(),
                contain: cs.contain(),
                scrollbar_width: cs.scrollbar_width(),
                box_sizing: cs.box_sizing(),
                position: cs.position(),
                justify_self,
                align_self,
                min_content_cache: Size::NONE,
                max_content_cache: Size::NONE,
                minimum_cache: Size::NONE,
                known_dims_cache: None,
                y_position: 0.0,
                height: 0.0,
            }
        };
        view.store.scratch.grid_items.push(item);
    }

    if !all_auto && !all_definite {
        return None;
    }

    let item_end = view.store.scratch.grid_items.len();
    let item_count = item_end - item_base;

    let (total_cols, total_rows) = if all_auto {
        if item_count == 0 {
            (explicit_cols, explicit_rows)
        } else if flow == GridAutoFlow::Row {
            let cols = explicit_cols.max(1);
            let rows = explicit_rows.max(item_count.div_ceil(cols));
            if cols > MAX_FAST_GRID_TRACKS || rows > MAX_FAST_GRID_TRACKS {
                return None;
            }
            for (k, it) in view.store.scratch.grid_items[item_base..item_end].iter_mut().enumerate() {
                it.col_track = (2 * (k % cols) + 1) as u32;
                it.row_track = (2 * (k / cols) + 1) as u32;
            }
            (cols, rows)
        } else {
            let rows = explicit_rows.max(1);
            let cols = explicit_cols.max(item_count.div_ceil(rows));
            if cols > MAX_FAST_GRID_TRACKS || rows > MAX_FAST_GRID_TRACKS {
                return None;
            }
            for (k, it) in view.store.scratch.grid_items[item_base..item_end].iter_mut().enumerate() {
                it.col_track = (2 * (k / rows) + 1) as u32;
                it.row_track = (2 * (k % rows) + 1) as u32;
            }
            (cols, rows)
        }
    } else {
        let cols = explicit_cols.max(max_def_col + 1);
        let rows = explicit_rows.max(max_def_row + 1);
        if cols > MAX_FAST_GRID_TRACKS || rows > MAX_FAST_GRID_TRACKS {
            return None;
        }
        if item_count > 1 {
            let cells = cols.checked_mul(rows)?;
            if cells > 1_000_000 {
                return None;
            }
            let words = cells.div_ceil(64);
            view.store.scratch.grid_occ.resize(occ_base + words, 0);
            let s = &mut view.store.scratch;
            let occ = &mut s.grid_occ[occ_base..occ_base + words];
            for it in &s.grid_items[item_base..item_end] {
                let bit = (it.row_track as usize) * cols + (it.col_track as usize);
                let mask = 1u64 << (bit & 63);
                let word = &mut occ[bit >> 6];
                if (*word & mask) != 0 {
                    return None;
                }
                *word |= mask;
            }
        }
        for it in &mut view.store.scratch.grid_items[item_base..item_end] {
            it.col_track = 2 * it.col_track + 1;
            it.row_track = 2 * it.row_track + 1;
        }
        (cols, rows)
    };

    append_implicit_tracks(view, node, true, explicit_cols, total_cols, gap.width);
    append_implicit_tracks(view, node, false, explicit_rows, total_rows, gap.height);
    let col_end = view.store.scratch.grid_cols.len();
    let row_end = view.store.scratch.grid_rows.len();

    run_track_sizing(
        view,
        AbstractAxis::Inline,
        inner_min_size.width,
        inner_max_size.width,
        justify_content,
        available_grid_space,
        inner_node_size,
        (col_base, col_end),
        (row_base, row_end),
        (item_base, item_end),
        false,
    );
    let initial_col_sum: f32 = view.store.scratch.grid_cols[col_base..col_end].iter().map(|t| t.base_size).sum();
    inner_node_size.width = inner_node_size.width.or(Some(initial_col_sum));

    if run_mode == RunMode::ComputeSize && inputs.axis == RequestedAxis::Horizontal {
        let width = (initial_col_sum + content_box_inset.horizontal_axis_sum())
            .maybe_clamp(min_size.width, max_size.width)
            .max(padding_border_size.width);
        return Some(LayoutOutput::from_outer_size(Size { width, height: 0.0 }));
    }

    for it in &mut view.store.scratch.grid_items[item_base..item_end] {
        it.known_dims_cache = None;
    }

    run_track_sizing(
        view,
        AbstractAxis::Block,
        inner_min_size.height,
        inner_max_size.height,
        align_content,
        available_grid_space,
        inner_node_size,
        (col_base, col_end),
        (row_base, row_end),
        (item_base, item_end),
        true,
    );
    let initial_row_sum: f32 = view.store.scratch.grid_rows[row_base..row_end].iter().map(|t| t.base_size).sum();

    let resolved_style_size = known_dimensions.or(preferred_size);
    let mut container_border_box = Size {
        width: resolved_style_size
            .width
            .unwrap_or_else(|| initial_col_sum + content_box_inset.horizontal_axis_sum())
            .maybe_clamp(min_size.width, max_size.width)
            .max(padding_border_size.width),
        height: resolved_style_size
            .height
            .unwrap_or_else(|| initial_row_sum + content_box_inset.vertical_axis_sum())
            .maybe_clamp(min_size.height, max_size.height)
            .max(padding_border_size.height),
    };
    let mut container_content_box = Size {
        width: (container_border_box.width - content_box_inset.horizontal_axis_sum()).max(0.0),
        height: (container_border_box.height - content_box_inset.vertical_axis_sum()).max(0.0),
    };

    if run_mode == RunMode::ComputeSize {
        return Some(LayoutOutput::from_outer_size(container_border_box));
    }

    inner_node_size = container_content_box.map(Some);
    let has_pct_col = view.store.scratch.grid_cols[col_base..col_end]
        .iter()
        .any(|t| t.min.uses_percentage() || t.max.uses_percentage());
    let has_pct_row = view.store.scratch.grid_rows[row_base..row_end]
        .iter()
        .any(|t| t.min.uses_percentage() || t.max.uses_percentage());
    let any_intrinsic_col = view.store.scratch.grid_cols[col_base..col_end]
        .iter()
        .any(|t| !t.is_gutter && t.has_intrinsic_sizing_function());
    let mut rerun_cols = false;
    let mut rerun_rows = false;
    if any_intrinsic_col {
        for item_idx in item_base..item_end {
            let Some(area) = ({
                let s = &view.store.scratch;
                let item = &s.grid_items[item_idx];
                let ct = s.grid_cols[col_base + item.col_track as usize];
                if !ct.has_intrinsic_sizing_function() {
                    None
                } else {
                    let rt = s.grid_rows[row_base + item.row_track as usize];
                    let col_est = track::definite_equal_track_size(&ct, inner_node_size.width);
                    Some(Size { width: col_est, height: Some(rt.base_size) })
                }
            }) else {
                continue;
            };
            let prev = view.store.scratch.grid_items[item_idx].min_content_cache.width;
            view.store.scratch.grid_items[item_idx].min_content_cache.width = None;
            view.store.scratch.grid_items[item_idx].known_dims_cache = None;
            let _ = min_content_contribution(view, item_idx, AbstractAxis::Inline, area, area.with_abstract(AbstractAxis::Inline, None));
            let new_val = view.store.scratch.grid_items[item_idx].min_content_cache.width;
            view.store.scratch.grid_items[item_idx].max_content_cache.width = None;
            view.store.scratch.grid_items[item_idx].minimum_cache.width = None;
            rerun_cols |= new_val != prev;
        }
        if rerun_cols {
            run_track_sizing(
                view,
                AbstractAxis::Inline,
                inner_min_size.width,
                inner_max_size.width,
                justify_content,
                available_grid_space,
                inner_node_size,
                (col_base, col_end),
                (row_base, row_end),
                (item_base, item_end),
                true,
            );
            let any_intrinsic_row = view.store.scratch.grid_rows[row_base..row_end]
                .iter()
                .any(|t| !t.is_gutter && t.has_intrinsic_sizing_function());
            if any_intrinsic_row {
                for item_idx in item_base..item_end {
                    let Some(area) = ({
                        let s = &view.store.scratch;
                        let item = &s.grid_items[item_idx];
                        let rt = s.grid_rows[row_base + item.row_track as usize];
                        if !rt.has_intrinsic_sizing_function() {
                            None
                        } else {
                            let ct = s.grid_cols[col_base + item.col_track as usize];
                            let row_est = track::definite_equal_track_size(&rt, inner_node_size.height);
                            Some(Size { width: Some(ct.base_size), height: row_est })
                        }
                    }) else {
                        continue;
                    };
                    let prev = view.store.scratch.grid_items[item_idx].min_content_cache.height;
                    view.store.scratch.grid_items[item_idx].min_content_cache.height = None;
                    view.store.scratch.grid_items[item_idx].known_dims_cache = None;
                    let _ = min_content_contribution(view, item_idx, AbstractAxis::Block, area, area.with_abstract(AbstractAxis::Block, None));
                    let new_val = view.store.scratch.grid_items[item_idx].min_content_cache.height;
                    view.store.scratch.grid_items[item_idx].max_content_cache.height = None;
                    view.store.scratch.grid_items[item_idx].minimum_cache.height = None;
                    rerun_rows |= new_val != prev;
                }
                if rerun_rows {
                    run_track_sizing(
                        view,
                        AbstractAxis::Block,
                        inner_min_size.height,
                        inner_max_size.height,
                        align_content,
                        available_grid_space,
                        inner_node_size,
                        (col_base, col_end),
                        (row_base, row_end),
                        (item_base, item_end),
                        true,
                    );
                }
            }
        }
    }

    if (rerun_cols && !has_pct_col) || (rerun_rows && !has_pct_row) {
        if rerun_cols && !has_pct_col {
            let final_col_sum: f32 = view.store.scratch.grid_cols[col_base..col_end].iter().map(|t| t.base_size).sum();
            container_border_box.width = resolved_style_size
                .width
                .unwrap_or_else(|| final_col_sum + content_box_inset.horizontal_axis_sum())
                .maybe_clamp(min_size.width, max_size.width)
                .max(padding_border_size.width);
            container_content_box.width = (container_border_box.width - content_box_inset.horizontal_axis_sum()).max(0.0);
        }
        if rerun_rows && !has_pct_row {
            let final_row_sum: f32 = view.store.scratch.grid_rows[row_base..row_end].iter().map(|t| t.base_size).sum();
            container_border_box.height = resolved_style_size
                .height
                .unwrap_or_else(|| final_row_sum + content_box_inset.vertical_axis_sum())
                .maybe_clamp(min_size.height, max_size.height)
                .max(padding_border_size.height);
            container_content_box.height = (container_border_box.height - content_box_inset.vertical_axis_sum()).max(0.0);
        }
    }

    let inline_without_scrollbar = (container_border_box.width - padding_border_size.width).max(0.0);
    let inline_gutter_for_align = scrollbar_gutter.x.min(inline_without_scrollbar);
    align_tracks(
        container_content_box.width,
        Line { start: padding.left, end: padding.right + inline_gutter_for_align },
        border.horizontal_components(),
        &mut view.store.scratch.grid_cols[col_base..col_end],
        justify_content,
    );
    align_tracks(
        container_content_box.height,
        padding.vertical_components(),
        border.vertical_components(),
        &mut view.store.scratch.grid_rows[row_base..row_end],
        align_content,
    );

    let mut item_overflow_rect = Rect::ZERO;
    let mut oof_candidates = OofCandidates::new();
    for item_idx in item_base..item_end {
        let (grid_area, item) = {
            let s = &view.store.scratch;
            let it = s.grid_items[item_idx];
            let ct = s.grid_cols[col_base + it.col_track as usize];
            let rt = s.grid_rows[row_base + it.row_track as usize];
            (
                Rect {
                    left: ct.offset,
                    right: ct.offset + ct.base_size,
                    top: rt.offset,
                    bottom: rt.offset + rt.base_size,
                },
                it,
            )
        };
        let (contrib, y, h) = align_and_position_item(
            view,
            item,
            grid_area,
            border,
            is_scroll_container,
            &mut oof_candidates,
        );
        item_overflow_rect = item_overflow_rect.union(contrib);
        let it_mut = &mut view.store.scratch.grid_items[item_idx];
        it_mut.y_position = y;
        it_mut.height = h;
    }

    let abs_inset = border
        + Rect {
            left: 0.0,
            right: scrollbar_gutter.x,
            top: 0.0,
            bottom: scrollbar_gutter.y,
        };
    let oof_positioning_area = Some(OofPositioningArea {
        size: container_border_box - abs_inset.sum_axes(),
        offset: Point { x: abs_inset.left, y: abs_inset.top },
    });

    if is_scroll_container {
        item_overflow_rect.right += padding.right;
        item_overflow_rect.bottom += padding.bottom;
    }

    let grid_baseline = if contain.suppresses_baseline() || item_count == 0 {
        None
    } else {
        let items = &view.store.scratch.grid_items[item_base..item_end];
        let first_row = items.iter().map(|it| it.row_track).min().unwrap();
        let first_item = items.iter().find(|it| it.row_track == first_row).unwrap();
        Some(first_item.y_position + first_item.height)
    };

    if !view.store.grid_infos.is_empty() {
        view.store.grid_infos.remove(&u64::from(node));
    }

    let mut output = LayoutOutput::from_sizes_and_baselines(
        container_border_box,
        item_overflow_rect,
        Baselines::from_first(grid_baseline),
    );
    output.oof_candidates = oof_candidates;
    output.oof_positioning_area = oof_positioning_area;
    Some(output)
}

fn append_implicit_tracks<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    is_col: bool,
    explicit: usize,
    total: usize,
    gap: LengthPercentage,
) where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let auto_len = {
        let style = view.get_grid_container_style(node);
        if is_col { style.grid_auto_columns().len() } else { style.grid_auto_rows().len() }
    };
    let extra = total.saturating_sub(explicit);
    let tracks_vec = if is_col { &mut view.store.scratch.grid_cols } else { &mut view.store.scratch.grid_rows };
    tracks_vec.reserve(extra * 2 + 1);
    for i in 0..extra {
        let t = if auto_len == 0 {
            TrackSizingFunction { min: MinTrackSizingFunction::auto(), max: MaxTrackSizingFunction::auto() }
        } else {
            let style = view.get_grid_container_style(node);
            if is_col {
                style.grid_auto_columns().nth(i % auto_len).unwrap()
            } else {
                style.grid_auto_rows().nth(i % auto_len).unwrap()
            }
        };
        let tracks_vec = if is_col { &mut view.store.scratch.grid_cols } else { &mut view.store.scratch.grid_rows };
        if explicit + i > 0 {
            tracks_vec.push(FastTrack::gutter(gap));
        }
        tracks_vec.push(FastTrack::track(t.min, t.max));
    }
    let tracks_vec = if is_col { &mut view.store.scratch.grid_cols } else { &mut view.store.scratch.grid_rows };
    if total > 0 {
        tracks_vec.push(FastTrack::gutter(LengthPercentage::ZERO));
    }
}