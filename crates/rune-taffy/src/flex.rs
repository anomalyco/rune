//! Zero-allocation scratch-backed CSS Flexbox solver matching Taffy 0.15.0 bit-for-bit.
//!
//! Uses stack-indexed slices of [`crate::scratch::SolverScratch`] (`flex_items`, `flex_lines`,
//! `flex_unfrozen`) so nested containers and warm resizes perform zero heap allocations.

#![forbid(unsafe_code)]

mod align;
pub(crate) mod cull;
mod fast_line;
#[cfg(test)]
mod fast_line_edge_tests;
#[cfg(test)]
mod fast_line_tests;
mod sizing;

use align::{
    align_flex_lines_per_align_content, calculate_children_base_lines, calculate_cross_size,
    collect_oof_candidates, determine_container_cross_size, determine_used_cross_size,
    distribute_remaining_free_space, final_layout_pass, handle_align_content_stretch,
    resolve_cross_axis_auto_margins,
};
use sizing::{
    collect_flex_lines, determine_container_main_size, determine_flex_base_size,
    determine_hypothetical_cross_size, resolve_flexible_lengths,
};

use taffy::geometry::{AbsoluteAxis, Line, Point, Rect, Size};
use taffy::style::{
    AlignContent, AlignContentKeyword, AlignItems, AlignItemsKeyword, AlignSelf, AvailableSpace,
    BoxGenerationMode, BoxSizing, CoreStyle, Direction, FlexDirection, FlexboxContainerStyle,
    FlexboxItemStyle, JustifyContent, LengthPercentageAuto, Overflow, Position,
};
use taffy::style_helpers::TaffyMaxContent;
use taffy::tree::{
    Baselines, Layout, LayoutFlexboxContainer, LayoutInput, LayoutOutput, LayoutPartialTree,
    NodeId, OofCandidates, OofPositioningArea, RequestedAxis, RunMode, SizingMode,
    TraversePartialTree,
};
use taffy::util::{MaybeMath, MaybeResolve, ResolveOrZero};

use crate::scratch::{
    FlexItem, RectAxisExt, RectAxisSumExt, SizeAxisExt, dir_is_column, dir_is_reverse,
    dir_is_row, no_calc, wrap_is_multi_line, wrap_is_reverse,
};
use crate::style::CompactStyle;
use crate::view::LayoutStoreView;

struct AlgoConstants {
    dir: FlexDirection,
    layout_direction: Direction,
    is_row: bool,
    is_column: bool,
    is_wrap: bool,
    is_wrap_reverse: bool,
    min_size: Size<Option<f32>>,
    max_size: Size<Option<f32>>,
    border: Rect<f32>,
    content_box_inset: Rect<f32>,
    scrollbar_gutter: Point<f32>,
    is_scroll_container: bool,
    gap: Size<f32>,
    align_items: AlignItems,
    align_content: AlignContent,
    justify_content: JustifyContent,
    node_outer_size: Size<Option<f32>>,
    node_inner_size: Size<Option<f32>>,
    known_main_size_is_definite: bool,
    has_definite_main_size: bool,
    has_definite_cross_size: bool,
    cross_axis_available_space_is_definite: bool,
    container_size: Size<f32>,
    inner_container_size: Size<f32>,
}

#[inline(always)]
fn resolve_normal_alignment(alignment: AlignItems) -> AlignItems {
    match alignment.keyword {
        AlignItemsKeyword::Normal => AlignItems::STRETCH,
        _ => alignment,
    }
}

#[inline(always)]
fn measure_child_size<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    known_dimensions: Size<Option<f32>>,
    parent_size: Size<Option<f32>>,
    available_space: Size<AvailableSpace>,
    sizing_mode: SizingMode,
    axis: AbsoluteAxis,
) -> f32
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    view.compute_child_layout(
        node,
        LayoutInput {
            known_dimensions,
            known_dimensions_are_definite: Size { width: true, height: true },
            parent_size,
            available_space,
            sizing_mode,
            axis: axis.into(),
            run_mode: RunMode::ComputeSize,
            vertical_margins_are_collapsible: Line::FALSE,
        },
    )
    .size
    .get_abs(axis)
}

