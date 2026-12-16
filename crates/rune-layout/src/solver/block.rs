//! Lazy-hooked iterative CSS Block / FlowRoot layout with vertical margin collapsing.

use crate::geom::{
    AvailableSpace, Line, MaybeMath, MaybeResolve, Point, Rect, ResolveOrZero, Size,
};
use crate::scratch::compute_scrollable_overflow_contribution;
use crate::store::SlotId;
use crate::types::{
    AxisStaticAlign, AxisStaticEdge, AxisStaticPosition, Baselines, BoxSizing,
    CollapsibleMarginSet, Display, Layout, LayoutInput, LayoutOutput, OofCandidate, OofCandidates,
    OofPositioningArea, Overflow, Position, RequestedAxis, RunMode, SizingMode, TextAlign,
};

use super::aspect::{ContainerCtx, resolve_container_size_and_ratio};
use super::root::clear_hidden_subtree;
use super::{LayoutSolver, StepOutcome};

#[derive(Debug, Clone)]
pub(crate) struct BlockResumeState {
    pub(crate) input: LayoutInput,
    pub(crate) padding: Rect<f32>,
    pub(crate) border: Rect<f32>,
    pub(crate) pb_sum: Size<f32>,
    pub(crate) content_inset: Rect<f32>,
    pub(crate) min_size: Size<Option<f32>>,
    pub(crate) max_size: Size<Option<f32>>,
    pub(crate) known_w: Option<f32>,
    pub(crate) known_h: Option<f32>,
    pub(crate) inner_w: Option<f32>,
    pub(crate) avail_inner: Size<AvailableSpace>,
    pub(crate) text_align: TextAlign,
    pub(crate) is_scroll: bool,
    pub(crate) establishes_bfc: bool,
    pub(crate) child_start: u32,
    pub(crate) child_count: u32,
    pub(crate) cursor: u32,
    pub(crate) y: f32,
    pub(crate) max_child_w: f32,
    pub(crate) first_baseline: Option<f32>,
    pub(crate) first_margin_set: CollapsibleMarginSet,
    pub(crate) active_margin: CollapsibleMarginSet,
    pub(crate) all_collapsed_through: bool,
    pub(crate) overflow_rect: Rect<f32>,
    pub(crate) oof_candidates: OofCandidates,
}

