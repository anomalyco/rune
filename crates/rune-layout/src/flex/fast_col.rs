//! Resumable zero-scratch unwrapping vertical flex-column fast path (with `whole_rows` rounding).

use crate::geom::{AvailableSpace, Line, MaybeMath, Point, Rect, Size};
use crate::scratch::{
    FrameStacks, apply_alignment_fallback, compute_alignment_offset, sum_axis_gaps,
};
use crate::solver::root::clear_hidden_subtree;
use crate::solver::{FramePhase, LayoutSolver, StepOutcome};
use crate::store::{LayoutStore, SlotId, SlotMeta};
use crate::types::{
    AlignContentKeyword, AlignItemsKeyword, BoxGenerationMode, LayoutInput,
    LayoutOutput, OofCandidates, RequestedAxis, RunMode, SizingMode,
};

use super::FlexBoxMetrics;
use super::auto_height::{auto_height_child_safe, two_pass_kdef_invariant_row};
use super::fast_row::{FastChild, PendingFastChild, resolve_fast_child};
use super::setup::{
    EXTREME_LAYOUT_COORD, FastContainerBox, NO_FAST_SLICE, cleanup_fast_slice, cross_pos_is_finite,
    fast_child_is_extreme, fast_child_margins_safe, fast_cross_offset, finalize_fast_grow,
    finish_fast_output, record_fast_child, refresh_unmeasured_auto_cross, resolve_fast_box,
    resolved_fast_main, verify_fast_col_extreme,
};

#[derive(Debug, Clone)]
pub(crate) struct FastColResumeState {
    pub(super) child_start: u32,
    pub(super) count: u32,
    dom_cursor: u32,
    active_cursor: u32,
    pub(super) active_count: u32,
    pub(super) fast_base: u32,
    pending: Option<PendingFastChild>,
    pub(super) whole_rows: bool,
    is_scroll: bool,
    auto_main: bool,
    compute_only: bool,
    vertical_only: bool,
    avail_main_definite: bool,
    outer_w: f32,
    outer_h: f32,
    pub(super) eff_inner_w: f32,
    eff_inner_h: f32,
    inner_w: Option<f32>,
    fixed_inner_h: Option<f32>,
    pub(super) free_main: f32,
    pub(super) grow_free: f32,
    pub(super) total_grow: f32,
    total_h: f32,
    min_h: Option<f32>,
    max_h: Option<f32>,
    pub(super) gap: f32,
    cursor_y: f32,
    pub(super) inset: Rect<f32>,
    border: Rect<f32>,
    scrollbar_gutter: Point<f32>,
    pub(super) jmode: AlignContentKeyword,
    overflow_rect: Rect<f32>,
    first_baseline: Option<f32>,
    oof_candidates: OofCandidates,
}

