//! Iterative out-of-flow (`Position::Absolute` / `Position::Fixed`) layout and static positioning.

use crate::geom::{
    AvailableSpace, Line, MaybeMath, MaybeResolve, Point, Rect, ResolveOrZero, Size,
};
use crate::length::{GridPlacement, LengthPercentageAuto};
use crate::scratch::compute_scrollable_overflow_contribution;
use crate::store::SlotId;
use crate::types::{
    AlignmentSafety, AxisStaticEdge, AxisStaticPosition, BoxSizing, DetailedGridTracksInfo,
    DetailedLayoutInfo, Layout, LayoutInput, LayoutOutput, OofCandidate, OofCandidates,
    OofPositioningArea, Overflow, Position, RequestedAxis, RunMode, SizingMode,
};

use super::aspect::{
    container_aspect_override, finite_non_neg, finite_opt, finite_or_zero, finite_rect,
    finite_rect_non_neg, finite_size_non_neg, finite_size_opt, finite_sum_axes, sanitize_min_max,
};
use super::{LayoutSolver, StepOutcome};

#[derive(Debug, Clone, Copy)]
pub(crate) enum OofPhase {
    Ready,
    Measuring { known: Size<Option<f32>>, avail: Size<AvailableSpace> },
    LayingOut { final_size: Size<f32> },
}

#[derive(Debug, Clone)]
pub(crate) struct OofResumeState {
    pub(crate) container: SlotId,
    pub(crate) in_flow_out: LayoutOutput,
    pub(crate) pos_area: OofPositioningArea,
    pub(crate) container_border: Rect<f32>,
    pub(crate) container_is_scroll: bool,
    pub(crate) is_root: bool,
    pub(crate) cb_pos: Position,
    pub(crate) cb_contain: crate::types::Contain,
    pub(crate) base: u32,
    pub(crate) cursor: u32,
    pub(crate) end: u32,
    pub(crate) phase: OofPhase,
    pub(crate) pending_area: Rect<f32>,
    pub(crate) pending_min: Size<Option<f32>>,
    pub(crate) pending_max: Size<Option<f32>>,
    pub(crate) pending_pad: Rect<f32>,
    pub(crate) pending_border: Rect<f32>,
}

#[inline]
fn oof_layout_input(
    run_mode: RunMode,
    known_dimensions: Size<Option<f32>>,
    cb_size: Size<f32>,
    available_space: Size<AvailableSpace>,
) -> LayoutInput {
    LayoutInput {
        run_mode,
        sizing_mode: SizingMode::ContentSize,
        axis: RequestedAxis::Both,
        known_dimensions,
        known_dimensions_are_definite: Size { width: true, height: true },
        parent_size: cb_size.map(Some),
        available_space,
        vertical_margins_are_collapsible: Line::FALSE,
    }
}

#[inline]
fn resolves_here(cand: &OofCandidate, is_root: bool, cb_pos: Position, cb_contain: crate::types::Contain) -> bool {
    match cand.position {
        Position::Absolute => {
            is_root || cb_pos != Position::Static || cb_contain.establishes_containing_block()
        }
        Position::Fixed => is_root || cb_contain.establishes_containing_block(),
        _ => false,
    }
}