/// Computes Flexbox layout for `node` using `view.store.scratch` with zero per-container heap
/// allocations once scratch capacity is warm.
pub(crate) fn compute_flexbox_layout<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    inputs: LayoutInput,
) -> LayoutOutput
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let LayoutInput { known_dimensions, parent_size, run_mode, .. } = inputs;
    let style = view.get_flexbox_container_style(node);
    let contain = style.contain();
    let aspect_ratio = style.aspect_ratio();
    let padding = style.padding().resolve_or_zero(parent_size.width, no_calc);
    let border = style.border().resolve_or_zero(parent_size.width, no_calc);
    let padding_border_sum = padding.sum_axes() + border.sum_axes();
    let box_sizing_adjustment =
        if style.box_sizing() == BoxSizing::ContentBox { padding_border_sum } else { Size::ZERO };

    let min_size = style
        .min_size()
        .maybe_resolve(parent_size, no_calc)
        .maybe_apply_aspect_ratio(aspect_ratio)
        .maybe_add(box_sizing_adjustment);
    let max_size = style
        .max_size()
        .maybe_resolve(parent_size, no_calc)
        .maybe_apply_aspect_ratio(aspect_ratio)
        .maybe_add(box_sizing_adjustment);
    let clamped_style_size = if inputs.sizing_mode == SizingMode::InherentSize {
        style
            .size()
            .maybe_resolve(parent_size, no_calc)
            .maybe_apply_aspect_ratio(aspect_ratio)
            .maybe_add(box_sizing_adjustment)
            .maybe_clamp(min_size, max_size)
    } else {
        Size::NONE
    };

    let min_max_definite_size = min_size.zip_map(max_size, |min, max| match (min, max) {
        (Some(min), Some(max)) if max <= min => Some(min),
        _ => None,
    });
    let styled_based_known_dimensions =
        known_dimensions.or(min_max_definite_size.or(clamped_style_size).maybe_max(padding_border_sum));

    if run_mode == RunMode::ComputeSize {
        if let Size { width: Some(width), height: Some(height) } = styled_based_known_dimensions {
            return LayoutOutput::from_outer_size(Size { width, height });
        }
        if inputs.axis == RequestedAxis::Horizontal
            && let Some(width) = styled_based_known_dimensions.width
        {
            return LayoutOutput::from_outer_size(Size { width, height: 0.0 });
        }
    }

    let known_dimensions_are_definite = inputs
        .known_dimensions_are_definite
        .zip_map(known_dimensions, |is_def, known| is_def || known.is_none());

    let mut is_scroll_cull_target = false;
    if !view.store.scroll_cull_targets.is_empty() {
        if run_mode == RunMode::PerformLayout
            && let Some(vp_h) = styled_based_known_dimensions.height
        {
            cull::note_viewport_height(
                &mut view.store.scroll_cull_targets,
                node,
                vp_h,
                padding.top + border.top,
            );
        }
        let node_slot = crate::store::SlotId::from_taffy(node);
        if let Some(target_idx) = view
            .store
            .scroll_cull_targets
            .iter()
            .position(|t| t.list_slot == node_slot)
        {
            is_scroll_cull_target = true;
            if let Some(mut output) = cull::try_compute_culled_column_layout(
                view,
                node,
                LayoutInput {
                    known_dimensions: styled_based_known_dimensions,
                    known_dimensions_are_definite,
                    ..inputs
                },
                target_idx,
            ) {
                if contain.suppresses_baseline() {
                    output.baselines = Baselines::NONE;
                }
                return output;
            }
        }
    }

    if !is_scroll_cull_target
        && let Some(mut output) = fast_line::try_compute_fast_single_line_layout(
            view,
            node,
            LayoutInput {
                known_dimensions: styled_based_known_dimensions,
                known_dimensions_are_definite,
                ..inputs
            },
        )
    {
        if contain.suppresses_baseline() {
            output.baselines = Baselines::NONE;
        }
        return output;
    }

    let item_base = view.store.scratch.flex_items.len();
    let line_base = view.store.scratch.flex_lines.len();
    let mut output = compute_preliminary(
        view,
        node,
        LayoutInput {
            known_dimensions: styled_based_known_dimensions,
            known_dimensions_are_definite,
            ..inputs
        },
        item_base,
        line_base,
    );
    view.store.scratch.note_flex_peaks();
    view.store.scratch.flex_items.truncate(item_base);
    view.store.scratch.flex_lines.truncate(line_base);

    if contain.suppresses_baseline() {
        output.baselines = Baselines::NONE;
    }
    output
}