enum SingleCol {
    Done(Option<(Option<FramePhase>, StepOutcome)>),
    Fallback,
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn cross_offset(eff_inner_w: f32, fc: &FastChild) -> f32 {
    fast_cross_offset(eff_inner_w, fc.cross, fc.margin.left, fc.cross + fc.margin.horizontal_axis_sum(), fc.aself)
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn auto_compute_input(fc: &FastChild, inner_w: Option<f32>) -> LayoutInput {
    LayoutInput {
        run_mode: RunMode::ComputeSize, sizing_mode: SizingMode::ContentSize,
        axis: RequestedAxis::Vertical, known_dimensions: Size { width: Some(fc.cross), height: None },
        known_dimensions_are_definite: Size { width: true, height: true },
        parent_size: Size { width: inner_w, height: None },
        available_space: Size { width: AvailableSpace::Definite(fc.cross_avail), height: AvailableSpace::MaxContent },
        vertical_margins_are_collapsible: Line::FALSE,
    }
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn two_pass_layout_input(
    s: &FastColResumeState, fc: &FastChild, inner_w: Option<f32>, h_k: f32,
) -> LayoutInput {
    let mh = fc.margin.horizontal_axis_sum();
    let mv = fc.margin.vertical_axis_sum();
    LayoutInput {
        run_mode: RunMode::PerformLayout, sizing_mode: SizingMode::ContentSize,
        axis: RequestedAxis::Both, known_dimensions: Size { width: Some(fc.cross), height: Some(h_k) },
        known_dimensions_are_definite: Size { width: true, height: s.fixed_inner_h.is_some() },
        parent_size: Size { width: inner_w, height: s.fixed_inner_h },
        available_space: Size {
            width: AvailableSpace::Definite((s.outer_w - mh).max(0.0)),
            height: if s.fixed_inner_h.is_some() {
                AvailableSpace::Definite((s.outer_h - mv).max(0.0))
            } else {
                AvailableSpace::MaxContent
            },
        },
        vertical_margins_are_collapsible: Line::FALSE,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn auto_outer_h(total_h: f32, inset_sum_h: f32, min_h: Option<f32>, max_h: Option<f32>, gutter_y: f32) -> f32 {
    (total_h + inset_sum_h).maybe_clamp(min_h, max_h).max(inset_sum_h - gutter_y)
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn child_auto_eligible(
    cmeta: SlotMeta, fc: &FastChild, mh: f32, mv: f32, margins_safe: bool,
    inner_w: Option<f32>, inset_left: f32,
) -> bool {
    let box_ok = cmeta.is_simple_box()
        || (mv >= 0.0 && fc.scrollbar_width >= 0.0 && fc.non_neg_pb() && margins_safe);
    box_ok && fc.flex_grow == 0.0 && !fc.cross_clamped_to_pb() && cmeta.ignores_parent_height()
        && fc.aself.keyword != AlignItemsKeyword::Baseline
        && fc.cross.abs() <= EXTREME_LAYOUT_COORD && (fc.cross + mh).abs() <= EXTREME_LAYOUT_COORD
        && (fc.is_auto_main() || (fc.main.abs() <= EXTREME_LAYOUT_COORD && (fc.main + mv).abs() <= EXTREME_LAYOUT_COORD))
        && cross_pos_is_finite(inset_left, inner_w.unwrap_or(0.0), fc.cross, fc.margin.left, fc.margin.right, fc.aself)
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn push_single_fc(solver: &mut LayoutSolver<'_, '_>, fc: FastChild) -> Option<u32> {
    let base = solver.store.scratch.fast_children.len();
    if base >= NO_FAST_SLICE as usize { return None; }
    solver.store.scratch.fast_children.push(fc);
    Some(base as u32)
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn finish_single_col_child(
    store: &mut LayoutStore, bx: &FastContainerBox, cs_idx: usize,
    cx: f32, cy: f32, outer_w: f32, outer_h: f32, fc: &FastChild, mut lo: LayoutOutput,
) -> StepOutcome {
    let mut oof = OofCandidates::NONE;
    let mut overflow_rect = Rect::ZERO;
    let size = record_fast_child(store, cs_idx, cx, cy, fc, &mut lo, bx.border, bx.is_scroll, &mut oof, &mut overflow_rect);
    let baseline = Some(cy + lo.baselines.first.unwrap_or(size.height));
    finish_fast_output(outer_w, outer_h, bx.is_scroll, bx.inset, bx.border, bx.scrollbar_gutter, overflow_rect, baseline, oof)
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn auto_main_term(child_h: f32, mv: f32, avail_main_definite: bool) -> f32 {
    if avail_main_definite || mv == 0.0 {
        child_h + mv
    } else {
        let diff = (child_h + mv) - child_h;
        if diff > 0.0 { child_h + diff } else { child_h }
    }
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn commit_col_child(
    store: &mut LayoutStore, s: &mut FastColResumeState, cs_idx: usize,
    active_k: u32, cx: f32, cy: f32, fc: &FastChild, mut lo: LayoutOutput,
) -> Size<f32> {
    let size = record_fast_child(
        store, cs_idx, cx, cy, fc, &mut lo, s.border, s.is_scroll,
        &mut s.oof_candidates, &mut s.overflow_rect,
    );
    if active_k == 0 { s.first_baseline = Some(cy + lo.baselines.first.unwrap_or(size.height)); }
    size
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn make_col_state(
    bx: &FastContainerBox, active_count: usize, fast_base: u32, pending: Option<PendingFastChild>,
    whole_rows: bool, auto_main: bool, inputs: LayoutInput, outer_w: f32, outer_h: f32,
    eff_inner_w: f32, eff_inner_h: f32, fixed_inner_h: Option<f32>, free_main: f32,
    grow_free: f32, total_grow: f32, jmode: AlignContentKeyword,
) -> FastColResumeState {
    FastColResumeState {
        child_start: bx.child_start, count: bx.count as u32, dom_cursor: 0, active_cursor: 0,
        active_count: active_count as u32, fast_base, pending, whole_rows, is_scroll: bx.is_scroll,
        auto_main, compute_only: auto_main && inputs.run_mode == RunMode::ComputeSize,
        vertical_only: auto_main && inputs.axis == RequestedAxis::Vertical,
        avail_main_definite: auto_main && inputs.available_space.height.is_definite(),
        outer_w, outer_h, eff_inner_w, eff_inner_h, inner_w: bx.inner_w,
        fixed_inner_h, free_main, grow_free, total_grow, total_h: 0.0,
        min_h: if auto_main { bx.raw_min.height } else { None },
        max_h: if auto_main { bx.raw_max.height } else { None },
        gap: bx.gap, cursor_y: bx.inset.top, inset: bx.inset, border: bx.border,
        scrollbar_gutter: bx.scrollbar_gutter, jmode,
        overflow_rect: Rect::ZERO, first_baseline: None, oof_candidates: OofCandidates::NONE,
    }
}

/// Inline single-child `fast_col` path avoiding loop, `fast_children`, and `FastColResumeState`
/// construction whenever the child completes synchronously.
fn try_enter_fast_col_single(
    solver: &mut LayoutSolver<'_, '_>,
    frames: &mut FrameStacks,
    bx: &FastContainerBox,
    inputs: LayoutInput,
    whole_rows: bool,
    auto_eligible: bool,
    allow_grow: bool,
    has_known_h: bool,
) -> SingleCol {
    let child_raw = solver.store.curr_children[bx.c_start];
    let child = SlotId(child_raw);
    let cs_idx = child_raw as usize;
    let cs = &solver.store.styles[cs_idx];
    if cs.box_generation_mode() == BoxGenerationMode::None {
        return SingleCol::Fallback;
    }
    let cmeta = solver.store.meta[cs_idx];
    let Some(fc) = resolve_fast_child(
        cs, cmeta, bx.inner_w, bx.main_pct, bx.inner_w, bx.inner_w, bx.align_items, true,
        whole_rows, auto_eligible, allow_grow, false, false,
    ) else {
        return SingleCol::Done(None);
    };
    if bx.inner_h.is_none() && fc.main_clamped() {
        return SingleCol::Done(None);
    }
    let known = inputs.known_dimensions;
    let mh = fc.margin.horizontal_axis_sum();
    let mv = fc.margin.vertical_axis_sum();
    if fc.is_auto_main() {
        let margins_safe = cmeta.is_simple_box() || fast_child_margins_safe(&fc, mh, mv);
        if !auto_eligible || !child_auto_eligible(cmeta, &fc, mh, mv, margins_safe, bx.inner_w, bx.inset.left) {
            return SingleCol::Done(None);
        }
        if inputs.run_mode == RunMode::PerformLayout
            && !auto_height_child_safe(solver.store, child, cmeta, &fc, has_known_h)
        {
            return if cmeta.child_len() > 0 && two_pass_kdef_invariant_row(solver.store, child) {
                SingleCol::Fallback
            } else {
                SingleCol::Done(None)
            };
        }
        let outer_w = known.width.expect("validated definite width");
        let eff_inner_w = bx.inner_w.expect("validated inner width");
        let fixed_outer_h = bx.inner_h.map_or(0.0, |ih| ih + bx.inset_sum.height);
        let avail_main_definite = inputs.available_space.height.is_definite();
        if inputs.run_mode == RunMode::ComputeSize {
            let inp = auto_compute_input(&fc, bx.inner_w);
            let Some(out) = solver.try_eval_immediate_visible(child, &inp, false) else {
                let Some(fb) = push_single_fc(solver, fc) else { return SingleCol::Done(None); };
                let st = make_col_state(
                    bx, 1, fb, Some(PendingFastChild { off_m: 0.0, cx: 0.0, cy: 0.0, measuring_main: false }),
                    false, true, inputs, outer_w, fixed_outer_h, eff_inner_w, 0.0, bx.inner_h,
                    0.0, 0.0, 0.0, AlignContentKeyword::Start,
                );
                return SingleCol::Done(Some((Some(frames.push_fast_col(st)), StepOutcome::PushUncachedChild { slot: child, input: inp, round_for_parent: false })));
            };
            let total_h = auto_main_term(out.size.height.max(fc.cpb_main), mv, avail_main_definite);
            let outer_h = auto_outer_h(total_h, bx.inset_sum.height, bx.raw_min.height, bx.raw_max.height, bx.scrollbar_gutter.y);
            let out_w = if inputs.axis == RequestedAxis::Vertical { 0.0 } else { outer_w };
            return SingleCol::Done(Some((None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: out_w, height: outer_h })))));
        }
        let cx = bx.inset.left + cross_offset(eff_inner_w, &fc) + fc.margin.left;
        let cy = bx.inset.top + fc.margin.top;
        let inp = LayoutInput {
            run_mode: RunMode::PerformLayout, sizing_mode: SizingMode::ContentSize,
            axis: RequestedAxis::Both, known_dimensions: Size { width: Some(fc.cross), height: None },
            known_dimensions_are_definite: Size { width: true, height: false },
            parent_size: Size { width: bx.inner_w, height: bx.inner_h },
            available_space: Size { width: AvailableSpace::Definite((outer_w - mh).max(0.0)), height: AvailableSpace::MaxContent },
            vertical_margins_are_collapsible: Line::FALSE,
        };
        let Some(lo) = solver.try_eval_immediate_visible(child, &inp, false) else {
            let Some(fb) = push_single_fc(solver, fc) else { return SingleCol::Done(None); };
            let st = make_col_state(
                bx, 1, fb, Some(PendingFastChild { off_m: 0.0, cx, cy, measuring_main: false }), false,
                true, inputs, outer_w, fixed_outer_h, eff_inner_w, 0.0, bx.inner_h, 0.0, 0.0, 0.0,
                AlignContentKeyword::Start,
            );
            return SingleCol::Done(Some((Some(frames.push_fast_col(st)), StepOutcome::PushUncachedChild { slot: child, input: inp, round_for_parent: false })));
        };
        let outer_h = if bx.inner_h.is_some() { fixed_outer_h } else {
            let total_h = auto_main_term(lo.size.height.max(fc.cpb_main), mv, avail_main_definite);
            auto_outer_h(total_h, bx.inset_sum.height, bx.raw_min.height, bx.raw_max.height, bx.scrollbar_gutter.y)
        };
        return SingleCol::Done(Some((None, finish_single_col_child(solver.store, bx, cs_idx, cx, cy, outer_w, outer_h, &fc, lo))));
    }
    if fc.flex_grow > 0.0 || bx.inner_w.is_none() { return SingleCol::Fallback; }
    let total_h = fc.main + mv;
    let outer_w = known.width.expect("validated definite width");
    let outer_h = known.height.unwrap_or_else(|| {
        (total_h + bx.inset_sum.height).maybe_clamp(bx.min_sz.height, bx.max_sz.height).max(bx.pb_sum.height)
    });
    if !total_h.is_finite() || !outer_w.is_finite() || !outer_h.is_finite() || outer_w < bx.inset_sum.width {
        return SingleCol::Done(None);
    }
    if inputs.run_mode == RunMode::ComputeSize {
        return SingleCol::Done(Some((None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: outer_w, height: outer_h })))));
    }
    let eff_inner_w = bx.inner_w.expect("validated inner width");
    let eff_inner_h = bx.inner_h.unwrap_or_else(|| (outer_h - bx.inset_sum.height).max(0.0));
    let free_main = eff_inner_h - total_h;
    if !eff_inner_h.is_finite() || !free_main.is_finite() { return SingleCol::Done(None); }
    let jmode = apply_alignment_fallback(free_main, 1, bx.justify);
    let off_m = compute_alignment_offset(free_main, 1, bx.gap, jmode, false, true);
    let cy = bx.inset.top + off_m + fc.margin.top;
    let mut end_y = bx.inset.top;
    end_y += off_m + mv + fc.main;
    if !off_m.is_finite() || !cy.is_finite() || !end_y.is_finite()
        || !cross_pos_is_finite(bx.inset.left, eff_inner_w, fc.cross, fc.margin.left, fc.margin.right, fc.aself)
    { return SingleCol::Done(None); }
    let cx = bx.inset.left + cross_offset(eff_inner_w, &fc) + fc.margin.left;
    let inp = LayoutInput {
        run_mode: RunMode::PerformLayout, sizing_mode: SizingMode::ContentSize,
        axis: RequestedAxis::Both, known_dimensions: Size { width: Some(fc.cross), height: Some(fc.main) },
        known_dimensions_are_definite: Size { width: true, height: true },
        parent_size: Size { width: bx.inner_w, height: Some(eff_inner_h) },
        available_space: (Size { width: outer_w, height: outer_h } - fc.margin.sum_axes()).map(|v| v.max(0.0).into()),
        vertical_margins_are_collapsible: Line::FALSE,
    };
    let Some(lo) = solver.try_eval_immediate_visible(child, &inp, whole_rows) else {
        let Some(fb) = push_single_fc(solver, fc) else { return SingleCol::Done(None); };
        let st = make_col_state(
            bx, 1, fb, Some(PendingFastChild { off_m, cx, cy, measuring_main: false }), whole_rows, false,
            inputs, outer_w, outer_h, eff_inner_w, eff_inner_h, None, free_main, 0.0, 0.0, jmode,
        );
        return SingleCol::Done(Some((Some(frames.push_fast_col(st)), StepOutcome::PushUncachedChild { slot: child, input: inp, round_for_parent: whole_rows })));
    };
    SingleCol::Done(Some((None, finish_single_col_child(solver.store, bx, cs_idx, cx, cy, outer_w, outer_h, &fc, lo))))
}

/// Attempts a resumable layout for a `Column` + `NoWrap` container whose visible children are all
/// fixed-length, eligible auto-height (when container width is definite and height is auto or
/// definite `PerformLayout`), or eligible growing (when container height is definite), plus
/// eligible stretched cross-width and non-OOF, caching validated `FastChild`s on `SolverScratch`.
pub(super) fn try_enter_fast_col(
    solver: &mut LayoutSolver<'_, '_>,
    frames: &mut FrameStacks,
    node: SlotId,
    inputs: LayoutInput,
    metrics: &FlexBoxMetrics,
    whole_rows: bool,
) -> Option<(Option<FramePhase>, StepOutcome)> {
    let idx = node.0 as usize;
    let bx = resolve_fast_box(
        &solver.store.styles[idx], metrics, solver.store.meta[idx], inputs, true,
    )?;
    let known = inputs.known_dimensions;
    let allow_grow = bx.main_pct.is_some();
    let has_known_h = known.height.is_some();
    let definite_auto_ok = known
        .height
        .is_some_and(|h| inputs.run_mode == RunMode::PerformLayout && h <= EXTREME_LAYOUT_COORD);
    let auto_eligible = !whole_rows
        && solver.store.scroll_cull_targets.len() <= 8
        && (!has_known_h || definite_auto_ok)
        && inputs.known_dimensions_are_definite.width
        && bx.sw >= 0.0
        && bx.gap >= 0.0
        && (has_known_h || inputs.available_space.height != AvailableSpace::MinContent)
        && inputs.run_mode != RunMode::PerformHiddenLayout
        && !(inputs.run_mode == RunMode::ComputeSize && inputs.axis == RequestedAxis::Horizontal)
        && (inputs.run_mode == RunMode::ComputeSize
            || matches!(
                bx.justify.keyword(),
                AlignContentKeyword::FlexStart | AlignContentKeyword::Start
            ))
        && bx.inset.left <= EXTREME_LAYOUT_COORD
        && bx.inset.top <= EXTREME_LAYOUT_COORD
        && bx.inset_sum.height <= EXTREME_LAYOUT_COORD
        && bx.gap <= EXTREME_LAYOUT_COORD
        && known.width.is_some_and(|w| {
            w <= EXTREME_LAYOUT_COORD
                && w.maybe_clamp(bx.raw_min.width, bx.raw_max.width).to_bits() == w.to_bits()
        })
        && bx.raw_min.height.is_none_or(|v| v.abs() <= EXTREME_LAYOUT_COORD)
        && bx.raw_max.height.is_none_or(|v| v.abs() <= EXTREME_LAYOUT_COORD);
    if bx.count == 1 {
        match try_enter_fast_col_single(
            solver, frames, &bx, inputs, whole_rows, auto_eligible, allow_grow, has_known_h,
        ) {
            SingleCol::Done(res) => return res,
            SingleCol::Fallback => {}
        }
    }
    let fast_base = solver.store.scratch.fast_children.len();
    if fast_base >= NO_FAST_SLICE as usize {
        return None;
    }
    let res = try_enter_fast_col_multi(
        solver, frames, &bx, inputs, whole_rows, auto_eligible, allow_grow, has_known_h, fast_base,
    );
    if res.is_none() {
        solver.store.scratch.fast_children.truncate(fast_base);
    }
    res
}

fn try_enter_fast_col_multi(
    solver: &mut LayoutSolver<'_, '_>,
    frames: &mut FrameStacks,
    bx: &FastContainerBox,
    inputs: LayoutInput,
    whole_rows: bool,
    mut auto_eligible: bool,
    allow_grow: bool,
    has_known_h: bool,
    fast_base: usize,
) -> Option<(Option<FramePhase>, StepOutcome)> {
    let known = inputs.known_dimensions;
    let mut has_auto_main = false;
    let mut total_h = 0.0f32;
    let mut total_grow = 0.0f32;
    let mut has_auto_cross_leaf = false;
    let mut max_w = bx.inner_w.unwrap_or(0.0);
    let mut extreme = bx.inset.left > EXTREME_LAYOUT_COORD
        || bx.inset.top > EXTREME_LAYOUT_COORD
        || bx.gap.abs() > EXTREME_LAYOUT_COORD;
    let mut active_count = 0usize;
    let mut reserved = false;
    for k in 0..bx.count {
        let (fc, mh, mv, margins_safe) = {
            let child_raw = solver.store.curr_children[bx.c_start + k];
            let cs_idx = child_raw as usize;
            let (cmeta, mut fc, mh, mv, margins_safe) = {
                let cs = &solver.store.styles[cs_idx];
                if cs.box_generation_mode() == BoxGenerationMode::None { continue; }
                let cmeta = solver.store.meta[cs_idx];
                let fc = resolve_fast_child(
                    cs, cmeta, bx.inner_w, bx.main_pct, bx.inner_w, bx.inner_w, bx.align_items,
                    true, whole_rows, auto_eligible, allow_grow, false, false,
                )?;
                if bx.inner_h.is_none() && fc.main_clamped() { return None; }
                let (mh, mv) = (fc.margin.horizontal_axis_sum(), fc.margin.vertical_axis_sum());
                let margins_safe = cmeta.is_simple_box() || fast_child_margins_safe(&fc, mh, mv);
                if auto_eligible {
                    auto_eligible = child_auto_eligible(cmeta, &fc, mh, mv, margins_safe, bx.inner_w, bx.inset.left);
                }
                (cmeta, fc, mh, mv, margins_safe)
            };
            if fc.is_auto_main() {
                if !auto_eligible { return None; }
                let child = SlotId(child_raw);
                if inputs.run_mode == RunMode::PerformLayout
                    && !auto_height_child_safe(solver.store, child, cmeta, &fc, has_known_h)
                {
                    if cmeta.child_len() > 0 && two_pass_kdef_invariant_row(solver.store, child) {
                        fc.set_needs_two_pass();
                    } else { return None; }
                }
            }
            (fc, mh, mv, margins_safe)
        };
        if fc.is_auto_main() { has_auto_main = true; }
        else if has_auto_main && !auto_eligible { return None; }
        total_h += fc.main + mv;
        if fc.flex_grow > 0.0 { total_grow += fc.flex_grow; }
        has_auto_cross_leaf |= fc.unmeasured_auto_cross();
        if bx.inner_w.is_none() { max_w = max_w.max(fc.cross + mh); }
        extreme |= fast_child_is_extreme(&fc, margins_safe, total_h);
        if !reserved && bx.count - k > 1 {
            solver.store.scratch.fast_children.reserve(bx.count - k);
            reserved = true;
        }
        solver.store.scratch.fast_children.push(fc);
        active_count += 1;
    }
    if has_auto_main {
        debug_assert_eq!(total_grow, 0.0);
        let fixed_outer_h = bx.inner_h.map_or(0.0, |ih| ih + bx.inset_sum.height);
        let mut state = make_col_state(
            bx, active_count, fast_base as u32, None, false, true, inputs,
            known.width.expect("validated definite width"), fixed_outer_h,
            bx.inner_w.expect("validated inner width"), 0.0, bx.inner_h, 0.0, 0.0, 0.0,
            AlignContentKeyword::Start,
        );
        return match step_fast_col_auto(solver, &mut state, None) {
            done @ StepOutcome::Done(_) => Some((None, done)),
            push @ (StepOutcome::PushChild { .. } | StepOutcome::PushUncachedChild { .. }) => {
                Some((Some(frames.push_fast_col(state)), push))
            }
        };
    }
    let total_gap = sum_axis_gaps(bx.gap, active_count);
    total_h += total_gap;
    if !total_h.is_finite()
        || !max_w.is_finite()
        || (total_grow > 0.0
            && (has_auto_cross_leaf
                || !total_grow.is_finite()
                || bx.inner_h.is_none_or(|ih| total_h > ih)
                || (known.width.is_none()
                    && inputs.sizing_mode != SizingMode::InherentSize
                    && (bx.raw_min.width.is_some() || bx.raw_max.width.is_some()))))
    {
        return None;
    }

    let outer_w = match known.width {
        Some(w) => w,
        None => (max_w + bx.inset_sum.width).maybe_clamp(bx.min_sz.width, bx.max_sz.width).max(bx.pb_sum.width),
    };
    let outer_h = match known.height {
        Some(h) => if total_grow > 0.0 { bx.inner_h.unwrap_or(h) + bx.inset_sum.height } else { h },
        None => (total_h + bx.inset_sum.height).maybe_clamp(bx.min_sz.height, bx.max_sz.height).max(bx.pb_sum.height),
    };
    if !outer_w.is_finite() || !outer_h.is_finite() || outer_w < bx.inset_sum.width {
        return None;
    }
    if inputs.run_mode == RunMode::ComputeSize {
        cleanup_fast_slice(solver, fast_base as u32);
        return Some((
            None,
            StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: outer_w, height: outer_h })),
        ));
    }

    let eff_inner_w = (outer_w - bx.inset_sum.width).max(0.0);
    let eff_inner_h = bx.inner_h.unwrap_or_else(|| (outer_h - bx.inset_sum.height).max(0.0));
    if !eff_inner_w.is_finite() || !eff_inner_h.is_finite() {
        return None;
    }
    let (grow_free, free_main, extreme) = if total_grow > 0.0 {
        finalize_fast_grow(
            solver.store, fast_base, active_count, eff_inner_h, total_gap, total_h, total_grow,
            true, extreme,
        )?
    } else {
        let free_main = eff_inner_h - total_h;
        if !free_main.is_finite() { return None; }
        (0.0, free_main, extreme)
    };
    if bx.inner_w.is_none()
        && has_auto_cross_leaf
        && !refresh_unmeasured_auto_cross(
            solver.store, bx, fast_base, active_count, eff_inner_w, true, whole_rows,
            total_grow > 0.0, false,
        )
    { return None; }
    let jmode = apply_alignment_fallback(free_main, active_count, bx.justify);
    let mut state = make_col_state(
        bx, active_count, fast_base as u32, None, whole_rows, false, inputs, outer_w, outer_h,
        eff_inner_w, eff_inner_h, None, free_main, grow_free, total_grow, jmode,
    );
    if (extreme
        || eff_inner_w > EXTREME_LAYOUT_COORD
        || eff_inner_h > EXTREME_LAYOUT_COORD
        || total_h.abs() > EXTREME_LAYOUT_COORD
        || free_main.abs() > EXTREME_LAYOUT_COORD)
        && !verify_fast_col_extreme(solver.store, &state)
    {
        return None;
    }
    match step_fast_col_fixed(solver, &mut state, None) {
        done @ StepOutcome::Done(_) => Some((None, done)),
        push @ (StepOutcome::PushChild { .. } | StepOutcome::PushUncachedChild { .. }) => {
            Some((Some(frames.push_fast_col(state)), push))
        }
    }
}

pub(crate) fn step_fast_col(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FastColResumeState,
    child_out: Option<LayoutOutput>,
) -> StepOutcome {
    if s.auto_main {
        return step_fast_col_auto(solver, s, child_out);
    }
    step_fast_col_fixed(solver, s, child_out)
}

fn step_fast_col_auto(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FastColResumeState,
    mut child_out: Option<LayoutOutput>,
) -> StepOutcome {
    let active_total = s.active_count as usize;
    let inner_w = Some(s.eff_inner_w);
    if let Some(p) = s.pending.take() {
        let dom_k = s.dom_cursor;
        let child = SlotId(solver.store.curr_children[(s.child_start + dom_k) as usize]);
        let cs_idx = child.0 as usize;
        let fc = solver.store.scratch.fast_children[(s.fast_base + s.active_cursor) as usize];
        let mv = fc.margin.vertical_axis_sum();
        let out = child_out.take().expect("fast col child output");
        if s.compute_only {
            s.total_h += auto_main_term(out.size.height.max(fc.cpb_main), mv, s.avail_main_definite);
        } else {
            let lo = if p.measuring_main {
                let h_k = out.size.height.max(fc.cpb_main);
                let inp = two_pass_layout_input(s, &fc, inner_w, h_k);
                let Some(lo) = solver.try_eval_immediate_visible(child, &inp, false) else {
                    s.pending = Some(PendingFastChild { measuring_main: false, ..p });
                    return StepOutcome::PushUncachedChild { slot: child, input: inp, round_for_parent: false };
                };
                lo
            } else { out };
            let active_k = s.active_cursor;
            let size = commit_col_child(solver.store, s, cs_idx, active_k, p.cx, p.cy, &fc, lo);
            if s.fixed_inner_h.is_none() {
                let child_h = if fc.is_auto_main() { size.height.max(fc.cpb_main) } else { fc.main };
                s.total_h += auto_main_term(child_h, mv, s.avail_main_definite);
            }
            s.cursor_y += p.off_m + mv + size.height;
        }
        s.dom_cursor += 1;
        s.active_cursor += 1;
    }
    while s.dom_cursor < s.count {
        let dom_k = s.dom_cursor;
        let child = SlotId(solver.store.curr_children[(s.child_start + dom_k) as usize]);
        let cs_idx = child.0 as usize;
        if s.active_count != s.count
            && solver.store.styles[cs_idx].box_generation_mode() == BoxGenerationMode::None
        {
            if !s.compute_only { clear_hidden_subtree(solver.store, child); }
            s.dom_cursor += 1;
            continue;
        }
        debug_assert_ne!(s.fast_base, NO_FAST_SLICE);
        let fc = solver.store.scratch.fast_children[(s.fast_base + s.active_cursor) as usize];
        let mv = fc.margin.vertical_axis_sum();
        if s.compute_only {
            let child_h = if !fc.is_auto_main() {
                fc.main
            } else {
                let inp = auto_compute_input(&fc, inner_w);
                if let Some(out) = solver.try_eval_immediate_visible(child, &inp, false) {
                    out.size.height.max(fc.cpb_main)
                } else {
                    s.pending = Some(PendingFastChild { off_m: 0.0, cx: 0.0, cy: 0.0, measuring_main: false });
                    return StepOutcome::PushUncachedChild { slot: child, input: inp, round_for_parent: false };
                }
            };
            s.total_h += auto_main_term(child_h, mv, s.avail_main_definite);
            s.dom_cursor += 1;
            s.active_cursor += 1;
            continue;
        }
        let active_k = s.active_cursor;
        let off_m = if active_k == 0 { 0.0 } else { s.gap };
        let mh = fc.margin.horizontal_axis_sum();
        let cx = s.inset.left + cross_offset(s.eff_inner_w, &fc) + fc.margin.left;
        let cy = s.cursor_y + off_m + fc.margin.top;
        let inp = if fc.needs_two_pass() {
            let meas_inp = auto_compute_input(&fc, inner_w);
            let Some(out) = solver.try_eval_immediate_visible(child, &meas_inp, false) else {
                s.pending = Some(PendingFastChild { off_m, cx, cy, measuring_main: true });
                return StepOutcome::PushUncachedChild { slot: child, input: meas_inp, round_for_parent: false };
            };
            two_pass_layout_input(s, &fc, inner_w, out.size.height.max(fc.cpb_main))
        } else {
            let avail_h = if !fc.is_auto_main() && s.fixed_inner_h.is_some() {
                AvailableSpace::Definite((s.outer_h - mv).max(0.0))
            } else {
                AvailableSpace::MaxContent
            };
            LayoutInput {
                run_mode: RunMode::PerformLayout, sizing_mode: SizingMode::ContentSize,
                axis: RequestedAxis::Both,
                known_dimensions: Size {
                    width: Some(fc.cross),
                    height: if fc.is_auto_main() { None } else { Some(fc.main) },
                },
                known_dimensions_are_definite: Size { width: true, height: !fc.is_auto_main() },
                parent_size: Size { width: inner_w, height: s.fixed_inner_h },
                available_space: Size {
                    width: AvailableSpace::Definite((s.outer_w - mh).max(0.0)),
                    height: avail_h,
                },
                vertical_margins_are_collapsible: Line::FALSE,
            }
        };
        let Some(lo) = solver.try_eval_immediate_visible(child, &inp, false) else {
            s.pending = Some(PendingFastChild { off_m, cx, cy, measuring_main: false });
            return StepOutcome::PushUncachedChild { slot: child, input: inp, round_for_parent: false };
        };
        let size = commit_col_child(solver.store, s, cs_idx, active_k, cx, cy, &fc, lo);
        if s.fixed_inner_h.is_none() {
            let child_h = if fc.is_auto_main() { size.height.max(fc.cpb_main) } else { fc.main };
            s.total_h += auto_main_term(child_h, mv, s.avail_main_definite);
        }
        s.cursor_y += off_m + mv + size.height;
        s.dom_cursor += 1;
        s.active_cursor += 1;
    }
    let outer_h = if s.fixed_inner_h.is_some() {
        s.outer_h
    } else {
        let total_h = s.total_h + sum_axis_gaps(s.gap, active_total);
        auto_outer_h(total_h, s.inset.vertical_axis_sum(), s.min_h, s.max_h, s.scrollbar_gutter.y)
    };
    cleanup_fast_slice(solver, s.fast_base);
    if s.compute_only {
        let out_w = if s.vertical_only { 0.0 } else { s.outer_w };
        return StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: out_w, height: outer_h }));
    }
    finish_fast_output(
        s.outer_w,
        outer_h,
        s.is_scroll,
        s.inset,
        s.border,
        s.scrollbar_gutter,
        s.overflow_rect,
        s.first_baseline,
        core::mem::take(&mut s.oof_candidates),
    )
}

