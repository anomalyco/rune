//! Track sizing and alignment passes for [`super::try_compute_grid_layout`].
//!
//! Handles 1-span regular CSS Grids (fixed lengths, resolved percentages, `minmax(length|auto, fr)`,
//! and `auto` tracks) directly in [`crate::scratch::SolverScratch`] with zero heap allocations.

#![forbid(unsafe_code)]

use taffy::geometry::{AbstractAxis, Line, Size};
use taffy::style::{
    AlignContent, AlignItemsKeyword, AlignSelf, AvailableSpace, BoxSizing, CompactLength,
};
use taffy::tree::{LayoutInput, LayoutOutput, LayoutPartialTree, RequestedAxis, RunMode, SizingMode};
use taffy::util::{MaybeMath, MaybeResolve, ResolveOrZero};

use crate::scratch::{
    FastGridItem, FastTrack, SizeAxisExt, apply_alignment_fallback, compute_alignment_offset,
    no_calc, overflow_auto_min,
};
use crate::style::CompactStyle;
use crate::view::LayoutStoreView;

#[inline(always)]
pub(super) fn definite_track_value(raw: CompactLength, parent_size: Option<f32>) -> Option<f32> {
    match raw.tag() {
        CompactLength::LENGTH_TAG => Some(raw.value()),
        CompactLength::PERCENT_TAG => parent_size.map(|s| raw.value() * s),
        _ => None,
    }
}

#[inline(always)]
pub(super) fn definite_equal_track_size(track: &FastTrack, parent_size: Option<f32>) -> Option<f32> {
    let min_sz = definite_track_value(track.min.into_raw(), parent_size)?;
    let max_sz = definite_track_value(track.max.into_raw(), parent_size)?;
    (min_sz == max_sz).then_some(track.base_size)
}

/// Whether a placed fast-path grid item's inline `min-content` contribution could change once its
/// row track `base_size` is resolved. Skips re-probing only when the row track height did not
/// change from Pass 1 or the item has a definite inline size without `aspect_ratio` (never
/// assuming leaves ignore `known_dimensions.height` or `available_space.height`).
#[inline]
pub(super) fn inline_min_may_depend_on_row_size<F>(
    view: &LayoutStoreView<'_, F>,
    item: &FastGridItem,
    row_track: &FastTrack,
    inner_height: Option<f32>,
    col_est: Option<f32>,
) -> bool
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    if definite_track_value(row_track.max.into_raw(), inner_height) == Some(row_track.base_size) {
        return false;
    }
    let slot = &view.store.slots[u64::from(item.node) as usize];
    if slot.style.aspect_ratio().is_some() {
        return true;
    }
    let w_raw = item.size.width.into_raw();
    !(w_raw.tag() == CompactLength::LENGTH_TAG
        || (w_raw.tag() == CompactLength::PERCENT_TAG && col_est.is_some()))
}

#[inline(always)]
fn track_limit_for_axis(track: &FastTrack, parent_size: Option<f32>, use_base: bool) -> Option<f32> {
    if use_base {
        Some(track.base_size)
    } else {
        definite_track_value(track.max.into_raw(), parent_size)
    }
}

#[inline]
fn item_grid_area_size(
    item: &FastGridItem,
    axis: AbstractAxis,
    axis_tracks: &[FastTrack],
    other_tracks: &[FastTrack],
    inner_node_size: Size<Option<f32>>,
    use_other_base: bool,
) -> Size<Option<f32>> {
    let (col_track, row_track) = match axis {
        AbstractAxis::Inline => (&axis_tracks[item.col_track as usize], &other_tracks[item.row_track as usize]),
        AbstractAxis::Block => (&other_tracks[item.col_track as usize], &axis_tracks[item.row_track as usize]),
    };
    let width = if axis == AbstractAxis::Inline {
        definite_equal_track_size(col_track, inner_node_size.width)
    } else {
        track_limit_for_axis(col_track, inner_node_size.width, use_other_base)
    };
    let height = if axis == AbstractAxis::Block {
        definite_equal_track_size(row_track, inner_node_size.height)
    } else {
        track_limit_for_axis(row_track, inner_node_size.height, use_other_base)
    };
    Size { width, height }
}

