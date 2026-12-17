//! Iterative fail-closed offscreen child culling for definite-height vertical flex columns.

use crate::geom::{AvailableSpace, Line, MaybeMath, MaybeResolve, Point, Rect, ResolveOrZero, Size};
use crate::scratch::{
    compute_scrollable_overflow_contribution, resolve_self_alignment_safety, sum_axis_gaps,
};
use crate::solver::LayoutSolver;
use crate::solver::StepOutcome;
use crate::solver::aspect::{round_dim, round_lpa};
use crate::store::SlotId;
use crate::types::{
    AlignContentKeyword, AlignItems, AlignItemsKeyword, Baselines, BoxSizing, Direction, Display,
    FlexWrap, Layout, LayoutInput, LayoutOutput, OofCandidates, OofPositioningArea, Position,
    RequestedAxis, RunMode, SizingMode,
};

use super::fast_row::{
    cross_pos_is_finite, is_finite_non_neg_rect, is_finite_rect, opt_is_finite, size_opt_is_finite,
};
use super::resolve_normal_alignment;

/// Minimum direct child count before offscreen column culling engages.
pub const MIN_SCROLL_CULL_ROWS: usize = 64;

/// Armed offscreen culling request for one eligible definite-height vertical scroll list.
#[derive(Debug, Clone)]
pub struct ScrollCullTarget {
    pub list_slot: SlotId,
    pub vp_slot: SlotId,
    pub scroll_y: f32,
    pub overscan_viewports: f32,
    pub pinned_bottom: bool,
    pub pinned_children: Vec<u32>,
    pub(crate) resolved_vp_h: Option<f32>,
    pub(crate) vp_top_inset: f32,
    pub result: Option<ScrollCullResult>,
}

/// Sorts and deduplicates pinned child indices in place without monomorphizing `ipnsort`.
#[inline(never)]
pub(crate) fn normalize_pinned_children(v: &mut Vec<u32>) {
    if v.len() <= 1 {
        return;
    }
    if !v.is_sorted() {
        let n = v.len();
        let mut gap = 1usize;
        while gap < n / 3 {
            gap = gap * 3 + 1;
        }
        while gap >= 1 {
            for i in gap..n {
                let key = v[i];
                let mut j = i;
                while j >= gap && v[j - gap] > key {
                    v[j] = v[j - gap];
                    j -= gap;
                }
                v[j] = key;
            }
            gap /= 3;
        }
    }
    v.dedup();
}

impl ScrollCullTarget {
    #[must_use]
    pub fn new(
        list_slot: SlotId,
        vp_slot: SlotId,
        scroll_y: f32,
        overscan_viewports: f32,
        pinned_bottom: bool,
        mut pinned_children: Vec<u32>,
    ) -> Self {
        normalize_pinned_children(&mut pinned_children);
        Self {
            list_slot,
            vp_slot,
            scroll_y,
            overscan_viewports,
            pinned_bottom,
            pinned_children,
            resolved_vp_h: None,
            vp_top_inset: 0.0,
            result: None,
        }
    }
}

/// Summary recorded when the culled `PerformLayout` fast path ran.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollCullResult {
    pub viewport_h: f32,
    pub list_top: f32,
    pub content_h: f32,
    pub scroll_y: f32,
    pub mat_y0: f32,
    pub mat_y1: f32,
    pub active_start: u32,
    pub active_end: u32,
    pub culled_count: u32,
}

#[derive(Debug, Clone)]
pub(crate) struct CullResumeState {
    pub(super) target_idx: usize,
    pub(super) child_start: u32,
    pub(super) count: u32,
    pub(super) cursor: u32,
    pub(super) waiting: bool,
    pub(super) whole_rows: bool,
    pub(super) outer_w: f32,
    pub(super) outer_h: f32,
    pub(super) inner_w: f32,
    pub(super) inset: Rect<f32>,
    pub(super) border: Rect<f32>,
    pub(super) pad: Rect<f32>,
    pub(super) gap: f32,
    pub(super) align_items: AlignItems,
    pub(super) is_scroll: bool,
    pub(super) viewport_h: f32,
    pub(super) list_top: f32,
    pub(super) scroll_y: f32,
    pub(super) mat_y0: f32,
    pub(super) mat_y1: f32,
    pub(super) y: f32,
    pub(super) active_start: u32,
    pub(super) active_end: u32,
    pub(super) culled_count: u32,
    pub(super) first_baseline: Option<f32>,
    pub(super) overflow_rect: Rect<f32>,
    pub(super) oof_candidates: OofCandidates,
}

