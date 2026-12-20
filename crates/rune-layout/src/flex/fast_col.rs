//! Resumable zero-scratch unwrapping vertical flex-column fast path (with `whole_rows` rounding).

use crate::geom::{AvailableSpace, Line, MaybeMath, MaybeResolve, Point, Rect, ResolveOrZero, Size};
use crate::scratch::{
    apply_alignment_fallback, compute_alignment_offset, compute_scrollable_overflow_contribution,
    resolve_self_alignment_safety, sum_axis_gaps,
};
use crate::solver::aspect::ContainerCtx;
use crate::solver::root::clear_hidden_subtree;
use crate::solver::{LayoutSolver, StepOutcome};
use crate::store::{LayoutStore, SlotId, SlotMeta};
use crate::style::LayoutStyle;
use crate::types::{
    AlignContentKeyword, AlignItems, AlignItemsKeyword, BoxGenerationMode, BoxSizing, Direction,
    Display, FlexWrap, JustifyContent, Layout, LayoutInput, LayoutOutput, OofCandidates, Overflow,
    Position, RequestedAxis, RunMode, SizingMode,
};

use super::fast_row::{
    EXTREME_LAYOUT_COORD, FastChild, cross_pos_is_finite, finish_fast_output,
    is_finite_non_neg_rect, opt_is_finite, resolve_fast_child, resolved_fast_main,
    size_opt_is_finite,
};
use super::resolve_normal_alignment;

#[derive(Debug, Clone)]
pub(super) struct FastColResumeState {
    child_start: u32,
    count: u32,
    dom_cursor: u32,
    active_cursor: u32,
    active_count: u32,
    waiting: bool,
    whole_rows: bool,
    is_scroll: bool,
    auto_main: bool,
    compute_only: bool,
    vertical_only: bool,
    avail_main_definite: bool,
    outer_w: f32,
    outer_h: f32,
    eff_inner_w: f32,
    eff_inner_h: f32,
    inner_w: Option<f32>,
    main_pct: Option<f32>,
    free_main: f32,
    grow_free: f32,
    total_grow: f32,
    total_h: f32,
    min_h: Option<f32>,
    max_h: Option<f32>,
    gap: f32,
    cursor_y: f32,
    inset: Rect<f32>,
    border: Rect<f32>,
    scrollbar_gutter: Point<f32>,
    align_items: AlignItems,
    jmode: AlignContentKeyword,
    overflow_rect: Rect<f32>,
    first_baseline: Option<f32>,
    oof_candidates: OofCandidates,
}

/// Computes `(grow_free, rem_free_main, extreme)` when a definite-main container has at least one
/// eligible growing child, matching `flexible::step_resolve_flexible_lengths` and
/// `align::distribute_remaining_free_space` bit-for-bit. Returns `None` on overflow, shrinking, or
/// non-finite results so the caller falls back to `enter_flex`.
pub(super) fn finalize_fast_grow(
    solver: &LayoutSolver<'_, '_>,
    c_start: usize,
    count: usize,
    inner_w: Option<f32>,
    main_pct: Option<f32>,
    inner_cross: Option<f32>,
    eff_inner_cross: f32,
    eff_inner_main: f32,
    total_gap: f32,
    total_main: f32,
    total_grow: f32,
    align_items: AlignItems,
    is_col: bool,
    whole_rows: bool,
    mut extreme: bool,
) -> Option<(f32, f32, bool)> {
    if !total_grow.is_finite() || !total_main.is_finite() || total_main > eff_inner_main {
        return None;
    }
    let raw_free = eff_inner_main - total_main;
    let grow_free = if total_main < eff_inner_main {
        if total_grow < 1.0 { (raw_free * total_grow).min(raw_free) } else { raw_free }
    } else {
        0.0
    };
    if !raw_free.is_finite() || !grow_free.is_finite() {
        return None;
    }
    let mut used_items = 0.0f32;
    for k in 0..count {
        let cs_idx = solver.store.curr_children[c_start + k] as usize;
        let cs = &solver.store.styles[cs_idx];
        if cs.box_generation_mode() == BoxGenerationMode::None {
            continue;
        }
        let fc = resolve_fast_child(
            cs, solver.store.meta[cs_idx], inner_w, main_pct, inner_cross, Some(eff_inner_cross),
            align_items, is_col, whole_rows, false, true,
        )?;
        let main = resolved_fast_main(fc.main, fc.flex_grow, grow_free, total_grow);
        let mm = if is_col { fc.margin.vertical_axis_sum() } else { fc.margin.horizontal_axis_sum() };
        let outer_m = main + mm;
        if !main.is_finite() || !outer_m.is_finite() || (fc.flex_grow > 0.0 && main < fc.cpb_main) {
            return None;
        }
        used_items += outer_m;
        if main.abs() > EXTREME_LAYOUT_COORD
            || outer_m.abs() > EXTREME_LAYOUT_COORD
            || used_items.abs() > EXTREME_LAYOUT_COORD
        {
            extreme = true;
        }
    }
    let free_main = eff_inner_main - (total_gap + used_items);
    if !used_items.is_finite() || !free_main.is_finite() {
        return None;
    }
    Some((grow_free, free_main, extreme))
}

