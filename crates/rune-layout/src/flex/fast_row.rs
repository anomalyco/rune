//! Resumable zero-scratch unwrapping horizontal flex-row fast path.

use crate::geom::{AvailableSpace, Line, MaybeMath, MaybeResolve, Point, Rect, Size};
use crate::length::{LengthPercentage, LengthPercentageAuto};
use crate::scratch::{apply_alignment_fallback, compute_alignment_offset, sum_axis_gaps};
use crate::solver::aspect::{round_dim, round_lpa};
use crate::solver::root::clear_hidden_subtree;
use crate::solver::{LayoutSolver, StepOutcome};
use crate::store::{LayoutStore, SlotId, SlotMeta};
use crate::style::LayoutStyle;
use crate::types::{
    AlignContentKeyword, AlignItems, AlignItemsKeyword, BoxGenerationMode, BoxSizing, Contain,
    Direction, LayoutInput, LayoutOutput, OofCandidates, Overflow, Position, RequestedAxis,
    RunMode, SizingMode,
};

pub(super) use super::setup::{
    is_finite_non_neg_rect, is_finite_rect, opt_is_finite, size_opt_is_finite,
};
use super::setup::{
    EXTREME_LAYOUT_COORD, FastContainerBox, NO_FAST_SLICE, cleanup_fast_slice, cross_pos_is_finite,
    fast_child_is_extreme, fast_child_margins_safe, fast_cross_offset, finalize_fast_grow,
    finish_fast_output, record_fast_child, resolve_fast_box, resolved_fast_main,
};
use super::{FlexBoxMetrics, resolve_normal_alignment};

#[derive(Debug, Clone, Copy)]
pub(super) struct PendingFastChild {
    pub(super) fc: FastChild,
    pub(super) off_m: f32,
    pub(super) cx: f32,
    pub(super) cy: f32,
}