#[inline]
fn resolve_grid_axis_area(
    info: &DetailedGridTracksInfo,
    placement: Line<GridPlacement>,
    cb_start: f32,
    cb_end: f32,
) -> (f32, f32) {
    let total = info.positions.len() as isize;
    if total == 0 {
        return (cb_start, cb_end);
    }
    let neg = info.negative_implicit_tracks as isize;
    let exp = info.explicit_tracks as isize;
    let line_of = |v: i16| -> Option<isize> {
        let v = v as isize;
        if v == 0 { None } else if v > 0 { Some(neg + (v - 1)) } else { Some(neg + exp + 1 + v) }
    };
    let coord = |idx: isize, is_end: bool| -> f32 {
        if idx <= 0 {
            info.positions.first().map_or(cb_start, |l| l.start)
        } else if idx >= total {
            info.positions.last().map_or(cb_end, |l| l.end)
        } else if is_end {
            info.positions[(idx - 1) as usize].end
        } else {
            info.positions[idx as usize].start
        }
    };
    match (placement.start, placement.end) {
        (GridPlacement::Line(a), GridPlacement::Line(b)) => match (line_of(a.as_i16()), line_of(b.as_i16())) {
            (Some(s), Some(e)) => {
                let (lo, hi) = if s <= e { (s, e) } else { (e, s) };
                (coord(lo, false), coord(hi, true))
            }
            (Some(s), None) => (coord(s, false), cb_end),
            (None, Some(e)) => (cb_start, coord(e, true)),
            (None, None) => (cb_start, cb_end),
        },
        (GridPlacement::Line(a), GridPlacement::Span(n)) => match line_of(a.as_i16()) {
            Some(s) => (coord(s, false), coord(s + n.max(1) as isize, true)),
            None => (cb_start, cb_end),
        },
        (GridPlacement::Span(n), GridPlacement::Line(b)) => match line_of(b.as_i16()) {
            Some(e) => (coord(e - n.max(1) as isize, false), coord(e, true)),
            None => (cb_start, cb_end),
        },
        (GridPlacement::Line(a), GridPlacement::Auto) => match line_of(a.as_i16()) {
            Some(s) => (coord(s, false), cb_end),
            None => (cb_start, cb_end),
        },
        (GridPlacement::Auto, GridPlacement::Line(b)) => match line_of(b.as_i16()) {
            Some(e) => (cb_start, coord(e, true)),
            None => (cb_start, cb_end),
        },
        _ => (cb_start, cb_end),
    }
}

fn candidate_cb_area(
    solver: &LayoutSolver<'_, '_>,
    container: SlotId,
    pos_area: OofPositioningArea,
    child: SlotId,
) -> Rect<f32> {
    let ox = finite_or_zero(pos_area.offset.x);
    let oy = finite_or_zero(pos_area.offset.y);
    let mut area = Rect {
        left: ox,
        top: oy,
        right: finite_or_zero(ox + finite_non_neg(pos_area.size.width)),
        bottom: finite_or_zero(oy + finite_non_neg(pos_area.size.height)),
    };
    if !solver.store.grid_infos.is_empty()
        && let Some(DetailedLayoutInfo::Grid(info)) = solver.store.grid_infos.get(&(container.0 as u64))
    {
        let cs = &solver.store.styles[child.0 as usize];
        let gc = cs.grid_column();
        let gr = cs.grid_row();
        if !matches!(gc.start, GridPlacement::Auto) || !matches!(gc.end, GridPlacement::Auto) {
            let (l, r) = resolve_grid_axis_area(&info.columns, gc, area.left, area.right);
            if l.is_finite() && r.is_finite() && r >= l {
                area.left = l;
                area.right = r;
            }
        }
        if !matches!(gr.start, GridPlacement::Auto) || !matches!(gr.end, GridPlacement::Auto) {
            let (t, b) = resolve_grid_axis_area(&info.rows, gr, area.top, area.bottom);
            if t.is_finite() && b.is_finite() && b >= t {
                area.top = t;
                area.bottom = b;
            }
        }
    }
    area
}