/// Checks whether evaluating an auto-height child once in `PerformLayout` with
/// `known_dimensions.height = None` matches generic `enter_flex`'s two-pass `ComputeSize` +
/// `PerformLayout` (`known_dimensions.height = Some(h)`, indefinite) output.
fn auto_height_child_safe(
    store: &LayoutStore,
    child: SlotId,
    cs: &LayoutStyle,
    meta: SlotMeta,
    fc: &FastChild,
) -> bool {
    let gc_len = meta.child_len() as usize;
    if gc_len == 0 {
        // `compute_leaf_layout` passes `known.width` on `ComputeSize` and `Size::NONE` plus
        // `avail.width = known.width - inset_sum.width` on `PerformLayout`. Require zero
        // horizontal inset so callbacks such as `picture_size` see the identical width.
        return fc.padding.left == 0.0 && fc.padding.right == 0.0
            && fc.border.left == 0.0 && fc.border.right == 0.0
            && (fc.overflow.y != Overflow::Scroll || fc.scrollbar_width == 0.0);
    }
    if !store.scroll_cull_targets.is_empty()
        && store.scroll_cull_targets.iter().any(|t| t.list_slot == child || t.vp_slot == child)
    {
        return false;
    }
    if cs.display() != Display::Flex
        || cs.flex_wrap() != FlexWrap::NoWrap
        || cs.gap().height.into_raw().is_percent()
        || (cs.overflow().x == Overflow::Scroll && cs.scrollbar_width() != 0.0)
    {
        return false;
    }
    let is_row = cs.flex_direction().is_row();
    let gc_start = meta.child_start as usize;
    for j in 0..gc_len {
        let gc_idx = store.curr_children[gc_start + j] as usize;
        let gc = &store.styles[gc_idx];
        if gc.box_generation_mode() == BoxGenerationMode::None || gc.position().is_out_of_flow() {
            continue;
        }
        if !gc.is_inline_only() && gc.position() == Position::Relative {
            let ins = gc.inset();
            if ins.top.into_raw().uses_percentage() || ins.bottom.into_raw().uses_percentage() {
                return false;
            }
        }
        // Inside `Row`/`RowReverse`, generic `FinalPass` supplies definite height availability;
        // admit only explicit finite `Length`-height leaves so neither nested containers nor
        // height-sensitive leaf callbacks observe `MaxContent` vs definite height.
        if is_row {
            let h_raw = gc.size().height.into_raw();
            if !gc.ignores_parent_height() || store.meta[gc_idx].child_len() != 0
                || !h_raw.is_length() || !h_raw.value().is_finite()
            {
                return false;
            }
        } else if gc.flex_grow() != 0.0 {
            return false;
        }
    }
    true
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn auto_main_term(child_h: f32, mv: f32, avail_main_definite: bool) -> f32 {
    if avail_main_definite || mv == 0.0 {
        child_h + mv
    } else {
        let diff = (child_h + mv) - child_h;
        if diff > 0.0 { child_h + diff } else { child_h }
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn commit_col_child(
    store: &mut LayoutStore,
    s: &mut FastColResumeState,
    cs_idx: usize,
    dom_k: u32,
    active_k: u32,
    cx: f32,
    cy: f32,
    fc: &FastChild,
    mut lo: LayoutOutput,
) -> Size<f32> {
    let size = lo.size;
    if active_k == 0 {
        s.first_baseline = Some(cy + lo.baselines.first.unwrap_or(size.height));
    }
    store.set_box_layout(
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
    size
}

/// Attempts a zero-scratch, resumable layout for a `Column` + `NoWrap` container whose visible
/// children are all fixed-length, eligible auto-height (when container width is definite and
/// height is auto), or eligible growing (when container height is definite), plus eligible
/// stretched cross-width and non-OOF, yielding onto `work_stack` only for uncached non-leaves.
pub(super) fn try_enter_fast_col(
    solver: &mut LayoutSolver<'_, '_>,
    node: SlotId,
    inputs: LayoutInput,
    _ctx: ContainerCtx,
    whole_rows: bool,
) -> Option<(Option<FastColResumeState>, StepOutcome)> {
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
    let main_pct = inner_h.filter(|_| inputs.known_dimensions_are_definite.height);
    if st.gap().height.into_raw().is_percent() && inner_h.is_none() {
        return None;
    }
    let gap = st.gap().height.resolve_or_zero(inner_h);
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
    let mut auto_eligible = !whole_rows
        && solver.store.scroll_cull_targets.len() <= 8
        && known.height.is_none()
        && inputs.known_dimensions_are_definite.width
        && sw >= 0.0
        && gap >= 0.0
        && inputs.available_space.height != AvailableSpace::MinContent
        && inputs.run_mode != RunMode::PerformHiddenLayout
        && !(inputs.run_mode == RunMode::ComputeSize && inputs.axis == RequestedAxis::Horizontal)
        && (inputs.run_mode == RunMode::ComputeSize
            || matches!(justify.keyword(), AlignContentKeyword::FlexStart | AlignContentKeyword::Start))
        && inset.left <= EXTREME_LAYOUT_COORD
        && inset.top <= EXTREME_LAYOUT_COORD
        && inset_sum.height <= EXTREME_LAYOUT_COORD
        && gap <= EXTREME_LAYOUT_COORD
        && known.width.is_some_and(|w| {
            w <= EXTREME_LAYOUT_COORD
                && w.maybe_clamp(raw_min.width, raw_max.width).to_bits() == w.to_bits()
        })
        && raw_min.height.is_none_or(|v| v.abs() <= EXTREME_LAYOUT_COORD)
        && raw_max.height.is_none_or(|v| v.abs() <= EXTREME_LAYOUT_COORD);
    let mut has_auto_main = false;
    let mut total_h = 0.0f32;
    let mut total_grow = 0.0f32;
    let mut has_auto_cross_leaf = false;
    let mut max_w = inner_w.unwrap_or(0.0);
    let mut extreme = inset.left > EXTREME_LAYOUT_COORD
        || inset.top > EXTREME_LAYOUT_COORD
        || gap.abs() > EXTREME_LAYOUT_COORD;
    let mut active_count = 0usize;
    for k in 0..count {
        let child_raw = solver.store.curr_children[c_start + k];
        let cs_idx = child_raw as usize;
        let cs = &solver.store.styles[cs_idx];
        if cs.box_generation_mode() == BoxGenerationMode::None {
            continue;
        }
        let cmeta = solver.store.meta[cs_idx];
        let fc = resolve_fast_child(
            cs, cmeta, inner_w, main_pct, inner_w, inner_w, align_items, true, whole_rows,
            auto_eligible, allow_grow,
        )?;
        if inner_h.is_none() && fc.main_clamped {
            return None;
        }
        let mh = fc.margin.horizontal_axis_sum();
        let mv = fc.margin.vertical_axis_sum();
        if auto_eligible {
            auto_eligible = !fc.cross_clamped_to_pb
                && cs.ignores_parent_height()
                && mv >= 0.0 && fc.scrollbar_width >= 0.0
                && is_finite_non_neg_rect(fc.padding) && is_finite_non_neg_rect(fc.border)
                && fc.aself.keyword != AlignItemsKeyword::Baseline
                && fc.cross.abs() <= EXTREME_LAYOUT_COORD
                && fc.margin.left.abs() <= EXTREME_LAYOUT_COORD && fc.margin.right.abs() <= EXTREME_LAYOUT_COORD
                && fc.margin.top.abs() <= EXTREME_LAYOUT_COORD && fc.margin.bottom.abs() <= EXTREME_LAYOUT_COORD
                && mh.abs() <= EXTREME_LAYOUT_COORD && mv.abs() <= EXTREME_LAYOUT_COORD
                && (fc.cross + mh).abs() <= EXTREME_LAYOUT_COORD
                && (fc.is_auto_main
                    || (fc.main.abs() <= EXTREME_LAYOUT_COORD && (fc.main + mv).abs() <= EXTREME_LAYOUT_COORD))
                && cross_pos_is_finite(inset.left, inner_w.unwrap_or(0.0), fc.cross, fc.margin.left, fc.margin.right, fc.aself);
        }
        if fc.is_auto_main {
            if !auto_eligible
                || (inputs.run_mode == RunMode::PerformLayout
                    && !auto_height_child_safe(solver.store, SlotId(child_raw), cs, cmeta, &fc))
            {
                return None;
            }
            has_auto_main = true;
        } else if has_auto_main && !auto_eligible {
            return None;
        }
        total_h += fc.main + mv;
        if fc.flex_grow > 0.0 {
            total_grow += fc.flex_grow;
        }
        has_auto_cross_leaf |= fc.unmeasured_auto_cross;
        if inner_w.is_none() {
            max_w = max_w.max(fc.cross + mh);
        }
        if fc.main.abs() > EXTREME_LAYOUT_COORD
            || fc.cross.abs() > EXTREME_LAYOUT_COORD
            || fc.margin.left.abs() > EXTREME_LAYOUT_COORD
            || fc.margin.right.abs() > EXTREME_LAYOUT_COORD
            || fc.margin.top.abs() > EXTREME_LAYOUT_COORD
            || fc.margin.bottom.abs() > EXTREME_LAYOUT_COORD
            || mh.abs() > EXTREME_LAYOUT_COORD
            || mv.abs() > EXTREME_LAYOUT_COORD
            || total_h.abs() > EXTREME_LAYOUT_COORD
        {
            extreme = true;
        }
        active_count += 1;
    }
    if has_auto_main {
        let mut state = FastColResumeState {
            child_start: m.child_start, count: count as u32, dom_cursor: 0, active_cursor: 0,
            active_count: active_count as u32, waiting: false, whole_rows: false, is_scroll,
            auto_main: true, compute_only: inputs.run_mode == RunMode::ComputeSize,
            vertical_only: inputs.axis == RequestedAxis::Vertical,
            avail_main_definite: inputs.available_space.height.is_definite(),
            outer_w: known.width.expect("validated definite width"), outer_h: 0.0,
            eff_inner_w: inner_w.expect("validated inner width"), eff_inner_h: 0.0,
            inner_w, main_pct: None, free_main: 0.0, grow_free: 0.0, total_grow: 0.0, total_h: 0.0,
            min_h: raw_min.height, max_h: raw_max.height, gap, cursor_y: inset.top, inset, border,
            scrollbar_gutter, align_items, jmode: AlignContentKeyword::Start,
            overflow_rect: Rect::ZERO, first_baseline: None, oof_candidates: OofCandidates::NONE,
        };
        return match step_fast_col_auto(solver, &mut state, None) {
            done @ StepOutcome::Done(_) => Some((None, done)),
            push @ StepOutcome::PushChild { .. } => Some((Some(state), push)),
        };
    }
    let total_gap = sum_axis_gaps(gap, active_count);
    total_h += total_gap;
    if !total_h.is_finite()
        || !max_w.is_finite()
        || (total_grow > 0.0
            && (has_auto_cross_leaf
                || !total_grow.is_finite()
                || inner_h.is_none_or(|ih| total_h > ih)
                || (known.width.is_none()
                    && inputs.sizing_mode != SizingMode::InherentSize
                    && (raw_min.width.is_some() || raw_max.width.is_some()))))
    {
        return None;
    }

    let outer_w = match known.width {
        Some(w) => w,
        None => (max_w + inset_sum.width).maybe_clamp(min_sz.width, max_sz.width).max(pb_sum.width),
    };
    let outer_h = match known.height {
        Some(h) => if total_grow > 0.0 { inner_h.unwrap_or(h) + inset_sum.height } else { h },
        None => (total_h + inset_sum.height).maybe_clamp(min_sz.height, max_sz.height).max(pb_sum.height),
    };
    if !outer_w.is_finite() || !outer_h.is_finite() || outer_w < inset_sum.width {
        return None;
    }
    if inputs.run_mode == RunMode::ComputeSize {
        return Some((
            None,
            StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: outer_w, height: outer_h })),
        ));
    }

    let eff_inner_w = (outer_w - inset_sum.width).max(0.0);
    let eff_inner_h = inner_h.unwrap_or_else(|| (outer_h - inset_sum.height).max(0.0));
    if !eff_inner_w.is_finite() || !eff_inner_h.is_finite() {
        return None;
    }
    let (grow_free, free_main, extreme) = if total_grow > 0.0 {
        finalize_fast_grow(
            solver, c_start, count, inner_w, main_pct, inner_w, eff_inner_w, eff_inner_h,
            total_gap, total_h, total_grow, align_items, true, whole_rows, extreme,
        )?
    } else {
        let free_main = eff_inner_h - total_h;
        if !free_main.is_finite() { return None; }
        (0.0, free_main, extreme)
    };
    let jmode = apply_alignment_fallback(free_main, active_count, justify);
    if extreme
        || eff_inner_w > EXTREME_LAYOUT_COORD
        || eff_inner_h > EXTREME_LAYOUT_COORD
        || total_h.abs() > EXTREME_LAYOUT_COORD
        || free_main.abs() > EXTREME_LAYOUT_COORD
    {
        let mut cursor_y = inset.top;
        let mut active_k = 0usize;
        for k in 0..count {
            let cs_idx = solver.store.curr_children[c_start + k] as usize;
            let cs = &solver.store.styles[cs_idx];
            if cs.box_generation_mode() == BoxGenerationMode::None {
                continue;
            }
            let fc = resolve_fast_child(
                cs, solver.store.meta[cs_idx], inner_w, main_pct, inner_w, Some(eff_inner_w),
                align_items, true, whole_rows, false, total_grow > 0.0,
            )?;
            let main = resolved_fast_main(fc.main, fc.flex_grow, grow_free, total_grow);
            let off_m =
                compute_alignment_offset(free_main, active_count, gap, jmode, false, active_k == 0);
            let cy = cursor_y + off_m + fc.margin.top;
            cursor_y += off_m + fc.margin.vertical_axis_sum() + main;
            if !off_m.is_finite()
                || !cy.is_finite()
                || !cursor_y.is_finite()
                || !cross_pos_is_finite(
                    inset.left,
                    eff_inner_w,
                    fc.cross,
                    fc.margin.left,
                    fc.margin.right,
                    fc.aself,
                )
            {
                return None;
            }
            active_k += 1;
        }
    }
    let mut state = FastColResumeState {
        child_start: m.child_start,
        count: count as u32,
        dom_cursor: 0,
        active_cursor: 0,
        active_count: active_count as u32,
        waiting: false,
        whole_rows,
        is_scroll,
        auto_main: false,
        compute_only: false,
        vertical_only: false,
        avail_main_definite: false,
        outer_w,
        outer_h,
        eff_inner_w,
        eff_inner_h,
        inner_w,
        main_pct,
        free_main,
        grow_free,
        total_grow,
        total_h: 0.0,
        min_h: None,
        max_h: None,
        gap,
        cursor_y: inset.top,
        inset,
        border,
        scrollbar_gutter,
        align_items,
        jmode,
        overflow_rect: Rect::ZERO,
        first_baseline: None,
        oof_candidates: OofCandidates::NONE,
    };
    match step_fast_col(solver, &mut state, None) {
        done @ StepOutcome::Done(_) => Some((None, done)),
        push @ StepOutcome::PushChild { .. } => Some((Some(state), push)),
    }
}

pub(super) fn step_fast_col(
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
    while s.dom_cursor < s.count {
        let dom_k = s.dom_cursor;
        let child = SlotId(solver.store.curr_children[(s.child_start + dom_k) as usize]);
        let cs_idx = child.0 as usize;
        if solver.store.styles[cs_idx].box_generation_mode() == BoxGenerationMode::None {
            if !s.compute_only {
                clear_hidden_subtree(solver.store, child);
            }
            s.dom_cursor += 1;
            continue;
        }
        let fc = resolve_fast_child(
            &solver.store.styles[cs_idx], solver.store.meta[cs_idx], inner_w, None, inner_w,
            inner_w, s.align_items, true, false, true, false,
        )
        .expect("validated fast col auto child");
        let mv = fc.margin.vertical_axis_sum();
        if s.compute_only {
            let child_h = if !fc.is_auto_main {
                fc.main
            } else if s.waiting {
                s.waiting = false;
                child_out.take().expect("fast col child output").size.height.max(fc.cpb_main)
            } else {
                let inp = LayoutInput {
                    run_mode: RunMode::ComputeSize,
                    sizing_mode: SizingMode::ContentSize,
                    axis: RequestedAxis::Vertical,
                    known_dimensions: Size { width: Some(fc.cross), height: None },
                    known_dimensions_are_definite: Size { width: true, height: true },
                    parent_size: Size { width: inner_w, height: None },
                    available_space: Size {
                        width: AvailableSpace::Definite(fc.cross_avail),
                        height: AvailableSpace::MaxContent,
                    },
                    vertical_margins_are_collapsible: Line::FALSE,
                };
                if let Some(out) = solver.try_eval_immediate(child, inp, false) {
                    out.size.height.max(fc.cpb_main)
                } else {
                    s.waiting = true;
                    return StepOutcome::PushChild { slot: child, input: inp, round_for_parent: false };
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
        let free_c = s.eff_inner_w - (fc.cross + mh);
        let off_c = match resolve_self_alignment_safety(fc.aself, free_c < 0.0) {
            AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd => free_c,
            AlignItemsKeyword::Center => free_c * 0.5,
            _ => 0.0,
        };
        let cx = s.inset.left + off_c + fc.margin.left;
        let cy = s.cursor_y + off_m + fc.margin.top;
        let lo = if s.waiting {
            s.waiting = false;
            child_out.take().expect("fast col child output")
        } else {
            let inp = LayoutInput {
                run_mode: RunMode::PerformLayout,
                sizing_mode: SizingMode::ContentSize,
                axis: RequestedAxis::Both,
                known_dimensions: Size {
                    width: Some(fc.cross),
                    height: if fc.is_auto_main { None } else { Some(fc.main) },
                },
                known_dimensions_are_definite: Size { width: true, height: !fc.is_auto_main },
                parent_size: Size { width: inner_w, height: None },
                available_space: Size {
                    width: AvailableSpace::Definite((s.outer_w - mh).max(0.0)),
                    height: AvailableSpace::MaxContent,
                },
                vertical_margins_are_collapsible: Line::FALSE,
            };
            if let Some(out) = solver.try_eval_immediate(child, inp, false) {
                out
            } else {
                s.waiting = true;
                return StepOutcome::PushChild { slot: child, input: inp, round_for_parent: false };
            }
        };
        let size = commit_col_child(solver.store, s, cs_idx, dom_k, active_k, cx, cy, &fc, lo);
        let child_h = if fc.is_auto_main { size.height.max(fc.cpb_main) } else { fc.main };
        s.total_h += auto_main_term(child_h, mv, s.avail_main_definite);
        s.cursor_y += off_m + mv + size.height;
        s.dom_cursor += 1;
        s.active_cursor += 1;
    }
    let total_h = s.total_h + sum_axis_gaps(s.gap, active_total);
    let inset_sum_h = s.inset.vertical_axis_sum();
    let outer_h = (total_h + inset_sum_h)
        .maybe_clamp(s.min_h, s.max_h)
        .max(inset_sum_h - s.scrollbar_gutter.y);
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
        if solver.store.styles[cs_idx].box_generation_mode() == BoxGenerationMode::None {
            clear_hidden_subtree(solver.store, child);
            s.dom_cursor += 1;
            continue;
        }
        let fc = resolve_fast_child(
            &solver.store.styles[cs_idx], solver.store.meta[cs_idx], s.inner_w, s.main_pct,
            s.inner_w, Some(s.eff_inner_w), s.align_items, true, s.whole_rows, false, s.total_grow > 0.0,
        )
        .expect("validated fast col child");
        let main = resolved_fast_main(fc.main, fc.flex_grow, s.grow_free, s.total_grow);
        let active_k = s.active_cursor;
        let off_m =
            compute_alignment_offset(s.free_main, active_total, s.gap, s.jmode, false, active_k == 0);
        let free_c = s.eff_inner_w - (fc.cross + fc.margin.horizontal_axis_sum());
        let off_c = match resolve_self_alignment_safety(fc.aself, free_c < 0.0) {
            AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd => free_c,
            AlignItemsKeyword::Center => free_c * 0.5,
            _ => 0.0,
        };
        let cx = s.inset.left + off_c + fc.margin.left;
        let cy = s.cursor_y + off_m + fc.margin.top;
        let lo = if s.waiting {
            s.waiting = false;
            child_out.take().expect("fast col child output")
        } else {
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
            if let Some(out) = solver.try_eval_immediate(child, inp, s.whole_rows) {
                out
            } else {
                s.waiting = true;
                return StepOutcome::PushChild {
                    slot: child,
                    input: inp,
                    round_for_parent: s.whole_rows,
                };
            }
        };
        let size = commit_col_child(solver.store, s, cs_idx, dom_k, active_k, cx, cy, &fc, lo);
        s.cursor_y += off_m + fc.margin.vertical_axis_sum() + size.height;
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
        s.first_baseline,
        core::mem::take(&mut s.oof_candidates),
    )
}