/// Validated child record stored in `SolverScratch::fast_children` for `fast_col` / `fast_row`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FastChild {
    pub(super) main: f32,
    pub(super) main_clamped: bool,
    pub(super) is_auto_main: bool,
    pub(super) flex_shrink_pos: bool,
    pub(super) flex_grow: f32,
    pub(super) cpb_main: f32,
    pub(super) cpb_cross: f32,
    pub(super) cross: f32,
    pub(super) cross_avail: f32,
    pub(super) cross_clamped_to_pb: bool,
    pub(super) unmeasured_auto_cross: bool,
    pub(super) is_auto_cross: bool,
    pub(super) margin: Rect<f32>,
    pub(super) border: Rect<f32>,
    pub(super) padding: Rect<f32>,
    pub(super) aself: AlignItems,
    pub(super) overflow: Point<Overflow>,
    pub(super) contain: Contain,
    pub(super) scrollbar_width: f32,
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn resolve_lp(lp: LengthPercentage, basis: Option<f32>) -> Option<f32> {
    let v = lp.maybe_resolve(basis)?;
    v.is_finite().then_some(v)
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn resolve_lp_rect(r: Rect<LengthPercentage>, basis: Option<f32>) -> Option<Rect<f32>> {
    Some(Rect {
        left: resolve_lp(r.left, basis)?,
        right: resolve_lp(r.right, basis)?,
        top: resolve_lp(r.top, basis)?,
        bottom: resolve_lp(r.bottom, basis)?,
    })
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn resolve_lpa_no_auto(lpa: LengthPercentageAuto, basis: Option<f32>) -> Option<f32> {
    if lpa.is_auto() {
        return None;
    }
    let v = lpa.maybe_resolve(basis)?;
    v.is_finite().then_some(v)
}

#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
fn resolve_lpa_rect_no_auto(r: Rect<LengthPercentageAuto>, basis: Option<f32>) -> Option<Rect<f32>> {
    Some(Rect {
        left: resolve_lpa_no_auto(r.left, basis)?,
        right: resolve_lpa_no_auto(r.right, basis)?,
        top: resolve_lpa_no_auto(r.top, basis)?,
        bottom: resolve_lpa_no_auto(r.bottom, basis)?,
    })
}

/// Validates and resolves one visible child for `fast_row` (`is_col == false`) or `fast_col`
/// (`is_col == true`), keeping `inner_cross` separate from `stretch_target` so auto-cross
/// percentage bounds never resolve against sibling-derived cross extent.
#[cfg_attr(not(any(feature = "size-lean", target_arch = "wasm32")), inline(always))]
pub(super) fn resolve_fast_child(
    cs: &LayoutStyle,
    meta: SlotMeta,
    inner_w: Option<f32>,
    main_pct: Option<f32>,
    inner_cross: Option<f32>,
    stretch_target: Option<f32>,
    align_items: AlignItems,
    is_col: bool,
    whole_rows: bool,
    allow_auto_main: bool,
    allow_grow: bool,
    allow_shrink: bool,
    allow_auto_cross: bool,
) -> Option<FastChild> {
    let pos = cs.position();
    let (fg, fs) = (cs.flex_grow(), cs.flex_shrink());
    if pos.is_out_of_flow() || !fg.is_finite() || !fs.is_finite() {
        return None;
    }
    let (is_grow, flex_shrink_pos) = match (fg == 0.0, fs == 0.0) {
        (true, true) => (false, false),
        (true, false) if allow_shrink && fs > 0.0 => (false, true),
        (false, _) if allow_grow && fg > 0.0 && fs >= 0.0 => (true, false),
        _ => return None,
    };
    let (margin, border, contain, scrollbar_width, cs_dir) = if cs.is_inline_only() {
        (Rect::ZERO, Rect::ZERO, Contain::NONE, 0.0, Direction::Ltr)
    } else {
        if cs.box_sizing() != BoxSizing::BorderBox
            || cs.aspect_ratio().is_some()
            || cs.order() != 0
        {
            return None;
        }
        if pos == Position::Relative {
            let ins = cs.inset();
            if !ins.left.is_auto()
                || !ins.right.is_auto()
                || !ins.top.is_auto()
                || !ins.bottom.is_auto()
            {
                return None;
            }
        }
        let sw = cs.scrollbar_width();
        if !sw.is_finite() {
            return None;
        }
        (
            resolve_lpa_rect_no_auto(cs.margin(), inner_w)?,
            resolve_lp_rect(cs.border(), inner_w)?,
            cs.contain(),
            sw,
            cs.direction(),
        )
    };
    let padding = resolve_lp_rect(cs.padding(), inner_w)?;
    let cpb = (padding + border).sum_axes();
    let margin_h = margin.horizontal_axis_sum();
    let margin_v = margin.vertical_axis_sum();
    if !cpb.width.is_finite()
        || !cpb.height.is_finite()
        || !margin_h.is_finite()
        || !margin_v.is_finite()
    {
        return None;
    }
    let sz = cs.size();
    let min_s = cs.min_size();
    let max_s = cs.max_size();
    let raw_fb = cs.flex_basis();
    let (
        sz_main,
        sz_cross,
        fb,
        min_main_s,
        max_main_s,
        min_cross_s,
        max_cross_s,
        cpb_main,
        cpb_cross,
        margin_cross,
    ) = if is_col {
        let sm = if whole_rows { round_dim(sz.height) } else { sz.height };
        let fb = if whole_rows { round_dim(raw_fb) } else { raw_fb };
        let mnm = if whole_rows { round_lpa(min_s.height) } else { min_s.height };
        let mxm = if whole_rows { round_lpa(max_s.height) } else { max_s.height };
        (
            sm,
            sz.width,
            fb,
            mnm,
            mxm,
            min_s.width,
            max_s.width,
            cpb.height,
            cpb.width,
            margin.horizontal_axis_sum(),
        )
    } else {
        (
            sz.width,
            sz.height,
            raw_fb,
            min_s.width,
            max_s.width,
            min_s.height,
            max_s.height,
            cpb.width,
            cpb.height,
            margin.vertical_axis_sum(),
        )
    };
    let overflow = cs.overflow();
    let (main, main_clamped, is_auto_main) = if is_grow {
        let ov_main = if is_col { overflow.y } else { overflow.x };
        let fb_raw = fb.into_raw();
        let fb_zero = (fb_raw.is_length() || fb_raw.is_percent()) && fb_raw.value() == 0.0;
        let min_ok = (min_main_s.is_auto() && ov_main.is_scroll_container())
            || min_main_s.maybe_resolve(main_pct) == Some(0.0);
        if !sz_main.is_auto() || !fb_zero || !min_ok || !max_main_s.is_auto()
            || scrollbar_width < 0.0 || !is_finite_non_neg_rect(padding) || !is_finite_non_neg_rect(border) || cpb_main < 0.0
        {
            return None;
        }
        (cpb_main, false, false)
    } else if let Some(main_val) = sz_main.maybe_resolve(main_pct) {
        if !main_val.is_finite() { return None; }
        if !fb.is_auto() {
            let fb_val = fb.maybe_resolve(main_pct)?;
            if !fb_val.is_finite() || fb_val != main_val { return None; }
        }
        let (cmin_main, cmax_main) = (min_main_s.maybe_resolve(main_pct), max_main_s.maybe_resolve(main_pct));
        if !opt_is_finite(cmin_main) || !opt_is_finite(cmax_main) { return None; }
        if flex_shrink_pos
            && (scrollbar_width < 0.0 || !is_finite_non_neg_rect(padding)
                || !is_finite_non_neg_rect(border) || cpb_main < 0.0
                || cmax_main.is_some_and(|mx| mx < cpb_main))
        { return None; }
        let main_clamped = cmin_main.is_some_and(|mn| mn > main_val) || cmax_main.is_some_and(|mx| mx < main_val);
        (main_val.maybe_clamp(cmin_main, cmax_main).max(cpb_main), main_clamped, false)
    } else if !flex_shrink_pos && allow_auto_main && sz_main.is_auto() && fb.is_auto() && min_main_s.is_auto() && max_main_s.is_auto() {
        (0.0, false, true)
    } else {
        return None;
    };
    let aself = resolve_normal_alignment(cs.align_self().unwrap_or(align_items))
        .resolve_self_relative(cs_dir, Direction::Ltr, is_col);
    let (cmin_cross, cmax_cross) = (min_cross_s.maybe_resolve(inner_cross), max_cross_s.maybe_resolve(inner_cross));
    if !opt_is_finite(cmin_cross) || !opt_is_finite(cmax_cross) { return None; }
    let cross_avail = inner_cross.map_or(0.0, |ic| (ic - margin_cross).max(0.0).maybe_clamp(cmin_cross, cmax_cross));
    let (cross, cross_clamped_to_pb, unmeasured_auto_cross, is_auto_cross) =
        if let Some(cv) = sz_cross.maybe_resolve(inner_cross) {
            if !cv.is_finite() { return None; }
            let clamped = cv.maybe_clamp(cmin_cross, cmax_cross);
            (clamped.max(cpb_cross), clamped < cpb_cross, false, false)
        } else if sz_cross.is_auto() {
            if let Some(target) = stretch_target
                && aself.keyword == AlignItemsKeyword::Stretch
            {
                let clamped = (target - margin_cross).max(0.0).maybe_clamp(cmin_cross, cmax_cross);
                (clamped.max(cpb_cross), clamped < cpb_cross, false, false)
            } else if stretch_target.is_none() && !is_grow {
                let cross_gutter_ov = if is_col { overflow.y } else { overflow.x };
                if aself.keyword == AlignItemsKeyword::Stretch && !meta.has_context()
                    && meta.child_len() == 0
                    && !(cross_gutter_ov == Overflow::Scroll && scrollbar_width != 0.0)
                {
                    (cpb_cross.maybe_clamp(cmin_cross, cmax_cross).max(cpb_cross), false, true, false)
                } else if allow_auto_cross && aself.keyword != AlignItemsKeyword::Baseline
                    && min_cross_s.is_auto() && max_cross_s.is_auto()
                    && is_finite_non_neg_rect(padding) && is_finite_non_neg_rect(border)
                    && scrollbar_width >= 0.0
                {
                    (cpb_cross, false, false, true)
                } else { return None; }
            } else { return None; }
        } else {
            return None;
        };
    let margin_main = if is_col { margin_v } else { margin_h };
    if (is_grow && cross_clamped_to_pb) || !main.is_finite() || !cross.is_finite()
        || !(main + margin_main).is_finite() || !(cross + margin_cross).is_finite()
    {
        return None;
    }
    Some(FastChild {
        main, main_clamped, is_auto_main, flex_shrink_pos, flex_grow: if is_grow { fg } else { 0.0 },
        cpb_main, cpb_cross, cross, cross_avail, cross_clamped_to_pb, unmeasured_auto_cross,
        is_auto_cross, margin, border, padding, aself, overflow, contain, scrollbar_width,
    })
}

#[derive(Debug, Clone)]
pub(crate) struct FastRowResumeState {
    child_start: u32,
    count: u32,
    dom_cursor: u32,
    active_cursor: u32,
    active_count: u32,
    fast_base: u32,
    pending: Option<PendingFastChild>,
    is_scroll: bool,
    measuring_cross: bool,
    compute_only: bool,
    row_avail_h: AvailableSpace,
    max_h: f32,
    inset_sum_h: f32,
    outer_w: f32,
    outer_h: f32,
    eff_inner_w: f32,
    eff_inner_h: f32,
    inner_w: Option<f32>,
    main_pct: Option<f32>,
    inner_h: Option<f32>,
    free_main: f32,
    grow_free: f32,
    total_grow: f32,
    gap: f32,
    cursor_x: f32,
    inset: Rect<f32>,
    border: Rect<f32>,
    scrollbar_gutter: Point<f32>,
    align_items: AlignItems,
    jmode: AlignContentKeyword,
    overflow_rect: Rect<f32>,
    child0_baseline: Option<f32>,
    participant_baseline: Option<f32>,
    oof_candidates: OofCandidates,
}

/// Attempts a resumable layout for a `Row` + `NoWrap` container whose visible children are all
/// fixed-length (or non-overflowing `flex_shrink >= 0`, eligible growing on a definite main axis,
/// and eligible auto-cross on a definite-width auto-height row) and non-OOF.
pub(super) fn try_enter_fast_row(
    solver: &mut LayoutSolver<'_, '_>,
    node: SlotId,
    inputs: LayoutInput,
    metrics: &FlexBoxMetrics,
) -> Option<(Option<FastRowResumeState>, StepOutcome)> {
    let idx = node.0 as usize;
    let st = &solver.store.styles[idx];
    let bx = resolve_fast_box(st, metrics, solver.store.meta[idx], inputs, false)?;
    let known = inputs.known_dimensions;
    let row_avail_h = inputs.available_space.height.maybe_sub(bx.inset_sum.height).maybe_max(0.0);
    let fast_base = solver.store.scratch.fast_children.len();
    let auto_cross_eligible = bx.inner_h.is_none() && bx.main_pct.is_some()
        && fast_base < NO_FAST_SLICE as usize
        && bx.raw_min.height.is_none() && bx.raw_max.height.is_none()
        && bx.sw >= 0.0 && bx.gap >= 0.0
        && inputs.run_mode != RunMode::PerformHiddenLayout
        && !(inputs.run_mode == RunMode::ComputeSize && inputs.axis == RequestedAxis::Horizontal)
        && matches!(st.align_content().keyword(), AlignContentKeyword::Normal
            | AlignContentKeyword::Stretch | AlignContentKeyword::Start | AlignContentKeyword::FlexStart)
        && inputs.available_space.height.into_option().is_none_or(|v| v.is_finite() && v <= EXTREME_LAYOUT_COORD)
        && bx.inset.left <= EXTREME_LAYOUT_COORD && bx.inset.top <= EXTREME_LAYOUT_COORD
        && bx.inset_sum.width <= EXTREME_LAYOUT_COORD && bx.inset_sum.height <= EXTREME_LAYOUT_COORD
        && bx.gap <= EXTREME_LAYOUT_COORD && known.width.is_some_and(|w| w <= EXTREME_LAYOUT_COORD);
    let res = try_enter_fast_row_inner(
        solver, &bx, inputs, auto_cross_eligible, row_avail_h, fast_base,
    );
    if res.is_none() {
        solver.store.scratch.fast_children.truncate(fast_base);
    }
    res
}

/// Closed-form single-shrink for an overflowing 2-active-child `Row`, matching `flexible.rs`.
fn try_shrink_two_child_row(
    store: &mut LayoutStore, bx: &FastContainerBox, pair_idx: [usize; 2], shrink_active: usize,
    total_gap: f32, iw: f32, auto_cross_eligible: bool, fast_base: usize,
) -> Option<f32> {
    if !iw.is_finite() || iw < 0.0 || iw > EXTREME_LAYOUT_COORD { return None; }
    if !auto_cross_eligible {
        let resolve = |ci: usize| resolve_fast_child(
            &store.styles[ci], store.meta[ci], bx.inner_w, bx.main_pct, bx.inner_h, bx.inner_h,
            bx.align_items, false, false, false, false, true, false,
        );
        let (fc0, fc1) = (resolve(pair_idx[0])?, resolve(pair_idx[1])?);
        store.scratch.fast_children.truncate(fast_base);
        store.scratch.fast_children.extend_from_slice(&[fc0, fc1]);
    }
    debug_assert_eq!(store.scratch.fast_children.len(), fast_base + 2);
    let (s_pos, o_pos) = (shrink_active, 1 - shrink_active);
    let (fc_s, fc_o) = (store.scratch.fast_children[fast_base + s_pos], store.scratch.fast_children[fast_base + o_pos]);
    let cs_s = &store.styles[pair_idx[s_pos]];
    let (fs_s, min_raw) = (cs_s.flex_shrink(), cs_s.min_size().width.into_raw());
    let min_w_s = min_raw.value();
    let rects_ok = |f: &FastChild| is_finite_non_neg_rect(f.padding) && is_finite_non_neg_rect(f.border) && is_finite_non_neg_rect(f.margin);
    if !fs_s.is_finite() || fs_s < 1.0 || cs_s.flex_grow() != 0.0 || !cs_s.flex_basis().is_auto()
        || !min_raw.is_length() || !min_w_s.is_finite() || min_w_s < 0.0
        || !fc_s.flex_shrink_pos || fc_o.flex_shrink_pos || !rects_ok(&fc_s) || !rects_ok(&fc_o)
    { return None; }
    let (main_val_s, cmax_s) = (cs_s.size().width.maybe_resolve(Some(iw))?, cs_s.max_size().width.maybe_resolve(Some(iw)));
    if !main_val_s.is_finite() || !opt_is_finite(cmax_s) { return None; }
    let fb_s = main_val_s.max(fc_s.cpb_main);
    let ifb_s = fb_s - fc_s.cpb_main;
    if !fb_s.is_finite() || fb_s > EXTREME_LAYOUT_COORD || fb_s < fc_s.main || !ifb_s.is_finite() || ifb_s < 0.0 || !(ifb_s * fs_s).is_finite() { return None; }
    let (mh_s, outer_o) = (fc_s.margin.horizontal_axis_sum(), fc_o.main + fc_o.margin.horizontal_axis_sum());
    let free = iw - (total_gap + ((fb_s + mh_s) + outer_o));
    let target = if free.is_normal() && ifb_s > 0.0 { fb_s + free } else { fc_s.main };
    if !free.is_finite() || !target.is_finite() { return None; }
    let shrunk_s = target.maybe_clamp(Some(min_w_s), cmax_s).max(0.0);
    let (outer_s, used_after) = (shrunk_s + mh_s, total_gap + ((shrunk_s + mh_s) + outer_o));
    if !shrunk_s.is_finite() || shrunk_s > fc_s.main || shrunk_s < fc_s.cpb_main || shrunk_s > EXTREME_LAYOUT_COORD || !outer_s.is_finite() || !used_after.is_finite() || used_after > EXTREME_LAYOUT_COORD { return None; }
    store.scratch.fast_children[fast_base + s_pos].main = shrunk_s;
    Some(used_after)
}

#[cold]
#[inline(never)]
fn verify_fast_row_extreme(store: &LayoutStore, s: &FastRowResumeState) -> bool {
    let active_count = s.active_count as usize;
    let c_start = s.child_start as usize;
    let mut cursor_x = s.inset.left;
    let mut active_k = 0usize;
    let re_shrink = s.main_pct.is_some() && s.total_grow == 0.0;
    for k in 0..s.count as usize {
        let cs_idx = store.curr_children[c_start + k] as usize;
        let cs = &store.styles[cs_idx];
        if cs.box_generation_mode() == BoxGenerationMode::None {
            continue;
        }
        let Some(fc) = resolve_fast_child(
            cs, store.meta[cs_idx], s.inner_w, s.main_pct, s.inner_h,
            Some(s.eff_inner_h), s.align_items, false, false, false, s.total_grow > 0.0,
            re_shrink, false,
        ) else {
            return false;
        };
        let main = resolved_fast_main(fc.main, fc.flex_grow, s.grow_free, s.total_grow);
        let off_m = compute_alignment_offset(
            s.free_main, active_count, s.gap, s.jmode, false, active_k == 0,
        );
        let cx = cursor_x + off_m + fc.margin.left;
        cursor_x += off_m + fc.margin.horizontal_axis_sum() + main;
        if !off_m.is_finite()
            || !cx.is_finite()
            || !cursor_x.is_finite()
            || !cross_pos_is_finite(
                s.inset.top, s.eff_inner_h, fc.cross, fc.margin.top, fc.margin.bottom, fc.aself,
            )
        {
            return false;
        }
        active_k += 1;
    }
    true
}

fn try_enter_fast_row_inner(
    solver: &mut LayoutSolver<'_, '_>,
    bx: &FastContainerBox,
    inputs: LayoutInput,
    mut auto_cross_eligible: bool,
    row_avail_h: AvailableSpace,
    fast_base: usize,
) -> Option<(Option<FastRowResumeState>, StepOutcome)> {
    let known = inputs.known_dimensions;
    let allow_grow = bx.main_pct.is_some();
    let allow_shrink = bx.main_pct.is_some();
    let mut total_w = 0.0f32;
    let mut total_grow = 0.0f32;
    let mut has_shrink = false;
    let mut has_auto_cross = false;
    let mut has_auto_cross_leaf = false;
    let mut max_h = 0.0f32;
    let mut extreme = bx.inset.left > EXTREME_LAYOUT_COORD
        || bx.inset.top > EXTREME_LAYOUT_COORD
        || bx.gap.abs() > EXTREME_LAYOUT_COORD;
    let (mut active_count, mut baseline_cnt, mut shrink_count, mut shrink_active) = (0usize, 0usize, 0usize, 0usize);
    let mut pair_idx = [0usize; 2];
    for k in 0..bx.count {
        let (cs_idx, fc, auto_leaf_minmax_auto) = {
            let cs_idx = solver.store.curr_children[bx.c_start + k] as usize;
            let cs = &solver.store.styles[cs_idx];
            if cs.box_generation_mode() == BoxGenerationMode::None { continue; }
            let fc = resolve_fast_child(
                cs, solver.store.meta[cs_idx], bx.inner_w, bx.main_pct, bx.inner_h, bx.inner_h,
                bx.align_items, false, false, false, allow_grow && !has_shrink,
                allow_shrink && total_grow == 0.0, auto_cross_eligible,
            )?;
            let mm_auto = !fc.unmeasured_auto_cross
                || (cs.min_size().height.is_auto() && cs.max_size().height.is_auto());
            (cs_idx, fc, mm_auto)
        };
        if bx.inner_w.is_none() && fc.main_clamped {
            return None;
        }
        if fc.aself.keyword == AlignItemsKeyword::Baseline {
            baseline_cnt += 1;
            if baseline_cnt > 1 {
                return None;
            }
        }
        let mh = fc.margin.horizontal_axis_sum();
        let mv = fc.margin.vertical_axis_sum();
        if auto_cross_eligible {
            auto_cross_eligible = fc.flex_grow == 0.0 && mv >= 0.0 && fc.scrollbar_width >= 0.0
                && is_finite_non_neg_rect(fc.padding) && is_finite_non_neg_rect(fc.border)
                && fc.aself.keyword != AlignItemsKeyword::Baseline && auto_leaf_minmax_auto
                && fc.main.abs() <= EXTREME_LAYOUT_COORD && fc.cross.abs() <= EXTREME_LAYOUT_COORD
                && (fc.main + mh).abs() <= EXTREME_LAYOUT_COORD
                && (fc.cross + mv).abs() <= EXTREME_LAYOUT_COORD
                && fast_child_margins_safe(&fc, mh, mv);
        }
        if fc.is_auto_cross {
            if !auto_cross_eligible { return None; }
            has_auto_cross = true;
        } else if has_auto_cross && !auto_cross_eligible { return None; }
        total_w += fc.main + mh;
        if fc.flex_grow > 0.0 { total_grow += fc.flex_grow; }
        has_shrink |= fc.flex_shrink_pos;
        has_auto_cross_leaf |= fc.unmeasured_auto_cross;
        if bx.inner_h.is_none() && !fc.is_auto_cross { max_h = max_h.max(fc.cross + mv); }
        extreme |= fast_child_is_extreme(&fc, mh, mv, total_w);
        if active_count < 2 { pair_idx[active_count] = cs_idx; }
        if fc.flex_shrink_pos { shrink_active = active_count; shrink_count += 1; }
        active_count += 1;
        let single_shrink_ok = active_count <= 2 && shrink_count == 1
            && !bx.is_scroll && baseline_cnt == 0 && bx.main_pct.is_some();
        if has_shrink
            && (total_grow > 0.0
                || (bx.gap >= 0.0 && !single_shrink_ok
                    && bx.inner_w.is_some_and(|iw| total_w + sum_axis_gaps(bx.gap, active_count) > iw)))
        { return None; }
        if auto_cross_eligible { solver.store.scratch.fast_children.push(fc); }
    }
    let total_gap = sum_axis_gaps(bx.gap, active_count);
    total_w += total_gap;
    if !total_w.is_finite() || !max_h.is_finite() || (has_shrink && total_grow > 0.0) { return None; }
    let mut did_shrink = false;
    if has_shrink && bx.inner_w.is_none_or(|iw| total_w > iw) {
        let iw = bx.main_pct.filter(|_| active_count == 2 && shrink_count == 1 && !bx.is_scroll
            && baseline_cnt == 0 && bx.gap >= 0.0 && !extreme && fast_base < NO_FAST_SLICE as usize)?;
        total_w = try_shrink_two_child_row(
            solver.store, bx, pair_idx, shrink_active, total_gap, iw, auto_cross_eligible, fast_base,
        )?;
        did_shrink = true;
    }
    if has_auto_cross {
        if !auto_cross_eligible
            || extreme
            || total_grow > 0.0
            || baseline_cnt > 0
            || total_w.abs() > EXTREME_LAYOUT_COORD
        {
            return None;
        }
        let eff_inner_w = bx.inner_w.expect("validated definite inner width");
        let outer_w = eff_inner_w + bx.inset_sum.width;
        let free_main = eff_inner_w - total_w;
        if !outer_w.is_finite() || !free_main.is_finite() || free_main.abs() > EXTREME_LAYOUT_COORD {
            return None;
        }
        let jmode = apply_alignment_fallback(free_main, active_count, bx.justify);
        let mut state = FastRowResumeState {
            child_start: bx.child_start, count: bx.count as u32, dom_cursor: 0, active_cursor: 0,
            active_count: active_count as u32, fast_base: fast_base as u32, pending: None,
            is_scroll: bx.is_scroll, measuring_cross: true,
            compute_only: inputs.run_mode == RunMode::ComputeSize, row_avail_h, max_h,
            inset_sum_h: bx.inset_sum.height, outer_w, outer_h: 0.0, eff_inner_w, eff_inner_h: 0.0,
            inner_w: bx.inner_w, main_pct: bx.main_pct, inner_h: None, free_main, grow_free: 0.0,
            total_grow: 0.0, gap: bx.gap, cursor_x: bx.inset.left, inset: bx.inset,
            border: bx.border, scrollbar_gutter: bx.scrollbar_gutter, align_items: bx.align_items,
            jmode, overflow_rect: Rect::ZERO, child0_baseline: None, participant_baseline: None,
            oof_candidates: OofCandidates::NONE,
        };
        return match step_fast_row(solver, &mut state, None) {
            done @ StepOutcome::Done(_) => Some((None, done)),
            push @ (StepOutcome::PushChild { .. } | StepOutcome::PushUncachedChild { .. }) => Some((Some(state), push)),
        };
    }
    if !did_shrink { solver.store.scratch.fast_children.truncate(fast_base); }
    if (total_grow > 0.0 || has_shrink)
        && (has_auto_cross_leaf
            || !total_grow.is_finite()
            || (!did_shrink && bx.inner_w.is_none_or(|iw| total_w > iw))
            || (known.height.is_none()
                && inputs.sizing_mode != SizingMode::InherentSize
                && (bx.raw_min.height.is_some() || bx.raw_max.height.is_some())))
    { return None; }

    let outer_w = match known.width {
        Some(w) => if total_grow > 0.0 || has_shrink { bx.inner_w.unwrap_or(w) + bx.inset_sum.width } else { w },
        None => (total_w + bx.inset_sum.width).maybe_clamp(bx.min_sz.width, bx.max_sz.width).max(bx.pb_sum.width),
    };
    let outer_h = match known.height {
        Some(h) => h,
        None => (max_h + bx.inset_sum.height).maybe_clamp(bx.min_sz.height, bx.max_sz.height).max(bx.pb_sum.height),
    };
    if !outer_w.is_finite() || !outer_h.is_finite() || outer_h < bx.inset_sum.height { return None; }
    if inputs.run_mode == RunMode::ComputeSize {
        if did_shrink { cleanup_fast_slice(solver, fast_base as u32); }
        return Some((None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: outer_w, height: outer_h }))));
    }
    let eff_inner_w = bx.inner_w.unwrap_or_else(|| (outer_w - bx.inset_sum.width).max(0.0));
    let eff_inner_h = (outer_h - bx.inset_sum.height).max(0.0);
    if !eff_inner_w.is_finite() || !eff_inner_h.is_finite() { return None; }
    let (grow_free, free_main, extreme) = if total_grow > 0.0 {
        finalize_fast_grow(
            solver.store, None, bx.c_start, bx.count, bx.inner_w, bx.main_pct, bx.inner_h,
            eff_inner_h, eff_inner_w, total_gap, total_w, total_grow, bx.align_items, false, false,
            extreme,
        )?
    } else {
        let free_main = eff_inner_w - total_w;
        if !free_main.is_finite() { return None; }
        (0.0, free_main, extreme)
    };
    let jmode = apply_alignment_fallback(free_main, active_count, bx.justify);
    let mut state = FastRowResumeState {
        child_start: bx.child_start, count: bx.count as u32, dom_cursor: 0, active_cursor: 0,
        active_count: active_count as u32, fast_base: if did_shrink { fast_base as u32 } else { NO_FAST_SLICE }, pending: None,
        is_scroll: bx.is_scroll, measuring_cross: false, compute_only: false,
        row_avail_h: AvailableSpace::MaxContent, max_h: 0.0, inset_sum_h: bx.inset_sum.height,
        outer_w, outer_h, eff_inner_w, eff_inner_h, inner_w: bx.inner_w, main_pct: bx.main_pct,
        inner_h: bx.inner_h, free_main, grow_free, total_grow, gap: bx.gap,
        cursor_x: bx.inset.left, inset: bx.inset, border: bx.border,
        scrollbar_gutter: bx.scrollbar_gutter, align_items: bx.align_items, jmode,
        overflow_rect: Rect::ZERO, child0_baseline: None, participant_baseline: None,
        oof_candidates: OofCandidates::NONE,
    };
    if (extreme
        || eff_inner_w > EXTREME_LAYOUT_COORD
        || eff_inner_h > EXTREME_LAYOUT_COORD
        || total_w.abs() > EXTREME_LAYOUT_COORD
        || free_main.abs() > EXTREME_LAYOUT_COORD)
        && (did_shrink || !verify_fast_row_extreme(solver.store, &state))
    { return None; }
    match step_fast_row(solver, &mut state, None) {
        done @ StepOutcome::Done(_) => Some((None, done)),
        push @ (StepOutcome::PushChild { .. } | StepOutcome::PushUncachedChild { .. }) => Some((Some(state), push)),
    }
}

