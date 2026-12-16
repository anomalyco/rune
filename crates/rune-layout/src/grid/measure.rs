//! Grid item intrinsic sizing measurement helpers and per-axis cache updates.

use crate::geom::{AbstractAxis, AvailableSpace, Line, MaybeMath, MaybeResolve, ResolveOrZero, Size};
use crate::scratch::{GridItemState, GridTrackState, SizeAxisExt};
use crate::solver::LayoutSolver;
use crate::store::SlotId;
use crate::types::{AlignItemsKeyword, AlignSelf, BoxSizing, LayoutInput, RunMode, SizingMode};

use super::track::definite_value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MeasureKind {
    Minimum,
    MinContent,
    MaxContent,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct MeasureRequest {
    pub(super) item_idx: u32,
    pub(super) kind: MeasureKind,
    pub(super) slot: SlotId,
    pub(super) input: LayoutInput,
    pub(super) extra_margin: f32,
    pub(super) clamp: Option<f32>,
}


#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn finite(v: Option<f32>) -> Option<f32> {
    v.filter(|x| x.is_finite())
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn finite_add(base: f32, extra: f32) -> f32 {
    let sum = base + extra;
    if sum.is_finite() { sum } else { base }
}

#[inline]
pub(super) fn span_other_size(tracks: &[GridTrackState], s: usize, e: usize, use_base: bool, parent: Option<f32>) -> Option<f32> {
    if s >= e {
        return Some(0.0);
    }
    let mut sum = 0.0;
    for i in (2 * s + 1)..=(2 * e - 1) {
        let t = &tracks[i];
        if t.is_collapsed {
            continue;
        }
        if t.is_gutter || use_base {
            sum += t.base_size;
        } else {
            sum += finite(definite_value(t.max, parent)).map(|v| v.max(0.0))?;
        }
    }
    sum.is_finite().then_some(sum)
}

#[inline]
fn item_known_dims(item: &GridItemState, area: Size<Option<f32>>) -> Size<Option<f32>> {
    let area = area.map(finite);
    let margins = item.margin.resolve_or_zero(area.width).map(finite_or_zero).sum_axes().map(finite_or_zero);
    let pad = item.padding.resolve_or_zero(area.width).map(finite_or_zero);
    let border = item.border.resolve_or_zero(area.width).map(finite_or_zero);
    let pb = (pad + border).map(finite_or_zero).sum_axes().map(finite_or_zero);
    let adj = if item.box_sizing == BoxSizing::ContentBox { pb } else { Size::ZERO };
    let inherent = item.size.maybe_resolve(area).maybe_add(adj).map(finite);
    let min_sz = item.min_size.maybe_resolve(area).maybe_add(adj).map(finite).or(pb.map(Some)).maybe_max(pb);
    let max_sz = item.max_size.maybe_resolve(area).maybe_add(adj).map(finite);
    let avail = area.maybe_sub(margins).maybe_max(Size::ZERO);
    let is_stretch = |a: AlignSelf| matches!(a.keyword, AlignItemsKeyword::Stretch | AlignItemsKeyword::Normal);
    let w = inherent.width.or_else(|| {
        if !item.margin.left.is_auto() && !item.margin.right.is_auto() && is_stretch(item.justify_self) {
            avail.width
        } else {
            None
        }
    });
    let h = inherent.height.or_else(|| {
        if !item.margin.top.is_auto() && !item.margin.bottom.is_auto() && is_stretch(item.align_self) {
            avail.height
        } else {
            None
        }
    });
    Size { width: w, height: h }.map(finite).maybe_clamp(min_sz, max_sz)
}

pub(super) fn ensure_measured(
    solver: &mut LayoutSolver<'_, '_>,
    item_idx: usize,
    axis: AbstractAxis,
    kind: MeasureKind,
    other_size: Option<f32>,
    area: Size<Option<f32>>,
    auto_min_is_content: bool,
    fixed_track_limit: Option<f32>,
) -> Result<f32, MeasureRequest> {
    let item = &mut solver.store.scratch.grid_items[item_idx];
    item.invalidate_axis_cache(axis, other_size);
    let cached = match kind {
        MeasureKind::Minimum => item.minimum_cache.get(axis),
        MeasureKind::MinContent => item.min_content_cache.get(axis),
        MeasureKind::MaxContent => item.max_content_cache.get(axis),
    };
    if let Some(v) = cached {
        return Ok(v);
    }
    let area = area.map(finite);
    let margin = item.margin.resolve_or_zero(area.width).map(finite_or_zero);
    let margins = finite_or_zero(margin.grid_axis_sum(axis));
    let pad = item.padding.resolve_or_zero(area.width).map(finite_or_zero);
    let border = item.border.resolve_or_zero(area.width).map(finite_or_zero);
    let pb = (pad + border).map(finite_or_zero).sum_axes().map(finite_or_zero);
    let pb_axis = pb.get(axis);
    let adj_size = if item.box_sizing == BoxSizing::ContentBox { pb } else { Size::ZERO };
    let adj = adj_size.get(axis);
    let min_style = finite(item.min_size.get(axis).maybe_resolve(area.get(axis)).map(|v| v + adj));
    let max_style = finite(item.max_size.get(axis).maybe_resolve(area.get(axis)).map(|v| v + adj));
    let pref_style = item
        .size
        .maybe_resolve(area)
        .map(finite)
        .maybe_apply_aspect_ratio(item.aspect_ratio)
        .maybe_add(adj_size)
        .map(finite)
        .get(axis);

    if let Some(p) = pref_style {
        let clamped = finite_add(p.maybe_clamp(min_style, max_style).max(pb_axis), margins);
        match kind {
            MeasureKind::Minimum => item.minimum_cache.set(axis, Some(clamped)),
            MeasureKind::MinContent => item.min_content_cache.set(axis, Some(clamped)),
            MeasureKind::MaxContent => item.max_content_cache.set(axis, Some(clamped)),
        }
        return Ok(clamped);
    }

    let size_dim = item.size.get(axis);
    let size_behaves_as_auto = !size_dim.is_sizing_keyword() || size_dim.is_stretch();
    if kind == MeasureKind::Minimum && size_behaves_as_auto {
        if let Some(ms) = min_style {
            let v = finite_add(ms.max(pb_axis), margins);
            item.minimum_cache.set(axis, Some(v));
            return Ok(v);
        }
        let is_scroll = item.overflow.get(axis).is_scroll_container();
        if is_scroll || !auto_min_is_content {
            let v = finite_add(pb_axis, margins);
            item.minimum_cache.set(axis, Some(v));
            return Ok(v);
        }
    }

    let known = item_known_dims(item, area).with_abstract(axis, None);
    let probe_avail = match kind {
        MeasureKind::Minimum | MeasureKind::MinContent => AvailableSpace::MinContent,
        MeasureKind::MaxContent => AvailableSpace::MaxContent,
    };
    let other_avail = finite(other_size).map_or(AvailableSpace::MaxContent, |s| {
        let om = finite_or_zero(margin.grid_axis_sum(axis.other()));
        AvailableSpace::Definite(finite_add(s, -om).max(0.0))
    });
    let avail = Size::from_axes(axis, probe_avail, other_avail);
    let slot = SlotId::from_node(item.node);
    let inp = LayoutInput {
        run_mode: RunMode::ComputeSize,
        sizing_mode: SizingMode::InherentSize,
        axis: axis.to_abs().into(),
        known_dimensions: known,
        known_dimensions_are_definite: Size { width: known.width.is_some(), height: known.height.is_some() },
        parent_size: area,
        available_space: avail,
        vertical_margins_are_collapsible: Line::FALSE,
    };
    let clamp = (kind == MeasureKind::Minimum && size_behaves_as_auto)
        .then_some(fixed_track_limit)
        .flatten()
        .map(|lim| lim.max(pb_axis));
    if let Some(out) = solver.try_eval_immediate(slot, inp, false) {
        let raw = out.size.get(axis);
        let val = record_measured(solver, item_idx, axis, kind, raw, margins, clamp);
        Ok(val)
    } else {
        Err(MeasureRequest {
            item_idx: item_idx as u32,
            kind,
            slot,
            input: inp,
            extra_margin: margins,
            clamp,
        })
    }
}

pub(super) fn record_measured(
    solver: &mut LayoutSolver<'_, '_>,
    item_idx: usize,
    axis: AbstractAxis,
    kind: MeasureKind,
    raw_size: f32,
    margins: f32,
    clamp: Option<f32>,
) -> f32 {
    let item = &mut solver.store.scratch.grid_items[item_idx];
    let raw = finite_or_zero(raw_size);
    let raw = clamp.map_or(raw, |c| raw.min(c));
    let v = finite_add(raw, finite_or_zero(margins));
    match kind {
        MeasureKind::Minimum => item.minimum_cache.set(axis, Some(v)),
        MeasureKind::MinContent => item.min_content_cache.set(axis, Some(v)),
        MeasureKind::MaxContent => item.max_content_cache.set(axis, Some(v)),
    }
    v
}
