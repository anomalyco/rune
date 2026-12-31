//! Iterative, concrete, scratch-backed CSS Flexbox solver.

mod align;
mod auto_height;
mod basis;
pub(crate) mod cull;
mod cull_cache;
mod fast_col;
mod fast_row;
mod flexible;
#[cfg(test)]
mod item_pack_fast_tests;
mod row_cross;
mod setup;

pub(crate) use cull::step_culled_column;
pub(crate) use fast_col::{FastColResumeState, step_fast_col};
pub(crate) use fast_row::{FastChild, FastRowResumeState, step_fast_row};
use setup::{
    compute_constants, determine_available_space, generate_anonymous_flex_items,
    item_known_dimension_definiteness,
};

use crate::geom::{AvailableSpace, MaybeMath, MaybeResolve, Point, Rect, ResolveOrZero, Size};
use crate::length::Dimension;
use crate::scratch::{FlexItem, FrameStacks, RectAxisExt, RectAxisSumExt, SizeAxisExt};
use crate::solver::aspect::{ContainerCtx, resolve_container_size_and_ratio};
use crate::solver::root::clear_hidden_subtree;
use crate::solver::{FramePhase, LayoutSolver, StepOutcome};
use crate::store::SlotMeta;
use crate::style::LayoutStyle;
use crate::types::{
    AlignContent, AlignItems, AlignItemsKeyword, Baselines, BoxGenerationMode, BoxSizing,
    Direction, FlexDirection, JustifyContent, LayoutInput, LayoutOutput, OofCandidates,
    OofPositioningArea, Overflow, RequestedAxis, RunMode, SizingMode,
};