#[inline(always)]
fn item_is_stretch_aligned(alignment: AlignSelf) -> bool {
    matches!(alignment.keyword, AlignItemsKeyword::Stretch | AlignItemsKeyword::Normal)
}

#[inline]
fn item_known_dimensions(item: &mut FastGridItem, grid_area_size: Size<Option<f32>>) -> Size<Option<f32>> {
    if let Some((cached_area, cached_dims)) = item.known_dims_cache
        && cached_area == grid_area_size
    {
        return cached_dims;
    }
    let margins = item.margin.resolve_or_zero(grid_area_size.width, no_calc).sum_axes();
    let padding = item.padding.resolve_or_zero(grid_area_size.width, no_calc);
    let border = item.border.resolve_or_zero(grid_area_size.width, no_calc);
    let pb_size = (padding + border).sum_axes();
    let box_adj = if item.box_sizing == BoxSizing::ContentBox { pb_size } else { Size::ZERO };

    let inherent = item.size.maybe_resolve(grid_area_size, no_calc).maybe_add(box_adj);
    let min_size = item
        .min_size
        .maybe_resolve(grid_area_size, no_calc)
        .maybe_add(box_adj)
        .or(pb_size.map(Some))
        .maybe_max(pb_size);
    let max_size = item.max_size.maybe_resolve(grid_area_size, no_calc).maybe_add(box_adj);
    let area_minus_margins = grid_area_size.maybe_sub(margins).maybe_max(Size::<f32>::ZERO);

    let width = inherent.width.or_else(|| {
        if !item.margin.left.is_auto() && !item.margin.right.is_auto() && item_is_stretch_aligned(item.justify_self) {
            area_minus_margins.width
        } else {
            None
        }
    });
    let height = inherent.height.or_else(|| {
        if !item.margin.top.is_auto() && !item.margin.bottom.is_auto() && item_is_stretch_aligned(item.align_self) {
            area_minus_margins.height
        } else {
            None
        }
    });
    let dims = Size { width, height }.maybe_clamp(min_size, max_size);
    item.known_dims_cache = Some((grid_area_size, dims));
    dims
}

#[allow(clippy::too_many_arguments)]
fn measure_item_content<F>(
    view: &mut LayoutStoreView<'_, F>,
    item_idx: usize,
    axis: AbstractAxis,
    grid_area_size: Size<Option<f32>>,
    available_space: Size<Option<f32>>,
    fallback: AvailableSpace,
) -> f32
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let (node, known_dims, margin) = {
        let item = &mut view.store.scratch.grid_items[item_idx];
        let kd = item_known_dimensions(item, grid_area_size);
        (item.node, kd, item.margin)
    };
    if let Some(sz) = known_dims.get_abstract(axis) {
        return sz;
    }
    let avail_minus_m = if available_space.width.is_none() && available_space.height.is_none() {
        available_space
    } else {
        let m = margin.resolve_or_zero(grid_area_size.width, no_calc);
        Size {
            width: available_space.width.map(|w| (w - m.horizontal_axis_sum()).max(0.0)),
            height: available_space.height.map(|h| (h - m.vertical_axis_sum()).max(0.0)),
        }
    };
    let avail = avail_minus_m.map(|opt| match opt {
        Some(s) => AvailableSpace::Definite(s),
        None => fallback,
    });
    view.compute_child_layout(
        node,
        LayoutInput {
            known_dimensions: known_dims,
            known_dimensions_are_definite: Size { width: true, height: true },
            parent_size: grid_area_size,
            available_space: avail,
            sizing_mode: SizingMode::InherentSize,
            axis: RequestedAxis::from(axis.as_abs_naive()),
            run_mode: RunMode::ComputeSize,
            vertical_margins_are_collapsible: Line::FALSE,
        },
    )
    .size
    .get_abs(axis.as_abs_naive())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn min_content_contribution<F>(
    view: &mut LayoutStoreView<'_, F>,
    item_idx: usize,
    axis: AbstractAxis,
    grid_area_size: Size<Option<f32>>,
    available_space: Size<Option<f32>>,
) -> f32
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let cached = view.store.scratch.grid_items[item_idx].min_content_cache.get_abstract(axis);
    let inner = match cached {
        Some(v) => v,
        None => {
            let v = measure_item_content(
                view,
                item_idx,
                axis,
                grid_area_size,
                available_space,
                AvailableSpace::MinContent,
            );
            view.store.scratch.grid_items[item_idx].min_content_cache.set_abstract(axis, Some(v));
            v
        }
    };
    let m = view.store.scratch.grid_items[item_idx]
        .margin
        .resolve_or_zero(available_space.width, no_calc)
        .sum_axes()
        .get_abstract(axis);
    inner + m
}