#[inline]
pub(super) fn note_viewport_height(
    targets: &mut [ScrollCullTarget],
    node: SlotId,
    vp_h: f32,
    top_inset: f32,
) {
    for t in targets {
        if t.vp_slot == node {
            t.resolved_vp_h = Some(vp_h);
            t.vp_top_inset = top_inset;
        }
    }
}

#[inline]
fn fixed_rect_lp(r: Rect<crate::length::LengthPercentage>) -> Option<Rect<f32>> {
    let one = |lp: crate::length::LengthPercentage| {
        let raw = lp.into_raw();
        (raw.is_length() && raw.value().is_finite()).then_some(raw.value())
    };
    Some(Rect { left: one(r.left)?, right: one(r.right)?, top: one(r.top)?, bottom: one(r.bottom)? })
}

#[inline]
fn fixed_or_auto_lpa(d: crate::length::LengthPercentageAuto) -> Option<Option<f32>> {
    let raw = d.into_raw();
    if raw.is_auto() {
        Some(None)
    } else if raw.is_length() && raw.value().is_finite() {
        Some(Some(raw.value()))
    } else {
        None
    }
}

#[inline]
fn resolve_child_fixed(
    cs: &crate::style::LayoutStyle,
    inner_w: f32,
    align_items: AlignItems,
    whole_rows: bool,
) -> Option<(f32, f32, Rect<f32>, Rect<f32>, Rect<f32>, AlignItems)> {
    let pos = cs.position();
    let ins = cs.inset();
    let inset_all_auto = ins.left.is_auto() && ins.right.is_auto() && ins.top.is_auto() && ins.bottom.is_auto();
    if cs.display() == Display::None
        || !matches!(pos, Position::Static | Position::Relative)
        || (pos == Position::Relative && !inset_all_auto)
        || cs.box_sizing() != BoxSizing::BorderBox
        || cs.direction() != Direction::Ltr
        || cs.aspect_ratio().is_some()
        || cs.order() != 0
        || cs.flex_grow() != 0.0
        || cs.flex_shrink() != 0.0
        || cs.scrollbar_width() != 0.0
    {
        return None;
    }
    let rm = cs.margin();
    if rm.left.is_auto() || rm.right.is_auto() || rm.top.is_auto() || rm.bottom.is_auto() {
        return None;
    }
    let margin = rm.resolve_or_zero(Some(inner_w));
    let margin_h = margin.horizontal_axis_sum();
    let margin_v = margin.vertical_axis_sum();
    if !is_finite_rect(margin) || !margin_h.is_finite() || !margin_v.is_finite() {
        return None;
    }
    let pad = fixed_rect_lp(cs.padding())?;
    let border = fixed_rect_lp(cs.border())?;
    let pb = (pad + border).sum_axes();
    if !pb.width.is_finite() || !pb.height.is_finite() {
        return None;
    }
    let sz = cs.size();
    let h_dim = if whole_rows { round_dim(sz.height) } else { sz.height };
    let h_raw = h_dim.into_raw();
    if !h_raw.is_length() || !h_raw.value().is_finite() || h_raw.value() < 0.0 {
        return None;
    }
    let v = h_raw.value();
    let fb_raw = if whole_rows { round_dim(cs.flex_basis()) } else { cs.flex_basis() }.into_raw();
    if !fb_raw.is_auto() && !(fb_raw.is_length() && fb_raw.value() == v) {
        return None;
    }
    let min_h = fixed_or_auto_lpa(if whole_rows { round_lpa(cs.min_size().height) } else { cs.min_size().height })?;
    let max_h = fixed_or_auto_lpa(if whole_rows { round_lpa(cs.max_size().height) } else { cs.max_size().height })?;
    if v < pb.height || min_h.is_some_and(|mn| mn > v) || max_h.is_some_and(|mx| mx < v) {
        return None;
    }
    let aself = resolve_normal_alignment(cs.align_self().unwrap_or(align_items))
        .resolve_self_relative(Direction::Ltr, Direction::Ltr, true);
    let w = match sz.width.maybe_resolve(Some(inner_w)) {
        Some(w) if w.is_finite() => w,
        None if sz.width.is_auto() && aself.keyword == AlignItemsKeyword::Stretch => {
            (inner_w - margin.horizontal_axis_sum()).max(0.0)
        }
        _ => return None,
    };
    let min_w = cs.min_size().width.maybe_resolve(Some(inner_w));
    let max_w = cs.max_size().width.maybe_resolve(Some(inner_w));
    if !opt_is_finite(min_w) || !opt_is_finite(max_w) {
        return None;
    }
    let cw = w.maybe_clamp(min_w, max_w).max(pb.width);
    if !cw.is_finite() || !(cw + margin_h).is_finite() || !(v + margin_v).is_finite() {
        return None;
    }
    Some((cw, v, pad, border, margin, aself))
}