/// Container box metrics resolved once in `enter_flex` and reused by `fast_col`, `fast_row`, and
/// `compute_constants` to avoid decoding padding, border, and min/max styles twice.
#[derive(Debug, Clone, Copy)]
pub(super) struct FlexBoxMetrics {
    pub(super) padding: Rect<f32>,
    pub(super) border: Rect<f32>,
    pub(super) pb_sum: Size<f32>,
    pub(super) adj: Size<f32>,
    pub(super) min_size: Size<Option<f32>>,
    pub(super) max_size: Size<Option<f32>>,
    pub(super) overflow: Point<Overflow>,
    pub(super) scrollbar_width: f32,
    pub(super) box_sizing: BoxSizing,
    pub(super) direction: Direction,
    pub(super) has_aspect_ratio: bool,
    pub(super) aspect_ratio: Option<f32>,
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn resolve_flex_box_metrics(
    st: &LayoutStyle,
    meta: SlotMeta,
    ctx: ContainerCtx,
    parent_size: Size<Option<f32>>,
) -> (FlexBoxMetrics, Size<Dimension>) {
    meta.debug_assert_style_flags(st);
    let overflow = st.overflow();
    if meta.is_simple_box() || st.is_inline_only() {
        let padding = if st.inline_padding_is_length() {
            st.inline_length_padding()
        } else {
            st.inline_padding().resolve_or_zero(parent_size.width)
        };
        let eff_size = if ctx.sizing_mode == SizingMode::InherentSize {
            st.inline_size()
        } else {
            Size::new(Dimension::AUTO, Dimension::AUTO)
        };
        let (min_size, max_size) = if st.inline_minmax_all_auto() {
            (Size::NONE, Size::NONE)
        } else {
            (
                st.inline_min_size().maybe_resolve(parent_size).maybe_add(Size::ZERO),
                st.inline_max_size().maybe_resolve(parent_size).maybe_add(Size::ZERO),
            )
        };
        return (
            FlexBoxMetrics {
                padding, border: Rect::ZERO, pb_sum: padding.sum_axes() + Size::ZERO,
                adj: Size::ZERO, min_size, max_size,
                overflow, scrollbar_width: 0.0, box_sizing: BoxSizing::BorderBox,
                direction: Direction::Ltr, has_aspect_ratio: false, aspect_ratio: None,
            },
            eff_size,
        );
    }
    let padding = st.padding().resolve_or_zero(parent_size.width);
    let raw_aspect = st.aspect_ratio();
    let (eff_size, aspect_ratio) = if ctx.sizing_mode == SizingMode::InherentSize {
        resolve_container_size_and_ratio(st, ctx)
    } else {
        (Size::new(Dimension::AUTO, Dimension::AUTO), raw_aspect.filter(|&r| r.is_finite() && r > 0.0))
    };
    let border = st.border().resolve_or_zero(parent_size.width);
    let pb_sum = padding.sum_axes() + border.sum_axes();
    let box_sizing = st.box_sizing();
    let adj = if box_sizing == BoxSizing::ContentBox { pb_sum } else { Size::ZERO };
    (
        FlexBoxMetrics {
            padding, border, pb_sum, adj,
            min_size: st.min_size().maybe_resolve(parent_size).maybe_apply_aspect_ratio(aspect_ratio).maybe_add(adj),
            max_size: st.max_size().maybe_resolve(parent_size).maybe_apply_aspect_ratio(aspect_ratio).maybe_add(adj),
            overflow, scrollbar_width: st.scrollbar_width(), box_sizing, direction: st.direction(),
            has_aspect_ratio: raw_aspect.is_some(), aspect_ratio,
        },
        eff_size,
    )
}

#[derive(Debug, Clone, Copy)]
pub(super) struct AlgoConstants {
    pub(super) dir: FlexDirection,
    pub(super) layout_direction: Direction,
    pub(super) is_row: bool,
    pub(super) is_column: bool,
    pub(super) is_wrap: bool,
    pub(super) is_wrap_reverse: bool,
    pub(super) min_size: Size<Option<f32>>,
    pub(super) max_size: Size<Option<f32>>,
    pub(super) border: Rect<f32>,
    pub(super) content_box_inset: Rect<f32>,
    pub(super) scrollbar_gutter: Point<f32>,
    pub(super) is_scroll_container: bool,
    pub(super) gap: Size<f32>,
    pub(super) align_items: AlignItems,
    pub(super) align_content: AlignContent,
    pub(super) justify_content: JustifyContent,
    pub(super) node_outer_size: Size<Option<f32>>,
    pub(super) node_inner_size: Size<Option<f32>>,
    pub(super) known_main_size_is_definite: bool,
    pub(super) has_definite_main_size: bool,
    pub(super) has_definite_cross_size: bool,
    pub(super) cross_axis_available_space_is_definite: bool,
    pub(super) container_size: Size<f32>,
    pub(super) inner_container_size: Size<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BaseWait {
    None,
    Basis,
    MinContent,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum HypCrossWait {
    None,
    Cross,
    ReMeasureMain,
    ReMeasureMin(f32),
}

#[derive(Debug, Clone)]
enum FlexStep {
    Base {
        i: u32,
        wait: BaseWait,
        main_avail: AvailableSpace,
        raw_flex_basis: f32,
        flex_basis_is_definite: bool,
        measured_avail: Option<AvailableSpace>,
    },
    ContainerMain {
        li: u32,
        i: u32,
        main_size: f32,
        waiting: bool,
        pending_cross_known: Option<f32>,
    },
    ResolveFlex {
        li: u32,
        unfrozen_base: u32,
        unfrozen_end: u32,
        u: u32,
        total_violation: f32,
        used_flex_factor: f32,
        growing: bool,
        shrinking: bool,
        initial_free_space: f32,
        total_main_gap: f32,
        waiting: bool,
        line_init: bool,
    },
    HypCross {
        li: u32,
        i: u32,
        wait: HypCrossWait,
        any_main_changed: bool,
    },
    StretchRemeasure {
        i: u32,
        line_cross: f32,
        wait: HypCrossWait,
        any_main_changed: bool,
    },
    Baselines {
        li: u32,
        i: u32,
        waiting: bool,
        line_checked: bool,
    },
    FinalPass {
        line_step: u32,
        item_k: u32,
        total_offset_main: f32,
        total_offset_cross: f32,
        overflow_rect: Rect<f32>,
        waiting: bool,
        line_started: bool,
    },
}

/// Heap-stacked iterative state for an active Flexbox container frame.
#[derive(Debug, Clone)]
pub(crate) struct FlexResumeState {
    pub(super) node: crate::store::SlotId,
    pub(super) input: LayoutInput,
    pub(super) constants: AlgoConstants,
    pub(super) available_space: Size<AvailableSpace>,
    pub(super) in_whole_rows_col: bool,
    pub(super) cross_remeasured: bool,
    pub(super) item_base: u32,
    pub(super) item_end: u32,
    pub(super) line_base: u32,
    pub(super) line_end: u32,
    step: FlexStep,
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) const fn resolve_normal_alignment(alignment: AlignItems) -> AlignItems {
    match alignment.keyword {
        AlignItemsKeyword::Normal => AlignItems::STRETCH,
        _ => alignment,
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(super) fn measure_input(
    known_dimensions: Size<Option<f32>>,
    parent_size: Size<Option<f32>>,
    available_space: Size<AvailableSpace>,
    sizing_mode: SizingMode,
    axis: RequestedAxis,
) -> LayoutInput {
    LayoutInput {
        known_dimensions,
        known_dimensions_are_definite: Size { width: true, height: true },
        parent_size,
        available_space,
        sizing_mode,
        axis,
        run_mode: RunMode::ComputeSize,
        vertical_margins_are_collapsible: crate::geom::Line::FALSE,
    }
}

pub(crate) fn enter_flex(
    solver: &mut LayoutSolver<'_, '_>,
    frames: &mut FrameStacks,
    node: crate::store::SlotId,
    inputs: LayoutInput,
    ctx: ContainerCtx,
) -> (Option<FramePhase>, StepOutcome) {
    let idx = node.0 as usize;
    let st = &solver.store.styles[idx];
    let (metrics, eff_size) = resolve_flex_box_metrics(st, solver.store.meta[idx], ctx, inputs.parent_size);
    let whole_col = st.whole_rows_column();
    let clamped_style = if inputs.sizing_mode == SizingMode::InherentSize {
        eff_size
            .maybe_resolve(inputs.parent_size)
            .maybe_apply_aspect_ratio(metrics.aspect_ratio)
            .maybe_add(metrics.adj)
            .maybe_clamp(metrics.min_size, metrics.max_size)
    } else {
        Size::NONE
    };
    let mm_def = metrics.min_size.zip_map(metrics.max_size, |a, b| match (a, b) {
        (Some(a), Some(b)) if b <= a => Some(a),
        _ => None,
    });
    let mut styled_known =
        inputs.known_dimensions.or(mm_def.or(clamped_style).maybe_max(metrics.pb_sum));
    if inputs.run_mode == RunMode::ComputeSize {
        let overflow = metrics.overflow;
        // Only `Overflow::Scroll` axes collapse on `MinContent` probes (`Overflow` has no `Auto`
        // variant here); `Overflow::Hidden` and `Clip` keep their intrinsic `min-content` size,
        // while zero automatic minimum size stays handled by `overflow_auto_min`.
        let scroll_min_x = styled_known.width.is_none()
            && inputs.available_space.width == AvailableSpace::MinContent
            && overflow.x == Overflow::Scroll;
        let scroll_min_y = styled_known.height.is_none()
            && inputs.available_space.height == AvailableSpace::MinContent
            && overflow.y == Overflow::Scroll;
        if scroll_min_x || scroll_min_y {
            let sw = if metrics.scrollbar_width.is_finite() {
                metrics.scrollbar_width.max(0.0)
            } else {
                0.0
            };
            if scroll_min_x {
                let gutter_x = if overflow.y == Overflow::Scroll { sw } else { 0.0 };
                styled_known.width = Some(
                    (metrics.pb_sum.width + gutter_x)
                        .maybe_clamp(metrics.min_size.width, metrics.max_size.width)
                        .max(metrics.pb_sum.width),
                );
            }
            if scroll_min_y {
                let gutter_y = if overflow.x == Overflow::Scroll { sw } else { 0.0 };
                styled_known.height = Some(
                    (metrics.pb_sum.height + gutter_y)
                        .maybe_clamp(metrics.min_size.height, metrics.max_size.height)
                        .max(metrics.pb_sum.height),
                );
            }
        }
        if let Size { width: Some(w), height: Some(h) } = styled_known {
            return (None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: w, height: h })));
        }
        if inputs.axis == RequestedAxis::Horizontal && let Some(w) = styled_known.width {
            return (None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: w, height: 0.0 })));
        }
        if inputs.axis == RequestedAxis::Vertical && let Some(h) = styled_known.height {
            return (None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: 0.0, height: h })));
        }
    }
    let kd_def = inputs.known_dimensions_are_definite.zip_map(inputs.known_dimensions, |d, k| d || k.is_none());
    let eff_inputs = LayoutInput {
        known_dimensions: styled_known,
        known_dimensions_are_definite: kd_def,
        ..inputs
    };

    let mut is_cull_target = false;
    if !solver.store.scroll_cull_targets.is_empty() && solver.store.scratch.baseline_probe_depth == 0 {
        if inputs.run_mode == RunMode::PerformLayout && let Some(vp_h) = styled_known.height {
            cull::note_viewport_height(
                &mut solver.store.scroll_cull_targets,
                node,
                vp_h,
                metrics.padding.top + metrics.border.top,
            );
        }
        if let Some(tidx) = solver.store.scroll_cull_targets.iter().position(|t| t.list_slot == node) {
            is_cull_target = true;
            if let Some((cull_st, oc)) = cull::try_enter_culled_column(solver, node, eff_inputs, tidx, whole_col) {
                return match (cull_st, oc) {
                    (None, done @ StepOutcome::Done(_)) => (None, done),
                    (Some(cs), push @ StepOutcome::PushChild { .. }) => (Some(frames.push_cull(cs)), push),
                    _ => unreachable!(),
                };
            }
        }
    }

    if !is_cull_target {
        match solver.store.styles[idx].flex_direction() {
            FlexDirection::Row => {
                if let Some(res) = fast_row::try_enter_fast_row(solver, frames, node, eff_inputs, &metrics) {
                    return res;
                }
            }
            FlexDirection::Column => {
                if let Some(res) = fast_col::try_enter_fast_col(solver, frames, node, eff_inputs, &metrics, whole_col) {
                    return res;
                }
            }
            _ => {}
        }
    }

    let constants = compute_constants(&solver.store.styles[idx], &metrics, styled_known, kd_def, inputs.available_space);
    let item_base = solver.store.scratch.flex_items.len() as u32;
    let line_base = solver.store.scratch.flex_lines.len() as u32;
    generate_anonymous_flex_items(solver, node, ctx, &constants, whole_col);
    let item_end = solver.store.scratch.flex_items.len() as u32;
    let available_space = determine_available_space(styled_known, inputs.available_space, &constants);

    let mut state = FlexResumeState {
        node,
        input: eff_inputs,
        constants,
        available_space,
        in_whole_rows_col: whole_col,
        cross_remeasured: false,
        item_base,
        item_end,
        line_base,
        line_end: line_base,
        step: FlexStep::Base {
            i: item_base,
            wait: BaseWait::None,
            main_avail: AvailableSpace::MaxContent,
            raw_flex_basis: 0.0,
            flex_basis_is_definite: false,
            measured_avail: None,
        },
    };
    match step_flex(solver, &mut state, None) {
        StepOutcome::Done(out) => (None, StepOutcome::Done(out)),
        push @ (StepOutcome::PushChild { .. } | StepOutcome::PushUncachedChild { .. }) => (Some(frames.push_flex(state)), push),
    }
}