fn compute_preliminary<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    inputs: LayoutInput,
    item_base: usize,
    line_base: usize,
) -> LayoutOutput
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let LayoutInput { known_dimensions, parent_size, available_space, run_mode, .. } = inputs;
    let mut constants = compute_constants(
        view.get_flexbox_container_style(node),
        known_dimensions,
        inputs.known_dimensions_are_definite,
        parent_size,
        available_space,
    );

    generate_anonymous_flex_items(view, node, &constants);
    let item_end = view.store.scratch.flex_items.len();

    let available_space = determine_available_space(known_dimensions, available_space, &constants);
    determine_flex_base_size(view, &constants, available_space, item_base, item_end);
    collect_flex_lines(&constants, available_space, &mut view.store.scratch, item_base, item_end);
    let line_end = view.store.scratch.flex_lines.len();

    if let Some(inner_main_size) = constants.node_inner_size.main_axis(constants.dir) {
        let outer_main_size = inner_main_size + constants.content_box_inset.main_axis_sum(constants.dir);
        constants.inner_container_size.set_main_axis(constants.dir, inner_main_size);
        constants.container_size.set_main_axis(constants.dir, outer_main_size);
    } else {
        determine_container_main_size(view, available_space, line_base, line_end, &mut constants);
        constants.node_inner_size.set_main_axis(constants.dir, Some(constants.inner_container_size.main_axis(constants.dir)));
        constants.node_outer_size.set_main_axis(constants.dir, Some(constants.container_size.main_axis(constants.dir)));
        let style = view.get_flexbox_container_style(node);
        let inner_main = constants.inner_container_size.main_axis(constants.dir);
        let new_gap = style.gap().main_axis(constants.dir).maybe_resolve(inner_main, no_calc).unwrap_or(0.0);
        constants.gap.set_main_axis(constants.dir, new_gap);
    }

    if run_mode == RunMode::ComputeSize {
        let main_is_requested = match inputs.axis {
            RequestedAxis::Horizontal => constants.is_row,
            RequestedAxis::Vertical => constants.is_column,
            RequestedAxis::Both => false,
        };
        if main_is_requested {
            let size = Size::ZERO.with_main_axis(constants.dir, constants.container_size.main_axis(constants.dir));
            return LayoutOutput::from_outer_size(size);
        }
    }

    for li in line_base..line_end {
        let (s, e) = {
            let line = view.store.scratch.flex_lines[li];
            (line.start as usize, line.end as usize)
        };
        resolve_flexible_lengths(view, s, e, &constants, available_space);
    }

    determine_hypothetical_cross_size(view, line_base, line_end, &constants, available_space);
    calculate_children_base_lines(view, known_dimensions, available_space, line_base, line_end, &constants);

    {
        let scratch = &mut view.store.scratch;
        let (items, lines) = (&mut scratch.flex_items, &mut scratch.flex_lines[line_base..line_end]);
        calculate_cross_size(items, lines, known_dimensions, &constants);
        handle_align_content_stretch(lines, known_dimensions, &constants);
    }

    determine_used_cross_size(view, line_base, line_end, &constants);

    let total_line_cross_size = {
        let scratch = &mut view.store.scratch;
        let (items, lines) = (&mut scratch.flex_items, &mut scratch.flex_lines[line_base..line_end]);
        distribute_remaining_free_space(items, lines, &constants);
        resolve_cross_axis_auto_margins(items, lines, &constants);
        determine_container_cross_size(lines, known_dimensions, &mut constants)
    };

    if run_mode == RunMode::ComputeSize {
        return LayoutOutput::from_outer_size(constants.container_size);
    }

    align_flex_lines_per_align_content(&mut view.store.scratch.flex_lines[line_base..line_end], &constants, total_line_cross_size);
    let inflow_overflow_rect = final_layout_pass(view, line_base, line_end, &constants);

    let mut candidates = OofCandidates::new();
    collect_oof_candidates(view, node, &constants, item_base, item_end, &mut candidates);

    let abs_inset = constants.border
        + Rect {
            left: if constants.layout_direction.is_rtl() { constants.scrollbar_gutter.x } else { 0.0 },
            right: if constants.layout_direction.is_rtl() { 0.0 } else { constants.scrollbar_gutter.x },
            top: 0.0,
            bottom: constants.scrollbar_gutter.y,
        };
    let abs_area = constants.container_size - abs_inset.sum_axes();
    let abs_offset = Point { x: abs_inset.left, y: abs_inset.top };

    let child_len = view.child_count(node);
    for order in 0..child_len {
        let child = view.get_child_id(node, order);
        if view.get_flexbox_child_style(child).box_generation_mode() == BoxGenerationMode::None {
            view.set_unrounded_layout(child, &Layout::with_order(order as u32));
            view.compute_child_layout(
                child,
                LayoutInput {
                    known_dimensions: Size::NONE,
                    known_dimensions_are_definite: Size { width: true, height: true },
                    parent_size: Size::NONE,
                    available_space: Size::MAX_CONTENT,
                    sizing_mode: SizingMode::ContentSize,
                    axis: RequestedAxis::Both,
                    run_mode: RunMode::PerformLayout,
                    vertical_margins_are_collapsible: Line::FALSE,
                },
            );
        }
    }

    let first_line = {
        let lines = &view.store.scratch.flex_lines[line_base..line_end];
        if constants.is_wrap_reverse { lines.last().copied() } else { lines.first().copied() }
    };
    let first_vertical_baseline = first_line.and_then(|line| {
        let line_items = &view.store.scratch.flex_items[line.start as usize..line.end as usize];
        if constants.is_column {
            let item = if dir_is_reverse(constants.dir) { line_items.last() } else { line_items.first() };
            item.map(|child| child.baseline)
        } else {
            line_items
                .iter()
                .find(|item| item.participates_in_baseline_alignment(constants.dir))
                .or_else(|| line_items.first())
                .map(|child| child.baseline)
        }
    });

    let mut output = LayoutOutput::from_sizes_and_baselines(
        constants.container_size,
        inflow_overflow_rect,
        Baselines::from_first(first_vertical_baseline),
    );
    output.oof_candidates = candidates;
    output.oof_positioning_area = Some(OofPositioningArea { size: abs_area, offset: abs_offset });
    output
}