pub(super) fn try_enter_culled_column(
    solver: &mut LayoutSolver<'_, '_>,
    node: SlotId,
    inputs: LayoutInput,
    target_idx: usize,
    whole_rows: bool,
) -> Option<(Option<CullResumeState>, StepOutcome)> {
    let idx = node.0 as usize;
    let st = &solver.store.styles[idx];
    if st.flex_direction() != crate::types::FlexDirection::Column
        || st.flex_wrap() != FlexWrap::NoWrap
        || st.direction() != Direction::Ltr
        || st.box_sizing() != BoxSizing::BorderBox
        || st.aspect_ratio().is_some()
        || !matches!(
            st.justify_content().keyword(),
            AlignContentKeyword::Normal | AlignContentKeyword::Start | AlignContentKeyword::FlexStart | AlignContentKeyword::Stretch
        )
    {
        return None;
    }
    if st.scrollbar_width() != 0.0
        || !matches!(
            st.align_content().keyword(),
            AlignContentKeyword::Normal | AlignContentKeyword::Start | AlignContentKeyword::FlexStart | AlignContentKeyword::Stretch
        )
    {
        return None;
    }
    let gap_raw = st.gap().height.into_raw();
    if !gap_raw.is_length() || !gap_raw.value().is_finite() || gap_raw.value() < 0.0 {
        return None;
    }
    let gap = gap_raw.value();
    let m = solver.store.meta[idx];
    let c_start = m.child_start;
    let count = m.child_len() as usize;
    if count < MIN_SCROLL_CULL_ROWS {
        return None;
    }
    let pad = st.padding().resolve_or_zero(inputs.parent_size.width);
    let border = st.border().resolve_or_zero(inputs.parent_size.width);
    if !is_finite_non_neg_rect(pad) || !is_finite_non_neg_rect(border) {
        return None;
    }
    let inset = pad + border;
    let inset_sum = inset.sum_axes();
    if !inset_sum.width.is_finite() || !inset_sum.height.is_finite() {
        return None;
    }
    let known = inputs.known_dimensions;
    if !size_opt_is_finite(known) {
        return None;
    }
    let outer_w = known.width?;
    if outer_w < inset_sum.width || known.height.is_some_and(|h| h < inset_sum.height) {
        return None;
    }
    let min_sz = st.min_size().maybe_resolve(inputs.parent_size);
    let max_sz = st.max_size().maybe_resolve(inputs.parent_size);
    if !size_opt_is_finite(min_sz) || !size_opt_is_finite(max_sz) {
        return None;
    }
    let list_margin_top = st.margin().top.resolve_or_zero(inputs.parent_size.width);
    if !list_margin_top.is_finite() {
        return None;
    }
    let inner_w = (outer_w - inset_sum.width).max(0.0);
    let align_items = resolve_normal_alignment(st.align_items());
    let ov = st.overflow();
    let is_scroll = ov.x.is_scroll_container() || ov.y.is_scroll_container();

    let mut total_h = 0.0f32;
    let mut cur_y = inset.top;
    for k in 0..count {
        let cs = &solver.store.styles[solver.store.curr_children[c_start as usize + k] as usize];
        let (cw, ch, _, _, margin, aself) = resolve_child_fixed(cs, inner_w, align_items, whole_rows)?;
        if !cross_pos_is_finite(inset.left, inner_w, cw, margin.left, margin.right, aself) {
            return None;
        }
        let gap_before = if k == 0 { 0.0 } else { gap };
        let row_y = cur_y + gap_before + margin.top;
        let row_end = row_y + ch;
        let mv = margin.vertical_axis_sum();
        cur_y += gap_before + mv + ch;
        if !row_y.is_finite() || !row_end.is_finite() || !cur_y.is_finite() {
            return None;
        }
        total_h += ch + mv;
    }
    total_h += sum_axis_gaps(gap, count);
    let content_h = total_h + inset_sum.height;
    if !content_h.is_finite() {
        return None;
    }
    let outer_h = match known.height {
        Some(h) => h,
        None if inputs.sizing_mode == SizingMode::InherentSize => {
            content_h.maybe_clamp(min_sz.height, max_sz.height).max(inset_sum.height)
        }
        None => content_h.max(inset_sum.height),
    };
    if !outer_h.is_finite() {
        return None;
    }
    if inputs.run_mode == RunMode::ComputeSize {
        return Some((None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: outer_w, height: outer_h }))));
    }

    let t = &solver.store.scroll_cull_targets[target_idx];
    let is_direct = t.vp_slot == t.list_slot;
    let vp_h = if is_direct { outer_h } else { t.resolved_vp_h? };
    if !vp_h.is_finite() || vp_h <= 0.0 {
        return None;
    }
    let list_top = if is_direct { 0.0 } else { t.vp_top_inset + list_margin_top };
    if !list_top.is_finite() {
        return None;
    }
    let total_content_h = content_h.max(outer_h);
    let max_f32 = f64::from(f32::MAX);
    let vp_h_f64 = f64::from(vp_h);
    let scroll_y = if t.pinned_bottom {
        (f64::from(list_top) + f64::from(total_content_h) - vp_h_f64).clamp(0.0, max_f32) as f32
    } else if t.scroll_y.is_finite() {
        t.scroll_y.max(0.0)
    } else {
        0.0
    };
    let overscan_vp = if t.overscan_viewports.is_finite() { t.overscan_viewports.max(0.0) } else { 0.0 };
    let overscan = (vp_h_f64 * f64::from(overscan_vp)).clamp(vp_h_f64, max_f32) as f32;
    let mat_y0 = (f64::from(scroll_y) - f64::from(overscan) - f64::from(list_top)).clamp(0.0, max_f32) as f32;
    let mat_y1 =
        (f64::from(scroll_y) + vp_h_f64 + f64::from(overscan) - f64::from(list_top)).clamp(0.0, max_f32) as f32;

    let mut state = CullResumeState {
        target_idx,
        child_start: c_start,
        count: count as u32,
        cursor: 0,
        waiting: false,
        whole_rows,
        outer_w,
        outer_h,
        inner_w,
        inset,
        border,
        pad,
        gap,
        align_items,
        is_scroll,
        viewport_h: vp_h,
        list_top,
        scroll_y,
        mat_y0,
        mat_y1,
        y: inset.top,
        active_start: u32::MAX,
        active_end: 0,
        culled_count: 0,
        first_baseline: None,
        overflow_rect: Rect::ZERO,
        oof_candidates: OofCandidates::new(),
    };
    match step_culled_column(solver, &mut state, None) {
        done @ StepOutcome::Done(_) => Some((None, done)),
        push @ StepOutcome::PushChild { .. } => Some((Some(state), push)),
    }
}

