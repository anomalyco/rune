//! Single-pass unwrapping vertical leaf-column fast path (with `whole_rows` rounding).

use crate::geom::{AvailableSpace, Line, MaybeMath, MaybeResolve, Point, Rect, ResolveOrZero, Size};
use crate::scratch::{
    apply_alignment_fallback, compute_alignment_offset, compute_scrollable_overflow_contribution,
    resolve_self_alignment_safety, sum_axis_gaps,
};
use crate::solver::LayoutSolver;
use crate::solver::aspect::{ContainerCtx, round_dim, round_lpa};
use crate::store::SlotId;
use crate::types::{
    AlignContentKeyword, AlignItemsKeyword, Baselines, BoxSizing, Contain, Direction, Display,
    FlexWrap, Layout, LayoutInput, LayoutOutput, OofPositioningArea, RequestedAxis, RunMode,
    SizingMode,
};

use super::resolve_normal_alignment;

/// Attempts a zero-scratch, single-pass layout for a simple `Column` + `NoWrap` container whose
/// children are all fixed-length (or stretched cross-width), non-growing, non-shrinking, inline leaves.
pub(super) fn try_compute_fast_col(
    solver: &mut LayoutSolver<'_, '_>,
    node: SlotId,
    inputs: LayoutInput,
    _ctx: ContainerCtx,
    whole_rows: bool,
) -> Option<LayoutOutput> {
    let idx = node.0 as usize;
    let st = &solver.store.styles[idx];
    if st.flex_wrap() != FlexWrap::NoWrap
        || st.direction() != Direction::Ltr
        || st.box_sizing() != BoxSizing::BorderBox
        || st.aspect_ratio().is_some()
        || st.scrollbar_width() != 0.0
    {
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
    let inset = pad + border;
    let inset_sum = inset.sum_axes();
    let known = inputs.known_dimensions;
    let inner_w = known.width.map(|w| (w - inset_sum.width).max(0.0));
    let inner_h = known.height.map(|h| (h - inset_sum.height).max(0.0));
    if st.gap().height.into_raw().is_percent() && inner_h.is_none() {
        return None;
    }
    let gap = st.gap().height.resolve_or_zero(inner_h);
    let align_items = resolve_normal_alignment(st.align_items());
    let justify = match st.justify_content().keyword() {
        AlignContentKeyword::Normal => crate::types::JustifyContent::FLEX_START,
        _ => st.justify_content(),
    };
    let min_sz = st.min_size().maybe_resolve(inputs.parent_size);
    let max_sz = st.max_size().maybe_resolve(inputs.parent_size);
    let ov = st.overflow();
    let is_scroll = ov.x.is_scroll_container() || ov.y.is_scroll_container();

    let mut total_h = sum_axis_gaps(gap, count);
    let mut max_w = inner_w.unwrap_or(0.0);
    for k in 0..count {
        let cs_idx = solver.store.curr_children[c_start + k] as usize;
        let cs = &solver.store.styles[cs_idx];
        if cs.display() == Display::None
            || cs.position().is_out_of_flow()
            || cs.box_sizing() != BoxSizing::BorderBox
            || cs.aspect_ratio().is_some()
            || cs.order() != 0
            || cs.flex_grow() != 0.0
            || cs.flex_shrink() != 0.0
            || !cs.flex_basis().is_auto()
            || !cs.is_inline_only()
        {
            return None;
        }
        if inputs.run_mode == RunMode::PerformLayout && solver.store.meta[cs_idx].child_len() != 0 {
            return None;
        }
        let sz = cs.size();
        let h_dim = if whole_rows { round_dim(sz.height) } else { sz.height };
        let h: f32 = h_dim.maybe_resolve(inner_h.filter(|_| inputs.known_dimensions_are_definite.height))?;
        let aself = resolve_normal_alignment(cs.align_self().unwrap_or(align_items))
            .resolve_self_relative(Direction::Ltr, Direction::Ltr, true);
        let w = match sz.width.maybe_resolve(inner_w) {
            Some(w) => w,
            None if sz.width.is_auto() && aself.keyword == AlignItemsKeyword::Stretch => inner_w?,
            None => return None,
        };
        let cpad = cs.padding().resolve_or_zero(inner_w);
        let cpb = cpad.sum_axes();
        let cmin_h = if whole_rows { round_lpa(cs.min_size().height) } else { cs.min_size().height };
        let cmax_h = if whole_rows { round_lpa(cs.max_size().height) } else { cs.max_size().height };
        let cw = w.maybe_clamp(cs.min_size().width.maybe_resolve(inner_w), cs.max_size().width.maybe_resolve(inner_w)).max(cpb.width);
        let ch = h.maybe_clamp(cmin_h.maybe_resolve(inner_h), cmax_h.maybe_resolve(inner_h)).max(cpb.height);
        total_h += ch;
        if inner_w.is_none() {
            max_w = max_w.max(cw);
        }
    }

    let outer_w = known.width.unwrap_or(max_w + inset_sum.width).maybe_clamp(min_sz.width, max_sz.width).max(inset_sum.width);
    let outer_h = known.height.unwrap_or(total_h + inset_sum.height).maybe_clamp(min_sz.height, max_sz.height).max(inset_sum.height);
    if inputs.run_mode == RunMode::ComputeSize {
        return Some(LayoutOutput::from_outer_size(Size { width: outer_w, height: outer_h }));
    }

    let eff_inner_w = (outer_w - inset_sum.width).max(0.0);
    let eff_inner_h = (outer_h - inset_sum.height).max(0.0);
    let free_main = eff_inner_h - total_h;
    let jmode = apply_alignment_fallback(free_main, count, justify);
    let mut y = inset.top;
    let mut overflow_rect = Rect::ZERO;
    let mut first_baseline = None;

    for k in 0..count {
        let child = SlotId(solver.store.curr_children[c_start + k]);
        let cs_idx = child.0 as usize;
        let (cw, ch, cpad, aself, cov) = {
            let cs = &solver.store.styles[cs_idx];
            let sz = cs.size();
            let h_dim = if whole_rows { round_dim(sz.height) } else { sz.height };
            let cpad = cs.padding().resolve_or_zero(inner_w);
            let cpb = cpad.sum_axes();
            let cmin_h = if whole_rows { round_lpa(cs.min_size().height) } else { cs.min_size().height };
            let cmax_h = if whole_rows { round_lpa(cs.max_size().height) } else { cs.max_size().height };
            let w = sz.width.maybe_resolve(Some(eff_inner_w)).unwrap_or(eff_inner_w)
                .maybe_clamp(cs.min_size().width.maybe_resolve(Some(eff_inner_w)), cs.max_size().width.maybe_resolve(Some(eff_inner_w)))
                .max(cpb.width);
            let h = h_dim.maybe_resolve(inner_h).unwrap_or(0.0)
                .maybe_clamp(cmin_h.maybe_resolve(inner_h), cmax_h.maybe_resolve(inner_h))
                .max(cpb.height);
            (w, h, cpad, resolve_normal_alignment(cs.align_self().unwrap_or(align_items)).resolve_self_relative(Direction::Ltr, Direction::Ltr, true), cs.overflow())
        };
        let off_m = compute_alignment_offset(free_main, count, gap, jmode, false, k == 0);
        let free_c = eff_inner_w - cw;
        let off_c = match resolve_self_alignment_safety(aself, free_c < 0.0) {
            AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd => free_c,
            AlignItemsKeyword::Center => free_c * 0.5,
            _ => 0.0,
        };
        let cx = inset.left + off_c;
        let cy = y + off_m;
        let inp = LayoutInput {
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::ContentSize,
            axis: RequestedAxis::Both,
            known_dimensions: Size { width: Some(cw), height: Some(ch) },
            known_dimensions_are_definite: Size { width: true, height: true },
            parent_size: Size { width: Some(eff_inner_w), height: Some(eff_inner_h) },
            available_space: Size { width: AvailableSpace::Definite(outer_w), height: AvailableSpace::Definite(outer_h) },
            vertical_margins_are_collapsible: Line::FALSE,
        };
        let lo = solver.try_eval_immediate(child, inp, whole_rows).unwrap_or_else(|| LayoutOutput::from_outer_size(Size { width: cw, height: ch }));
        let final_h = lo.size.height;
        if k == 0 {
            first_baseline = Some(cy + lo.baselines.first.unwrap_or(final_h));
        }
        solver.store.set_box_layout(
            cs_idx,
            &Layout {
                order: k as u32,
                location: Point { x: cx, y: cy },
                size: Size { width: cw, height: final_h },
                scrollable_overflow_rect: lo.scrollable_overflow_rect,
                scrollbar_size: Size::ZERO,
                border: Rect::ZERO,
                padding: cpad,
                margin: Rect::ZERO,
            },
        );
        overflow_rect = overflow_rect.union(compute_scrollable_overflow_contribution(
            Point { x: cx - border.left, y: cy - border.top },
            Size { width: cw, height: final_h },
            lo.scrollable_overflow_rect,
            cov,
            Contain::NONE,
            is_scroll,
        ));
        y = cy + final_h;
    }
    if is_scroll {
        overflow_rect.right += pad.right;
        overflow_rect.bottom += pad.bottom;
    }
    let size = Size { width: outer_w, height: outer_h };
    let mut out = LayoutOutput::from_sizes_and_baselines(size, overflow_rect, Baselines::from_first(first_baseline));
    out.oof_positioning_area = Some(OofPositioningArea {
        size: size - border.sum_axes(),
        offset: Point { x: border.left, y: border.top },
    });
    Some(out)
}