pub(crate) fn step_flex(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FlexResumeState,
    mut child_out: Option<LayoutOutput>,
) -> StepOutcome {
    loop {
        match &mut s.step {
            FlexStep::Base { .. } => {
                if let Some(push) = basis::step_flex_base_size(solver, s, &mut child_out) {
                    return push;
                }
                basis::collect_flex_lines(
                    &s.constants,
                    s.available_space,
                    &mut solver.store.scratch,
                    s.item_base as usize,
                    s.item_end as usize,
                );
                s.line_end = solver.store.scratch.flex_lines.len() as u32;
                if let Some(inner_main) = s.constants.node_inner_size.main_axis(s.constants.dir) {
                    let outer = inner_main + s.constants.content_box_inset.main_axis_sum(s.constants.dir);
                    s.constants.inner_container_size.set_main_axis(s.constants.dir, inner_main);
                    s.constants.container_size.set_main_axis(s.constants.dir, outer);
                    if let Some(early) = maybe_return_main_only(solver, s) {
                        return early;
                    }
                    s.step = start_resolve_flex(solver, s.line_base);
                } else if basis::try_resolve_container_main_sync(solver, s) {
                    finish_container_main_size(solver, s);
                    if let Some(early) = maybe_return_main_only(solver, s) {
                        return early;
                    }
                    s.step = start_resolve_flex(solver, s.line_base);
                } else {
                    let first_i = if s.line_base < s.line_end {
                        solver.store.scratch.flex_lines[s.line_base as usize].start
                    } else {
                        0
                    };
                    s.step = FlexStep::ContainerMain {
                        li: s.line_base,
                        i: first_i,
                        main_size: 0.0,
                        waiting: false,
                        pending_cross_known: None,
                    };
                }
            }
            FlexStep::ContainerMain { .. } => {
                if let Some(push) = basis::step_container_main_size(solver, s, &mut child_out) {
                    return push;
                }
                finish_container_main_size(solver, s);
                if let Some(early) = maybe_return_main_only(solver, s) {
                    return early;
                }
                s.step = start_resolve_flex(solver, s.line_base);
            }
            FlexStep::ResolveFlex { .. } => {
                if let Some(push) = flexible::step_resolve_flexible_lengths(solver, s, &mut child_out) {
                    return push;
                }
                let first_i = if s.line_base < s.line_end {
                    solver.store.scratch.flex_lines[s.line_base as usize].start
                } else {
                    0
                };
                s.step = FlexStep::HypCross {
                    li: s.line_base,
                    i: first_i,
                    wait: HypCrossWait::None,
                    any_main_changed: false,
                };
            }
            FlexStep::HypCross { .. } => {
                if let Some(push) = flexible::step_hypothetical_cross_size(solver, s, &mut child_out) {
                    return push;
                }
                let any_main_changed = match &s.step {
                    FlexStep::HypCross { any_main_changed, .. } => *any_main_changed,
                    _ => unreachable!(),
                };
                let want_main = !(s.input.run_mode == RunMode::ComputeSize
                    && s.input.axis == RequestedAxis::Horizontal);
                if want_main && flexible::needs_stretch_remeasure_check(solver.store, s) {
                    let line_cross = flexible::single_line_column_cross(solver.store, s);
                    s.step = FlexStep::StretchRemeasure {
                        i: s.item_base,
                        line_cross,
                        wait: HypCrossWait::None,
                        any_main_changed,
                    };
                } else if let Some(early) = finish_hyp_cross(solver, s, any_main_changed) {
                    return early;
                }
            }
            FlexStep::StretchRemeasure { .. } => {
                if let Some(push) = flexible::step_stretch_remeasure(solver, s, &mut child_out) {
                    return push;
                }
                let any_main_changed = match &s.step {
                    FlexStep::StretchRemeasure { any_main_changed, .. } => *any_main_changed,
                    _ => unreachable!(),
                };
                if let Some(early) = finish_hyp_cross(solver, s, any_main_changed) {
                    return early;
                }
            }
            FlexStep::Baselines { .. } => {
                if let Some(push) = align::step_children_baselines(solver, s, &mut child_out) {
                    return push;
                }
                let (lb, le) = (s.line_base as usize, s.line_end as usize);
                // Leave column horizontal `ContentSize` probes unclamped so `HypCross` clamps once
                // and detects narrowing without losing main-axis or row cross-height clamping.
                if s.constants.is_column
                    && s.input.run_mode == RunMode::ComputeSize
                    && s.input.sizing_mode == SizingMode::ContentSize
                    && s.input.axis == RequestedAxis::Horizontal
                {
                    s.constants.min_size = Size::NONE;
                    s.constants.max_size = Size::NONE;
                }
                let total_line_cross = {
                    let sc = &mut solver.store.scratch;
                    let (items, lines) = (&mut sc.flex_items, &mut sc.flex_lines[lb..le]);
                    align::calculate_cross_size(items, lines, s.input.known_dimensions, &s.constants);
                    align::handle_align_content_stretch(lines, s.input.known_dimensions, &s.constants);
                    align::determine_used_cross_size(items, lines, &s.constants);
                    align::distribute_remaining_free_space(items, lines, &s.constants);
                    align::resolve_cross_axis_auto_margins(items, lines, &s.constants);
                    align::determine_container_cross_size(lines, s.input.known_dimensions, &mut s.constants)
                };
                if s.input.run_mode == RunMode::ComputeSize {
                    let size = s.constants.container_size;
                    cleanup_scratch(solver, s);
                    return StepOutcome::Done(LayoutOutput::from_outer_size(size));
                }
                align::align_flex_lines_per_align_content(
                    &mut solver.store.scratch.flex_lines[lb..le],
                    &s.constants,
                    total_line_cross,
                );
                let dir = s.constants.dir;
                let init_cross = if s.constants.is_column && s.constants.layout_direction.is_rtl() {
                    s.constants.container_size.width - s.constants.content_box_inset.cross_end(dir)
                } else {
                    s.constants.content_box_inset.cross_start(dir)
                };
                s.step = FlexStep::FinalPass {
                    line_step: 0,
                    item_k: 0,
                    total_offset_main: 0.0,
                    total_offset_cross: init_cross,
                    overflow_rect: Rect::ZERO,
                    waiting: false,
                    line_started: false,
                };
            }
            FlexStep::FinalPass { .. } => {
                if let Some(push) = align::step_final_layout_pass(solver, s, &mut child_out) {
                    return push;
                }
                let overflow_rect = match &s.step {
                    FlexStep::FinalPass { overflow_rect, .. } => *overflow_rect,
                    _ => unreachable!(),
                };
                return finish_flex(solver, s, overflow_rect);
            }
        }
    }
}

