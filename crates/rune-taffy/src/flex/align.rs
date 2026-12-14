//! Flex cross-axis sizing, alignment, baseline calculation, final layout pass, and out-of-flow
//! candidate collection for [`super::compute_flexbox_layout`].

#![forbid(unsafe_code)]

use taffy::geometry::{Line, Point, Rect, Size};
use taffy::style::{
    AlignContent, AlignContentKeyword, AlignItemsKeyword, AlignSelf, AvailableSpace,
    BoxGenerationMode, BoxSizing, CoreStyle, FlexboxItemStyle, Overflow,
};
use taffy::tree::{
    AxisStaticAlign, AxisStaticEdge, AxisStaticPosition, Layout, LayoutFlexboxContainer,
    LayoutInput, LayoutOutput, LayoutPartialTree, NodeId, OofCandidate, OofCandidates, RequestedAxis,
    RunMode, SizingMode, TraversePartialTree,
};
use taffy::util::{MaybeMath, MaybeResolve, ResolveOrZero};

use super::{AlgoConstants, item_known_dimension_definiteness, resolve_normal_alignment};
use crate::scratch::{
    FlexItem, FlexLineRange, PointAxisExt, RectAxisExt, RectAxisSumExt, SizeAxisExt,
    apply_alignment_fallback, compute_alignment_offset, compute_scrollable_overflow_contribution,
    dir_is_reverse, no_calc, resolve_self_alignment_safety, sum_axis_gaps,
};
use crate::style::CompactStyle;
use crate::view::LayoutStoreView;
pub(super) fn calculate_children_base_lines<F>(
    view: &mut LayoutStoreView<'_, F>,
    node_size: Size<Option<f32>>,
    available_space: Size<AvailableSpace>,
    line_base: usize,
    line_end: usize,
    constants: &AlgoConstants,
) where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    if !constants.is_row {
        return;
    }
    for li in line_base..line_end {
        let (start, end, count) = {
            let l = view.store.scratch.flex_lines[li];
            let (s, e) = (l.start as usize, l.end as usize);
            let cnt = view.store.scratch.flex_items[s..e]
                .iter()
                .filter(|c| c.participates_in_baseline_alignment(constants.dir))
                .count();
            (s, e, cnt)
        };
        if count <= 1 {
            continue;
        }
        for i in start..end {
            let (participates, child_node, target_w, hyp_h, known_def, margin, overflow_y) = {
                let c = &view.store.scratch.flex_items[i];
                (
                    c.participates_in_baseline_alignment(constants.dir),
                    c.node,
                    c.target_size.width,
                    c.hypothetical_inner_size.height,
                    item_known_dimension_definiteness(constants, c),
                    c.margin,
                    c.overflow.y,
                )
            };
            if !participates {
                continue;
            }
            let measured = view.compute_child_layout(
                child_node,
                LayoutInput {
                    run_mode: RunMode::PerformLayout,
                    sizing_mode: SizingMode::ContentSize,
                    axis: RequestedAxis::Both,
                    known_dimensions: Size { width: Some(target_w), height: Some(hyp_h) },
                    known_dimensions_are_definite: known_def,
                    parent_size: constants.node_inner_size,
                    available_space: Size {
                        width: constants.container_size.width.into(),
                        height: available_space.height.maybe_set(node_size.height),
                    }
                    .maybe_sub(margin.sum_axes())
                    .maybe_max(Size::<f32>::ZERO),
                    vertical_margins_are_collapsible: Line::FALSE,
                },
            );
            let height = measured.size.height;
            let baseline = if overflow_y.is_scroll_container() {
                measured.baselines.first.unwrap_or(height).min(height).max(0.0)
            } else {
                measured.baselines.first.unwrap_or(height)
            };
            view.store.scratch.flex_items[i].baseline = baseline + margin.top;
        }
    }
}