pub(crate) fn enter_block(
    solver: &mut LayoutSolver<'_, '_>,
    slot: SlotId,
    input: LayoutInput,
    ctx: ContainerCtx,
) -> (Option<BlockResumeState>, StepOutcome) {
    let idx = slot.0 as usize;
    let m = solver.store.meta[idx];
    let st = &solver.store.styles[idx];
    let padding = st.padding().resolve_or_zero(input.parent_size.width);
    let border = st.border().resolve_or_zero(input.parent_size.width);
    let pb_sum = (padding + border).sum_axes();
    let adj = if st.box_sizing() == BoxSizing::ContentBox { pb_sum } else { Size::ZERO };
    let (eff_size, ratio) = resolve_container_size_and_ratio(st, ctx);
    let min_size = st.min_size().maybe_resolve(input.parent_size).maybe_apply_aspect_ratio(ratio).maybe_add(adj);
    let max_size = st.max_size().maybe_resolve(input.parent_size).maybe_apply_aspect_ratio(ratio).maybe_add(adj);
    let style_sz = if input.sizing_mode == SizingMode::InherentSize {
        eff_size.maybe_resolve(input.parent_size).maybe_apply_aspect_ratio(ratio).maybe_add(adj).maybe_clamp(min_size, max_size)
    } else {
        Size::NONE
    };
    let known = input.known_dimensions.or(style_sz.maybe_max(pb_sum));
    if input.run_mode == RunMode::ComputeSize
        && let (Some(w), Some(h)) = (known.width, known.height)
        && !input.vertical_margins_are_collapsible.start
        && !input.vertical_margins_are_collapsible.end
    {
        return (None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: w, height: h })));
    }
    let overflow = st.overflow();
    let is_scroll = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
    let sw = st.scrollbar_width();
    let mut content_inset = padding + border;
    if overflow.y == Overflow::Scroll { content_inset.right += sw; }
    if overflow.x == Overflow::Scroll { content_inset.bottom += sw; }
    let inset_sum = content_inset.sum_axes();
    let known_w = known.width;
    let known_h = known.height;
    let inner_w = known_w.map(|w| (w - inset_sum.width).max(0.0));
    let avail_inner = Size {
        width: known_w
            .map(|w| AvailableSpace::Definite((w - inset_sum.width).max(0.0)))
            .unwrap_or_else(|| input.available_space.width.maybe_sub(inset_sum.width).maybe_max(0.0))
            .maybe_clamp(min_size.width.maybe_sub(inset_sum.width), max_size.width.maybe_sub(inset_sum.width)),
        height: known_h
            .map(|h| AvailableSpace::Definite((h - inset_sum.height).max(0.0)))
            .unwrap_or_else(|| input.available_space.height.maybe_sub(inset_sum.height).maybe_max(0.0)),
    };
    let establishes_bfc = st.display() == Display::FlowRoot
        || is_scroll
        || st.contain().establishes_containing_block()
        || (!input.vertical_margins_are_collapsible.start && !input.vertical_margins_are_collapsible.end);
    let mut state = BlockResumeState {
        input,
        padding,
        border,
        pb_sum,
        content_inset,
        min_size,
        max_size,
        known_w,
        known_h,
        inner_w,
        avail_inner,
        text_align: st.text_align(),
        is_scroll,
        establishes_bfc,
        child_start: m.child_start,
        child_count: m.child_len(),
        cursor: 0,
        y: content_inset.top,
        max_child_w: 0.0,
        first_baseline: None,
        first_margin_set: CollapsibleMarginSet::ZERO,
        active_margin: CollapsibleMarginSet::ZERO,
        all_collapsed_through: true,
        overflow_rect: Rect::ZERO,
        oof_candidates: OofCandidates::new(),
    };
    match step_block(solver, &mut state, None) {
        StepOutcome::Done(out) => (None, StepOutcome::Done(out)),
        push @ StepOutcome::PushChild { .. } => (Some(state), push),
    }
}