#[inline]
fn start_resolve_flex(solver: &LayoutSolver<'_, '_>, line_base: u32) -> FlexStep {
    FlexStep::ResolveFlex {
        li: line_base,
        unfrozen_base: solver.store.scratch.flex_unfrozen.len() as u32,
        unfrozen_end: 0,
        u: 0,
        total_violation: 0.0,
        used_flex_factor: 0.0,
        growing: false,
        shrinking: false,
        initial_free_space: 0.0,
        total_main_gap: 0.0,
        waiting: false,
        line_init: false,
    }
}

#[inline]
fn finish_container_main_size(solver: &LayoutSolver<'_, '_>, s: &mut FlexResumeState) {
    let dir = s.constants.dir;
    let inner_main = s.constants.inner_container_size.main_axis(dir);
    s.constants.node_inner_size.set_main_axis(dir, Some(inner_main));
    s.constants.node_outer_size.set_main_axis(dir, Some(s.constants.container_size.main_axis(dir)));
    let new_gap = solver.store.styles[s.node.0 as usize]
        .gap()
        .main_axis(dir)
        .maybe_resolve(inner_main)
        .unwrap_or(0.0);
    s.constants.gap.set_main_axis(dir, new_gap);
}

#[inline]
fn maybe_return_main_only(solver: &mut LayoutSolver<'_, '_>, s: &FlexResumeState) -> Option<StepOutcome> {
    if s.input.run_mode != RunMode::ComputeSize {
        return None;
    }
    let main_req = match s.input.axis {
        RequestedAxis::Horizontal => s.constants.is_row,
        RequestedAxis::Vertical => s.constants.is_column,
        RequestedAxis::Both => false,
    };
    if !main_req {
        return None;
    }
    if !s.cross_remeasured
        && s.constants.is_column
        && !s.constants.is_wrap
        && (solver.store.scratch.flex_items[s.item_base as usize..s.item_end as usize]
            .iter()
            .any(|it| flexible::can_remeasure_clamped_cross(&s.constants, it))
            || flexible::needs_stretch_remeasure_check(solver.store, s))
    {
        return None;
    }
    let size = Size::ZERO.with_main_axis(s.constants.dir, s.constants.container_size.main_axis(s.constants.dir));
    cleanup_scratch(solver, s);
    Some(StepOutcome::Done(LayoutOutput::from_outer_size(size)))
}