#[inline]
fn compute_constants(
    style: impl FlexboxContainerStyle,
    known_dimensions: Size<Option<f32>>,
    known_dimensions_are_definite: Size<bool>,
    parent_size: Size<Option<f32>>,
    available_space: Size<AvailableSpace>,
) -> AlgoConstants {
    let dir = style.flex_direction();
    let is_row = dir_is_row(dir);
    let is_column = dir_is_column(dir);
    let flex_wrap = style.flex_wrap();
    let is_wrap = wrap_is_multi_line(flex_wrap);
    let is_wrap_reverse = wrap_is_reverse(flex_wrap);

    let aspect_ratio = style.aspect_ratio();
    let padding = style.padding().resolve_or_zero(parent_size.width, no_calc);
    let border = style.border().resolve_or_zero(parent_size.width, no_calc);
    let padding_border_sum = padding.sum_axes() + border.sum_axes();
    let box_sizing_adjustment =
        if style.box_sizing() == BoxSizing::ContentBox { padding_border_sum } else { Size::ZERO };

    let align_items = resolve_normal_alignment(style.align_items());
    let align_content = match style.align_content() {
        AlignContent { keyword: AlignContentKeyword::Normal, .. } => AlignContent::STRETCH,
        ac => ac,
    };
    let justify_content = match style.justify_content() {
        JustifyContent { keyword: AlignContentKeyword::Normal, .. } => JustifyContent::FLEX_START,
        jc => jc,
    };
    let layout_direction = style.direction();
    let overflow = style.overflow();
    let scrollbar_gutter = overflow.transpose().map(|o| match o {
        Overflow::Scroll => style.scrollbar_width(),
        _ => 0.0,
    });
    let is_scroll_container = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
    let mut content_box_inset = padding + border;
    content_box_inset.bottom += scrollbar_gutter.y;
    match layout_direction {
        Direction::Ltr => content_box_inset.right += scrollbar_gutter.x,
        Direction::Rtl => content_box_inset.left += scrollbar_gutter.x,
    }

    let node_outer_size = known_dimensions;
    let node_inner_size = node_outer_size.maybe_sub(content_box_inset.sum_axes());
    let known_main_size_is_definite = known_dimensions_are_definite.main_axis(dir);
    let has_definite_main_size = known_main_size_is_definite && known_dimensions.main_axis(dir).is_some();
    let has_definite_cross_size = known_dimensions_are_definite.cross_axis(dir) && known_dimensions.cross_axis(dir).is_some();
    let cross_axis_available_space_is_definite =
        has_definite_cross_size || matches!(available_space.cross_axis(dir), AvailableSpace::Definite(_));
    let gap = style.gap().resolve_or_zero(node_inner_size.or(Size::zero()), no_calc);

    AlgoConstants {
        dir,
        layout_direction,
        is_row,
        is_column,
        is_wrap,
        is_wrap_reverse,
        min_size: style.min_size().maybe_resolve(parent_size, no_calc).maybe_apply_aspect_ratio(aspect_ratio).maybe_add(box_sizing_adjustment),
        max_size: style.max_size().maybe_resolve(parent_size, no_calc).maybe_apply_aspect_ratio(aspect_ratio).maybe_add(box_sizing_adjustment),
        border,
        gap,
        content_box_inset,
        scrollbar_gutter,
        is_scroll_container,
        align_items,
        align_content,
        justify_content,
        node_outer_size,
        node_inner_size,
        known_main_size_is_definite,
        has_definite_main_size,
        has_definite_cross_size,
        cross_axis_available_space_is_definite,
        container_size: Size::zero(),
        inner_container_size: Size::zero(),
    }
}