#[inline]
fn resolve_axis_pos(
    area: Line<f32>,
    size: f32,
    inset: Line<Option<f32>>,
    margin: Line<LengthPercentageAuto>,
    cb_width: f32,
    static_pos: AxisStaticPosition,
) -> (f32, Line<f32>) {
    let area = area.map(finite_or_zero);
    let size = finite_non_neg(size);
    let cb_width = finite_non_neg(cb_width);
    let inset = inset.map(finite_opt);
    let m_start = finite_opt(margin.start.resolve_to_option(Some(cb_width)));
    let m_end = finite_opt(margin.end.resolve_to_option(Some(cb_width)));
    let cb_len = finite_non_neg(area.end - area.start);
    match (inset.start, inset.end) {
        (Some(l), Some(r)) => {
            let non_auto = finite_or_zero(m_start.unwrap_or(0.0) + m_end.unwrap_or(0.0));
            let free = finite_or_zero(cb_len - size - l - r - non_auto);
            let (ms, me) = match (m_start, m_end) {
                (Some(a), Some(b)) => (a, b),
                (None, Some(b)) => (free, b),
                (Some(a), None) => (a, free),
                (None, None) => {
                    if free >= 0.0 { (free * 0.5, free * 0.5) } else { (0.0, free) }
                }
            };
            (finite_or_zero(area.start + l + ms), Line { start: ms, end: me })
        }
        (Some(l), None) => {
            let ms = m_start.unwrap_or(0.0);
            let me = m_end.unwrap_or(0.0);
            (finite_or_zero(area.start + l + ms), Line { start: ms, end: me })
        }
        (None, Some(r)) => {
            let ms = m_start.unwrap_or(0.0);
            let me = m_end.unwrap_or(0.0);
            (finite_or_zero(area.end - r - me - size), Line { start: ms, end: me })
        }
        (None, None) => {
            let ms = m_start.unwrap_or(0.0);
            let me = m_end.unwrap_or(0.0);
            let sa = static_pos.area.map(finite_or_zero);
            let free = finite_or_zero((sa.end - sa.start) - (size + ms + me));
            let edge = if matches!(static_pos.align.safety, AlignmentSafety::Safe) && free < 0.0 {
                static_pos.align.fallback
            } else {
                static_pos.align.keyword
            };
            let pos = match edge {
                AxisStaticEdge::Start => sa.start + ms,
                AxisStaticEdge::Center => sa.start + free * 0.5 + ms,
                AxisStaticEdge::End => sa.end - me - size,
            };
            (finite_or_zero(pos), Line { start: ms, end: me })
        }
    }
}

/// Begins placing out-of-flow candidates owned by `container`. Returns `None` if everything was
/// resolved immediately (leaving updated `out` in place), or `Some((state, outcome))` to push.
pub(crate) fn begin_oof_pass(
    solver: &mut LayoutSolver<'_, '_>,
    container: SlotId,
    parent_width: Option<f32>,
    is_root: bool,
    out: &mut LayoutOutput,
) -> Option<(OofResumeState, StepOutcome)> {
    if out.oof_candidates.is_empty() {
        return None;
    }
    let ci = container.0 as usize;
    let parent_width = finite_opt(parent_width);
    let (cb_pos, cb_contain, cb_border, cb_scroll) = {
        let st = &solver.store.styles[ci];
        let ov = st.overflow();
        (
            st.position(),
            st.contain(),
            finite_rect_non_neg(st.border().resolve_or_zero(parent_width)),
            ov.x.is_scroll_container() || ov.y.is_scroll_container(),
        )
    };
    let cb_border_sum = finite_sum_axes(cb_border);
    let raw_area = out.oof_positioning_area.unwrap_or(OofPositioningArea {
        size: finite_size_non_neg(out.size - cb_border_sum),
        offset: Point { x: cb_border.left, y: cb_border.top },
    });
    let pos_area = OofPositioningArea {
        size: finite_size_non_neg(raw_area.size),
        offset: Point { x: finite_or_zero(raw_area.offset.x), y: finite_or_zero(raw_area.offset.y) },
    };
    let base = solver.store.scratch.oof_list.len() as u32;
    let mut remaining = OofCandidates::new();
    for cand in out.oof_candidates.take() {
        if resolves_here(&cand, is_root, cb_pos, cb_contain) {
            solver.store.scratch.oof_list.push(cand);
        } else {
            remaining.push(cand);
        }
    }
    let end = solver.store.scratch.oof_list.len() as u32;
    if base == end {
        out.oof_candidates = remaining;
        return None;
    }
    solver.store.scratch.note_oof_peak();
    out.oof_candidates = remaining;
    let mut state = OofResumeState {
        container,
        in_flow_out: core::mem::take(out),
        pos_area,
        container_border: cb_border,
        container_is_scroll: cb_scroll,
        is_root,
        cb_pos,
        cb_contain,
        base,
        cursor: base,
        end,
        phase: OofPhase::Ready,
        pending_area: Rect::ZERO,
        pending_min: Size::NONE,
        pending_max: Size::NONE,
        pending_pad: Rect::ZERO,
        pending_border: Rect::ZERO,
    };
    match step_oof_pass(solver, &mut state, None) {
        StepOutcome::Done(done) => {
            *out = done;
            None
        }
        push @ (StepOutcome::PushChild { .. } | StepOutcome::PushUncachedChild { .. }) => Some((state, push)),
    }
}

