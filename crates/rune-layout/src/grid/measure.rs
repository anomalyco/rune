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
            sum += definite_value(t.max, parent)?;
        }
    }
    Some(sum)
}

#[inline]
fn item_known_dims(item: &GridItemState, area: Size<Option<f32>>) -> Size<Option<f32>> {
    let margins = item.margin.resolve_or_zero(area.width).sum_axes();
    let pad = item.padding.resolve_or_zero(area.width);
    let border = item.border.resolve_or_zero(area.width);
    let pb = (pad + border).sum_axes();
    let adj = if item.box_sizing == BoxSizing::ContentBox { pb } else { Size::ZERO };
    let inherent = item.size.maybe_resolve(area).maybe_add(adj);
    let min_sz = item.min_size.maybe_resolve(area).maybe_add(adj).or(pb.map(Some)).maybe_max(pb);
    let max_sz = item.max_size.maybe_resolve(area).maybe_add(adj);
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
    Size { width: w, height: h }.maybe_clamp(min_sz, max_sz)
}

pub(super) fn ensure_measured(
    solver: &mut LayoutSolver<'_, '_>,
    item_idx: usize,
    axis: AbstractAxis,
    kind: MeasureKind,
    other_size: Option<f32>,
    area: Size<Option<f32>>,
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
    let margins = item.margin.resolve_or_zero(area.width).grid_axis_sum(axis);
    let pad = item.padding.resolve_or_zero(area.width);
    let border = item.border.resolve_or_zero(area.width);
    let pb = (pad + border).sum_axes();
    let adj = if item.box_sizing == BoxSizing::ContentBox { pb.get(axis) } else { 0.0 };
    let min_style = item.min_size.get(axis).maybe_resolve(area.get(axis)).map(|v| v + adj);
    let max_style = item.max_size.get(axis).maybe_resolve(area.get(axis)).map(|v| v + adj);
    let pref_style = item.size.get(axis).maybe_resolve(area.get(axis)).map(|v| v + adj);
    let is_scroll = item.overflow.get(axis).is_scroll_container();

    if kind == MeasureKind::Minimum {
        if let Some(ms) = min_style {
            let v = ms.max(pb.get(axis)) + margins;
            item.minimum_cache.set(axis, Some(v));
            return Ok(v);
        }
        if is_scroll {
            let v = pb.get(axis) + margins;
            item.minimum_cache.set(axis, Some(v));
            return Ok(v);
        }
    }

    if let Some(p) = pref_style {
        let clamped = p.maybe_clamp(min_style, max_style).max(pb.get(axis)) + margins;
        match kind {
            MeasureKind::Minimum => {
                // Bounded by preferred size; still measure min-content only if smaller.
                item.minimum_cache.set(axis, Some(clamped));
                return Ok(clamped);
            }
            MeasureKind::MinContent => {
                item.min_content_cache.set(axis, Some(clamped));
                return Ok(clamped);
            }
            MeasureKind::MaxContent => {
                item.max_content_cache.set(axis, Some(clamped));
                return Ok(clamped);
            }
        }
    }

    let known = item_known_dims(item, area).with_abstract(axis, None);
    let probe_avail = match kind {
        MeasureKind::Minimum | MeasureKind::MinContent => AvailableSpace::MinContent,
        MeasureKind::MaxContent => AvailableSpace::MaxContent,
    };
    let other_avail = other_size.map_or(AvailableSpace::MaxContent, |s| {
        let om = item.margin.resolve_or_zero(area.width).grid_axis_sum(axis.other());
        AvailableSpace::Definite((s - om).max(0.0))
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
    if let Some(out) = solver.try_eval_immediate(slot, inp, false) {
        let raw = out.size.get(axis);
        let val = record_measured(solver, item_idx, axis, kind, raw, margins);
        Ok(val)
    } else {
        Err(MeasureRequest {
            item_idx: item_idx as u32,
            kind,
            slot,
            input: inp,
            extra_margin: margins,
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
) -> f32 {
    let item = &mut solver.store.scratch.grid_items[item_idx];
    let v = raw_size + margins;
    match kind {
        MeasureKind::Minimum => item.minimum_cache.set(axis, Some(v)),
        MeasureKind::MinContent => item.min_content_cache.set(axis, Some(v)),
        MeasureKind::MaxContent => item.max_content_cache.set(axis, Some(v)),
    }
    v
}