pub(crate) fn step_block(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut BlockResumeState,
    mut child_out: Option<LayoutOutput>,
) -> StepOutcome {
    while s.cursor < s.child_count {
        let child = SlotId(solver.store.curr_children[(s.child_start + s.cursor) as usize]);
        let ci = child.0 as usize;
        let (disp, pos) = {
            let cs = &solver.store.styles[ci];
            (cs.display(), cs.position())
        };
        if disp == Display::None {
            if s.input.run_mode == RunMode::PerformLayout {
                clear_hidden_subtree(solver.store, child);
            }
            s.cursor += 1;
            continue;
        }
        if pos.is_out_of_flow() {
            if s.input.run_mode == RunMode::PerformLayout {
                let x = s.content_inset.left;
                let y = s.y + s.active_margin.resolve();
                s.oof_candidates.push(OofCandidate {
                    node: child.to_node(),
                    order: s.cursor,
                    position: pos,
                    static_position: Point {
                        x: AxisStaticPosition {
                            area: Line { start: x, end: x + s.inner_w.unwrap_or(0.0) },
                            align: AxisStaticAlign::from_keyword(AxisStaticEdge::Start),
                        },
                        y: AxisStaticPosition {
                            area: Line { start: y, end: y },
                            align: AxisStaticAlign::from_keyword(AxisStaticEdge::Start),
                        },
                    },
                });
            }
            s.cursor += 1;
            continue;
        }
        let parent_w = s.inner_w.or(s.avail_inner.width.into_option());
        let parent_h = s.known_h.map(|h| (h - s.content_inset.vertical_axis_sum()).max(0.0));
        let (margin, pad, border, raw_m, is_block_child, ov, contain, sw, rel_inset) = {
            let cs = &solver.store.styles[ci];
            let ins = cs.inset();
            (
                cs.margin().resolve_or_zero(parent_w),
                cs.padding().resolve_or_zero(parent_w),
                cs.border().resolve_or_zero(parent_w),
                cs.margin(),
                matches!(cs.display(), Display::Block | Display::FlowRoot),
                cs.overflow(),
                cs.contain(),
                cs.scrollbar_width(),
                if pos == Position::Relative {
                    Point {
                        x: ins.left.resolve_to_option(parent_w).or(ins.right.resolve_to_option(parent_w).map(|v| -v)).unwrap_or(0.0),
                        y: ins.top.resolve_to_option(parent_h).or(ins.bottom.resolve_to_option(parent_h).map(|v| -v)).unwrap_or(0.0),
                    }
                } else {
                    Point::ZERO
                },
            )
        };
        let mut co = if let Some(out) = child_out.take() {
            out
        } else {
            let cs = &solver.store.styles[ci];
            let c_pb = (pad + border).sum_axes();
            let c_adj = if cs.box_sizing() == BoxSizing::ContentBox { c_pb } else { Size::ZERO };
            let mut known_w = cs.size().width.maybe_resolve(parent_w).maybe_add(c_adj.width);
            if known_w.is_none()
                && cs.size().width.is_auto()
                && !cs.is_replaced()
                && let Some(pw) = s.inner_w
            {
                known_w = Some((pw - margin.horizontal_axis_sum()).max(0.0));
            }
            let min_w = cs.min_size().width.maybe_resolve(parent_w).maybe_add(c_adj.width);
            let max_w = cs.max_size().width.maybe_resolve(parent_w).maybe_add(c_adj.width);
            known_w = known_w.maybe_clamp(min_w, max_w).maybe_max(c_pb.width);
            let min_h = cs.min_size().height.maybe_resolve(parent_h).maybe_add(c_adj.height);
            let max_h = cs.max_size().height.maybe_resolve(parent_h).maybe_add(c_adj.height);
            let known_h = cs
                .size()
                .height
                .maybe_resolve(parent_h)
                .maybe_add(c_adj.height)
                .maybe_clamp(min_h, max_h)
                .maybe_max(c_pb.height);
            let avail_w = known_w
                .map(AvailableSpace::Definite)
                .unwrap_or_else(|| s.avail_inner.width.maybe_sub(margin.horizontal_axis_sum()).maybe_max(0.0));
            let c_input = LayoutInput {
                run_mode: s.input.run_mode,
                sizing_mode: SizingMode::InherentSize,
                axis: RequestedAxis::Both,
                known_dimensions: Size { width: known_w, height: known_h },
                known_dimensions_are_definite: Size { width: known_w.is_some(), height: known_h.is_some() },
                parent_size: Size { width: s.inner_w, height: parent_h },
                available_space: Size { width: avail_w, height: s.avail_inner.height },
                vertical_margins_are_collapsible: Line { start: is_block_child, end: is_block_child },
            };
            match solver.try_eval_immediate(child, c_input, false) {
                Some(out) => out,
                None => return StepOutcome::PushChild { slot: child, input: c_input, round_for_parent: false },
            }
        };

        let child_top = if is_block_child {
            co.top_margin.collapse_with_margin(margin.top)
        } else {
            CollapsibleMarginSet::from_margin(margin.top)
        };
        let child_bottom = if is_block_child {
            co.bottom_margin.collapse_with_margin(margin.bottom)
        } else {
            CollapsibleMarginSet::from_margin(margin.bottom)
        };
        let collapses_through = is_block_child && co.margins_can_collapse_through;
        let can_collapse_top = !s.establishes_bfc
            && s.input.vertical_margins_are_collapsible.start
            && s.padding.top == 0.0
            && s.border.top == 0.0;

        let child_y = if s.all_collapsed_through {
            let combined = s.active_margin.collapse_with_set(child_top);
            if can_collapse_top {
                s.first_margin_set = combined;
                s.y
            } else {
                s.y + combined.resolve()
            }
        } else {
            s.y + s.active_margin.collapse_with_set(child_top).resolve()
        };

        let child_outer_w = co.size.width + margin.horizontal_axis_sum();
        s.max_child_w = s.max_child_w.max(child_outer_w);

        let container_inner_w = s.inner_w.unwrap_or(s.max_child_w);
        let free_x = (container_inner_w - child_outer_w).max(0.0);
        let (ml, mr) = match (raw_m.left.is_auto(), raw_m.right.is_auto()) {
            (true, true) => (free_x * 0.5, free_x * 0.5),
            (true, false) => (free_x, margin.right),
            (false, true) => (margin.left, free_x),
            (false, false) => {
                let extra = match s.text_align {
                    TextAlign::LegacyCenter => free_x * 0.5,
                    TextAlign::LegacyRight => free_x,
                    _ => 0.0,
                };
                (margin.left + extra, margin.right)
            }
        };
        let child_x = s.content_inset.left + ml;
        let loc = Point { x: child_x + rel_inset.x, y: child_y + rel_inset.y };

        if s.first_baseline.is_none() && !collapses_through {
            s.first_baseline = Some(child_y + co.baselines.first.unwrap_or(co.size.height));
        }

        if s.input.run_mode == RunMode::PerformLayout {
            let mut cands = co.oof_candidates.take();
            if !cands.is_empty() {
                cands.translate(loc);
                s.oof_candidates.append(&mut cands);
            }
            solver.store.set_box_layout(
                ci,
                &Layout {
                    order: s.cursor,
                    location: loc,
                    size: co.size,
                    scrollable_overflow_rect: co.scrollable_overflow_rect,
                    scrollbar_size: Size {
                        width: if ov.y == Overflow::Scroll { sw } else { 0.0 },
                        height: if ov.x == Overflow::Scroll { sw } else { 0.0 },
                    },
                    border,
                    padding: pad,
                    margin: Rect { left: ml, right: mr, top: margin.top, bottom: margin.bottom },
                },
            );
            let contrib = compute_scrollable_overflow_contribution(
                Point { x: loc.x - s.border.left, y: loc.y - s.border.top },
                co.size,
                co.scrollable_overflow_rect,
                ov,
                contain,
                s.is_scroll,
            );
            s.overflow_rect = s.overflow_rect.union(contrib);
        }

        if collapses_through {
            s.active_margin = s.active_margin.collapse_with_set(child_top).collapse_with_set(child_bottom);
        } else {
            s.all_collapsed_through = false;
            s.y = child_y + co.size.height;
            s.active_margin = child_bottom;
        }
        s.cursor += 1;
    }

    let can_collapse_bottom = !s.establishes_bfc
        && s.input.vertical_margins_are_collapsible.end
        && s.padding.bottom == 0.0
        && s.border.bottom == 0.0
        && s.known_h.is_none();
    let trailing = if can_collapse_bottom { 0.0 } else { s.active_margin.resolve() };
    let content_h = (s.y - s.content_inset.top) + trailing;
    let outer_w = s
        .known_w
        .unwrap_or(s.max_child_w + s.content_inset.horizontal_axis_sum())
        .maybe_clamp(s.min_size.width, s.max_size.width)
        .max(s.pb_sum.width);
    let outer_h = s
        .known_h
        .unwrap_or(content_h + s.content_inset.vertical_axis_sum())
        .maybe_clamp(s.min_size.height, s.max_size.height)
        .max(s.pb_sum.height);
    let size = Size { width: outer_w, height: outer_h };
    let mut out = LayoutOutput::from_sizes_and_baselines(
        size,
        s.overflow_rect.union(Rect { left: 0.0, top: 0.0, right: outer_w, bottom: outer_h }),
        Baselines::from_first(s.first_baseline),
    );
    out.top_margin = s.first_margin_set;
    out.bottom_margin = if can_collapse_bottom { s.active_margin } else { CollapsibleMarginSet::ZERO };
    out.margins_can_collapse_through =
        !s.establishes_bfc && s.all_collapsed_through && s.pb_sum.height == 0.0 && outer_h == 0.0;
    out.oof_candidates = core::mem::take(&mut s.oof_candidates);
    out.oof_positioning_area = Some(OofPositioningArea {
        size: size - s.border.sum_axes(),
        offset: Point { x: s.border.left, y: s.border.top },
    });
    StepOutcome::Done(out)
}