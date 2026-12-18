//! Iterative CSS Grid §11 track sizing algorithm (`Fixed`, `Percent`, `Auto`, `MinContent`,
//! `MaxContent`, `FitContent`, `Fr`, multi-span intrinsic distribution, `auto-fit` collapse,
//! and track alignment).

use crate::geom::{AbstractAxis, AvailableSpace, Size};
use crate::length::{CompactLength, MAX_GRID_TRACKS};
use crate::scratch::{
    GridItemState, GridTrackState, apply_alignment_fallback, compute_alignment_offset,
};
use crate::solver::LayoutSolver;
use crate::types::{AlignContent, AlignContentKeyword};

use super::measure::{MeasureKind, MeasureRequest, ensure_measured, span_other_size};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrackStage {
    Init,
    Intrinsic { span: u16, substep: u8, flex_phase: bool, cursor: u32 },
    MeasureFlex { cursor: u32 },
    Finalize,
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn definite_value(raw: CompactLength, parent: Option<f32>) -> Option<f32> {
    raw.resolve_to_option(parent)
}

/// Maps expansion space so indefinite axes size to content, not definite parent space (§11.7–§11.8).
#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn expansion_available_space(axis: AbstractAxis, inner: Option<f32>, avail: AvailableSpace) -> AvailableSpace {
    inner.map_or(if axis == AbstractAxis::Inline && avail == AvailableSpace::MinContent {
        AvailableSpace::MinContent
    } else { AvailableSpace::MaxContent }, AvailableSpace::Definite)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn definite_finite(raw: CompactLength, parent: Option<f32>) -> Option<f32> {
    definite_value(raw, parent).filter(|v| v.is_finite()).map(|v| v.max(0.0))
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn finite_flex(t: &GridTrackState) -> f32 {
    let f = t.flex_factor();
    if f.is_finite() && f > 0.0 { f } else { 0.0 }
}

fn split_tracks(
    sc: &mut crate::scratch::SolverScratch, axis: AbstractAxis, cb: usize, ce: usize, rb: usize, re: usize,
) -> (&mut [GridTrackState], &[GridTrackState]) {
    match axis {
        AbstractAxis::Inline => (&mut sc.grid_cols[cb..ce], &sc.grid_rows[rb..re]),
        AbstractAxis::Block => (&mut sc.grid_rows[rb..re], &sc.grid_cols[cb..ce]),
    }
}

/// Steps CSS Grid §11 track sizing for one axis. Returns `Ok(())` when complete or `Err(req)`
/// when an uncached child container must be pushed onto the solver work stack.
#[allow(clippy::too_many_arguments)]
pub(super) fn step_size_tracks(
    solver: &mut LayoutSolver<'_, '_>,
    axis: AbstractAxis,
    stage: &mut TrackStage,
    col_range: (usize, usize),
    row_range: (usize, usize),
    item_range: (usize, usize),
    inner_size: Size<Option<f32>>,
    avail_space: Size<AvailableSpace>,
    use_other_base: bool,
    auto_fit_range: Option<core::ops::Range<usize>>,
    axis_min_size: Option<f32>,
    axis_max_size: Option<f32>,
    content_align: AlignContent,
) -> Result<(), MeasureRequest> {
    let axis_inner = inner_size.get(axis);
    let axis_avail = avail_space.get(axis);
    let expand_avail = expansion_available_space(axis, axis_inner, axis_avail);
    let other_inner = inner_size.get(axis.other());
    let (cb, ce) = col_range;
    let (rb, re) = row_range;
    let (ib, ie) = item_range;

    loop {
        match *stage {
            TrackStage::Init => {
                let (tracks, _) = split_tracks(&mut solver.store.scratch, axis, cb, ce, rb, re);
                for t in tracks.iter_mut() {
                    if t.is_collapsed {
                        t.base_size = 0.0;
                        t.growth_limit = 0.0;
                        continue;
                    }
                    if t.is_gutter {
                        let g = definite_finite(t.min, axis_inner).unwrap_or(0.0);
                        t.base_size = g;
                        t.growth_limit = g;
                        continue;
                    }
                    t.base_size = definite_finite(t.min, axis_inner).unwrap_or(0.0);
                    t.growth_limit = match definite_finite(t.max, axis_inner) {
                        Some(v) => v.max(t.base_size),
                        None => f32::INFINITY,
                    };
                    t.planned_increase = 0.0;
                    t.incurred_increase = 0.0;
                    t.infinitely_growable = false;
                }
                let has_intrinsic = tracks.iter().any(|t| {
                    !t.is_collapsed
                        && !t.is_gutter
                        && (t.has_intrinsic()
                            || (axis_inner.is_none()
                                && (t.min.uses_percentage() || t.max.uses_percentage())))
                });
                *stage = if has_intrinsic {
                    next_intrinsic_stage(&solver.store.scratch, axis, col_range, row_range, item_range, 0)
                } else {
                    TrackStage::MeasureFlex { cursor: ib as u32 }
                };
            }
            TrackStage::Intrinsic { span, substep, flex_phase, cursor } => {
                // substep: 0=minimum->min, 1=min_content->min, 2=max_content->min, 3=min_content->max, 4=max_content->max
                // CSS Grid §11.5: commit non-flex items by increasing span first, then all flex-spanning items together.
                let kind = match substep {
                    0 => MeasureKind::Minimum,
                    1 | 3 => MeasureKind::MinContent,
                    _ => MeasureKind::MaxContent,
                };
                let updates_max = substep >= 3;
                let mut cur = cursor as usize;
                while cur < ie {
                    let (item_span, c0, c1, oc0, oc1, item_is_scroll) = {
                        let it = &solver.store.scratch.grid_items[cur];
                        let (a0, a1) = it.cell_range(axis);
                        let (b0, b1) = it.cell_range(axis.other());
                        (it.span_on(axis), a0, a1, b0, b1, it.overflow.get(axis).is_scroll_container())
                    };
                    if !flex_phase && item_span != span { cur += 1; continue; }
                    let (other_sz, spans_auto_min, any_affected, fixed_limit, full_limit) = {
                        let sc = &mut solver.store.scratch;
                        let (tracks, other_tracks) = split_tracks(sc, axis, cb, ce, rb, re);
                        if item_spans_flex(tracks, c0, c1) != flex_phase { cur += 1; continue; }
                        let osz = span_other_size(other_tracks, oc0, oc1, use_other_base, other_inner);
                        let sam = (c0..c1).any(|c| {
                            let t = &tracks[2 * c + 1];
                            !t.is_collapsed && !t.is_gutter && min_behaves_as_auto(t.min, axis_inner)
                        });
                        let affected = (c0..c1).any(|c| {
                            let t = &tracks[2 * c + 1];
                            !t.is_collapsed && !t.is_gutter && track_affected(t, substep, axis_inner, flex_phase)
                        });
                        let (fix_l, full_l) = if affected && substep == 0 {
                            (
                                spanned_track_limit(tracks, c0, c1, axis_inner, false),
                                spanned_track_limit(tracks, c0, c1, axis_inner, true),
                            )
                        } else { (None, None) };
                        (osz, sam, affected, fix_l, full_l)
                    };
                    if !any_affected { cur += 1; continue; }
                    let auto_min_is_content = spans_auto_min && (item_span == 1 || !flex_phase);
                    // CSS Grid §11.5: sized-axis percentages behave as `auto` until spanned tracks are sized.
                    let area = Size::from_axes(axis, None, other_sz);
                    let contrib = if substep == 0 {
                        let min_c = match ensure_measured(
                            solver, cur, axis, kind, other_sz, area, auto_min_is_content, fixed_limit,
                        ) {
                            Ok(v) => v,
                            Err(req) => {
                                *stage = TrackStage::Intrinsic { span, substep, flex_phase, cursor: cur as u32 };
                                return Err(req);
                            }
                        };
                        if matches!(axis_avail, AvailableSpace::MinContent | AvailableSpace::MaxContent)
                            && !item_is_scroll
                        {
                            let mc = match ensure_measured(
                                solver, cur, axis, MeasureKind::MinContent, other_sz, area, false, None,
                            ) {
                                Ok(v) => v,
                                Err(req) => {
                                    *stage = TrackStage::Intrinsic { span, substep, flex_phase, cursor: cur as u32 };
                                    return Err(req);
                                }
                            };
                            let limited_mc = full_limit.map_or(mc, |l| mc.min(l)).max(min_c);
                            if flex_phase {
                                let (tracks, _) = split_tracks(&mut solver.store.scratch, axis, cb, ce, rb, re);
                                let (mut inflex_sum, mut flex_sum) = (0.0f32, 0.0f32);
                                for i in (2 * c0 + 1)..=(2 * c1 - 1) {
                                    let t = &tracks[i];
                                    if t.is_collapsed { continue; }
                                    if t.is_gutter || !t.is_flexible() {
                                        inflex_sum += t.base_size;
                                    } else {
                                        flex_sum += finite_flex(t);
                                    }
                                }
                                min_c.max(inflex_sum + (limited_mc - inflex_sum).max(0.0) * flex_sum.min(1.0))
                            } else {
                                limited_mc
                            }
                        } else {
                            min_c
                        }
                    } else {
                        match ensure_measured(solver, cur, axis, kind, other_sz, area, false, None) {
                            Ok(v) => v,
                            Err(req) => {
                                *stage = TrackStage::Intrinsic { span, substep, flex_phase, cursor: cur as u32 };
                                return Err(req);
                            }
                        }
                    };
                    let (tracks, _) = split_tracks(&mut solver.store.scratch, axis, cb, ce, rb, re);
                    let mut current = 0.0f32;
                    let mut eligible = 0usize;
                    for i in (2 * c0 + 1)..=(2 * c1 - 1) {
                        let t = &tracks[i];
                        if t.is_collapsed { continue; }
                        if t.is_gutter {
                            current += t.base_size;
                        } else {
                            current += if updates_max && t.growth_limit.is_finite() {
                                t.growth_limit
                            } else {
                                t.base_size
                            };
                            if track_affected(t, substep, axis_inner, flex_phase) {
                                eligible += 1;
                            }
                        }
                    }
                    let extra = if contrib.is_finite() { (contrib - current).max(0.0) } else { 0.0 };
                    if extra > 0.0 && eligible > 0 {
                        distribute_extra(
                            tracks, c0, c1, substep, extra, updates_max, axis_inner, flex_phase, item_is_scroll,
                        );
                    }
                    cur += 1;
                }
                // Commit planned increases for this (phase, span, substep).
                {
                    let (tracks, _) = split_tracks(&mut solver.store.scratch, axis, cb, ce, rb, re);
                    for t in tracks.iter_mut() {
                        if updates_max {
                            if t.planned_increase > 0.0 {
                                if t.growth_limit.is_infinite() {
                                    t.growth_limit = t.base_size + t.planned_increase;
                                    t.infinitely_growable = substep == 3;
                                } else {
                                    t.growth_limit += t.planned_increase;
                                    if substep != 3 { t.infinitely_growable = false; }
                                }
                                t.planned_increase = 0.0;
                            } else if substep == 4 {
                                t.infinitely_growable = false;
                            }
                        } else if t.planned_increase > 0.0 {
                            t.base_size += t.planned_increase;
                            if t.growth_limit < t.base_size { t.growth_limit = t.base_size; }
                            t.planned_increase = 0.0;
                        }
                    }
                }
                let max_substep = if flex_phase { 2 } else { 4 };
                *stage = if substep < max_substep {
                    TrackStage::Intrinsic { span, substep: substep + 1, flex_phase, cursor: ib as u32 }
                } else if !flex_phase {
                    next_intrinsic_stage(&solver.store.scratch, axis, col_range, row_range, item_range, span)
                } else {
                    TrackStage::MeasureFlex { cursor: ib as u32 }
                };
            }
            TrackStage::MeasureFlex { cursor } => {
                let need_flex = expand_avail == AvailableSpace::MaxContent && {
                    let (tracks, _) = split_tracks(&mut solver.store.scratch, axis, cb, ce, rb, re);
                    tracks.iter().any(|t| !t.is_gutter && !t.is_collapsed && t.is_flexible())
                };
                if !need_flex {
                    *stage = TrackStage::Finalize;
                    continue;
                }
                let mut cur = cursor as usize;
                while cur < ie {
                    let (c0, c1, oc0, oc1) = {
                        let it = &solver.store.scratch.grid_items[cur];
                        let (a0, a1) = it.cell_range(axis);
                        let (b0, b1) = it.cell_range(axis.other());
                        (a0, a1, b0, b1)
                    };
                    let (spans_flex, other_sz) = {
                        let (tracks, other_tracks) = split_tracks(&mut solver.store.scratch, axis, cb, ce, rb, re);
                        (item_spans_flex(tracks, c0, c1), span_other_size(other_tracks, oc0, oc1, use_other_base, other_inner))
                    };
                    if spans_flex {
                        let area = Size::from_axes(axis, None, other_sz);
                        if let Err(req) = ensure_measured(solver, cur, axis, MeasureKind::MaxContent, other_sz, area, false, None) {
                            *stage = TrackStage::MeasureFlex { cursor: cur as u32 };
                            return Err(req);
                        }
                    }
                    cur += 1;
                }
                *stage = TrackStage::Finalize;
            }
            TrackStage::Finalize => {
                // Copy base_size into infinite growth_limits for non-flex tracks before maximizing.
                let sc = &mut solver.store.scratch;
                let (tracks, frozen, items) = match axis {
                    AbstractAxis::Inline => (&mut sc.grid_cols[cb..ce], &mut sc.grid_frozen, &sc.grid_items[ib..ie]),
                    AbstractAxis::Block => (&mut sc.grid_rows[rb..re], &mut sc.grid_frozen, &sc.grid_items[ib..ie]),
                };
                if let Some(ref range) = auto_fit_range {
                    collapse_empty_auto_fit(tracks, items, axis, range.clone());
                }
                for t in tracks.iter_mut() {
                    if !t.is_gutter && !t.is_collapsed && t.growth_limit.is_infinite() && !t.is_flexible() {
                        t.growth_limit = t.base_size;
                    }
                }
                maximize_tracks(tracks, axis_avail, frozen);
                expand_flexible_tracks(tracks, items, axis, expand_avail, axis_min_size, axis_max_size, frozen);
                stretch_auto_tracks(tracks, axis_min_size, expand_avail, content_align);
                return Ok(());
            }
        }
    }
}

#[inline]
fn item_spans_flex(tracks: &[GridTrackState], c0: usize, c1: usize) -> bool {
    (c0..c1).any(|c| { let t = &tracks[2 * c + 1]; !t.is_collapsed && !t.is_gutter && t.is_flexible() })
}

fn next_intrinsic_stage(
    sc: &crate::scratch::SolverScratch, axis: AbstractAxis,
    (cb, ce): (usize, usize), (rb, re): (usize, usize), (ib, ie): (usize, usize), after_span: u16,
) -> TrackStage {
    let tracks = match axis {
        AbstractAxis::Inline => &sc.grid_cols[cb..ce],
        AbstractAxis::Block => &sc.grid_rows[rb..re],
    };
    let has_flex = tracks.iter().any(|t| !t.is_collapsed && !t.is_gutter && t.is_flexible());
    let (mut best, mut any_flex) = (None::<u16>, false);
    for it in &sc.grid_items[ib..ie] {
        let (c0, c1) = it.cell_range(axis);
        if has_flex && item_spans_flex(tracks, c0, c1) {
            any_flex = true;
        } else {
            let s = it.span_on(axis);
            if s > after_span && best.is_none_or(|b| s < b) { best = Some(s); }
        }
    }
    let cursor = ib as u32;
    if let Some(span) = best {
        TrackStage::Intrinsic { span, substep: 0, flex_phase: false, cursor }
    } else if any_flex {
        TrackStage::Intrinsic { span: 0, substep: 0, flex_phase: true, cursor }
    } else {
        TrackStage::MeasureFlex { cursor }
    }
}

#[inline]
fn min_behaves_as_auto(min: CompactLength, axis_inner: Option<f32>) -> bool {
    min.is_auto() || (axis_inner.is_none() && min.uses_percentage())
}

#[inline]
fn max_behaves_as_auto(max: CompactLength, axis_inner: Option<f32>) -> bool {
    max.is_auto() || (axis_inner.is_none() && max.uses_percentage())
}

#[inline]
fn definite_limit(t: &GridTrackState, axis_inner: Option<f32>, include_fit_content: bool) -> Option<f32> {
    let raw = definite_finite(t.max, axis_inner).or_else(|| {
        if include_fit_content { t.fit_content_limit(axis_inner).filter(|v| v.is_finite()) } else { None }
    })?;
    Some(definite_finite(t.min, axis_inner).map_or(raw, |lo| raw.max(lo)))
}

#[inline]
fn spanned_track_limit(
    tracks: &[GridTrackState], c0: usize, c1: usize, axis_inner: Option<f32>, include_fit_content: bool,
) -> Option<f32> {
    if c0 >= c1 { return Some(0.0); }
    let mut sum = 0.0f32;
    for i in (2 * c0 + 1)..=(2 * c1 - 1) {
        let t = &tracks[i];
        if t.is_collapsed { continue; }
        sum += if t.is_gutter { t.base_size } else { definite_limit(t, axis_inner, include_fit_content)? };
    }
    sum.is_finite().then_some(sum)
}

#[inline]
fn track_affected(t: &GridTrackState, substep: u8, axis_inner: Option<f32>, spans_flex: bool) -> bool {
    if spans_flex && (!t.is_flexible() || substep >= 3) {
        return false;
    }
    match substep {
        0 => min_behaves_as_auto(t.min, axis_inner) || t.min.is_min_content() || t.min.is_max_content(),
        1 => t.min.is_min_content() || t.min.is_max_content(),
        2 => t.min.is_max_content(),
        3 => {
            t.max.is_min_content()
                || t.max.is_max_content()
                || max_behaves_as_auto(t.max, axis_inner)
                || t.max.is_fit_content()
        }
        _ => t.max.is_max_content() || max_behaves_as_auto(t.max, axis_inner) || t.max.is_fit_content(),
    }
}

fn distribute_extra(
    tracks: &mut [GridTrackState], c0: usize, c1: usize, substep: u8, mut remaining: f32,
    updates_max: bool, axis_inner: Option<f32>, spans_flex: bool, item_is_scroll: bool,
) {
    for c in c0..c1 {
        tracks[2 * c + 1].incurred_increase = 0.0;
    }
    distribute_pass(
        tracks, c0, c1, &mut remaining, substep, updates_max, axis_inner, spans_flex, item_is_scroll, false,
        |t| {
            track_affected(t, substep, axis_inner, spans_flex)
                && (!updates_max || t.growth_limit.is_infinite() || t.infinitely_growable)
        },
    );
    if remaining.is_finite() && remaining > 1e-4 {
        let prefer_intrinsic_max = !updates_max
            && (c0..c1).any(|c| {
                let t = &tracks[2 * c + 1];
                !t.is_collapsed
                    && track_affected(t, substep, axis_inner, spans_flex)
                    && (t.has_intrinsic_max() || max_behaves_as_auto(t.max, axis_inner))
            });
        distribute_pass(
            tracks, c0, c1, &mut remaining, substep, updates_max, axis_inner, spans_flex, item_is_scroll, true,
            |t| {
                track_affected(t, substep, axis_inner, spans_flex)
                    && (!prefer_intrinsic_max
                        || t.has_intrinsic_max()
                        || max_behaves_as_auto(t.max, axis_inner))
            },
        );
    }
    for c in c0..c1 {
        let t = &mut tracks[2 * c + 1];
        if t.incurred_increase > t.planned_increase {
            t.planned_increase = t.incurred_increase;
        }
    }
}

#[inline]
fn distribute_pass<F: FnMut(&GridTrackState) -> bool>(
    tracks: &mut [GridTrackState], c0: usize, c1: usize, remaining: &mut f32, substep: u8,
    updates_max: bool, axis_inner: Option<f32>, spans_flex: bool, item_is_scroll: bool,
    beyond_limits: bool, mut include: F,
) {
    let max_iters = tracks.len().saturating_add(1);
    for _ in 0..max_iters {
        if !remaining.is_finite() || *remaining <= 1e-4 { break; }
        let (mut active, mut flex_sum) = (0usize, 0.0f32);
        for c in c0..c1 {
            let t = &tracks[2 * c + 1];
            if !t.is_collapsed && include(t) {
                let cap = track_headroom(t, substep, updates_max, axis_inner, item_is_scroll, beyond_limits);
                if cap > t.incurred_increase + 1e-4 {
                    active += 1;
                    if spans_flex { flex_sum += finite_flex(t); }
                }
            }
        }
        if active == 0 { break; }
        let use_flex = spans_flex && flex_sum.is_finite() && flex_sum > 0.0;
        let (mut spent, mut any_clamped) = (0.0f32, false);
        for c in c0..c1 {
            let t = &mut tracks[2 * c + 1];
            if !t.is_collapsed && include(t) {
                let cap = track_headroom(t, substep, updates_max, axis_inner, item_is_scroll, beyond_limits);
                if cap > t.incurred_increase + 1e-4 {
                    let share = if use_flex {
                        let f = finite_flex(t);
                        if f <= 0.0 { continue; }
                        *remaining * (f / flex_sum)
                    } else {
                        *remaining / active as f32
                    };
                    if !share.is_finite() { continue; }
                    let room = (cap - t.incurred_increase).max(0.0);
                    if share >= room {
                        any_clamped = true;
                        t.incurred_increase = cap;
                        spent += room;
                    } else {
                        t.incurred_increase += share;
                        spent += share;
                    }
                }
            }
        }
        *remaining -= spent;
        if !any_clamped || *remaining <= 1e-4 || spent <= 1e-5 { break; }
    }
}

#[inline]
fn track_headroom(
    t: &GridTrackState, substep: u8, updates_max: bool, axis_inner: Option<f32>,
    item_is_scroll: bool, beyond_limits: bool,
) -> f32 {
    let fit_lim = t.fit_content_limit(axis_inner).filter(|v| v.is_finite());
    if updates_max {
        if substep == 4 || item_is_scroll {
            let cur = if t.growth_limit.is_finite() { t.growth_limit } else { t.base_size };
            fit_lim.map_or(f32::INFINITY, |lim| (lim - cur).max(0.0))
        } else {
            f32::INFINITY
        }
    } else {
        let scroll_cap = if item_is_scroll { fit_lim } else { None };
        let cap = if beyond_limits {
            scroll_cap
        } else if t.growth_limit.is_finite() {
            Some(scroll_cap.map_or(t.growth_limit, |lim| t.growth_limit.min(lim)))
        } else {
            scroll_cap
        };
        cap.map_or(f32::INFINITY, |lim| (lim - t.base_size).max(0.0))
    }
}

fn maximize_tracks(tracks: &mut [GridTrackState], avail: AvailableSpace, frozen: &mut Vec<u8>) {
    let used: f32 = tracks.iter().map(|t| t.base_size).sum();
    let mut free = avail.compute_free_space(used);
    if free == f32::INFINITY {
        for t in tracks.iter_mut() {
            if !t.is_gutter && !t.is_collapsed && t.growth_limit.is_finite() {
                t.base_size = t.growth_limit;
            }
        }
        return;
    }
    if !free.is_finite() || free <= 0.0 {
        return;
    }
    frozen.clear();
    frozen.resize(tracks.len(), 0);
    loop {
        let mut count = 0usize;
        for (i, t) in tracks.iter().enumerate() {
            if !t.is_gutter && !t.is_collapsed && !t.is_flexible() && frozen[i] == 0 && t.growth_limit > t.base_size + 1e-4 {
                count += 1;
            }
        }
        if count == 0 || free <= 1e-4 {
            break;
        }
        let share = free / count as f32;
        let mut any_clamped = false;
        let mut spent = 0.0;
        for (i, t) in tracks.iter_mut().enumerate() {
            if !t.is_gutter && !t.is_collapsed && !t.is_flexible() && frozen[i] == 0 && t.growth_limit > t.base_size + 1e-4 {
                let cap = t.growth_limit - t.base_size;
                if share >= cap {
                    t.base_size = t.growth_limit;
                    frozen[i] = 1;
                    spent += cap;
                    any_clamped = true;
                } else {
                    t.base_size += share;
                    spent += share;
                }
            }
        }
        free -= spent;
        if !any_clamped {
            break;
        }
    }
}

fn expand_flexible_tracks(
    tracks: &mut [GridTrackState],
    items: &[GridItemState],
    axis: AbstractAxis,
    avail: AvailableSpace,
    axis_min_size: Option<f32>,
    axis_max_size: Option<f32>,
    frozen: &mut Vec<u8>,
) {
    if !tracks.iter().any(|t| !t.is_gutter && !t.is_collapsed && t.is_flexible()) {
        return;
    }
    let fr_size = match avail {
        AvailableSpace::Definite(avail_px) => {
            if !avail_px.is_finite() {
                0.0
            } else {
                let used: f32 = tracks.iter().map(|t| t.base_size).sum();
                if avail_px - used <= 0.0 { 0.0 } else { find_fr_size(tracks, avail_px, frozen) }
            }
        }
        AvailableSpace::MinContent => 0.0,
        AvailableSpace::MaxContent => {
            let mut fr = tracks
                .iter()
                .filter(|t| !t.is_gutter && !t.is_collapsed && t.is_flexible())
                .map(|t| {
                    let f = finite_flex(t);
                    if f > 1.0 { t.base_size / f } else { t.base_size }
                })
                .max_by(|a, b| a.total_cmp(b))
                .unwrap_or(0.0);
            for it in items {
                let (c0, c1) = it.cell_range(axis);
                let span_slice = &tracks[(2 * c0 + 1)..=(2 * c1 - 1)];
                if !span_slice.iter().any(|t| !t.is_gutter && !t.is_collapsed && t.is_flexible()) {
                    continue;
                }
                if let Some(max_c) = it.max_content_cache.get(axis) {
                    fr = fr.max(find_fr_size(span_slice, max_c, frozen));
                }
            }
            let hyp: f32 = tracks
                .iter()
                .map(|t| {
                    if !t.is_gutter && !t.is_collapsed && t.is_flexible() {
                        t.base_size.max(finite_flex(t) * fr)
                    } else {
                        t.base_size
                    }
                })
                .sum();
            let min_s = axis_min_size.filter(|v| v.is_finite()).unwrap_or(0.0).max(0.0);
            let max_s = axis_max_size.filter(|v| v.is_finite()).map_or(f32::INFINITY, |m| m.max(min_s));
            if hyp < min_s {
                find_fr_size(tracks, min_s, frozen)
            } else if hyp > max_s {
                find_fr_size(tracks, max_s, frozen)
            } else {
                fr
            }
        }
    };
    for t in tracks.iter_mut() {
        if !t.is_gutter && !t.is_collapsed && t.is_flexible() {
            let grown = finite_flex(t) * fr_size;
            if grown.is_finite() {
                t.base_size = t.base_size.max(grown);
            }
            t.growth_limit = t.base_size;
        }
    }
}

/// CSS Grid §11.7.1: `Find the Size of an fr`.
fn find_fr_size(tracks: &[GridTrackState], space: f32, frozen: &mut Vec<u8>) -> f32 {
    if !space.is_finite() || space <= 0.0 {
        return 0.0;
    }
    frozen.clear();
    frozen.resize(tracks.len(), 0);
    for (i, t) in tracks.iter().enumerate() {
        if t.is_gutter || t.is_collapsed || !t.is_flexible() || finite_flex(t) == 0.0 {
            frozen[i] = 1;
        }
    }
    loop {
        let mut leftover = space;
        let mut flex_sum = 0.0f32;
        for (i, t) in tracks.iter().enumerate() {
            if frozen[i] != 0 {
                leftover -= t.base_size;
            } else {
                flex_sum += finite_flex(t);
            }
        }
        if !flex_sum.is_finite() || flex_sum <= 0.0 || !leftover.is_finite() || leftover <= 0.0 {
            return 0.0;
        }
        let hyp = leftover / flex_sum.max(1.0);
        if !hyp.is_finite() || hyp <= 0.0 {
            return 0.0;
        }
        let mut any_new = false;
        for (i, t) in tracks.iter().enumerate() {
            if frozen[i] == 0 && finite_flex(t) * hyp < t.base_size {
                frozen[i] = 1;
                any_new = true;
            }
        }
        if !any_new {
            return hyp;
        }
    }
}

fn stretch_auto_tracks(tracks: &mut [GridTrackState], axis_min_size: Option<f32>, expand_avail: AvailableSpace, align: AlignContent) {
    if !matches!(align.keyword(), AlignContentKeyword::Normal | AlignContentKeyword::Stretch) { return; }
    let used: f32 = tracks.iter().map(|t| t.base_size).sum();
    let free = if expand_avail.is_definite() {
        expand_avail.compute_free_space(used)
    } else {
        axis_min_size.map_or(0.0, |min_s| min_s - used)
    };
    if !free.is_finite() || free <= 0.0 { return; }
    let count = tracks.iter().filter(|t| !t.is_gutter && !t.is_collapsed && t.max.is_auto()).count();
    if count == 0 { return; }
    let add = free / count as f32;
    for t in tracks.iter_mut() {
        if !t.is_gutter && !t.is_collapsed && t.max.is_auto() {
            t.base_size += add;
            t.growth_limit = t.base_size;
        }
    }
}

/// Collapses empty `auto-fit` tracks inside `range` (never implicit tracks outside `range`).
pub(super) fn collapse_empty_auto_fit(
    tracks: &mut [GridTrackState],
    items: &[GridItemState],
    axis: AbstractAxis,
    range: core::ops::Range<usize>,
) {
    let count = (tracks.len() / 2).min(MAX_GRID_TRACKS);
    let r_start = range.start.min(count);
    let r_end = range.end.min(count);
    if r_start >= r_end {
        return;
    }
    let mut occupied = [0u64; MAX_GRID_TRACKS.div_ceil(64)];
    for it in items {
        let (s, e) = it.cell_range(axis);
        for c in s..e.min(count) {
            occupied[c >> 6] |= 1u64 << (c & 63);
        }
    }
    let mut seen_kept = r_start > 0;
    for c in r_start..r_end {
        if (occupied[c >> 6] >> (c & 63)) & 1 == 0 {
            tracks[2 * c + 1].is_collapsed = true;
            tracks[2 * c + 1].base_size = 0.0;
            tracks[2 * c + 1].growth_limit = 0.0;
            let g_idx = if !seen_kept { 2 * c + 2 } else { 2 * c };
            tracks[g_idx].is_collapsed = true;
            tracks[g_idx].base_size = 0.0;
            tracks[g_idx].growth_limit = 0.0;
        } else {
            seen_kept = true;
        }
    }
}

/// Computes `offset` for every track entry using `align` (`justify-content` / `align-content`).
pub(super) fn align_tracks(
    tracks: &mut [GridTrackState],
    origin: f32,
    inner_size: f32,
    align: AlignContent,
) {
    let total_used: f32 = tracks.iter().map(|t| t.base_size).sum();
    let raw_free = inner_size - total_used;
    let free = if raw_free.is_finite() { raw_free } else { 0.0 };
    let non_collapsed = tracks.iter().filter(|t| !t.is_gutter && !t.is_collapsed).count();
    let eff = match align.keyword() {
        AlignContentKeyword::Normal => AlignContent::START,
        _ => align,
    };
    let mode = apply_alignment_fallback(free, non_collapsed, eff);
    let mut pos = if origin.is_finite() { origin } else { 0.0 };
    let mut content_idx = 0usize;
    let mut pending_gap = 0.0f32;
    for t in tracks.iter_mut() {
        if t.is_collapsed {
            t.offset = pos;
            continue;
        }
        if t.is_gutter {
            t.offset = pos;
            pending_gap += t.base_size;
        } else {
            let delta = compute_alignment_offset(free, non_collapsed, pending_gap, mode, false, content_idx == 0);
            pos += delta;
            t.offset = pos;
            pos += t.base_size;
            pending_gap = 0.0;
            content_idx += 1;
        }
    }
}
