//! Iterative cross-axis sizing, baseline alignment, final placement pass, and OOF collection.

use crate::geom::{Line, MaybeMath, Point, Size};
use crate::scratch::{
    FlexItem, FlexLineRange, PointAxisExt, RectAxisExt, RectAxisSumExt, SizeAxisExt,
    apply_alignment_fallback, compute_alignment_offset, compute_scrollable_overflow_contribution,
    resolve_self_alignment_safety, sort_by_order_keys, sum_axis_gaps,
};
use crate::solver::{LayoutSolver, StepOutcome};
use crate::store::SlotId;
use crate::types::{
    AlignContent, AlignContentKeyword, AlignItemsKeyword, AlignmentSafety, AxisStaticAlign,
    AxisStaticEdge, AxisStaticPosition, BoxGenerationMode, Layout, LayoutInput,
    LayoutOutput, OofCandidate, OofCandidates, Overflow, RequestedAxis, RunMode, SizingMode,
};

use super::{
    AlgoConstants, FlexResumeState, FlexStep, item_known_dimension_definiteness,
    resolve_normal_alignment,
};

pub(super) fn step_children_baselines(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FlexResumeState,
    child_out: &mut Option<LayoutOutput>,
) -> Option<StepOutcome> {
    let c = &s.constants;
    if !c.is_row {
        return None;
    }
    let line_end = s.line_end;
    let node_size = s.input.known_dimensions;
    loop {
        let FlexStep::Baselines { li, i, waiting, line_checked } = &mut s.step else { unreachable!() };
        if *li >= line_end {
            return None;
        }
        let line = solver.store.scratch.flex_lines[*li as usize];
        if !*line_checked {
            let cnt = solver.store.scratch.flex_items[line.start as usize..line.end as usize]
                .iter()
                .filter(|it| it.participates_in_baseline_alignment(c.dir))
                .count();
            if cnt <= 1 {
                *li += 1;
                continue;
            }
            *i = line.start;
            *line_checked = true;
        }
        if *i >= line.end {
            *li += 1;
            *line_checked = false;
            continue;
        }
        let idx = *i as usize;
        let (part, node, tw, hh, kdef, margin, ovy) = {
            let it = &solver.store.scratch.flex_items[idx];
            (it.participates_in_baseline_alignment(c.dir), it.node, it.target_size.width,
             it.hypothetical_inner_size.height, item_known_dimension_definiteness(c, it), it.margin, it.overflow.y)
        };
        if !part {
            *i += 1;
            continue;
        }
        let probing = s.input.run_mode == RunMode::ComputeSize;
        let measured = if *waiting {
            *waiting = false;
            if probing {
                solver.store.scratch.baseline_probe_depth -= 1;
            }
            child_out.take().expect("baseline child output")
        } else {
            let slot = SlotId::from_node(node);
            let inp = LayoutInput {
                run_mode: RunMode::PerformLayout,
                sizing_mode: SizingMode::ContentSize,
                axis: RequestedAxis::Both,
                known_dimensions: Size { width: Some(tw), height: Some(hh) },
                known_dimensions_are_definite: kdef,
                parent_size: c.node_inner_size,
                available_space: Size {
                    width: c.container_size.width.into(),
                    height: s.available_space.height.maybe_set(node_size.height),
                }
                .maybe_sub(margin.sum_axes())
                .maybe_max(Size::ZERO),
                vertical_margins_are_collapsible: Line::FALSE,
            };
            if probing {
                solver.store.scratch.baseline_probe_depth += 1;
            }
            if let Some(out) = solver.try_eval_immediate(slot, inp, s.in_whole_rows_col) {
                if probing {
                    solver.store.scratch.baseline_probe_depth -= 1;
                }
                out
            } else {
                *waiting = true;
                return Some(StepOutcome::PushUncachedChild { slot, input: inp, round_for_parent: s.in_whole_rows_col });
            }
        };
        let h = measured.size.height;
        let b = if ovy.is_scroll_container() {
            measured.baselines.first.unwrap_or(h).min(h).max(0.0)
        } else {
            measured.baselines.first.unwrap_or(h)
        };
        solver.store.scratch.flex_items[idx].baseline = b + margin.top;
        *i += 1;
    }
}