#[allow(clippy::too_many_arguments)]
fn max_content_contribution<F>(
    view: &mut LayoutStoreView<'_, F>,
    item_idx: usize,
    axis: AbstractAxis,
    grid_area_size: Size<Option<f32>>,
    available_space: Size<Option<f32>>,
) -> f32
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let cached = view.store.scratch.grid_items[item_idx].max_content_cache.get_abstract(axis);
    let inner = match cached {
        Some(v) => v,
        None => {
            let v = measure_item_content(
                view,
                item_idx,
                axis,
                grid_area_size,
                available_space,
                AvailableSpace::MaxContent,
            );
            view.store.scratch.grid_items[item_idx].max_content_cache.set_abstract(axis, Some(v));
            v
        }
    };
    let m = view.store.scratch.grid_items[item_idx]
        .margin
        .resolve_or_zero(available_space.width, no_calc)
        .sum_axes()
        .get_abstract(axis);
    inner + m
}

#[allow(clippy::too_many_arguments)]
fn minimum_contribution<F>(
    view: &mut LayoutStoreView<'_, F>,
    item_idx: usize,
    axis: AbstractAxis,
    track: FastTrack,
    grid_area_size: Size<Option<f32>>,
    inner_node_size: Size<Option<f32>>,
) -> f32
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let available_space = grid_area_size.with_abstract(axis, None);
    let cached = view.store.scratch.grid_items[item_idx].minimum_cache.get_abstract(axis);
    let inner = match cached {
        Some(v) => v,
        None => {
            let item = view.store.scratch.grid_items[item_idx];
            let padding = item.padding.resolve_or_zero(grid_area_size.width, no_calc);
            let border = item.border.resolve_or_zero(grid_area_size.width, no_calc);
            let pb = (padding + border).sum_axes();
            let box_adj = if item.box_sizing == BoxSizing::ContentBox { pb } else { Size::ZERO };

            let v = item
                .size
                .maybe_resolve(grid_area_size, no_calc)
                .maybe_add(box_adj)
                .get_abstract(axis)
                .map(|sz| {
                    let min_s = item.min_size.get_abstract(axis);
                    let max_s = item.max_size.get_abstract(axis);
                    if min_s.is_auto() && max_s.is_auto() {
                        return sz;
                    }
                    let basis = grid_area_size.get_abstract(axis);
                    let adj = box_adj.get_abstract(axis);
                    let mn = min_s.maybe_resolve(basis, no_calc).maybe_add(adj);
                    let mx = max_s.maybe_resolve(basis, no_calc).maybe_add(adj);
                    sz.maybe_clamp(mn, mx)
                })
                .or_else(|| {
                    item.min_size
                        .maybe_resolve(grid_area_size.map(|s| s.unwrap_or(0.0)), no_calc)
                        .maybe_add(box_adj)
                        .get_abstract(axis)
                })
                .or_else(|| overflow_auto_min(item.overflow.get(axis)))
                .unwrap_or_else(|| {
                    if track.min.behaves_as_auto(inner_node_size.get_abstract(axis)) {
                        let min_c = match view.store.scratch.grid_items[item_idx]
                            .min_content_cache
                            .get_abstract(axis)
                        {
                            Some(v) => v,
                            None => {
                                let v = measure_item_content(
                                    view,
                                    item_idx,
                                    axis,
                                    grid_area_size,
                                    grid_area_size,
                                    AvailableSpace::MinContent,
                                );
                                view.store.scratch.grid_items[item_idx]
                                    .min_content_cache
                                    .set_abstract(axis, Some(v));
                                v
                            }
                        };
                        let limit = definite_track_value(track.max.into_raw(), inner_node_size.get_abstract(axis));
                        min_c.maybe_min(limit.map(|l| l.max(pb.get_abstract(axis))))
                    } else {
                        0.0
                    }
                });
            view.store.scratch.grid_items[item_idx].minimum_cache.set_abstract(axis, Some(v));
            v
        }
    };
    let m = view.store.scratch.grid_items[item_idx]
        .margin
        .resolve_or_zero(available_space.width, no_calc)
        .sum_axes()
        .get_abstract(axis);
    inner + m
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_track_sizing<F>(
    view: &mut LayoutStoreView<'_, F>,
    axis: AbstractAxis,
    axis_min_size: Option<f32>,
    axis_max_size: Option<f32>,
    axis_alignment: AlignContent,
    available_grid_space: Size<AvailableSpace>,
    inner_node_size: Size<Option<f32>>,
    col_range: (usize, usize),
    row_range: (usize, usize),
    item_range: (usize, usize),
    use_other_base: bool,
) where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let percentage_basis = inner_node_size.get_abstract(axis).or(axis_min_size);
    let (axis_start, axis_end) = match axis {
        AbstractAxis::Inline => col_range,
        AbstractAxis::Block => row_range,
    };

    // 11.4 Initialize Track sizes
    let mut all_fixed = true;
    {
        let tracks = match axis {
            AbstractAxis::Inline => &mut view.store.scratch.grid_cols[axis_start..axis_end],
            AbstractAxis::Block => &mut view.store.scratch.grid_rows[axis_start..axis_end],
        };
        for t in tracks.iter_mut() {
            let min_def = definite_track_value(t.min.into_raw(), percentage_basis);
            t.base_size = min_def.unwrap_or(0.0);
            t.growth_limit = definite_track_value(t.max.into_raw(), percentage_basis).unwrap_or(f32::INFINITY);
            if t.growth_limit < t.base_size {
                t.growth_limit = t.base_size;
            }
            t.growth_limit_planned_increase = 0.0;
            t.item_incurred_increase = 0.0;
            if t.base_size != t.growth_limit || min_def.is_none() {
                all_fixed = false;
            }
        }
    }
    if all_fixed {
        return;
    }

    let axis_avail = available_grid_space.get_abstract(axis);
    let axis_inner = inner_node_size.get_abstract(axis);

    // 11.5 Resolve Intrinsic Track Sizes (all items have span 1)
    let has_any_intrinsic = {
        let tracks = match axis {
            AbstractAxis::Inline => &view.store.scratch.grid_cols[axis_start..axis_end],
            AbstractAxis::Block => &view.store.scratch.grid_rows[axis_start..axis_end],
        };
        tracks.iter().any(|t| !t.is_gutter && t.has_intrinsic_sizing_function())
    };
    if has_any_intrinsic {
        // Non-flex intrinsic 1-span items first, then flex-track auto-min 1-span items.
        for pass_flex in [false, true] {
            for item_idx in item_range.0..item_range.1 {
                let (track_rel, track, grid_area_size, is_scroll) = {
                    let s = &view.store.scratch;
                    let item = &s.grid_items[item_idx];
                    let cols = &s.grid_cols[col_range.0..col_range.1];
                    let rows = &s.grid_rows[row_range.0..row_range.1];
                    let (axis_tracks, other_tracks, tr) = match axis {
                        AbstractAxis::Inline => (cols, rows, item.col_track as usize),
                        AbstractAxis::Block => (rows, cols, item.row_track as usize),
                    };
                    let t = axis_tracks[tr];
                    if t.is_flexible() != pass_flex || !t.has_intrinsic_sizing_function() {
                        continue;
                    }
                    let area = item_grid_area_size(item, axis, axis_tracks, other_tracks, inner_node_size, use_other_base);
                    (tr, t, area, item.overflow.get(axis).is_scroll_container())
                };
                let avail_space = grid_area_size.with_abstract(axis, None);

                if track.min.behaves_as_auto(axis_inner) {
                    let space = match axis_avail {
                        AvailableSpace::MinContent | AvailableSpace::MaxContent if !is_scroll => {
                            let min_contrib = minimum_contribution(view, item_idx, axis, track, grid_area_size, inner_node_size);
                            let min_c = min_content_contribution(view, item_idx, axis, grid_area_size, avail_space);
                            let limit = definite_track_value(track.max.into_raw(), axis_inner);
                            min_c.maybe_min(limit).max(min_contrib)
                        }
                        _ => minimum_contribution(view, item_idx, axis, track, grid_area_size, inner_node_size),
                    };
                    let t_mut = match axis {
                        AbstractAxis::Inline => &mut view.store.scratch.grid_cols[axis_start + track_rel],
                        AbstractAxis::Block => &mut view.store.scratch.grid_rows[axis_start + track_rel],
                    };
                    t_mut.base_size = t_mut.base_size.max(space);
                }

                if !pass_flex {
                    let _ = min_content_contribution(view, item_idx, axis, grid_area_size, avail_space);
                    if track.max.is_max_content_alike() || (track.max.uses_percentage() && axis_inner.is_none()) {
                        let max_c = max_content_contribution(view, item_idx, axis, grid_area_size, avail_space);
                        let t_mut = match axis {
                            AbstractAxis::Inline => &mut view.store.scratch.grid_cols[axis_start + track_rel],
                            AbstractAxis::Block => &mut view.store.scratch.grid_rows[axis_start + track_rel],
                        };
                        t_mut.growth_limit_planned_increase = t_mut.growth_limit_planned_increase.max(max_c);
                    }
                } else if axis_avail == AvailableSpace::MaxContent && track.min.is_auto() {
                    let max_c = max_content_contribution(view, item_idx, axis, grid_area_size, avail_space);
                    let t_mut = match axis {
                        AbstractAxis::Inline => &mut view.store.scratch.grid_cols[axis_start + track_rel],
                        AbstractAxis::Block => &mut view.store.scratch.grid_rows[axis_start + track_rel],
                    };
                    t_mut.base_size = t_mut.base_size.max(max_c);
                }
            }

            if !pass_flex {
                let tracks = match axis {
                    AbstractAxis::Inline => &mut view.store.scratch.grid_cols[axis_start..axis_end],
                    AbstractAxis::Block => &mut view.store.scratch.grid_rows[axis_start..axis_end],
                };
                for t in tracks.iter_mut() {
                    if t.growth_limit_planned_increase > 0.0 {
                        t.growth_limit = if t.growth_limit == f32::INFINITY {
                            t.growth_limit_planned_increase
                        } else {
                            t.growth_limit.max(t.growth_limit_planned_increase)
                        };
                    }
                    t.growth_limit_planned_increase = 0.0;
                    if t.growth_limit < t.base_size {
                        t.growth_limit = t.base_size;
                    }
                }
            }
        }
    }

    // Convert remaining infinite growth limits to base_size before Maximise Tracks.
    {
        let tracks = match axis {
            AbstractAxis::Inline => &mut view.store.scratch.grid_cols[axis_start..axis_end],
            AbstractAxis::Block => &mut view.store.scratch.grid_rows[axis_start..axis_end],
        };
        for t in tracks.iter_mut() {
            if t.growth_limit == f32::INFINITY {
                t.growth_limit = t.base_size;
            }
        }
        // 11.6 Maximise Tracks
        maximise_tracks(tracks, axis_avail);
    }

    let expand_avail = if let Some(avail) = axis_inner {
        AvailableSpace::Definite(avail)
    } else {
        match axis_avail {
            AvailableSpace::MinContent if axis == AbstractAxis::Inline => AvailableSpace::MinContent,
            _ => AvailableSpace::MaxContent,
        }
    };

    // 11.7 Expand Flexible Tracks
    let has_flex = {
        let tracks = match axis {
            AbstractAxis::Inline => &view.store.scratch.grid_cols[axis_start..axis_end],
            AbstractAxis::Block => &view.store.scratch.grid_rows[axis_start..axis_end],
        };
        tracks.iter().any(|t| t.is_flexible())
    };
    if has_flex {
        let flex_fraction = match expand_avail {
            AvailableSpace::Definite(avail) => {
                let tracks = match axis {
                    AbstractAxis::Inline => &view.store.scratch.grid_cols[axis_start..axis_end],
                    AbstractAxis::Block => &view.store.scratch.grid_rows[axis_start..axis_end],
                };
                let used: f32 = tracks.iter().map(|t| t.base_size).sum();
                if avail - used <= 0.0 { 0.0 } else { find_size_of_fr(tracks, avail) }
            }
            AvailableSpace::MinContent => 0.0,
            AvailableSpace::MaxContent => {
                let mut fr = {
                    let tracks = match axis {
                        AbstractAxis::Inline => &view.store.scratch.grid_cols[axis_start..axis_end],
                        AbstractAxis::Block => &view.store.scratch.grid_rows[axis_start..axis_end],
                    };
                    tracks
                        .iter()
                        .filter(|t| t.is_flexible())
                        .map(|t| {
                            let f = t.flex_factor();
                            if f > 1.0 { t.base_size / f } else { t.base_size }
                        })
                        .max_by(|a, b| a.total_cmp(b))
                        .unwrap_or(0.0)
                };
                for item_idx in item_range.0..item_range.1 {
                    let (track, area) = {
                        let s = &view.store.scratch;
                        let item = &s.grid_items[item_idx];
                        let cols = &s.grid_cols[col_range.0..col_range.1];
                        let rows = &s.grid_rows[row_range.0..row_range.1];
                        let (at, ot, tr) = match axis {
                            AbstractAxis::Inline => (cols, rows, item.col_track as usize),
                            AbstractAxis::Block => (rows, cols, item.row_track as usize),
                        };
                        let t = at[tr];
                        if !t.is_flexible() {
                            continue;
                        }
                        (t, item_grid_area_size(item, axis, at, ot, inner_node_size, use_other_base))
                    };
                    let max_c = max_content_contribution(view, item_idx, axis, area, area.with_abstract(axis, None));
                    let f = find_size_of_fr(&[track], max_c);
                    fr = fr.max(f);
                }
                let tracks = match axis {
                    AbstractAxis::Inline => &view.store.scratch.grid_cols[axis_start..axis_end],
                    AbstractAxis::Block => &view.store.scratch.grid_rows[axis_start..axis_end],
                };
                let hyp: f32 = tracks
                    .iter()
                    .map(|t| if t.is_flexible() { t.base_size.max(t.flex_factor() * fr) } else { t.base_size })
                    .sum();
                let min_s = axis_min_size.unwrap_or(0.0);
                let max_s = axis_max_size.unwrap_or(f32::INFINITY);
                if hyp < min_s {
                    find_size_of_fr(tracks, min_s)
                } else if hyp > max_s {
                    find_size_of_fr(tracks, max_s)
                } else {
                    fr
                }
            }
        };
        let tracks = match axis {
            AbstractAxis::Inline => &mut view.store.scratch.grid_cols[axis_start..axis_end],
            AbstractAxis::Block => &mut view.store.scratch.grid_rows[axis_start..axis_end],
        };
        for t in tracks.iter_mut() {
            if t.is_flexible() {
                t.base_size = t.base_size.max(t.flex_factor() * flex_fraction);
            }
        }
    }

    // 11.8 Stretch auto Tracks
    if axis_alignment == AlignContent::STRETCH {
        let tracks = match axis {
            AbstractAxis::Inline => &mut view.store.scratch.grid_cols[axis_start..axis_end],
            AbstractAxis::Block => &mut view.store.scratch.grid_rows[axis_start..axis_end],
        };
        let num_auto = tracks.iter().filter(|t| t.max.is_auto()).count();
        if num_auto > 0 {
            let used: f32 = tracks.iter().map(|t| t.base_size).sum();
            let free = if expand_avail.is_definite() {
                expand_avail.compute_free_space(used)
            } else {
                axis_min_size.map_or(0.0, |s| s - used)
            };
            if free > 0.0 {
                let extra = free / num_auto as f32;
                for t in tracks.iter_mut() {
                    if t.max.is_auto() {
                        t.base_size += extra;
                    }
                }
            }
        }
    }
}