#[inline]
pub(super) fn calculate_cross_size(
    items: &[FlexItem],
    lines: &mut [FlexLineRange],
    node_size: Size<Option<f32>>,
    constants: &AlgoConstants,
) {
    let dir = constants.dir;
    if !constants.is_wrap && node_size.cross_axis(dir).is_some() {
        let cross_pb = constants.content_box_inset.cross_axis_sum(dir);
        lines[0].cross_size = node_size
            .cross_axis(dir)
            .maybe_clamp(constants.min_size.cross_axis(dir), constants.max_size.cross_axis(dir))
            .maybe_sub(cross_pb)
            .maybe_max(0.0)
            .unwrap_or(0.0);
    } else {
        for line in lines.iter_mut() {
            let slice = &items[line.start as usize..line.end as usize];
            let max_baseline = slice.iter().map(|c| c.baseline).fold(0.0f32, f32::max);
            line.cross_size = slice
                .iter()
                .map(|c| {
                    if c.participates_in_baseline_alignment(dir) {
                        max_baseline - c.baseline + c.hypothetical_outer_size.cross_axis(dir)
                    } else {
                        c.hypothetical_outer_size.cross_axis(dir)
                    }
                })
                .fold(0.0f32, f32::max);
        }
        if !constants.is_wrap {
            let cross_pb = constants.content_box_inset.cross_axis_sum(dir);
            lines[0].cross_size = lines[0].cross_size.maybe_clamp(
                constants.min_size.cross_axis(dir).maybe_sub(cross_pb),
                constants.max_size.cross_axis(dir).maybe_sub(cross_pb),
            );
        }
    }
}

#[inline]
pub(super) fn handle_align_content_stretch(
    lines: &mut [FlexLineRange],
    node_size: Size<Option<f32>>,
    constants: &AlgoConstants,
) {
    let dir = constants.dir;
    if constants.align_content == AlignContent::STRETCH {
        let cross_pb = constants.content_box_inset.cross_axis_sum(dir);
        let cross_min = constants.min_size.cross_axis(dir);
        let cross_max = constants.max_size.cross_axis(dir);
        let min_inner_cross = node_size
            .cross_axis(dir)
            .or(cross_min)
            .maybe_clamp(cross_min, cross_max)
            .maybe_sub(cross_pb)
            .maybe_max(0.0)
            .unwrap_or(0.0);
        let total_cross_gap = sum_axis_gaps(constants.gap.cross_axis(dir), lines.len());
        let lines_total: f32 = lines.iter().map(|l| l.cross_size).sum::<f32>() + total_cross_gap;
        if lines_total < min_inner_cross {
            let addition = (min_inner_cross - lines_total) / lines.len() as f32;
            for line in lines.iter_mut() {
                line.cross_size += addition;
            }
        }
    }
}

pub(super) fn determine_used_cross_size<F>(
    view: &mut LayoutStoreView<'_, F>,
    line_base: usize,
    line_end: usize,
    constants: &AlgoConstants,
) where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let dir = constants.dir;
    for li in line_base..line_end {
        let (start, end, line_cross) = {
            let l = view.store.scratch.flex_lines[li];
            (l.start as usize, l.end as usize, l.cross_size)
        };
        for i in start..end {
            let (node, no_cross_auto_margin, cross_is_stretch, align_self, margin_cross, min_cross, hyp_cross) = {
                let c = &view.store.scratch.flex_items[i];
                (
                    c.node,
                    !c.margin_is_auto.cross_start(dir) && !c.margin_is_auto.cross_end(dir),
                    c.size_style.cross_axis(dir).is_stretch(),
                    c.align_self,
                    c.margin.cross_axis_sum(dir),
                    c.min_size.cross_axis(dir),
                    c.hypothetical_inner_size.cross_axis(dir),
                )
            };
            let target_cross = if no_cross_auto_margin {
                let cs = view.get_flexbox_child_style(node);
                if cross_is_stretch || (align_self == AlignSelf::STRETCH && cs.size().cross_axis(dir).is_auto()) {
                    let padding = cs.padding().resolve_or_zero(constants.node_inner_size.width, no_calc);
                    let border = cs.border().resolve_or_zero(constants.node_inner_size.width, no_calc);
                    let pb_sum = (padding + border).sum_axes();
                    let adj = if cs.box_sizing() == BoxSizing::ContentBox { pb_sum } else { Size::ZERO };
                    let max_no_ar = cs.max_size().maybe_resolve(constants.node_inner_size, no_calc).maybe_add(adj);
                    (line_cross - margin_cross).max(0.0).maybe_clamp(min_cross, max_no_ar.cross_axis(dir))
                } else {
                    hyp_cross
                }
            } else {
                hyp_cross
            };
            let c = &mut view.store.scratch.flex_items[i];
            c.target_size.set_cross_axis(dir, target_cross);
            c.outer_target_size.set_cross_axis(dir, target_cross + margin_cross);
        }
    }
}