pub(super) fn calculate_cross_size(
    items: &[FlexItem],
    lines: &mut [FlexLineRange],
    node_size: Size<Option<f32>>,
    c: &AlgoConstants,
) {
    let dir = c.dir;
    if !c.is_wrap && !lines.is_empty() && node_size.cross_axis(dir).is_some() {
        let pb = c.content_box_inset.cross_axis_sum(dir);
        lines[0].cross_size = node_size
            .cross_axis(dir)
            .maybe_clamp(c.min_size.cross_axis(dir), c.max_size.cross_axis(dir))
            .maybe_sub(pb)
            .maybe_max(0.0)
            .unwrap_or(0.0);
    } else {
        for line in lines.iter_mut() {
            let slice = &items[line.start as usize..line.end as usize];
            let max_b = slice.iter().map(|it| it.baseline).fold(0.0f32, f32::max);
            line.cross_size = slice
                .iter()
                .map(|it| {
                    if it.participates_in_baseline_alignment(dir) {
                        max_b - it.baseline + it.hypothetical_outer_size.cross_axis(dir)
                    } else {
                        it.hypothetical_outer_size.cross_axis(dir)
                    }
                })
                .fold(0.0f32, f32::max);
        }
        if !c.is_wrap && !lines.is_empty() {
            let pb = c.content_box_inset.cross_axis_sum(dir);
            lines[0].cross_size = lines[0].cross_size.maybe_clamp(
                c.min_size.cross_axis(dir).maybe_sub(pb),
                c.max_size.cross_axis(dir).maybe_sub(pb),
            );
        }
    }
}

pub(super) fn handle_align_content_stretch(
    lines: &mut [FlexLineRange],
    node_size: Size<Option<f32>>,
    c: &AlgoConstants,
) {
    if c.align_content != AlignContent::STRETCH || lines.is_empty() {
        return;
    }
    let dir = c.dir;
    let pb = c.content_box_inset.cross_axis_sum(dir);
    let min_inner = node_size
        .cross_axis(dir)
        .or(c.min_size.cross_axis(dir))
        .maybe_clamp(c.min_size.cross_axis(dir), c.max_size.cross_axis(dir))
        .maybe_sub(pb)
        .maybe_max(0.0)
        .unwrap_or(0.0);
    let total: f32 = lines.iter().map(|l| l.cross_size).sum::<f32>()
        + sum_axis_gaps(c.gap.cross_axis(dir), lines.len());
    if total < min_inner {
        let add = (min_inner - total) / lines.len() as f32;
        for l in lines.iter_mut() {
            l.cross_size += add;
        }
    }
}

pub(super) fn determine_used_cross_size(
    items: &mut [FlexItem],
    lines: &[FlexLineRange],
    c: &AlgoConstants,
) {
    let dir = c.dir;
    for line in lines {
        for it in &mut items[line.start as usize..line.end as usize] {
            let mc = it.margin.cross_axis_sum(dir);
            let m_auto = it.margin_is_auto();
            let cross_sz = it.size_style.cross_axis(dir);
            let stretched = !m_auto.cross_start(dir)
                && !m_auto.cross_end(dir)
                && (cross_sz.is_stretch()
                    || (it.align_self.keyword == AlignItemsKeyword::Stretch && cross_sz.is_auto()));
            let target_c = if stretched {
                (line.cross_size - mc)
                    .max(0.0)
                    .maybe_clamp(it.min_size.cross_axis(dir).to_option(), it.max_size.cross_axis(dir).to_option())
            } else {
                it.hypothetical_inner_size.cross_axis(dir)
            };
            it.target_size.set_cross_axis(dir, target_c);
            it.outer_target_size.set_cross_axis(dir, target_c + mc);
        }
    }
}