#[inline]
fn finish_hyp_cross(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FlexResumeState,
    any_main_changed: bool,
) -> Option<StepOutcome> {
    if !s.cross_remeasured && any_main_changed {
        s.cross_remeasured = true;
        if s.input.known_dimensions.main_axis(s.constants.dir).is_none() {
            basis::recompute_container_main_after_remeasure(solver, s);
            finish_container_main_size(solver, s);
        }
        if let Some(early) = maybe_return_main_only(solver, s) {
            return Some(early);
        }
        for it in &mut solver.store.scratch.flex_items[s.item_base as usize..s.item_end as usize] {
            it.set_frozen(false);
        }
        s.step = start_resolve_flex(solver, s.line_base);
    } else {
        s.cross_remeasured = true;
        if let Some(early) = maybe_return_main_only(solver, s) {
            return Some(early);
        }
        s.step = FlexStep::Baselines { li: s.line_base, i: 0, waiting: false, line_checked: false };
    }
    None
}

#[inline]
fn cleanup_scratch(solver: &mut LayoutSolver<'_, '_>, s: &FlexResumeState) {
    solver.store.scratch.note_flex_peaks();
    solver.store.scratch.flex_items.truncate(s.item_base as usize);
    solver.store.scratch.flex_lines.truncate(s.line_base as usize);
}