fn step_fast_col_fixed(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FastColResumeState,
    mut child_out: Option<LayoutOutput>,
) -> StepOutcome {
    let active_total = s.active_count as usize;
    while s.dom_cursor < s.count {
        let dom_k = s.dom_cursor;
        let child = SlotId(solver.store.curr_children[(s.child_start + dom_k) as usize]);
        let cs_idx = child.0 as usize;
        let active_k = s.active_cursor;
        let (fc, off_m, cx, cy, lo) = if let Some(p) = s.pending.take() {
            let fc = solver.store.scratch.fast_children[(s.fast_base + active_k) as usize];
            (fc, p.off_m, p.cx, p.cy, child_out.take().expect("fast col child output"))
        } else {
            if s.active_count != s.count
                && solver.store.styles[cs_idx].box_generation_mode() == BoxGenerationMode::None
            {
                clear_hidden_subtree(solver.store, child);
                s.dom_cursor += 1;
                continue;
            }
            let fc = solver.store.scratch.fast_children[(s.fast_base + active_k) as usize];
            let main = resolved_fast_main(fc.main, fc.flex_grow, s.grow_free, s.total_grow);
            let off_m = compute_alignment_offset(
                s.free_main, active_total, s.gap, s.jmode, false, active_k == 0,
            );
            let cx = s.inset.left + cross_offset(s.eff_inner_w, &fc) + fc.margin.left;
            let cy = s.cursor_y + off_m + fc.margin.top;
            let inp = LayoutInput {
                run_mode: RunMode::PerformLayout,
                sizing_mode: SizingMode::ContentSize,
                axis: RequestedAxis::Both,
                known_dimensions: Size { width: Some(fc.cross), height: Some(main) },
                known_dimensions_are_definite: Size { width: true, height: true },
                parent_size: Size { width: s.inner_w, height: Some(s.eff_inner_h) },
                available_space: (Size { width: s.outer_w, height: s.outer_h } - fc.margin.sum_axes())
                    .map(|v| v.max(0.0).into()),
                vertical_margins_are_collapsible: Line::FALSE,
            };
            if let Some(out) = solver.try_eval_immediate_visible(child, &inp, s.whole_rows) {
                (fc, off_m, cx, cy, out)
            } else {
                s.pending = Some(PendingFastChild { off_m, cx, cy, measuring_main: false });
                return StepOutcome::PushUncachedChild {
                    slot: child,
                    input: inp,
                    round_for_parent: s.whole_rows,
                };
            }
        };
        let size = commit_col_child(solver.store, s, cs_idx, active_k, cx, cy, &fc, lo);
        s.cursor_y += off_m + fc.margin.vertical_axis_sum() + size.height;
        s.dom_cursor += 1;
        s.active_cursor += 1;
    }
    cleanup_fast_slice(solver, s.fast_base);
    finish_fast_output(
        s.outer_w,
        s.outer_h,
        s.is_scroll,
        s.inset,
        s.border,
        s.scrollbar_gutter,
        s.overflow_rect,
        s.first_baseline,
        core::mem::take(&mut s.oof_candidates),
    )
}