pub(crate) fn step_oof_pass(
    solver: &mut LayoutSolver<'_, '_>,
    state: &mut OofResumeState,
    mut child_out: Option<LayoutOutput>,
) -> StepOutcome {
    while state.cursor < state.end {
        let cand = solver.store.scratch.oof_list[state.cursor as usize];
        let child = SlotId::from_node(cand.node);
        // Resolve indefinite axes via `ComputeSize` and clamp before `PerformLayout` so percentage
        // descendants resolve against the final clamped border box (CSS Position 3 / Taffy 0.15).
        let (mut c_out, size) = 'layout: loop {
            match state.phase {
                OofPhase::Ready => {
                    let area = candidate_cb_area(solver, state.container, state.pos_area, child);
                    let cb_size = Size {
                        width: finite_non_neg(area.right - area.left),
                        height: finite_non_neg(area.bottom - area.top),
                    };
                    let cs = &solver.store.styles[child.0 as usize];
                    let pad = finite_rect_non_neg(cs.padding().resolve_or_zero(Some(cb_size.width)));
                    let border = finite_rect_non_neg(cs.border().resolve_or_zero(Some(cb_size.width)));
                    let pb = finite_sum_axes(finite_rect_non_neg(pad + border));
                    let is_content_box = cs.box_sizing() == BoxSizing::ContentBox;
                    let adj = if is_content_box { pb } else { Size::ZERO };
                    let ov = container_aspect_override(cs, cb_size.map(Some), Size::NONE, SizingMode::InherentSize);
                    let raw_size = ov.map_or_else(|| cs.size(), |o| o.size);
                    let ratio = ov.map_or_else(
                        || cs.aspect_ratio().filter(|&r| r.is_finite() && r > 0.0),
                        |o| o.aspect_ratio,
                    );
                    let pb_floor = if is_content_box { Size::ZERO } else { pb };
                    let (min_in, max_in) = sanitize_min_max(
                        cs.min_size().maybe_resolve(cb_size).map(finite_opt).maybe_max(pb_floor),
                        cs.max_size().maybe_resolve(cb_size).map(finite_opt).maybe_max(pb_floor),
                    );
                    let (min_raw, max_raw) = sanitize_min_max(
                        min_in.maybe_apply_aspect_ratio(ratio).maybe_add(adj),
                        max_in.maybe_apply_aspect_ratio(ratio).maybe_add(adj),
                    );
                    let min_sz = min_raw.or(pb.map(Some)).maybe_max(pb);
                    let max_sz = min_sz.zip_map(max_raw, |lo, hi| match (lo, hi) {
                        (Some(lo), Some(hi)) => Some(hi.max(lo)),
                        (_, hi) => hi,
                    });
                    let mut style_sz = finite_size_opt(
                        raw_size.maybe_resolve(cb_size).map(finite_opt).maybe_add(adj),
                    );
                    let ins = cs.inset();
                    let il = finite_opt(ins.left.resolve_to_option(Some(cb_size.width)));
                    let ir = finite_opt(ins.right.resolve_to_option(Some(cb_size.width)));
                    let it = finite_opt(ins.top.resolve_to_option(Some(cb_size.height)));
                    let ib = finite_opt(ins.bottom.resolve_to_option(Some(cb_size.height)));
                    let m = finite_rect(cs.margin().resolve_or_zero(Some(cb_size.width)));
                    let m_h = finite_or_zero(m.horizontal_axis_sum());
                    let m_v = finite_or_zero(m.vertical_axis_sum());
                    if style_sz.width.is_none() && let (Some(l), Some(r)) = (il, ir) {
                        style_sz.width = Some(finite_non_neg(cb_size.width - l - r - m_h));
                    }
                    if style_sz.height.is_none() && let (Some(t), Some(b)) = (it, ib) {
                        style_sz.height = Some(finite_non_neg(cb_size.height - t - b - m_v));
                    }
                    if let Some(r) = ratio {
                        match (style_sz.width, style_sz.height) {
                            (Some(w), None) => {
                                let cw = w.maybe_clamp(min_sz.width, max_sz.width).max(pb.width);
                                let basis = if is_content_box { (cw - pb.width).max(0.0) } else { cw };
                                let transferred = basis / r;
                                if transferred.is_finite() {
                                    let h = if is_content_box { transferred + pb.height } else { transferred };
                                    if h.is_finite() {
                                        style_sz.height = Some(h);
                                    }
                                }
                            }
                            (None, Some(h)) => {
                                let ch = h.maybe_clamp(min_sz.height, max_sz.height).max(pb.height);
                                let basis = if is_content_box { (ch - pb.height).max(0.0) } else { ch };
                                let transferred = basis * r;
                                if transferred.is_finite() {
                                    let w = if is_content_box { transferred + pb.width } else { transferred };
                                    if w.is_finite() {
                                        style_sz.width = Some(w);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    let known = style_sz.maybe_clamp(min_sz, max_sz);
                    let avail = Size {
                        width: known
                            .width
                            .unwrap_or_else(|| finite_non_neg(cb_size.width - il.unwrap_or(0.0) - ir.unwrap_or(0.0) - m_h))
                            .maybe_clamp(min_sz.width, max_sz.width),
                        height: known
                            .height
                            .unwrap_or_else(|| finite_non_neg(cb_size.height - it.unwrap_or(0.0) - ib.unwrap_or(0.0) - m_v))
                            .maybe_clamp(min_sz.height, max_sz.height),
                    }
                    .map(AvailableSpace::Definite);
                    state.pending_area = area;
                    state.pending_min = min_sz;
                    state.pending_max = max_sz;
                    state.pending_pad = pad;
                    state.pending_border = border;
                    if let (Some(width), Some(height)) = (known.width, known.height) {
                        let final_size = Size { width, height }.maybe_clamp(min_sz, max_sz);
                        let input = oof_layout_input(RunMode::PerformLayout, final_size.map(Some), cb_size, avail);
                        state.phase = OofPhase::LayingOut { final_size };
                        match solver.try_eval_immediate(child, input, false) {
                            Some(co) => break 'layout (co, final_size),
                            None => return StepOutcome::PushChild { slot: child, input, round_for_parent: false },
                        }
                    }
                    let input = oof_layout_input(RunMode::ComputeSize, known, cb_size, avail);
                    state.phase = OofPhase::Measuring { known, avail };
                    match solver.try_eval_immediate(child, input, false) {
                        Some(co) => child_out = Some(co),
                        None => return StepOutcome::PushChild { slot: child, input, round_for_parent: false },
                    }
                }
                OofPhase::Measuring { known, avail } => {
                    let measured = finite_size_non_neg(child_out.take().expect("oof measure output").size);
                    let final_size = known.unwrap_or(measured).maybe_clamp(state.pending_min, state.pending_max);
                    let cb_size = Size {
                        width: finite_non_neg(state.pending_area.right - state.pending_area.left),
                        height: finite_non_neg(state.pending_area.bottom - state.pending_area.top),
                    };
                    let input = oof_layout_input(RunMode::PerformLayout, final_size.map(Some), cb_size, avail);
                    state.phase = OofPhase::LayingOut { final_size };
                    match solver.try_eval_immediate(child, input, false) {
                        Some(co) => break 'layout (co, final_size),
                        None => return StepOutcome::PushChild { slot: child, input, round_for_parent: false },
                    }
                }
                OofPhase::LayingOut { final_size } => {
                    break 'layout (child_out.take().expect("oof layout output"), final_size);
                }
            }
        };
        state.phase = OofPhase::Ready;
        let area = state.pending_area;
        let cb_w = finite_non_neg(area.right - area.left);
        let cb_h = finite_non_neg(area.bottom - area.top);
        let (x, y, margin, overflow, contain, sw) = {
            let cs = &solver.store.styles[child.0 as usize];
            let ins = cs.inset();
            let raw_m = cs.margin();
            let (x, mx) = resolve_axis_pos(
                area.horizontal_components(),
                size.width,
                Line {
                    start: ins.left.resolve_to_option(Some(cb_w)),
                    end: ins.right.resolve_to_option(Some(cb_w)),
                },
                raw_m.horizontal_components(),
                cb_w,
                cand.static_position.x,
            );
            let (y, my) = resolve_axis_pos(
                area.vertical_components(),
                size.height,
                Line {
                    start: ins.top.resolve_to_option(Some(cb_h)),
                    end: ins.bottom.resolve_to_option(Some(cb_h)),
                },
                raw_m.vertical_components(),
                cb_w,
                cand.static_position.y,
            );
            (
                x,
                y,
                Rect { left: mx.start, right: mx.end, top: my.start, bottom: my.end },
                cs.overflow(),
                cs.contain(),
                finite_non_neg(cs.scrollbar_width()),
            )
        };
        let scrollbar_size = Size {
            width: if overflow.y == Overflow::Scroll { sw } else { 0.0 },
            height: if overflow.x == Overflow::Scroll { sw } else { 0.0 },
        };
        let child_overflow = finite_rect(c_out.scrollable_overflow_rect);
        solver.store.set_box_layout(
            child.0 as usize,
            &Layout {
                order: cand.order,
                location: Point { x, y },
                size,
                scrollable_overflow_rect: child_overflow,
                scrollbar_size,
                border: state.pending_border,
                padding: state.pending_pad,
                margin,
            },
        );
        let contrib = compute_scrollable_overflow_contribution(
            Point {
                x: finite_or_zero(x - state.container_border.left),
                y: finite_or_zero(y - state.container_border.top),
            },
            size,
            child_overflow,
            overflow,
            contain,
            state.container_is_scroll,
        );
        let mut nested = c_out.oof_candidates.take();
        if !nested.is_empty() {
            nested.translate(Point { x, y });
            for nc in nested {
                if resolves_here(&nc, state.is_root, state.cb_pos, state.cb_contain) {
                    debug_assert_eq!(solver.store.scratch.oof_list.len() as u32, state.end);
                    solver.store.scratch.oof_list.push(nc);
                    state.end += 1;
                    solver.store.scratch.note_oof_peak();
                } else {
                    state.in_flow_out.oof_candidates.push(nc);
                }
            }
        }
        state.in_flow_out.scrollable_overflow_rect =
            finite_rect(state.in_flow_out.scrollable_overflow_rect.union(contrib));
        state.cursor += 1;
    }
    solver.store.scratch.oof_list.truncate(state.base as usize);
    StepOutcome::Done(core::mem::take(&mut state.in_flow_out))
}

#[cfg(test)]
#[path = "oof_tests.rs"]
mod tests;
