//! Resumable zero-scratch unwrapping vertical flex-column fast path (with `whole_rows` rounding).

use crate::geom::{Line, MaybeMath, MaybeResolve, Point, Rect, ResolveOrZero, Size};
use crate::scratch::{
    apply_alignment_fallback, compute_alignment_offset, compute_scrollable_overflow_contribution,
    resolve_self_alignment_safety, sum_axis_gaps,
};
use crate::solver::aspect::ContainerCtx;
use crate::solver::root::clear_hidden_subtree;
use crate::solver::{LayoutSolver, StepOutcome};
use crate::store::SlotId;
use crate::types::{
    AlignContentKeyword, AlignItems, AlignItemsKeyword, BoxGenerationMode, BoxSizing, Direction,
    FlexWrap, JustifyContent, Layout, LayoutInput, LayoutOutput, OofCandidates, Overflow,
    RequestedAxis, RunMode, SizingMode,
};

use super::fast_row::{
    EXTREME_LAYOUT_COORD, cross_pos_is_finite, finish_fast_output, is_finite_non_neg_rect,
    opt_is_finite, resolve_fast_child, size_opt_is_finite,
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
    outer_w: f32,
    outer_h: f32,
    eff_inner_w: f32,
    eff_inner_h: f32,
    inner_w: Option<f32>,
    main_pct: Option<f32>,
    free_main: f32,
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

/// Attempts a zero-scratch, resumable layout for a `Column` + `NoWrap` container whose visible
/// children are all fixed-length (or eligible stretched cross-width), non-growing, non-shrinking,
/// and non-OOF, yielding onto `work_stack` only when an uncached non-leaf child runs.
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

    let mut total_h = 0.0f32;
    let mut max_w = inner_w.unwrap_or(0.0);
    let mut extreme = inset.left > EXTREME_LAYOUT_COORD
        || inset.top > EXTREME_LAYOUT_COORD
        || gap.abs() > EXTREME_LAYOUT_COORD;
    let mut active_count = 0usize;
    for k in 0..count {
        let cs_idx = solver.store.curr_children[c_start + k] as usize;
        let cs = &solver.store.styles[cs_idx];
        if cs.box_generation_mode() == BoxGenerationMode::None {
            continue;
        }
        let fc = resolve_fast_child(
            cs,
            solver.store.meta[cs_idx],
            inner_w,
            main_pct,
            inner_w,
            inner_w,
            align_items,
            true,
            whole_rows,
        )?;
        if inner_h.is_none() && fc.main_clamped {
            return None;
        }
        let mh = fc.margin.horizontal_axis_sum();
        let mv = fc.margin.vertical_axis_sum();
        total_h += fc.main + mv;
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
    total_h += sum_axis_gaps(gap, active_count);
    if !total_h.is_finite() || !max_w.is_finite() {
        return None;
    }

    let outer_w = match known.width {
        Some(w) => w,
        None => (max_w + inset_sum.width).maybe_clamp(min_sz.width, max_sz.width).max(pb_sum.width),
    };
    let outer_h = match known.height {
        Some(h) => h,
        None => {
            (total_h + inset_sum.height).maybe_clamp(min_sz.height, max_sz.height).max(pb_sum.height)
        }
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
    let eff_inner_h = (outer_h - inset_sum.height).max(0.0);
    let free_main = eff_inner_h - total_h;
    if !eff_inner_w.is_finite() || !eff_inner_h.is_finite() || !free_main.is_finite() {
        return None;
    }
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
                cs,
                solver.store.meta[cs_idx],
                inner_w,
                main_pct,
                inner_w,
                Some(eff_inner_w),
                align_items,
                true,
                whole_rows,
            )?;
            let off_m =
                compute_alignment_offset(free_main, active_count, gap, jmode, false, active_k == 0);
            let cy = cursor_y + off_m + fc.margin.top;
            cursor_y += off_m + fc.margin.vertical_axis_sum() + fc.main;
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
        outer_w,
        outer_h,
        eff_inner_w,
        eff_inner_h,
        inner_w,
        main_pct,
        free_main,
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
    mut child_out: Option<LayoutOutput>,
) -> StepOutcome {
    let active_total = s.active_count as usize;
    while s.dom_cursor < s.count {
        let dom_k = s.dom_cursor;
        let child = SlotId(solver.store.curr_children[(s.child_start + dom_k) as usize]);
        let cs_idx = child.0 as usize;
        if solver.store.styles[cs_idx].box_generation_mode() == BoxGenerationMode::None {
            solver.store.set_box_layout(cs_idx, &Layout::with_order(dom_k));
            clear_hidden_subtree(solver.store, child);
            s.dom_cursor += 1;
            continue;
        }
        let fc = resolve_fast_child(
            &solver.store.styles[cs_idx],
            solver.store.meta[cs_idx],
            s.inner_w,
            s.main_pct,
            s.inner_w,
            Some(s.eff_inner_w),
            s.align_items,
            true,
            s.whole_rows,
        )
        .expect("validated fast col child");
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
        let mut lo = if s.waiting {
            s.waiting = false;
            child_out.take().expect("fast col child output")
        } else {
            let inp = LayoutInput {
                run_mode: RunMode::PerformLayout,
                sizing_mode: SizingMode::ContentSize,
                axis: RequestedAxis::Both,
                known_dimensions: Size { width: Some(fc.cross), height: Some(fc.main) },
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
        let size = lo.size;
        if active_k == 0 {
            s.first_baseline = Some(cy + lo.baselines.first.unwrap_or(size.height));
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