pub(super) fn distribute_remaining_free_space(
    items: &mut [FlexItem],
    lines: &[FlexLineRange],
    c: &AlgoConstants,
) {
    let dir = c.dir;
    let rev = dir.is_reverse();
    let gap = c.gap.main_axis(dir);
    for line in lines {
        let slice = &mut items[line.start as usize..line.end as usize];
        let used: f32 = sum_axis_gaps(gap, slice.len())
            + slice.iter().map(|it| it.outer_target_size.main_axis(dir)).sum::<f32>();
        let mut free = c.inner_container_size.main_axis(dir) - used;
        let auto_n: u32 = slice
            .iter()
            .map(|it| { let ma = it.margin_is_auto(); ma.main_start(dir) as u32 + ma.main_end(dir) as u32 })
            .sum();
        if free > 0.0 && auto_n > 0 {
            let m = free / auto_n as f32;
            for it in slice.iter_mut() {
                let ma = it.margin_is_auto();
                if ma.main_start(dir) {
                    if c.is_row { it.margin.left = m; } else { it.margin.top = m; }
                }
                if ma.main_end(dir) {
                    if c.is_row { it.margin.right = m; } else { it.margin.bottom = m; }
                }
            }
            free = 0.0;
        }
        let n = slice.len();
        let mode = apply_alignment_fallback(free, n, c.justify_content);
        if rev {
            for (k, it) in slice.iter_mut().rev().enumerate() {
                it.offset_main = compute_alignment_offset(free, n, gap, mode, true, k == 0);
            }
        } else {
            for (k, it) in slice.iter_mut().enumerate() {
                it.offset_main = compute_alignment_offset(free, n, gap, mode, false, k == 0);
            }
        }
    }
}

pub(super) fn resolve_cross_axis_auto_margins(
    items: &mut [FlexItem],
    lines: &[FlexLineRange],
    c: &AlgoConstants,
) {
    let dir = c.dir;
    let cross_rev = c.is_column && c.layout_direction.is_rtl();
    for line in lines {
        let slice = &mut items[line.start as usize..line.end as usize];
        let max_b = slice.iter().map(|it| it.baseline).fold(0.0f32, f32::max);
        let max_b2b = slice
            .iter()
            .filter(|it| it.participates_in_baseline_alignment(dir))
            .map(|it| it.outer_target_size.cross_axis(dir) - it.baseline)
            .fold(0.0f32, f32::max);
        for it in slice.iter_mut() {
            let child_cross = it.outer_target_size.cross_axis(dir);
            let free = line.cross_size - child_cross;
            let ma = it.margin_is_auto();
            if ma.cross_start(dir) && ma.cross_end(dir) {
                if c.is_row { it.margin.top = free * 0.5; it.margin.bottom = free * 0.5; }
                else { it.margin.left = free * 0.5; it.margin.right = free * 0.5; }
            } else if ma.cross_start(dir) {
                if c.is_row { it.margin.top = free; } else { it.margin.left = free; }
            } else if ma.cross_end(dir) {
                if c.is_row { it.margin.bottom = free; } else { it.margin.right = free; }
            } else {
                let start_offset = if cross_rev { free } else { 0.0 };
                let kw = resolve_self_alignment_safety(it.align_self, free < 0.0);
                it.offset_cross = match kw {
                    AlignItemsKeyword::Start => start_offset,
                    AlignItemsKeyword::FlexStart | AlignItemsKeyword::Stretch => {
                        if c.is_wrap_reverse ^ cross_rev { free } else { 0.0 }
                    }
                    AlignItemsKeyword::End => if cross_rev { 0.0 } else { free },
                    AlignItemsKeyword::FlexEnd => {
                        if c.is_wrap_reverse ^ cross_rev { 0.0 } else { free }
                    }
                    AlignItemsKeyword::Center => {
                        if matches!(it.align_self.safety, AlignmentSafety::Clamp) {
                            let size_cross = it.target_size.cross_axis(dir);
                            let ms = it.margin.cross_start(dir);
                            let max_x = (line.cross_size - size_cross).max(0.0);
                            (free * 0.5 + ms).clamp(0.0, max_x) - ms
                        } else {
                            free * 0.5
                        }
                    }
                    AlignItemsKeyword::Baseline => {
                        if c.is_row {
                            let offset = if c.is_wrap_reverse {
                                line.cross_size - max_b2b - it.baseline
                            } else {
                                max_b - it.baseline
                            };
                            if it.align_self.is_safe()
                                && (offset < 0.0 || offset + child_cross > line.cross_size)
                            {
                                start_offset
                            } else {
                                offset
                            }
                        } else if c.is_wrap_reverse ^ (cross_rev && !c.is_wrap) {
                            free
                        } else {
                            0.0
                        }
                    }
                    _ => 0.0,
                };
            }
        }
    }
}