fn step_fast_row_measure_cross(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FastRowResumeState,
    child_out: &mut Option<LayoutOutput>,
) -> Option<StepOutcome> {
    if let Some(p) = s.pending.take() {
        let lo = child_out.take().expect("fast row cross output");
        let hyp_h = lo.size.height.max(p.fc.cpb_cross);
        solver.store.scratch.fast_children[(s.fast_base + s.active_cursor) as usize].cross = hyp_h;
        s.max_h = s.max_h.max(hyp_h + p.fc.margin.vertical_axis_sum());
        s.dom_cursor += 1;
        s.active_cursor += 1;
    }
    while s.dom_cursor < s.count {
        let child = SlotId(solver.store.curr_children[(s.child_start + s.dom_cursor) as usize]);
        if solver.store.styles[child.0 as usize].box_generation_mode() == BoxGenerationMode::None {
            s.dom_cursor += 1;
            continue;
        }
        let fc = solver.store.scratch.fast_children[(s.fast_base + s.active_cursor) as usize];
        if fc.is_auto_cross || fc.unmeasured_auto_cross {
            let mh = fc.margin.horizontal_axis_sum();
            let mv = fc.margin.vertical_axis_sum();
            let inp = LayoutInput {
                run_mode: RunMode::ComputeSize,
                sizing_mode: SizingMode::ContentSize,
                axis: RequestedAxis::Vertical,
                known_dimensions: Size { width: Some(fc.main), height: None },
                known_dimensions_are_definite: Size {
                    width: true,
                    height: fc.aself.keyword == AlignItemsKeyword::Stretch,
                },
                parent_size: Size { width: Some(s.eff_inner_w), height: None },
                available_space: Size {
                    width: AvailableSpace::Definite((s.outer_w - mh).max(0.0)),
                    height: s.row_avail_h
                        .map_definite_value(|v| (v - mv).max(0.0))
                        .maybe_max(fc.cpb_cross),
                },
                vertical_margins_are_collapsible: Line::FALSE,
            };
            let Some(lo) = solver.try_eval_immediate(child, inp, false) else {
                s.pending = Some(PendingFastChild { fc, off_m: 0.0, cx: 0.0, cy: 0.0 });
                return Some(StepOutcome::PushUncachedChild { slot: child, input: inp, round_for_parent: false });
            };
            let hyp_h = lo.size.height.max(fc.cpb_cross);
            solver.store.scratch.fast_children[(s.fast_base + s.active_cursor) as usize].cross = hyp_h;
            s.max_h = s.max_h.max(hyp_h + mv);
        }
        s.dom_cursor += 1;
        s.active_cursor += 1;
    }
    s.eff_inner_h = s.max_h;
    let outer_h = (s.max_h + s.inset_sum_h).max(s.inset_sum_h - s.scrollbar_gutter.y);
    s.outer_h = outer_h;
    if s.compute_only {
        cleanup_fast_slice(solver, s.fast_base);
        return Some(StepOutcome::Done(LayoutOutput::from_outer_size(Size {
            width: s.outer_w,
            height: outer_h,
        })));
    }
    s.measuring_cross = false;
    s.dom_cursor = 0;
    s.active_cursor = 0;
    None
}