#[inline]
pub(super) fn distribute_remaining_free_space(
    items: &mut [FlexItem],
    lines: &[FlexLineRange],
    constants: &AlgoConstants,
) {
    let dir = constants.dir;
    let layout_reverse = dir_is_reverse(dir);
    let gap = constants.gap.main_axis(dir);
    for line in lines {
        let slice = &mut items[line.start as usize..line.end as usize];
        let total_gap = sum_axis_gaps(gap, slice.len());
        let used: f32 = total_gap + slice.iter().map(|c| c.outer_target_size.main_axis(dir)).sum::<f32>();
        let mut free_space = constants.inner_container_size.main_axis(dir) - used;
        let mut num_auto = 0u32;
        for c in slice.iter() {
            num_auto += c.margin_is_auto.main_start(dir) as u32 + c.margin_is_auto.main_end(dir) as u32;
        }
        if free_space > 0.0 && num_auto > 0 {
            let m = free_space / num_auto as f32;
            for c in slice.iter_mut() {
                if c.margin_is_auto.main_start(dir) {
                    if constants.is_row { c.margin.left = m; } else { c.margin.top = m; }
                }
                if c.margin_is_auto.main_end(dir) {
                    if constants.is_row { c.margin.right = m; } else { c.margin.bottom = m; }
                }
            }
            free_space = 0.0;
        }
        let num_items = slice.len();
        let mode = apply_alignment_fallback(free_space, num_items, constants.justify_content);
        if layout_reverse {
            for (i, c) in slice.iter_mut().rev().enumerate() {
                c.offset_main = compute_alignment_offset(free_space, num_items, gap, mode, layout_reverse, i == 0);
            }
        } else {
            for (i, c) in slice.iter_mut().enumerate() {
                c.offset_main = compute_alignment_offset(free_space, num_items, gap, mode, layout_reverse, i == 0);
            }
        }
    }
}

#[inline]
pub(super) fn resolve_cross_axis_auto_margins(
    items: &mut [FlexItem],
    lines: &[FlexLineRange],
    constants: &AlgoConstants,
) {
    let dir = constants.dir;
    for line in lines {
        let slice = &mut items[line.start as usize..line.end as usize];
        let line_cross = line.cross_size;
        let max_baseline = slice.iter().map(|c| c.baseline).fold(0.0f32, f32::max);
        let max_base_to_bottom = slice
            .iter()
            .filter(|c| c.participates_in_baseline_alignment(dir))
            .map(|c| c.outer_target_size.cross_axis(dir) - c.baseline)
            .fold(0.0f32, f32::max);
        for c in slice.iter_mut() {
            let free = line_cross - c.outer_target_size.cross_axis(dir);
            if c.margin_is_auto.cross_start(dir) && c.margin_is_auto.cross_end(dir) {
                if constants.is_row { c.margin.top = free / 2.0; c.margin.bottom = free / 2.0; }
                else { c.margin.left = free / 2.0; c.margin.right = free / 2.0; }
            } else if c.margin_is_auto.cross_start(dir) {
                if constants.is_row { c.margin.top = free; } else { c.margin.left = free; }
            } else if c.margin_is_auto.cross_end(dir) {
                if constants.is_row { c.margin.bottom = free; } else { c.margin.right = free; }
            } else {
                c.offset_cross = align_flex_item_cross(c, free, max_baseline, max_base_to_bottom, constants);
            }
        }
    }
}