fn maximise_tracks(tracks: &mut [FastTrack], avail: AvailableSpace) {
    let used: f32 = tracks.iter().map(|t| t.base_size).sum();
    let free = avail.compute_free_space(used);
    if free == f32::INFINITY {
        for t in tracks.iter_mut() {
            t.base_size = t.growth_limit;
        }
    } else if free > 0.0 {
        const THRESHOLD: f32 = 0.01;
        let mut rem = free;
        for _ in 0..=tracks.len() {
            if rem <= THRESHOLD {
                break;
            }
            let mut count = 0.0f32;
            let mut min_lim = f32::INFINITY;
            for t in tracks.iter() {
                if t.base_size + t.item_incurred_increase < t.growth_limit {
                    count += 1.0;
                    min_lim = min_lim.min(t.growth_limit - t.base_size - t.item_incurred_increase);
                }
            }
            if count == 0.0 {
                break;
            }
            let inc = min_lim.min(rem / count);
            for t in tracks.iter_mut() {
                if inc > 0.0 && t.base_size + t.item_incurred_increase + inc <= t.growth_limit + THRESHOLD {
                    t.item_incurred_increase += inc;
                    rem -= inc;
                }
            }
        }
        for t in tracks.iter_mut() {
            t.base_size += t.item_incurred_increase;
            t.item_incurred_increase = 0.0;
        }
    }
}