#[inline]
fn resolve_relative_inset(inset: Rect<Option<f32>>, constants: &AlgoConstants) -> Size<f32> {
    let dir = constants.dir;
    let is_rtl_row = constants.is_row && constants.layout_direction.is_rtl();
    let is_rtl_column = constants.is_column && constants.layout_direction.is_rtl();
    let main = if is_rtl_row {
        inset.main_end(dir).or(inset.main_start(dir).map(|pos| -pos)).unwrap_or(0.0)
    } else {
        inset.main_start(dir).or(inset.main_end(dir).map(|pos| -pos)).unwrap_or(0.0)
    };
    let cross = if is_rtl_column {
        inset.cross_end(dir).map(|pos| -pos).or(inset.cross_start(dir)).unwrap_or(0.0)
    } else {
        inset.cross_start(dir).or(inset.cross_end(dir).map(|pos| -pos)).unwrap_or(0.0)
    };
    let mut out = Size::ZERO;
    out.set_main_axis(dir, main);
    out.set_cross_axis(dir, cross);
    out
}

#[inline]
fn generate_anonymous_flex_items<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    constants: &AlgoConstants,
) where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let percent_resolution_size = if constants.known_main_size_is_definite {
        constants.node_inner_size
    } else {
        constants.node_inner_size.with_main_axis(constants.dir, None)
    };
    let count = view.child_count(node);
    view.store.scratch.flex_items.reserve(count);
    for index in 0..count {
        let child = view.get_child_id(node, index);
        let item = {
            let cs = view.get_flexbox_child_style(child);
            if cs.position().is_out_of_flow() || cs.box_generation_mode() == BoxGenerationMode::None {
                continue;
            }
            let aspect_ratio = cs.aspect_ratio();
            let padding = cs.padding().resolve_or_zero(constants.node_inner_size.width, no_calc);
            let border = cs.border().resolve_or_zero(constants.node_inner_size.width, no_calc);
            let pb_sum = (padding + border).sum_axes();
            let box_sizing_adj = if cs.box_sizing() == BoxSizing::ContentBox { pb_sum } else { Size::ZERO };
            let relative_inset = if cs.position() == Position::Relative {
                let inset = cs.inset().zip_with_size(constants.node_inner_size, |p, s| p.maybe_resolve(s, no_calc));
                resolve_relative_inset(inset, constants)
            } else {
                Size::ZERO
            };
            FlexItem {
                node: child,
                order: index as u32,
                size: cs.size().maybe_resolve(percent_resolution_size, no_calc).maybe_apply_aspect_ratio(aspect_ratio).maybe_add(box_sizing_adj),
                size_style: cs.size(),
                min_size: cs.min_size().maybe_resolve(percent_resolution_size, no_calc).maybe_add(box_sizing_adj),
                max_size: cs.max_size().maybe_resolve(percent_resolution_size, no_calc).maybe_add(box_sizing_adj),
                aspect_ratio,
                relative_inset,
                margin: cs.margin().resolve_or_zero(constants.node_inner_size.width, no_calc),
                margin_is_auto: cs.margin().map(LengthPercentageAuto::is_auto),
                padding,
                border,
                align_self: resolve_normal_alignment(cs.align_self().unwrap_or(constants.align_items))
                    .resolve_self_relative(cs.direction(), constants.layout_direction, constants.is_column),
                overflow: cs.overflow(),
                contain: cs.contain(),
                scrollbar_width: cs.scrollbar_width(),
                flex_grow: cs.flex_grow(),
                flex_shrink: cs.flex_shrink(),
                flex_basis_is_definite: false,
                flex_basis: 0.0,
                inner_flex_basis: 0.0,
                violation: 0.0,
                frozen: false,
                resolved_minimum_main_size: 0.0,
                hypothetical_inner_size: Size::zero(),
                hypothetical_outer_size: Size::zero(),
                target_size: Size::zero(),
                outer_target_size: Size::zero(),
                content_flex_fraction: 0.0,
                baseline: 0.0,
                offset_main: 0.0,
                offset_cross: 0.0,
                oof_candidates: OofCandidates::NONE,
            }
        };
        view.store.scratch.flex_items.push(item);
    }
}