fn finish_flex(
    solver: &mut LayoutSolver<'_, '_>,
    s: &FlexResumeState,
    mut overflow_rect: Rect<f32>,
) -> StepOutcome {
    let c = &s.constants;
    let is_rtl = c.layout_direction.is_rtl();
    if c.is_scroll_container {
        overflow_rect.right += if is_rtl {
            c.content_box_inset.left - c.border.left - c.scrollbar_gutter.x
        } else {
            c.content_box_inset.right - c.border.right - c.scrollbar_gutter.x
        };
        overflow_rect.bottom += c.content_box_inset.bottom - c.border.bottom - c.scrollbar_gutter.y;
    }
    let first_line = {
        let lines = &solver.store.scratch.flex_lines[s.line_base as usize..s.line_end as usize];
        if c.is_wrap_reverse { lines.last().copied() } else { lines.first().copied() }
    };
    let first_baseline = first_line.and_then(|line| {
        let items = &solver.store.scratch.flex_items[line.start as usize..line.end as usize];
        if c.is_column {
            let item = if c.dir.is_reverse() { items.last() } else { items.first() };
            item.map(|it| it.baseline)
        } else {
            items
                .iter()
                .find(|it| it.participates_in_baseline_alignment(c.dir))
                .or_else(|| items.first())
                .map(|it| it.baseline)
        }
    });

    let mut candidates = OofCandidates::new();
    align::collect_oof_candidates(solver, s.node, c, s.item_base as usize, s.item_end as usize, &mut candidates);

    let m = solver.store.meta[s.node.0 as usize];
    let c_start = m.child_start as usize;
    let c_len = m.child_len() as usize;
    for order in 0..c_len {
        let child = crate::store::SlotId(solver.store.curr_children[c_start + order]);
        if solver.store.styles[child.0 as usize].box_generation_mode() == BoxGenerationMode::None {
            clear_hidden_subtree(solver.store, child);
        }
    }

    let abs_inset = c.border
        + Rect {
            left: if is_rtl { c.scrollbar_gutter.x } else { 0.0 },
            right: if is_rtl { 0.0 } else { c.scrollbar_gutter.x },
            top: 0.0,
            bottom: c.scrollbar_gutter.y,
        };
    let mut out = LayoutOutput::from_sizes_and_baselines(
        c.container_size,
        overflow_rect,
        Baselines::from_first(first_baseline),
    );
    out.oof_candidates = candidates;
    out.oof_positioning_area = Some(OofPositioningArea {
        size: c.container_size - abs_inset.sum_axes(),
        offset: Point { x: abs_inset.left, y: abs_inset.top },
    });
    cleanup_scratch(solver, s);
    StepOutcome::Done(out)
}

