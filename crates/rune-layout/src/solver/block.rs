//! Lazy-hooked iterative CSS Block / FlowRoot layout with vertical margin collapsing.

use crate::geom::{
    AvailableSpace, Line, MaybeMath, MaybeResolve, Point, Rect, ResolveOrZero, Size,
};
use crate::scratch::compute_scrollable_overflow_contribution;
use crate::store::{LayoutStore, SlotId};
use crate::types::{
    AxisStaticAlign, AxisStaticEdge, AxisStaticPosition, Baselines, BoxSizing,
    CollapsibleMarginSet, Contain, Direction, Display, Layout, LayoutInput, LayoutOutput,
    OofCandidate, OofCandidates, OofPositioningArea, Overflow, Position, RequestedAxis, RunMode,
    SizingMode, TextAlign,
};

use super::aspect::{
    ContainerCtx, finite_non_neg, finite_opt, finite_or_zero, finite_rect, finite_rect_non_neg,
    finite_size_non_neg, finite_size_opt, finite_sum_axes, resolve_container_size_and_ratio,
    sanitize_available_space, sanitize_min_max,
};
use super::root::clear_hidden_subtree;
use super::{LayoutSolver, StepOutcome};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) enum BlockXAlign {
    #[default]
    Center,
    End,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DeferredAlignChild {
    pub(crate) slot_idx: u32,
    pub(crate) align: BlockXAlign,
    pub(crate) child_outer_w: f32,
    pub(crate) applied_extra_x: f32,
    pub(crate) oof_start: u32,
    pub(crate) oof_end: u32,
    pub(crate) child_overflow: Rect<f32>,
    pub(crate) child_size: Size<f32>,
    pub(crate) overflow: Point<Overflow>,
    pub(crate) contain: Contain,
}

#[derive(Debug, Clone)]
pub(crate) enum TinyBuf<T: Copy + Default, const N: usize> {
    Inline { buf: [T; N], len: u8 },
    Heap(Vec<T>),
}

impl<T: Copy + Default, const N: usize> TinyBuf<T, N> {
    #[inline]
    pub(crate) fn new() -> Self {
        Self::Inline {
            buf: [T::default(); N],
            len: 0,
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, value: T) {
        const { assert!(N <= u8::MAX as usize) };
        match self {
            Self::Inline { buf, len } => {
                let idx = usize::from(*len);
                if idx < N {
                    buf[idx] = value;
                    *len += 1;
                } else {
                    let mut v = Vec::with_capacity(N.saturating_mul(2).max(1));
                    v.extend_from_slice(buf.as_slice());
                    v.push(value);
                    *self = Self::Heap(v);
                }
            }
            Self::Heap(v) => v.push(value),
        }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[T] {
        match self {
            Self::Inline { buf, len } => &buf[..usize::from(*len)],
            Self::Heap(v) => v.as_slice(),
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => usize::from(*len),
            Self::Heap(v) => v.len(),
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn spilled(&self) -> bool {
        matches!(self, Self::Heap(_))
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn sanitize_margin_set(m: CollapsibleMarginSet) -> CollapsibleMarginSet {
    CollapsibleMarginSet {
        positive: finite_non_neg(m.positive),
        negative: if m.negative.is_finite() { m.negative.min(0.0) } else { 0.0 },
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn mark_box_written(store: &mut LayoutStore, idx: usize) {
    if !store.boxes_clean_since_apply {
        return;
    }
    let word = idx >> 6;
    if word >= store.box_written_slots.len() {
        store.box_written_slots.resize(word + 1, 0);
    }
    store.box_written_slots[word] |= 1u64 << (idx & 63);
}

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
    pub(crate) deferred_align: TinyBuf<DeferredAlignChild, 4>,
    pub(crate) direct_oof_indices: TinyBuf<u32, 8>,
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
    let parent_size = finite_size_opt(input.parent_size);
    let known_dimensions = finite_size_opt(input.known_dimensions);
    let available_space = input.available_space.map(sanitize_available_space);
    let input = LayoutInput { parent_size, known_dimensions, available_space, ..input };
    let padding = finite_rect_non_neg(st.padding().resolve_or_zero(parent_size.width));
    let border = finite_rect_non_neg(st.border().resolve_or_zero(parent_size.width));
    let pb_rect = finite_rect_non_neg(padding + border);
    let pb_sum = finite_sum_axes(pb_rect);
    let adj = if st.box_sizing() == BoxSizing::ContentBox { pb_sum } else { Size::ZERO };
    let (eff_size, ratio) = resolve_container_size_and_ratio(st, ctx);
    let (min_size, max_size) = sanitize_min_max(
        st.min_size().maybe_resolve(parent_size).map(finite_opt).maybe_apply_aspect_ratio(ratio).maybe_add(adj),
        st.max_size().maybe_resolve(parent_size).map(finite_opt).maybe_apply_aspect_ratio(ratio).maybe_add(adj),
    );
    let style_sz = if input.sizing_mode == SizingMode::InherentSize {
        finite_size_opt(
            eff_size
                .maybe_resolve(parent_size)
                .map(finite_opt)
                .maybe_apply_aspect_ratio(ratio)
                .maybe_add(adj),
        )
        .maybe_clamp(min_size, max_size)
    } else {
        Size::NONE
    };
    let known = known_dimensions.or(style_sz.maybe_max(pb_sum));
    if input.run_mode == RunMode::ComputeSize
        && !input.vertical_margins_are_collapsible.start
        && !input.vertical_margins_are_collapsible.end
    {
        match (input.axis, known.width, known.height) {
            (_, Some(w), Some(h)) => {
                return (None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: w, height: h })));
            }
            (RequestedAxis::Horizontal, Some(w), None) => {
                return (None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: w, height: 0.0 })));
            }
            (RequestedAxis::Vertical, None, Some(h)) => {
                return (None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: 0.0, height: h })));
            }
            _ => {}
        }
    }
    let overflow = st.overflow();
    let is_scroll = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
    let sw = finite_non_neg(st.scrollbar_width());
    let mut content_inset = pb_rect;
    if overflow.y == Overflow::Scroll {
        match st.direction() {
            Direction::Ltr => content_inset.right = finite_non_neg(content_inset.right + sw),
            Direction::Rtl => content_inset.left = finite_non_neg(content_inset.left + sw),
        }
    }
    if overflow.x == Overflow::Scroll {
        content_inset.bottom = finite_non_neg(content_inset.bottom + sw);
    }
    let inset_sum = finite_sum_axes(content_inset);
    let known_w = known.width;
    let known_h = known.height;
    let inner_w = known_w.map(|w| (w - inset_sum.width).max(0.0));
    let avail_inner = Size {
        width: known_w
            .map(|w| AvailableSpace::Definite((w - inset_sum.width).max(0.0)))
            .unwrap_or_else(|| input.available_space.width.maybe_sub(inset_sum.width).maybe_max(0.0))
            .maybe_clamp(min_size.width.maybe_sub(inset_sum.width), max_size.width.maybe_sub(inset_sum.width))
            .maybe_max(0.0),
        height: known_h
            .map(|h| AvailableSpace::Definite((h - inset_sum.height).max(0.0)))
            .unwrap_or_else(|| input.available_space.height.maybe_sub(inset_sum.height).maybe_max(0.0)),
    }
    .map(sanitize_available_space);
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
        deferred_align: TinyBuf::new(),
        direct_oof_indices: TinyBuf::new(),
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
                let y = finite_or_zero(s.y + finite_or_zero(s.active_margin.resolve()));
                if s.inner_w.is_none() {
                    s.direct_oof_indices.push(s.oof_candidates.len() as u32);
                }
                s.oof_candidates.push(OofCandidate {
                    node: child.to_node(),
                    order: s.cursor,
                    position: pos,
                    static_position: Point {
                        x: AxisStaticPosition {
                            area: Line { start: x, end: finite_or_zero(x + s.inner_w.unwrap_or(0.0)) },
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
        let parent_w = finite_opt(s.inner_w.or(s.avail_inner.width.into_option()));
        let parent_h = finite_opt(
            s.known_h.map(|h| finite_non_neg(h - finite_non_neg(s.content_inset.vertical_axis_sum()))),
        );
        let (margin, pad, border, raw_m, is_block_child, ov, contain, sw, rel_inset) = {
            let cs = &solver.store.styles[ci];
            let ins = cs.inset();
            (
                finite_rect(cs.margin().resolve_or_zero(parent_w)),
                finite_rect_non_neg(cs.padding().resolve_or_zero(parent_w)),
                finite_rect_non_neg(cs.border().resolve_or_zero(parent_w)),
                cs.margin(),
                matches!(cs.display(), Display::Block | Display::FlowRoot),
                cs.overflow(),
                cs.contain(),
                finite_non_neg(cs.scrollbar_width()),
                if pos == Position::Relative {
                    Point {
                        x: finite_opt(ins.left.resolve_to_option(parent_w))
                            .or_else(|| finite_opt(ins.right.resolve_to_option(parent_w)).map(|v| -v))
                            .unwrap_or(0.0),
                        y: finite_opt(ins.top.resolve_to_option(parent_h))
                            .or_else(|| finite_opt(ins.bottom.resolve_to_option(parent_h)).map(|v| -v))
                            .unwrap_or(0.0),
                    }
                } else {
                    Point::ZERO
                },
            )
        };
        let margin_h = finite_or_zero(margin.horizontal_axis_sum());
        let mut co = if let Some(out) = child_out.take() {
            out
        } else {
            let cs = &solver.store.styles[ci];
            let c_pb = finite_sum_axes(finite_rect_non_neg(pad + border));
            let c_adj = if cs.box_sizing() == BoxSizing::ContentBox { c_pb } else { Size::ZERO };
            let mut known_w = finite_opt(
                finite_opt(cs.size().width.maybe_resolve(parent_w)).maybe_add(c_adj.width),
            );
            if known_w.is_none()
                && cs.size().width.is_auto()
                && !cs.is_replaced()
                && let Some(pw) = s.inner_w
            {
                known_w = Some(finite_non_neg(pw - margin_h));
            }
            let (c_min, c_max) = sanitize_min_max(
                Size {
                    width: finite_opt(cs.min_size().width.maybe_resolve(parent_w)).maybe_add(c_adj.width),
                    height: finite_opt(cs.min_size().height.maybe_resolve(parent_h)).maybe_add(c_adj.height),
                },
                Size {
                    width: finite_opt(cs.max_size().width.maybe_resolve(parent_w)).maybe_add(c_adj.width),
                    height: finite_opt(cs.max_size().height.maybe_resolve(parent_h)).maybe_add(c_adj.height),
                },
            );
            known_w = known_w.maybe_clamp(c_min.width, c_max.width).maybe_max(c_pb.width);
            let known_h = finite_opt(
                finite_opt(cs.size().height.maybe_resolve(parent_h)).maybe_add(c_adj.height),
            )
            .maybe_clamp(c_min.height, c_max.height)
            .maybe_max(c_pb.height);
            let avail_w = known_w
                .map(AvailableSpace::Definite)
                .unwrap_or_else(|| sanitize_available_space(s.avail_inner.width.maybe_sub(margin_h).maybe_max(0.0)));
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

        co.size = finite_size_non_neg(co.size);
        co.scrollable_overflow_rect = finite_rect(co.scrollable_overflow_rect);
        co.baselines.first = finite_opt(co.baselines.first);
        let child_top = if is_block_child {
            sanitize_margin_set(co.top_margin).collapse_with_margin(margin.top)
        } else {
            CollapsibleMarginSet::from_margin(margin.top)
        };
        let child_bottom = if is_block_child {
            sanitize_margin_set(co.bottom_margin).collapse_with_margin(margin.bottom)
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
                finite_or_zero(s.y + finite_or_zero(combined.resolve()))
            }
        } else {
            finite_or_zero(s.y + finite_or_zero(s.active_margin.collapse_with_set(child_top).resolve()))
        };

        let child_outer_w = finite_or_zero(co.size.width + margin_h);
        s.max_child_w = s.max_child_w.max(child_outer_w);

        let container_inner_w = s.inner_w.unwrap_or(s.max_child_w);
        let free_x = finite_non_neg(container_inner_w - child_outer_w);
        let (ml, mr, align, applied_extra_x) = match (raw_m.left.is_auto(), raw_m.right.is_auto()) {
            (true, true) => {
                let extra = free_x * 0.5;
                (extra, extra, Some(BlockXAlign::Center), extra)
            }
            (true, false) => (free_x, margin.right, Some(BlockXAlign::End), free_x),
            (false, true) => (margin.left, free_x, None, 0.0),
            (false, false) => match s.text_align {
                TextAlign::LegacyCenter => {
                    let extra = free_x * 0.5;
                    (finite_or_zero(margin.left + extra), margin.right, Some(BlockXAlign::Center), extra)
                }
                TextAlign::LegacyRight => {
                    (finite_or_zero(margin.left + free_x), margin.right, Some(BlockXAlign::End), free_x)
                }
                _ => (margin.left, margin.right, None, 0.0),
            },
        };
        let child_x = finite_or_zero(s.content_inset.left + ml);
        let loc = Point { x: finite_or_zero(child_x + rel_inset.x), y: finite_or_zero(child_y + rel_inset.y) };

        if s.first_baseline.is_none() && !collapses_through {
            s.first_baseline = finite_opt(Some(child_y + co.baselines.first.unwrap_or(co.size.height)));
        }

        if s.input.run_mode == RunMode::PerformLayout {
            let oof_start = s.oof_candidates.len() as u32;
            let mut cands = co.oof_candidates.take();
            if !cands.is_empty() {
                cands.translate(loc);
                s.oof_candidates.append(&mut cands);
            }
            let oof_end = s.oof_candidates.len() as u32;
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
            if s.inner_w.is_none() && let Some(align) = align {
                s.deferred_align.push(DeferredAlignChild {
                    slot_idx: child.0,
                    align,
                    child_outer_w,
                    applied_extra_x,
                    oof_start,
                    oof_end,
                    child_overflow: co.scrollable_overflow_rect,
                    child_size: co.size,
                    overflow: ov,
                    contain,
                });
            } else {
                let contrib = compute_scrollable_overflow_contribution(
                    Point {
                        x: finite_or_zero(loc.x - s.border.left),
                        y: finite_or_zero(loc.y - s.border.top),
                    },
                    co.size,
                    co.scrollable_overflow_rect,
                    ov,
                    contain,
                    s.is_scroll,
                );
                s.overflow_rect = s.overflow_rect.union(contrib);
            }
        }

        if collapses_through {
            s.active_margin = s.active_margin.collapse_with_set(child_top).collapse_with_set(child_bottom);
        } else {
            s.all_collapsed_through = false;
            s.y = finite_or_zero(child_y + co.size.height);
            s.active_margin = child_bottom;
        }
        s.cursor += 1;
    }

    let can_collapse_bottom = !s.establishes_bfc
        && s.input.vertical_margins_are_collapsible.end
        && s.padding.bottom == 0.0
        && s.border.bottom == 0.0
        && s.known_h.is_none();
    let trailing = if can_collapse_bottom { 0.0 } else { finite_or_zero(s.active_margin.resolve()) };
    let content_h = finite_or_zero((s.y - s.content_inset.top) + trailing);
    let inset_w = finite_non_neg(s.content_inset.horizontal_axis_sum());
    let inset_h = finite_non_neg(s.content_inset.vertical_axis_sum());
    let outer_w = s
        .known_w
        .unwrap_or_else(|| finite_non_neg(s.max_child_w + inset_w))
        .maybe_clamp(s.min_size.width, s.max_size.width)
        .max(s.pb_sum.width);
    let outer_h = s
        .known_h
        .unwrap_or_else(|| finite_non_neg(content_h + inset_h))
        .maybe_clamp(s.min_size.height, s.max_size.height)
        .max(s.pb_sum.height);
    if s.inner_w.is_none()
        && s.input.run_mode == RunMode::PerformLayout
        && (!s.direct_oof_indices.is_empty() || !s.deferred_align.is_empty())
    {
        let final_inner_w = (outer_w - inset_w).max(0.0);
        if !s.direct_oof_indices.is_empty() {
            let end_x = finite_or_zero(s.content_inset.left + final_inner_w);
            let cands = s.oof_candidates.as_mut_slice();
            for &oi in s.direct_oof_indices.as_slice() {
                cands[oi as usize].static_position.x.area.end = end_x;
            }
        }
        for &rec in s.deferred_align.as_slice() {
            let ci = rec.slot_idx as usize;
            let final_free_x = finite_non_neg(final_inner_w - rec.child_outer_w);
            let target_extra_x = match rec.align {
                BlockXAlign::Center => final_free_x * 0.5,
                BlockXAlign::End => final_free_x,
            };
            let dx = target_extra_x - rec.applied_extra_x;
            if dx != 0.0 && dx.is_finite() {
                let prev_x = solver.store.boxes[ci].x;
                let next_x = finite_or_zero(prev_x + dx);
                if next_x.to_bits() != prev_x.to_bits() {
                    solver.store.boxes[ci].x = next_x;
                    mark_box_written(solver.store, ci);
                }
                let start = rec.oof_start as usize;
                let end = rec.oof_end as usize;
                if start < end {
                    let cands = s.oof_candidates.as_mut_slice();
                    for cand in &mut cands[start..end] {
                        cand.static_position.x.area.start =
                            finite_or_zero(cand.static_position.x.area.start + dx);
                        cand.static_position.x.area.end =
                            finite_or_zero(cand.static_position.x.area.end + dx);
                    }
                }
            }
            let b = solver.store.boxes[ci];
            let contrib = compute_scrollable_overflow_contribution(
                Point {
                    x: finite_or_zero(b.x - s.border.left),
                    y: finite_or_zero(b.y - s.border.top),
                },
                rec.child_size,
                rec.child_overflow,
                rec.overflow,
                rec.contain,
                s.is_scroll,
            );
            s.overflow_rect = s.overflow_rect.union(contrib);
        }
    }
    let size = Size { width: outer_w, height: outer_h };
    let mut out = LayoutOutput::from_sizes_and_baselines(
        size,
        finite_rect(s.overflow_rect).union(Rect { left: 0.0, top: 0.0, right: outer_w, bottom: outer_h }),
        Baselines::from_first(s.first_baseline),
    );
    out.top_margin = s.first_margin_set;
    out.bottom_margin = if can_collapse_bottom { s.active_margin } else { CollapsibleMarginSet::ZERO };
    out.margins_can_collapse_through =
        !s.establishes_bfc && s.all_collapsed_through && s.pb_sum.height == 0.0 && outer_h == 0.0;
    out.oof_candidates = core::mem::take(&mut s.oof_candidates);
    out.oof_positioning_area = Some(OofPositioningArea {
        size: Size {
            width: finite_non_neg(size.width - finite_non_neg(s.border.horizontal_axis_sum())),
            height: finite_non_neg(size.height - finite_non_neg(s.border.vertical_axis_sum())),
        },
        offset: Point { x: s.border.left, y: s.border.top },
    });
    StepOutcome::Done(out)
}

#[cfg(test)]
mod tests {
    use super::TinyBuf;

    #[test]
    fn tiny_buf_inline_and_spill_preserve_order_and_clone() {
        let mut buf: TinyBuf<u32, 4> = TinyBuf::new();
        assert!(buf.is_empty());
        assert_eq!(buf.len(), 0);
        assert!(!buf.spilled());
        for i in 0..4 {
            buf.push(i * 10);
            assert!(!buf.spilled());
        }
        assert_eq!(buf.len(), 4);
        assert_eq!(buf.as_slice(), &[0, 10, 20, 30]);
        let inline_clone = buf.clone();
        assert!(!inline_clone.spilled());
        assert_eq!(inline_clone.as_slice(), &[0, 10, 20, 30]);

        buf.push(40);
        assert!(buf.spilled());
        assert_eq!(buf.len(), 5);
        assert_eq!(buf.as_slice(), &[0, 10, 20, 30, 40]);
        let heap_clone = buf.clone();
        assert!(heap_clone.spilled());
        assert_eq!(heap_clone.as_slice(), &[0, 10, 20, 30, 40]);
    }
}