pub(super) fn step_culled_column(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut CullResumeState,
    mut child_out: Option<LayoutOutput>,
) -> StepOutcome {
    while s.cursor < s.count {
        let k = s.cursor;
        let child = SlotId(solver.store.curr_children[(s.child_start + k) as usize]);
        let ci = child.0 as usize;
        let (cw, ch, pad, border, margin, aself, cov, contain) = {
            let cs = &solver.store.styles[ci];
            let (cw, ch, pad, border, margin, aself) =
                resolve_child_fixed(cs, s.inner_w, s.align_items, s.whole_rows).expect("validated");
            (cw, ch, pad, border, margin, aself, cs.overflow(), cs.contain())
        };
        let gap_before = if k == 0 { 0.0 } else { s.gap };
        let row_y = s.y + gap_before + margin.top;
        let row_end = row_y + ch;
        let intersects = row_end >= s.mat_y0 && row_y <= s.mat_y1;
        let pinned = solver.store.scroll_cull_targets[s.target_idx].pinned_children.binary_search(&k).is_ok();
        let materialize = k == 0 || intersects || pinned;
        let free_c = s.inner_w - (cw + margin.horizontal_axis_sum());
        let off_c = match resolve_self_alignment_safety(aself, free_c < 0.0) {
            AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd => free_c,
            AlignItemsKeyword::Center => free_c * 0.5,
            _ => 0.0,
        };
        let cx = s.inset.left + off_c + margin.left;

        if materialize {
            let mut lo = if s.waiting {
                s.waiting = false;
                child_out.take().expect("culled child output")
            } else {
                let inp = LayoutInput {
                    run_mode: RunMode::PerformLayout,
                    sizing_mode: SizingMode::ContentSize,
                    axis: RequestedAxis::Both,
                    known_dimensions: Size { width: Some(cw), height: Some(ch) },
                    known_dimensions_are_definite: Size { width: true, height: true },
                    parent_size: Size { width: Some(s.inner_w), height: Some((s.outer_h - s.inset.vertical_axis_sum()).max(0.0)) },
                    available_space: Size {
                        width: AvailableSpace::Definite((s.outer_w - margin.horizontal_axis_sum()).max(0.0)),
                        height: AvailableSpace::Definite((s.outer_h - margin.vertical_axis_sum()).max(0.0)),
                    },
                    vertical_margins_are_collapsible: Line::FALSE,
                };
                if let Some(out) = solver.try_eval_immediate(child, inp, s.whole_rows) {
                    out
                } else {
                    s.waiting = true;
                    return StepOutcome::PushChild { slot: child, input: inp, round_for_parent: s.whole_rows };
                }
            };
            if k == 0 {
                s.first_baseline = Some(row_y + lo.baselines.first.unwrap_or(ch));
            }
            if intersects {
                s.active_start = s.active_start.min(k);
                s.active_end = k + 1;
            }
            let mut cands = lo.oof_candidates.take();
            if !cands.is_empty() {
                cands.translate(Point { x: cx, y: row_y });
                s.oof_candidates.append(&mut cands);
            }
            solver.store.set_box_layout(
                ci,
                &Layout {
                    order: k,
                    location: Point { x: cx, y: row_y },
                    size: Size { width: cw, height: ch },
                    scrollable_overflow_rect: lo.scrollable_overflow_rect,
                    scrollbar_size: Size::ZERO,
                    border,
                    padding: pad,
                    margin,
                },
            );
            s.overflow_rect = s.overflow_rect.union(compute_scrollable_overflow_contribution(
                Point { x: cx - s.border.left, y: row_y - s.border.top },
                Size { width: cw, height: ch },
                lo.scrollable_overflow_rect,
                cov,
                contain,
                s.is_scroll,
            ));
        } else {
            s.culled_count += 1;
            solver.store.set_box_layout(
                ci,
                &Layout {
                    order: k,
                    location: Point { x: cx, y: row_y },
                    size: Size { width: cw, height: ch },
                    scrollable_overflow_rect: Rect { left: 0.0, top: 0.0, right: cw, bottom: ch },
                    scrollbar_size: Size::ZERO,
                    border,
                    padding: pad,
                    margin,
                },
            );
            solver.store.clear_culled_subtree_cache(child);
            s.overflow_rect = s.overflow_rect.union(compute_scrollable_overflow_contribution(
                Point { x: cx - s.border.left, y: row_y - s.border.top },
                Size { width: cw, height: ch },
                Rect { left: 0.0, top: 0.0, right: cw, bottom: ch },
                cov,
                contain,
                s.is_scroll,
            ));
        }
        s.y += gap_before + margin.vertical_axis_sum() + ch;
        s.cursor += 1;
    }
    if s.is_scroll {
        s.overflow_rect.right += s.pad.right;
        s.overflow_rect.bottom += s.pad.bottom;
    }
    let raw_content_h = (s.y - s.inset.top).max(0.0) + s.inset.vertical_axis_sum();
    let content_h = if raw_content_h.is_finite() { raw_content_h } else { f32::MAX };
    if let Some(t) = solver.store.scroll_cull_targets.get_mut(s.target_idx) {
        let a_start = if s.active_start == u32::MAX { 0 } else { s.active_start };
        t.result = Some(ScrollCullResult {
            viewport_h: s.viewport_h,
            list_top: s.list_top,
            content_h,
            scroll_y: s.scroll_y,
            mat_y0: s.mat_y0,
            mat_y1: s.mat_y1,
            active_start: a_start,
            active_end: s.active_end,
            culled_count: s.culled_count,
        });
    }
    let size = Size { width: s.outer_w, height: s.outer_h };
    let mut out = LayoutOutput::from_sizes_and_baselines(size, s.overflow_rect, Baselines::from_first(s.first_baseline));
    out.oof_candidates = core::mem::take(&mut s.oof_candidates);
    out.oof_positioning_area = Some(OofPositioningArea {
        size: size - s.border.sum_axes(),
        offset: Point { x: s.border.left, y: s.border.top },
    });
    StepOutcome::Done(out)
}