pub(super) fn determine_container_cross_size(
    lines: &[FlexLineRange],
    node_size: Size<Option<f32>>,
    c: &mut AlgoConstants,
) -> f32 {
    let dir = c.dir;
    let total_gap = sum_axis_gaps(c.gap.cross_axis(dir), lines.len());
    let total: f32 = lines.iter().map(|l| l.cross_size).sum();
    let pb = c.content_box_inset.cross_axis_sum(dir);
    let gutter = c.scrollbar_gutter.cross_axis(dir);
    let outer = node_size
        .cross_axis(dir)
        .unwrap_or(total + total_gap + pb)
        .maybe_clamp(c.min_size.cross_axis(dir), c.max_size.cross_axis(dir))
        .max(pb - gutter);
    c.container_size.set_cross_axis(dir, outer);
    c.inner_container_size.set_cross_axis(dir, (outer - pb).max(0.0));
    total
}

pub(super) fn align_flex_lines_per_align_content(
    lines: &mut [FlexLineRange],
    c: &AlgoConstants,
    total_cross: f32,
) {
    let dir = c.dir;
    let n = lines.len();
    let gap = c.gap.cross_axis(dir);
    let free = c.inner_container_size.cross_axis(dir) - total_cross - sum_axis_gaps(gap, n);
    let mode = apply_alignment_fallback(free, n, c.align_content);
    if c.is_wrap_reverse {
        for (k, l) in lines.iter_mut().rev().enumerate() {
            l.offset_cross = compute_alignment_offset(free, n, gap, mode, true, k == 0);
        }
    } else {
        for (k, l) in lines.iter_mut().enumerate() {
            l.offset_cross = compute_alignment_offset(free, n, gap, mode, false, k == 0);
        }
    }
}