pub(crate) fn step_fast_row(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FastRowResumeState,
    mut child_out: Option<LayoutOutput>,
) -> StepOutcome {
    if s.measuring_cross
        && let Some(outcome) = step_fast_row_measure_cross(solver, s, &mut child_out)
    {
        return outcome;
    }
    let active_total = s.active_count as usize;
    while s.dom_cursor < s.count {
        let dom_k = s.dom_cursor;
        let child = SlotId(solver.store.curr_children[(s.child_start + dom_k) as usize]);
        let cs_idx = child.0 as usize;
        let active_k = s.active_cursor;
        let (fc, off_m, cx, cy, mut lo) = if let Some(p) = s.pending.take() {
            (p.fc, p.off_m, p.cx, p.cy, child_out.take().expect("fast row child output"))
        } else {
            if solver.store.styles[cs_idx].box_generation_mode() == BoxGenerationMode::None {
                clear_hidden_subtree(solver.store, child);
                s.dom_cursor += 1;
                continue;
            }
            let fc = if s.fast_base != NO_FAST_SLICE {
                solver.store.scratch.fast_children[(s.fast_base + active_k) as usize]
            } else {
                resolve_fast_child(
                    &solver.store.styles[cs_idx], solver.store.meta[cs_idx], s.inner_w, s.main_pct,
                    s.inner_h, Some(s.eff_inner_h), s.align_items, false, false, false,
                    s.total_grow > 0.0, s.main_pct.is_some() && s.total_grow == 0.0, false,
                )
                .expect("validated fast row child")
            };
            let main = resolved_fast_main(fc.main, fc.flex_grow, s.grow_free, s.total_grow);
            let off_m = compute_alignment_offset(
                s.free_main, active_total, s.gap, s.jmode, false, active_k == 0,
            );
            let mv = fc.margin.vertical_axis_sum();
            let (target_h, height_def) = if fc.is_auto_cross || fc.unmeasured_auto_cross {
                if fc.aself.keyword == AlignItemsKeyword::Stretch {
                    ((s.eff_inner_h - mv).max(0.0), true)
                } else {
                    (fc.cross, false)
                }
            } else {
                (fc.cross, true)
            };
            let cx = s.cursor_x + off_m + fc.margin.left;
            let cy = s.inset.top + fast_cross_offset(s.eff_inner_h, target_h + mv, fc.aself) + fc.margin.top;
            let inp = LayoutInput {
                run_mode: RunMode::PerformLayout,
                sizing_mode: SizingMode::ContentSize,
                axis: RequestedAxis::Both,
                known_dimensions: Size { width: Some(main), height: Some(target_h) },
                known_dimensions_are_definite: Size { width: true, height: height_def },
                parent_size: Size { width: Some(s.eff_inner_w), height: s.inner_h },
                available_space: (Size { width: s.outer_w, height: s.outer_h } - fc.margin.sum_axes())
                    .map(|v| v.max(0.0).into()),
                vertical_margins_are_collapsible: Line::FALSE,
            };
            if let Some(out) = solver.try_eval_immediate(child, inp, false) {
                (fc, off_m, cx, cy, out)
            } else {
                s.pending = Some(PendingFastChild { fc, off_m, cx, cy });
                return StepOutcome::PushUncachedChild { slot: child, input: inp, round_for_parent: false };
            }
        };
        let size = record_fast_child(
            solver.store, cs_idx, dom_k, cx, cy, &fc, &mut lo, s.border, s.is_scroll,
            &mut s.oof_candidates, &mut s.overflow_rect,
        );
        let raw_b = lo.baselines.first.unwrap_or(size.height);
        let eff_b = cy + if fc.overflow.y.is_scroll_container() { raw_b.min(size.height).max(0.0) } else { raw_b };
        if active_k == 0 { s.child0_baseline = Some(eff_b); }
        if fc.aself.keyword == AlignItemsKeyword::Baseline && s.participant_baseline.is_none() {
            s.participant_baseline = Some(eff_b);
        }
        s.cursor_x += off_m + fc.margin.horizontal_axis_sum() + size.width;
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
        s.participant_baseline.or(s.child0_baseline),
        core::mem::take(&mut s.oof_candidates),
    )
}