#[inline]
fn align_flex_item_cross(
    child: &FlexItem,
    free_space: f32,
    max_baseline: f32,
    max_base_to_bottom: f32,
    constants: &AlgoConstants,
) -> f32 {
    let cross_rev = constants.is_column && constants.layout_direction.is_rtl();
    let keyword = if child.align_self.is_safe() && free_space < 0.0 {
        AlignItemsKeyword::Start
    } else {
        child.align_self.keyword
    };
    match keyword {
        AlignItemsKeyword::Start => if cross_rev { free_space } else { 0.0 },
        AlignItemsKeyword::FlexStart => if constants.is_wrap_reverse ^ cross_rev { free_space } else { 0.0 },
        AlignItemsKeyword::End => if cross_rev { 0.0 } else { free_space },
        AlignItemsKeyword::FlexEnd => if constants.is_wrap_reverse ^ cross_rev { 0.0 } else { free_space },
        AlignItemsKeyword::Center => free_space / 2.0,
        AlignItemsKeyword::Baseline => {
            if constants.is_row {
                if constants.is_wrap_reverse {
                    let line_cross = free_space + child.outer_target_size.cross_axis(constants.dir);
                    line_cross - max_base_to_bottom - child.baseline
                } else {
                    max_baseline - child.baseline
                }
            } else {
                let base_col_rev = cross_rev && !constants.is_wrap;
                if constants.is_wrap_reverse ^ base_col_rev { free_space } else { 0.0 }
            }
        }
        AlignItemsKeyword::Stretch => if constants.is_wrap_reverse ^ cross_rev { free_space } else { 0.0 },
        AlignItemsKeyword::Normal | AlignItemsKeyword::SelfStart | AlignItemsKeyword::SelfEnd => unreachable!(),
    }
}

#[inline]
pub(super) fn determine_container_cross_size(
    lines: &[FlexLineRange],
    node_size: Size<Option<f32>>,
    constants: &mut AlgoConstants,
) -> f32 {
    let dir = constants.dir;
    let total_gap = sum_axis_gaps(constants.gap.cross_axis(dir), lines.len());
    let total_line_cross: f32 = lines.iter().map(|l| l.cross_size).sum();
    let pb = constants.content_box_inset.cross_axis_sum(dir);
    let gutter = constants.scrollbar_gutter.cross_axis(dir);
    let outer = node_size
        .cross_axis(dir)
        .unwrap_or(total_line_cross + total_gap + pb)
        .maybe_clamp(constants.min_size.cross_axis(dir), constants.max_size.cross_axis(dir))
        .max(pb - gutter);
    constants.container_size.set_cross_axis(dir, outer);
    constants.inner_container_size.set_cross_axis(dir, (outer - pb).max(0.0));
    total_line_cross
}