pub(super) fn step_final_layout_pass(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FlexResumeState,
    child_out: &mut Option<LayoutOutput>,
) -> Option<StepOutcome> {
    let c = &s.constants;
    let dir = c.dir;
    let is_rtl = c.layout_direction.is_rtl();
    let is_rtl_col = is_rtl && c.is_column;
    let is_rtl_row = is_rtl && c.is_row;
    let dir_rev = dir.is_reverse();
    let line_count = s.line_end - s.line_base;

    loop {
        let FlexStep::FinalPass {
            line_step, item_k, total_offset_main, total_offset_cross, overflow_rect, waiting,
            line_started,
        } = &mut s.step else {
            unreachable!()
        };
        if *line_step >= line_count {
            return None;
        }
        let li = if c.is_wrap_reverse { s.line_end - 1 - *line_step } else { s.line_base + *line_step };
        let line = solver.store.scratch.flex_lines[li as usize];
        let len = line.end - line.start;
        if !*line_started {
            *total_offset_main = if is_rtl_row {
                c.container_size.width - c.content_box_inset.main_end(dir)
            } else {
                c.content_box_inset.main_start(dir)
            };
            if is_rtl_col {
                *total_offset_cross -= line.offset_cross + line.cross_size;
            }
            *item_k = 0;
            *line_started = true;
        }
        if *item_k >= len {
            if !is_rtl_col {
                *total_offset_cross += line.offset_cross + line.cross_size;
            }
            *line_step += 1;
            *line_started = false;
            continue;
        }
        let item_idx = if dir_rev { (line.end - 1 - *item_k) as usize } else { (line.start + *item_k) as usize };
        let (node, order, target_sz, kdef, margin, pad, border, rel, om, oc, ov, contain, sw) = {
            let it = &solver.store.scratch.flex_items[item_idx];
            (it.node, it.order, it.target_size, item_known_dimension_definiteness(c, it), it.margin,
             it.padding, it.border, it.relative_inset, it.offset_main, it.offset_cross, it.overflow,
             it.contain, it.scrollbar_width)
        };
        let slot = SlotId::from_node(node);
        let mut lo = if *waiting {
            *waiting = false;
            child_out.take().expect("final flex child output")
        } else {
            let inp = LayoutInput {
                run_mode: RunMode::PerformLayout,
                sizing_mode: SizingMode::ContentSize,
                axis: RequestedAxis::Both,
                known_dimensions: target_sz.map(Some),
                known_dimensions_are_definite: kdef,
                parent_size: c.node_inner_size,
                available_space: (c.container_size - margin.sum_axes()).map(|v| v.max(0.0).into()),
                vertical_margins_are_collapsible: Line::FALSE,
            };
            if let Some(out) = solver.try_eval_immediate(slot, inp, s.in_whole_rows_col) {
                out
            } else {
                *waiting = true;
                return Some(StepOutcome::PushUncachedChild { slot, input: inp, round_for_parent: s.in_whole_rows_col });
            }
        };
        let size = lo.size;
        let eff_line_cross = if is_rtl_col { 0.0 } else { line.offset_cross };
        let off_m = if is_rtl_row {
            *total_offset_main - om - margin.main_end(dir) - rel.main_axis(dir) - size.width
        } else {
            *total_offset_main + om + margin.main_start(dir) + rel.main_axis(dir)
        };
        let off_c = *total_offset_cross + oc + eff_line_cross + margin.cross_start(dir) + rel.cross_axis(dir);
        let baseline = if c.is_row {
            let bc = *total_offset_cross + oc + eff_line_cross + margin.cross_start(dir);
            let b = lo.baselines.first.unwrap_or(size.height);
            bc + if ov.y.is_scroll_container() { b.min(size.height).max(0.0) } else { b }
        } else {
            *total_offset_main + om + margin.main_start(dir) + lo.baselines.first.unwrap_or(size.height)
        };
        let loc = if c.is_row { Point { x: off_m, y: off_c } } else { Point { x: off_c, y: off_m } };
        solver.store.set_box_layout(
            slot.0 as usize,
            &Layout {
                order,
                size,
                scrollable_overflow_rect: lo.scrollable_overflow_rect,
                scrollbar_size: Size {
                    width: if ov.y == Overflow::Scroll { sw } else { 0.0 },
                    height: if ov.x == Overflow::Scroll { sw } else { 0.0 },
                },
                location: loc,
                padding: pad,
                border,
                margin,
            },
        );
        let mut oof = lo.oof_candidates.take();
        if !oof.is_empty() {
            oof.translate(loc);
        }
        let it = &mut solver.store.scratch.flex_items[item_idx];
        it.baseline = baseline;
        it.oof_candidates = oof;

        let advance = om + margin.main_axis_sum(dir) + size.main_axis(dir);
        if is_rtl_row { *total_offset_main -= advance; } else { *total_offset_main += advance; }
        let cloc = if is_rtl {
            Point { x: c.container_size.width - (loc.x + size.width) - c.border.right, y: loc.y - c.border.top }
        } else {
            Point { x: loc.x - c.border.left, y: loc.y - c.border.top }
        };
        *overflow_rect = overflow_rect.union(compute_scrollable_overflow_contribution(
            cloc, size, lo.scrollable_overflow_rect, ov, contain, c.is_scroll_container,
        ));
        *item_k += 1;
    }
}