/// Sorts `(key, original_index)` pairs via one shared, non-generic `ipnsort` instantiation so
/// `rune-layout` stays zero-dependency without duplicating `driftsort`/`ipnsort` per item type.
#[inline(never)]
pub(crate) fn sort_u64_u32_pairs(slice: &mut [(u64, u32)]) {
    slice.sort_unstable();
}

/// Reorders `items` in place according to `(key, original_index)` pairs using one shared,
/// non-generic `ipnsort` instantiation (keeps `rune-layout` zero-dependency and avoids
/// monomorphizing `driftsort` or `ipnsort` over the full `FlexItem` struct).
#[inline(never)]
pub(super) fn sort_flex_items_by_keys(items: &mut [FlexItem], keys: &mut [(u64, u32)]) {
    debug_assert_eq!(items.len(), keys.len());
    assert!(items.len() < u32::MAX as usize);
    sort_u64_u32_pairs(keys);
    for start in 0..keys.len() {
        if keys[start].1 == u32::MAX {
            continue;
        }
        let mut cur = start;
        loop {
            let src = keys[cur].1 as usize;
            keys[cur].1 = u32::MAX;
            if src == start {
                break;
            }
            items.swap(cur, src);
            cur = src;
        }
    }
}

#[cfg(test)]
mod baseline_probe_tests;
