//! Resumable zero-scratch unwrapping horizontal flex-row fast path.

use crate::geom::{Line, MaybeMath, MaybeResolve, Point, Rect, ResolveOrZero, Size};
use crate::length::{LengthPercentage, LengthPercentageAuto};
use crate::scratch::{
    apply_alignment_fallback, compute_alignment_offset, compute_scrollable_overflow_contribution,
    resolve_self_alignment_safety, sum_axis_gaps,
};
use crate::solver::aspect::{ContainerCtx, round_dim, round_lpa};
use crate::solver::root::clear_hidden_subtree;
use crate::solver::{LayoutSolver, StepOutcome};
use crate::store::{SlotId, SlotMeta};
use crate::style::LayoutStyle;
use crate::types::{
    AlignContentKeyword, AlignItems, AlignItemsKeyword, Baselines, BoxGenerationMode, BoxSizing,
    Contain, Direction, FlexWrap, JustifyContent, Layout, LayoutInput, LayoutOutput, OofCandidates,
    OofPositioningArea, Overflow, Position, RequestedAxis, RunMode, SizingMode,
};

use super::fast_col::finalize_fast_grow;
use super::resolve_normal_alignment;

#[derive(Debug, Clone, Copy)]
pub(super) struct PendingFastChild {
    pub(super) fc: FastChild,
    pub(super) off_m: f32,
    pub(super) cx: f32,
    pub(super) cy: f32,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct FastChild {
    pub(super) main: f32,
    pub(super) main_clamped: bool,
    pub(super) is_auto_main: bool,
    pub(super) flex_grow: f32,
    pub(super) cpb_main: f32,
    pub(super) cross: f32,
    pub(super) cross_avail: f32,
    pub(super) cross_clamped_to_pb: bool,
    pub(super) unmeasured_auto_cross: bool,
    pub(super) margin: Rect<f32>,
    pub(super) border: Rect<f32>,
    pub(super) padding: Rect<f32>,
    pub(super) aself: AlignItems,
    pub(super) overflow: Point<Overflow>,
    pub(super) contain: Contain,
    pub(super) scrollbar_width: f32,
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn resolved_fast_main(main: f32, flex_grow: f32, grow_free: f32, total_grow: f32) -> f32 {
    if flex_grow > 0.0 && grow_free.is_normal() { main + grow_free * (flex_grow / total_grow) } else { main }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn is_finite_rect(r: Rect<f32>) -> bool {
    r.left.is_finite() && r.right.is_finite() && r.top.is_finite() && r.bottom.is_finite()
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn is_finite_non_neg_rect(r: Rect<f32>) -> bool {
    is_finite_rect(r) && r.left >= 0.0 && r.right >= 0.0 && r.top >= 0.0 && r.bottom >= 0.0
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn opt_is_finite(v: Option<f32>) -> bool {
    v.is_none_or(f32::is_finite)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn size_opt_is_finite(s: Size<Option<f32>>) -> bool {
    opt_is_finite(s.width) && opt_is_finite(s.height)
}

/// Threshold below which up to 7 additions/subtractions of coordinates cannot overflow `f32`.
pub(super) const EXTREME_LAYOUT_COORD: f32 = f32::MAX * 0.125;

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn cross_pos_is_finite(
    inset_start: f32,
    eff_inner: f32,
    cross: f32,
    margin_start: f32,
    margin_end: f32,
    aself: AlignItems,
) -> bool {
    let outer = cross + (margin_start + margin_end);
    let free_c = eff_inner - outer;
    if !outer.is_finite() || !free_c.is_finite() {
        return false;
    }
    let off_c = match resolve_self_alignment_safety(aself, free_c < 0.0) {
        AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd => free_c,
        AlignItemsKeyword::Center => free_c * 0.5,
        _ => 0.0,
    };
    (inset_start + off_c + margin_start).is_finite()
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn resolve_lp(lp: LengthPercentage, basis: Option<f32>) -> Option<f32> {
    let v = lp.maybe_resolve(basis)?;
    v.is_finite().then_some(v)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn resolve_lp_rect(r: Rect<LengthPercentage>, basis: Option<f32>) -> Option<Rect<f32>> {
    Some(Rect {
        left: resolve_lp(r.left, basis)?,
        right: resolve_lp(r.right, basis)?,
        top: resolve_lp(r.top, basis)?,
        bottom: resolve_lp(r.bottom, basis)?,
    })
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn resolve_lpa_no_auto(lpa: LengthPercentageAuto, basis: Option<f32>) -> Option<f32> {
    if lpa.is_auto() {
        return None;
    }
    let v = lpa.maybe_resolve(basis)?;
    v.is_finite().then_some(v)
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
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
#[cfg_attr(not(feature = "size-lean"), inline(always))]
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
) -> Option<FastChild> {
    let pos = cs.position();
    let (fg, fs) = (cs.flex_grow(), cs.flex_shrink());
    if pos.is_out_of_flow() || !fg.is_finite() || !fs.is_finite() {
        return None;
    }
    let is_grow = if fg == 0.0 {
        if fs != 0.0 { return None; }
        false
    } else if allow_grow && fg > 0.0 && fs >= 0.0 {
        true
    } else {
        return None;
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
        let main_clamped = cmin_main.is_some_and(|mn| mn > main_val) || cmax_main.is_some_and(|mx| mx < main_val);
        (main_val.maybe_clamp(cmin_main, cmax_main).max(cpb_main), main_clamped, false)
    } else if allow_auto_main && sz_main.is_auto() && fb.is_auto() && min_main_s.is_auto() && max_main_s.is_auto() {
        (0.0, false, true)
    } else {
        return None;
    };
    let aself = resolve_normal_alignment(cs.align_self().unwrap_or(align_items))
        .resolve_self_relative(cs_dir, Direction::Ltr, is_col);
    let (cmin_cross, cmax_cross) = (min_cross_s.maybe_resolve(inner_cross), max_cross_s.maybe_resolve(inner_cross));
    if !opt_is_finite(cmin_cross) || !opt_is_finite(cmax_cross) { return None; }
    let cross_avail = inner_cross.map_or(0.0, |ic| (ic - margin_cross).max(0.0).maybe_clamp(cmin_cross, cmax_cross));
    let (cross, cross_clamped_to_pb, unmeasured_auto_cross) = if let Some(cv) = sz_cross.maybe_resolve(inner_cross) {
        if !cv.is_finite() { return None; }
        let clamped = cv.maybe_clamp(cmin_cross, cmax_cross);
        (clamped.max(cpb_cross), clamped < cpb_cross, false)
    } else if sz_cross.is_auto() && aself.keyword == AlignItemsKeyword::Stretch {
        if let Some(target) = stretch_target {
            let clamped = (target - margin_cross).max(0.0).maybe_clamp(cmin_cross, cmax_cross);
            (clamped.max(cpb_cross), clamped < cpb_cross, false)
        } else {
            let cross_gutter_ov = if is_col { overflow.y } else { overflow.x };
            if is_grow || meta.has_context() || meta.child_len() != 0 || (cross_gutter_ov == Overflow::Scroll && scrollbar_width != 0.0) {
                return None;
            }
            (cpb_cross.maybe_clamp(cmin_cross, cmax_cross).max(cpb_cross), false, true)
        }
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
        main, main_clamped, is_auto_main, flex_grow: if is_grow { fg } else { 0.0 }, cpb_main,
        cross, cross_avail, cross_clamped_to_pb, unmeasured_auto_cross, margin, border, padding, aself, overflow, contain, scrollbar_width,
    })
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn finish_fast_output(
    outer_w: f32,
    outer_h: f32,
    is_scroll: bool,
    inset: Rect<f32>,
    border: Rect<f32>,
    scrollbar_gutter: Point<f32>,
    mut overflow_rect: Rect<f32>,
    first_baseline: Option<f32>,
    oof_candidates: OofCandidates,
) -> StepOutcome {
    if is_scroll {
        overflow_rect.right += inset.right - border.right - scrollbar_gutter.x;
        overflow_rect.bottom += inset.bottom - border.bottom - scrollbar_gutter.y;
    }
    let size = Size { width: outer_w, height: outer_h };
    let abs_inset = border
        + Rect { left: 0.0, right: scrollbar_gutter.x, top: 0.0, bottom: scrollbar_gutter.y };
    let mut out = LayoutOutput::from_sizes_and_baselines(
        size,
        overflow_rect,
        Baselines::from_first(first_baseline),
    );
    out.oof_candidates = oof_candidates;
    out.oof_positioning_area = Some(OofPositioningArea {
        size: size - abs_inset.sum_axes(),
        offset: Point { x: abs_inset.left, y: abs_inset.top },
    });
    StepOutcome::Done(out)
}

#[derive(Debug, Clone)]
pub(crate) struct FastRowResumeState {
    child_start: u32,
    count: u32,
    dom_cursor: u32,
    active_cursor: u32,
    active_count: u32,
    pending: Option<PendingFastChild>,
    is_scroll: bool,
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

/// Attempts a zero-scratch, resumable layout for a `Row` + `NoWrap` container whose visible
/// children are all fixed-length (or eligible growing on a definite main axis, plus eligible
/// stretched cross-height) and non-OOF, yielding onto `work_stack` only for uncached non-leaves.
pub(super) fn try_enter_fast_row(
    solver: &mut LayoutSolver<'_, '_>,
    node: SlotId,
    inputs: LayoutInput,
    _ctx: ContainerCtx,
) -> Option<(Option<FastRowResumeState>, StepOutcome)> {
    let idx = node.0 as usize;
    let st = &solver.store.styles[idx];
    if st.flex_wrap() != FlexWrap::NoWrap
        || st.direction() != Direction::Ltr
        || st.box_sizing() != BoxSizing::BorderBox
        || st.aspect_ratio().is_some()
    {
        return None;
    }
    let sw = st.scrollbar_width();
    if !sw.is_finite() {
        return None;
    }
    let m = solver.store.meta[idx];
    let c_start = m.child_start as usize;
    let count = m.child_len() as usize;
    if count == 0 {
        return None;
    }
    let pad = st.padding().resolve_or_zero(inputs.parent_size.width);
    let border = st.border().resolve_or_zero(inputs.parent_size.width);
    if !is_finite_non_neg_rect(pad) || !is_finite_non_neg_rect(border) {
        return None;
    }
    let pb_sum = (pad + border).sum_axes();
    let ov = st.overflow();
    let scrollbar_gutter = ov.transpose().map(|o| if o == Overflow::Scroll { sw } else { 0.0 });
    let is_scroll = ov.x.is_scroll_container() || ov.y.is_scroll_container();
    let inset = Rect {
        left: pad.left + border.left,
        right: pad.right + border.right + scrollbar_gutter.x,
        top: pad.top + border.top,
        bottom: pad.bottom + border.bottom + scrollbar_gutter.y,
    };
    let inset_sum = inset.sum_axes();
    if !pb_sum.width.is_finite()
        || !pb_sum.height.is_finite()
        || !inset_sum.width.is_finite()
        || !inset_sum.height.is_finite()
    {
        return None;
    }
    let known = inputs.known_dimensions;
    if !size_opt_is_finite(known)
        || known.width.is_some_and(|w| w < inset_sum.width)
        || known.height.is_some_and(|h| h < inset_sum.height)
    {
        return None;
    }
    let inner_w = known.width.map(|w| (w - inset_sum.width).max(0.0));
    let inner_h = known.height.map(|h| (h - inset_sum.height).max(0.0));
    if !opt_is_finite(inner_w) || !opt_is_finite(inner_h) {
        return None;
    }
    let main_pct = inner_w.filter(|_| inputs.known_dimensions_are_definite.width);
    if st.gap().width.into_raw().is_percent() && inner_w.is_none() {
        return None;
    }
    let gap = st.gap().width.resolve_or_zero(inner_w);
    if !gap.is_finite() {
        return None;
    }
    let align_items = resolve_normal_alignment(st.align_items());
    let justify = match st.justify_content().keyword() {
        AlignContentKeyword::Normal => JustifyContent::FLEX_START,
        _ => st.justify_content(),
    };
    let raw_min = st.min_size().maybe_resolve(inputs.parent_size);
    let raw_max = st.max_size().maybe_resolve(inputs.parent_size);
    if !size_opt_is_finite(raw_min) || !size_opt_is_finite(raw_max) {
        return None;
    }
    let (min_sz, max_sz) = if inputs.sizing_mode == SizingMode::InherentSize {
        (raw_min, raw_max)
    } else {
        (Size::NONE, Size::NONE)
    };

    let allow_grow = main_pct.is_some();
    let mut total_w = 0.0f32;
    let mut total_grow = 0.0f32;
    let mut has_auto_cross_leaf = false;
    let mut max_h = 0.0f32;
    let mut extreme = inset.left > EXTREME_LAYOUT_COORD
        || inset.top > EXTREME_LAYOUT_COORD
        || gap.abs() > EXTREME_LAYOUT_COORD;
    let mut active_count = 0usize;
    let mut baseline_cnt = 0usize;
    for k in 0..count {
        let cs_idx = solver.store.curr_children[c_start + k] as usize;
        let cs = &solver.store.styles[cs_idx];
        if cs.box_generation_mode() == BoxGenerationMode::None {
            continue;
        }
        let fc = resolve_fast_child(
            cs, solver.store.meta[cs_idx], inner_w, main_pct, inner_h, inner_h, align_items, false, false, false, allow_grow,
        )?;
        if inner_w.is_none() && fc.main_clamped {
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
        total_w += fc.main + mh;
        if fc.flex_grow > 0.0 {
            total_grow += fc.flex_grow;
        }
        has_auto_cross_leaf |= fc.unmeasured_auto_cross;
        if inner_h.is_none() {
            max_h = max_h.max(fc.cross + mv);
        }
        if fc.main.abs() > EXTREME_LAYOUT_COORD
            || fc.cross.abs() > EXTREME_LAYOUT_COORD
            || fc.margin.left.abs() > EXTREME_LAYOUT_COORD
            || fc.margin.right.abs() > EXTREME_LAYOUT_COORD
            || fc.margin.top.abs() > EXTREME_LAYOUT_COORD
            || fc.margin.bottom.abs() > EXTREME_LAYOUT_COORD
            || mh.abs() > EXTREME_LAYOUT_COORD
            || mv.abs() > EXTREME_LAYOUT_COORD
            || total_w.abs() > EXTREME_LAYOUT_COORD
        {
            extreme = true;
        }
        active_count += 1;
    }
    let total_gap = sum_axis_gaps(gap, active_count);
    total_w += total_gap;
    if !total_w.is_finite() || !max_h.is_finite()
        || (total_grow > 0.0 && (has_auto_cross_leaf || !total_grow.is_finite() || inner_w.is_none_or(|iw| total_w > iw)
            || (known.height.is_none() && inputs.sizing_mode != SizingMode::InherentSize
                && (raw_min.height.is_some() || raw_max.height.is_some()))))
    {
        return None;
    }

    let outer_w = match known.width {
        Some(w) => if total_grow > 0.0 { inner_w.unwrap_or(w) + inset_sum.width } else { w },
        None => (total_w + inset_sum.width).maybe_clamp(min_sz.width, max_sz.width).max(pb_sum.width),
    };
    let outer_h = match known.height {
        Some(h) => h,
        None => (max_h + inset_sum.height).maybe_clamp(min_sz.height, max_sz.height).max(pb_sum.height),
    };
    if !outer_w.is_finite() || !outer_h.is_finite() || outer_h < inset_sum.height {
        return None;
    }
    if inputs.run_mode == RunMode::ComputeSize {
        return Some((
            None,
            StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: outer_w, height: outer_h })),
        ));
    }

    let eff_inner_w = inner_w.unwrap_or_else(|| (outer_w - inset_sum.width).max(0.0));
    let eff_inner_h = (outer_h - inset_sum.height).max(0.0);
    if !eff_inner_w.is_finite() || !eff_inner_h.is_finite() {
        return None;
    }
    let (grow_free, free_main, extreme) = if total_grow > 0.0 {
        finalize_fast_grow(
            solver, c_start, count, inner_w, main_pct, inner_h, eff_inner_h, eff_inner_w,
            total_gap, total_w, total_grow, align_items, false, false, extreme,
        )?
    } else {
        let free_main = eff_inner_w - total_w;
        if !free_main.is_finite() { return None; }
        (0.0, free_main, extreme)
    };
    let jmode = apply_alignment_fallback(free_main, active_count, justify);
    if extreme
        || eff_inner_w > EXTREME_LAYOUT_COORD
        || eff_inner_h > EXTREME_LAYOUT_COORD
        || total_w.abs() > EXTREME_LAYOUT_COORD
        || free_main.abs() > EXTREME_LAYOUT_COORD
    {
        let mut cursor_x = inset.left;
        let mut active_k = 0usize;
        for k in 0..count {
            let cs_idx = solver.store.curr_children[c_start + k] as usize;
            let cs = &solver.store.styles[cs_idx];
            if cs.box_generation_mode() == BoxGenerationMode::None {
                continue;
            }
            let fc = resolve_fast_child(
                cs, solver.store.meta[cs_idx], inner_w, main_pct, inner_h, Some(eff_inner_h),
                align_items, false, false, false, total_grow > 0.0,
            )?;
            let main = resolved_fast_main(fc.main, fc.flex_grow, grow_free, total_grow);
            let off_m =
                compute_alignment_offset(free_main, active_count, gap, jmode, false, active_k == 0);
            let cx = cursor_x + off_m + fc.margin.left;
            cursor_x += off_m + fc.margin.horizontal_axis_sum() + main;
            if !off_m.is_finite()
                || !cx.is_finite()
                || !cursor_x.is_finite()
                || !cross_pos_is_finite(
                    inset.top,
                    eff_inner_h,
                    fc.cross,
                    fc.margin.top,
                    fc.margin.bottom,
                    fc.aself,
                )
            {
                return None;
            }
            active_k += 1;
        }
    }
    let mut state = FastRowResumeState {
        child_start: m.child_start,
        count: count as u32,
        dom_cursor: 0,
        active_cursor: 0,
        active_count: active_count as u32,
        pending: None,
        is_scroll,
        outer_w,
        outer_h,
        eff_inner_w,
        eff_inner_h,
        inner_w,
        main_pct,
        inner_h,
        free_main,
        grow_free,
        total_grow,
        gap,
        cursor_x: inset.left,
        inset,
        border,
        scrollbar_gutter,
        align_items,
        jmode,
        overflow_rect: Rect::ZERO,
        child0_baseline: None,
        participant_baseline: None,
        oof_candidates: OofCandidates::NONE,
    };
    match step_fast_row(solver, &mut state, None) {
        done @ StepOutcome::Done(_) => Some((None, done)),
        push @ StepOutcome::PushChild { .. } => Some((Some(state), push)),
    }
}

pub(crate) fn step_fast_row(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FastRowResumeState,
    mut child_out: Option<LayoutOutput>,
) -> StepOutcome {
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
            let fc = resolve_fast_child(
                &solver.store.styles[cs_idx], solver.store.meta[cs_idx], s.inner_w, s.main_pct,
                s.inner_h, Some(s.eff_inner_h), s.align_items, false, false, false,
                s.total_grow > 0.0,
            )
            .expect("validated fast row child");
            let main = resolved_fast_main(fc.main, fc.flex_grow, s.grow_free, s.total_grow);
            let off_m = compute_alignment_offset(
                s.free_main, active_total, s.gap, s.jmode, false, active_k == 0,
            );
            let free_c = s.eff_inner_h - (fc.cross + fc.margin.vertical_axis_sum());
            let off_c = match resolve_self_alignment_safety(fc.aself, free_c < 0.0) {
                AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd => free_c,
                AlignItemsKeyword::Center => free_c * 0.5,
                _ => 0.0,
            };
            let cx = s.cursor_x + off_m + fc.margin.left;
            let cy = s.inset.top + off_c + fc.margin.top;
            let inp = LayoutInput {
                run_mode: RunMode::PerformLayout,
                sizing_mode: SizingMode::ContentSize,
                axis: RequestedAxis::Both,
                known_dimensions: Size { width: Some(main), height: Some(fc.cross) },
                known_dimensions_are_definite: Size { width: true, height: true },
                parent_size: Size { width: Some(s.eff_inner_w), height: s.inner_h },
                available_space: (Size { width: s.outer_w, height: s.outer_h } - fc.margin.sum_axes())
                    .map(|v| v.max(0.0).into()),
                vertical_margins_are_collapsible: Line::FALSE,
            };
            if let Some(out) = solver.try_eval_immediate(child, inp, false) {
                (fc, off_m, cx, cy, out)
            } else {
                s.pending = Some(PendingFastChild { fc, off_m, cx, cy });
                return StepOutcome::PushChild { slot: child, input: inp, round_for_parent: false };
            }
        };
        let size = lo.size;
        let raw_b = lo.baselines.first.unwrap_or(size.height);
        let eff_b =
            cy + if fc.overflow.y.is_scroll_container() { raw_b.min(size.height).max(0.0) } else { raw_b };
        if active_k == 0 {
            s.child0_baseline = Some(eff_b);
        }
        if fc.aself.keyword == AlignItemsKeyword::Baseline && s.participant_baseline.is_none() {
            s.participant_baseline = Some(eff_b);
        }
        solver.store.set_box_layout(
            cs_idx,
            &Layout {
                order: dom_k,
                location: Point { x: cx, y: cy },
                size,
                scrollable_overflow_rect: lo.scrollable_overflow_rect,
                scrollbar_size: Size {
                    width: if fc.overflow.y == Overflow::Scroll { fc.scrollbar_width } else { 0.0 },
                    height: if fc.overflow.x == Overflow::Scroll { fc.scrollbar_width } else { 0.0 },
                },
                border: fc.border,
                padding: fc.padding,
                margin: fc.margin,
            },
        );
        let mut cands = lo.oof_candidates.take();
        if !cands.is_empty() {
            cands.translate(Point { x: cx, y: cy });
            s.oof_candidates.append(&mut cands);
        }
        s.overflow_rect = s.overflow_rect.union(compute_scrollable_overflow_contribution(
            Point { x: cx - s.border.left, y: cy - s.border.top },
            size,
            lo.scrollable_overflow_rect,
            fc.overflow,
            fc.contain,
            s.is_scroll,
        ));
        s.cursor_x += off_m + fc.margin.horizontal_axis_sum() + size.width;
        s.dom_cursor += 1;
        s.active_cursor += 1;
    }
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