pub(super) fn collect_oof_candidates(
    solver: &mut LayoutSolver<'_, '_>,
    node: SlotId,
    c: &AlgoConstants,
    item_base: usize,
    item_end: usize,
    candidates: &mut OofCandidates,
) {
    let dir = c.dir;
    let main_rtl = c.is_row && c.layout_direction.is_rtl();
    let cross_rtl = !c.is_row && c.layout_direction.is_rtl();
    let main_rev = dir.is_reverse() ^ main_rtl;
    let cross_rev = c.is_wrap_reverse ^ cross_rtl;
    let main_area = Line {
        start: c.content_box_inset.main_start(dir),
        end: c.container_size.main_axis(dir) - c.content_box_inset.main_end(dir),
    };
    let cross_area = Line {
        start: c.content_box_inset.cross_start(dir),
        end: c.container_size.cross_axis(dir) - c.content_box_inset.cross_end(dir),
    };
    // Restore DOM order only when CSS `order` reordered items, then advance a linear O(N) cursor.
    {
        let sc = &mut solver.store.scratch;
        let items = &mut sc.flex_items[item_base..item_end];
        if !items.is_sorted_by_key(|it| it.order) {
            sort_by_order_keys(
                items,
                &mut sc.order_keys,
                &mut sc.peak_order_keys,
                |it| u64::from(it.order),
                super::sort_flex_items_by_keys,
            );
        }
    }
    let mut item_cursor = item_base;
    let m = solver.store.meta[node.0 as usize];
    let c_start = m.child_start as usize;
    let count = m.child_len() as usize;
    for order in 0..count {
        let child = SlotId(solver.store.curr_children[c_start + order]);
        let cs = &solver.store.styles[child.0 as usize];
        if cs.box_generation_mode() == BoxGenerationMode::None {
            continue;
        }
        let pos = cs.position();
        if !pos.is_out_of_flow() {
            while item_cursor < item_end
                && solver.store.scratch.flex_items[item_cursor].order < order as u32
            {
                item_cursor += 1;
            }
            if item_cursor < item_end
                && solver.store.scratch.flex_items[item_cursor].order == order as u32
            {
                let it = &mut solver.store.scratch.flex_items[item_cursor];
                if !it.oof_candidates.is_empty() {
                    candidates.append(&mut it.oof_candidates);
                }
                item_cursor += 1;
            }
            continue;
        }
        let aself = resolve_normal_alignment(cs.align_self().unwrap_or(c.align_items))
            .resolve_self_relative(cs.direction(), c.layout_direction, c.is_column);
        let main_kw = c.justify_content.keyword();
        let main_edge = match (main_kw, main_rev) {
            (AlignContentKeyword::SpaceBetween | AlignContentKeyword::Normal | AlignContentKeyword::Stretch | AlignContentKeyword::FlexStart, false)
            | (AlignContentKeyword::FlexEnd, true) => AxisStaticEdge::Start,
            (AlignContentKeyword::Start, _) => if !main_rtl { AxisStaticEdge::Start } else { AxisStaticEdge::End },
            (AlignContentKeyword::End, _) => if main_rtl { AxisStaticEdge::Start } else { AxisStaticEdge::End },
            (AlignContentKeyword::SpaceEvenly | AlignContentKeyword::SpaceAround | AlignContentKeyword::Center, _) => AxisStaticEdge::Center,
            _ => AxisStaticEdge::End,
        };
        let cross_edge = |kw: AlignItemsKeyword| match (kw, cross_rev) {
            (AlignItemsKeyword::Start | AlignItemsKeyword::Baseline, _) => if !cross_rtl { AxisStaticEdge::Start } else { AxisStaticEdge::End },
            (AlignItemsKeyword::End, _) => if cross_rtl { AxisStaticEdge::Start } else { AxisStaticEdge::End },
            (AlignItemsKeyword::Stretch | AlignItemsKeyword::FlexStart, false)
            | (AlignItemsKeyword::FlexEnd, true) => AxisStaticEdge::Start,
            (AlignItemsKeyword::Center, _) => AxisStaticEdge::Center,
            _ => AxisStaticEdge::End,
        };
        let main = AxisStaticPosition { area: main_area, align: AxisStaticAlign::from_keyword(main_edge) };
        let cross = AxisStaticPosition {
            area: cross_area,
            align: AxisStaticAlign {
                keyword: cross_edge(aself.keyword),
                safety: aself.safety,
                fallback: cross_edge(resolve_self_alignment_safety(aself, true)),
            },
        };
        candidates.push(OofCandidate {
            node: child.to_node(),
            order: order as u32,
            position: pos,
            static_position: if c.is_row { Point { x: main, y: cross } } else { Point { x: cross, y: main } },
        });
    }
}