#[inline]
pub(super) fn align_flex_lines_per_align_content(
    lines: &mut [FlexLineRange],
    constants: &AlgoConstants,
    total_cross_size: f32,
) {
    let dir = constants.dir;
    let num_lines = lines.len();
    let gap = constants.gap.cross_axis(dir);
    let free = constants.inner_container_size.cross_axis(dir) - total_cross_size - sum_axis_gaps(gap, num_lines);
    let mode = apply_alignment_fallback(free, num_lines, constants.align_content);
    if constants.is_wrap_reverse {
        for (i, line) in lines.iter_mut().rev().enumerate() {
            line.offset_cross = compute_alignment_offset(free, num_lines, gap, mode, true, i == 0);
        }
    } else {
        for (i, line) in lines.iter_mut().enumerate() {
            line.offset_cross = compute_alignment_offset(free, num_lines, gap, mode, false, i == 0);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn calculate_flex_item<F>(
    view: &mut LayoutStoreView<'_, F>,
    item_idx: usize,
    total_offset_main: &mut f32,
    total_offset_cross: f32,
    line_offset_cross: f32,
    total_overflow_rect: &mut Rect<f32>,
    constants: &AlgoConstants,
) where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let dir = constants.dir;
    let layout_dir = constants.layout_direction;
    let (
        node, order, target_size, known_def, margin, padding, border,
        relative_inset, offset_main_item, offset_cross_item, overflow, contain, scrollbar_width,
    ) = {
        let it = &view.store.scratch.flex_items[item_idx];
        (
            it.node,
            it.order,
            it.target_size,
            item_known_dimension_definiteness(constants, it),
            it.margin,
            it.padding,
            it.border,
            it.relative_inset,
            it.offset_main,
            it.offset_cross,
            it.overflow,
            it.contain,
            it.scrollbar_width,
        )
    };

    let mut layout_output = view.compute_child_layout(
        node,
        LayoutInput {
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::ContentSize,
            axis: RequestedAxis::Both,
            known_dimensions: target_size.map(Some),
            known_dimensions_are_definite: known_def,
            parent_size: constants.node_inner_size,
            available_space: (constants.container_size - margin.sum_axes()).map(|s| s.max(0.0).into()),
            vertical_margins_are_collapsible: Line::FALSE,
        },
    );
    let size = layout_output.size;
    let scrollable_overflow_rect = layout_output.scrollable_overflow_rect;

    let is_rtl_row = constants.is_row && layout_dir.is_rtl();
    let is_rtl_col = constants.is_column && layout_dir.is_rtl();
    let main_rel = relative_inset.main_axis(dir);
    let cross_rel = relative_inset.cross_axis(dir);
    let eff_line_cross = if is_rtl_col { 0.0 } else { line_offset_cross };

    let offset_main = if is_rtl_row {
        *total_offset_main - offset_main_item - margin.main_end(dir) - main_rel - size.width
    } else {
        *total_offset_main + offset_main_item + margin.main_start(dir) + main_rel
    };
    let offset_cross = total_offset_cross + offset_cross_item + eff_line_cross + margin.cross_start(dir) + cross_rel;

    let baseline = if constants.is_row {
        let base_cross = total_offset_cross + offset_cross_item + eff_line_cross + margin.cross_start(dir);
        let b = layout_output.baselines.first.unwrap_or(size.height);
        let inner = if overflow.y.is_scroll_container() { b.min(size.height).max(0.0) } else { b };
        base_cross + inner
    } else {
        let base_main = *total_offset_main + offset_main_item + margin.main_start(dir);
        base_main + layout_output.baselines.first.unwrap_or(size.height)
    };

    let location = if constants.is_row {
        Point { x: offset_main, y: offset_cross }
    } else {
        Point { x: offset_cross, y: offset_main }
    };
    let scrollbar_size = Size {
        width: if overflow.y == Overflow::Scroll { scrollbar_width } else { 0.0 },
        height: if overflow.x == Overflow::Scroll { scrollbar_width } else { 0.0 },
    };

    view.set_unrounded_layout(
        node,
        &Layout {
            order,
            size,
            scrollable_overflow_rect,
            scrollbar_size,
            location,
            padding,
            border,
            margin,
        },
    );

    let mut oof = layout_output.oof_candidates.take();
    if !oof.is_empty() {
        oof.translate(location);
    }
    let it = &mut view.store.scratch.flex_items[item_idx];
    it.baseline = baseline;
    it.oof_candidates = oof;

    if is_rtl_row {
        *total_offset_main -= offset_main_item + margin.main_axis_sum(dir) + size.main_axis(dir);
    } else {
        *total_offset_main += offset_main_item + margin.main_axis_sum(dir) + size.main_axis(dir);
    }

    let contrib_loc = if layout_dir.is_rtl() {
        Point {
            x: constants.container_size.width - (location.x + size.width) - constants.border.right,
            y: location.y - constants.border.top,
        }
    } else {
        Point { x: location.x - constants.border.left, y: location.y - constants.border.top }
    };
    *total_overflow_rect = total_overflow_rect.union(compute_scrollable_overflow_contribution(
        contrib_loc,
        size,
        scrollable_overflow_rect,
        overflow,
        contain,
        constants.is_scroll_container,
    ));
}

pub(super) fn final_layout_pass<F>(
    view: &mut LayoutStoreView<'_, F>,
    line_base: usize,
    line_end: usize,
    constants: &AlgoConstants,
) -> Rect<f32>
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let dir = constants.dir;
    let is_rtl = constants.layout_direction.is_rtl();
    let mut total_offset_cross = if constants.is_column && is_rtl {
        constants.container_size.width - constants.content_box_inset.cross_end(dir)
    } else {
        constants.content_box_inset.cross_start(dir)
    };
    let mut overflow_rect = Rect::ZERO;
    let is_rtl_col = is_rtl && constants.is_column;
    let is_rtl_row = is_rtl && constants.is_row;
    let dir_rev = dir_is_reverse(dir);

    let line_count = line_end - line_base;
    for step in 0..line_count {
        let li = if constants.is_wrap_reverse { line_end - 1 - step } else { line_base + step };
        let line = view.store.scratch.flex_lines[li];
        let mut total_offset_main = if is_rtl_row {
            constants.container_size.width - constants.content_box_inset.main_end(dir)
        } else {
            constants.content_box_inset.main_start(dir)
        };
        if is_rtl_col {
            total_offset_cross -= line.offset_cross + line.cross_size;
        }
        let (start, end) = (line.start as usize, line.end as usize);
        let len = end - start;
        for k in 0..len {
            let item_idx = if dir_rev { end - 1 - k } else { start + k };
            calculate_flex_item(
                view,
                item_idx,
                &mut total_offset_main,
                total_offset_cross,
                line.offset_cross,
                &mut overflow_rect,
                constants,
            );
        }
        if !is_rtl_col {
            total_offset_cross += line.offset_cross + line.cross_size;
        }
    }

    if constants.is_scroll_container {
        overflow_rect.right += if is_rtl {
            constants.content_box_inset.left - constants.border.left - constants.scrollbar_gutter.x
        } else {
            constants.content_box_inset.right - constants.border.right - constants.scrollbar_gutter.x
        };
        overflow_rect.bottom +=
            constants.content_box_inset.bottom - constants.border.bottom - constants.scrollbar_gutter.y;
    }
    overflow_rect
}

pub(super) fn collect_oof_candidates<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    constants: &AlgoConstants,
    item_base: usize,
    item_end: usize,
    candidates: &mut OofCandidates,
) where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let dir = constants.dir;
    let main_is_rtl = constants.is_row && constants.layout_direction.is_rtl();
    let cross_is_rtl = !constants.is_row && constants.layout_direction.is_rtl();
    let main_flex_rev = dir_is_reverse(dir) ^ main_is_rtl;
    let cross_flex_rev = constants.is_wrap_reverse ^ cross_is_rtl;

    let main_area = Line {
        start: constants.content_box_inset.main_start(dir),
        end: constants.container_size.main_axis(dir) - constants.content_box_inset.main_end(dir),
    };
    let cross_area = Line {
        start: constants.content_box_inset.cross_start(dir),
        end: constants.container_size.cross_axis(dir) - constants.content_box_inset.cross_end(dir),
    };

    let mut item_cursor = item_base;
    let child_count = view.child_count(node);
    for order in 0..child_count {
        let child = view.get_child_id(node, order);
        let (position, align_self_resolved) = {
            let cs = view.get_flexbox_child_style(child);
            if cs.box_generation_mode() == BoxGenerationMode::None {
                continue;
            }
            let pos = cs.position();
            if !pos.is_out_of_flow() {
                (pos, AlignSelf::STRETCH)
            } else {
                let a = resolve_normal_alignment(cs.align_self().unwrap_or(constants.align_items))
                    .resolve_self_relative(cs.direction(), constants.layout_direction, constants.is_column);
                (pos, a)
            }
        };

        if !position.is_out_of_flow() {
            while item_cursor < item_end && view.store.scratch.flex_items[item_cursor].order < order as u32 {
                item_cursor += 1;
            }
            if item_cursor < item_end && view.store.scratch.flex_items[item_cursor].order == order as u32 {
                let item = &mut view.store.scratch.flex_items[item_cursor];
                if !item.oof_candidates.is_empty() {
                    candidates.append(&mut item.oof_candidates);
                }
                item_cursor += 1;
            }
            continue;
        }

        let main_kw = constants.justify_content.keyword();
        let main_start_pos = match main_kw {
            AlignContentKeyword::Start => !main_is_rtl,
            AlignContentKeyword::End => main_is_rtl,
            _ => true,
        };
        let main_edge = match (main_kw, main_flex_rev) {
            (
                AlignContentKeyword::SpaceBetween
                | AlignContentKeyword::Normal
                | AlignContentKeyword::Stretch
                | AlignContentKeyword::FlexStart,
                false,
            )
            | (AlignContentKeyword::FlexEnd, true) => AxisStaticEdge::Start,
            (AlignContentKeyword::Start | AlignContentKeyword::End, _) => {
                if main_start_pos { AxisStaticEdge::Start } else { AxisStaticEdge::End }
            }
            (AlignContentKeyword::FlexEnd, false)
            | (
                AlignContentKeyword::FlexStart
                | AlignContentKeyword::Normal
                | AlignContentKeyword::Stretch
                | AlignContentKeyword::SpaceBetween,
                true,
            ) => AxisStaticEdge::End,
            (AlignContentKeyword::SpaceEvenly | AlignContentKeyword::SpaceAround | AlignContentKeyword::Center, _) => {
                AxisStaticEdge::Center
            }
        };

        let cross_edge_for = |keyword: AlignItemsKeyword| {
            let start_pos = match keyword {
                AlignItemsKeyword::Start | AlignItemsKeyword::Baseline => !cross_is_rtl,
                AlignItemsKeyword::End => cross_is_rtl,
                _ => true,
            };
            match (keyword, cross_flex_rev) {
                (AlignItemsKeyword::Start | AlignItemsKeyword::End | AlignItemsKeyword::Baseline, _) => {
                    if start_pos { AxisStaticEdge::Start } else { AxisStaticEdge::End }
                }
                (AlignItemsKeyword::Stretch | AlignItemsKeyword::FlexStart, false)
                | (AlignItemsKeyword::FlexEnd, true) => AxisStaticEdge::Start,
                (AlignItemsKeyword::Stretch | AlignItemsKeyword::FlexStart, true)
                | (AlignItemsKeyword::FlexEnd, false) => AxisStaticEdge::End,
                (AlignItemsKeyword::Center, _) => AxisStaticEdge::Center,
                (AlignItemsKeyword::Normal | AlignItemsKeyword::SelfStart | AlignItemsKeyword::SelfEnd, _) => {
                    unreachable!()
                }
            }
        };

        let cross = AxisStaticPosition {
            area: cross_area,
            align: AxisStaticAlign {
                keyword: cross_edge_for(align_self_resolved.keyword),
                safety: align_self_resolved.safety,
                fallback: cross_edge_for(resolve_self_alignment_safety(align_self_resolved, true)),
            },
        };
        let main = AxisStaticPosition { area: main_area, align: AxisStaticAlign::from_keyword(main_edge) };
        let static_position = if constants.is_row { Point { x: main, y: cross } } else { Point { x: cross, y: main } };
        candidates.push(OofCandidate { node: child, order: order as u32, position, static_position });
    }
}