fn find_size_of_fr(tracks: &[FastTrack], space_to_fill: f32) -> f32 {
    if space_to_fill == 0.0 {
        return 0.0;
    }
    let mut hyp = f32::INFINITY;
    for _ in 0..=tracks.len() {
        let mut used = 0.0f32;
        let mut fr_sum = 0.0f32;
        for t in tracks {
            let f = t.flex_factor();
            if t.is_flexible() && f * hyp >= t.base_size {
                fr_sum += f;
            } else {
                used += t.base_size;
            }
        }
        let prev = hyp;
        hyp = (space_to_fill - used) / fr_sum.max(1.0);
        let valid = tracks.iter().all(|t| {
            if t.is_flexible() {
                let f = t.flex_factor();
                f * hyp >= t.base_size || f * prev < t.base_size
            } else {
                true
            }
        });
        if valid {
            break;
        }
    }
    hyp
}

pub(super) fn align_tracks(
    content_box_size: f32,
    padding: Line<f32>,
    border: Line<f32>,
    tracks: &mut [FastTrack],
    alignment_style: AlignContent,
) {
    let used: f32 = tracks.iter().map(|t| t.base_size).sum();
    let free = content_box_size - used;
    let origin = padding.start + border.start;
    let num_tracks = tracks.iter().skip(1).step_by(2).count();
    let mode = apply_alignment_fallback(free, num_tracks, alignment_style);
    let empty_off = if num_tracks == 0 {
        compute_alignment_offset(free, num_tracks, 0.0, mode, false, true)
    } else {
        0.0
    };
    let mut cursor = origin + empty_off;
    let mut seen_first = false;
    for (i, t) in tracks.iter_mut().enumerate() {
        let is_track = i % 2 == 1;
        let is_first = is_track && !seen_first;
        let off = if is_track {
            compute_alignment_offset(free, num_tracks, 0.0, mode, false, is_first)
        } else {
            0.0
        };
        t.offset = cursor + off;
        cursor = cursor + off + t.base_size;
        if is_track {
            seen_first = true;
        }
    }
}