#[inline]
fn determine_available_space(
    known_dimensions: Size<Option<f32>>,
    outer_available_space: Size<AvailableSpace>,
    constants: &AlgoConstants,
) -> Size<AvailableSpace> {
    let width = match known_dimensions.width {
        Some(w) => AvailableSpace::Definite((w - constants.content_box_inset.horizontal_axis_sum()).max(0.0)),
        None => outer_available_space.width.maybe_sub(constants.content_box_inset.horizontal_axis_sum()).maybe_max(0.0),
    };
    let height = match known_dimensions.height {
        Some(h) => AvailableSpace::Definite((h - constants.content_box_inset.vertical_axis_sum()).max(0.0)),
        None => outer_available_space.height.maybe_sub(constants.content_box_inset.vertical_axis_sum()).maybe_max(0.0),
    };
    Size { width, height }
}

fn item_known_dimension_definiteness(constants: &AlgoConstants, item: &FlexItem) -> Size<bool> {
    let dir = constants.dir;
    let main_is_definite = constants.has_definite_main_size || item.flex_basis_is_definite;
    let has_cross_auto_margins =
        item.margin_is_auto.cross_start(dir) || item.margin_is_auto.cross_end(dir);
    let cross_size = item.size_style.cross_axis(dir);
    let is_stretched = !has_cross_auto_margins
        && (cross_size.is_stretch() || (item.align_self == AlignSelf::STRETCH && cross_size.is_auto()));
    let cross_is_definite = is_stretched
        || item.size.cross_axis(dir).is_some()
        || (!constants.is_row && constants.cross_axis_available_space_is_definite);

    Size { width: true, height: true }
        .with_main_axis(dir, main_is_definite)
        .with_cross_axis(dir, cross_is_definite)
}
