//! Iterative CSS Flexbox §9.7 freeze loop (`flex-grow` / `flex-shrink`) and hypothetical cross sizing.

use crate::geom::{AvailableSpace, Line, MaybeMath, Size};
use crate::scratch::{
    FlexItem, RectAxisExt, RectAxisSumExt, SizeAxisExt, SizingKeywordResolution, dir_cross_axis,
    dir_main_axis, overflow_auto_min, resolve_sizing_keyword, sum_axis_gaps,
};
use crate::solver::{LayoutSolver, StepOutcome};
use crate::store::{LayoutStore, SlotId};
use crate::types::{
    AlignItemsKeyword, LayoutInput, LayoutOutput, RequestedAxis, RunMode, SizingMode,
};

use super::basis::{child_cross_avail_and_known_dims, compute_flex_fraction, stretched_cross_size};
use super::{
    AlgoConstants, FlexResumeState, FlexStep, HypCrossWait, item_known_dimension_definiteness,
    measure_input,
};

pub(super) fn step_resolve_flexible_lengths(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FlexResumeState,
    child_out: &mut Option<LayoutOutput>,
) -> Option<StepOutcome> {
    let c = &s.constants;
    let dir = c.dir;
    let main_axis = dir_main_axis(dir);
    let line_end = s.line_end;
    let child_parent = Size::from_cross(dir, c.node_inner_size.cross_axis(dir));

    loop {
        let FlexStep::ResolveFlex {
            li, unfrozen_base, unfrozen_end, u, total_violation, used_flex_factor, growing,
            shrinking, initial_free_space, total_main_gap, waiting, line_init,
        } = &mut s.step else {
            unreachable!()
        };
        if *li >= line_end {
            solver.store.scratch.flex_unfrozen.truncate(*unfrozen_base as usize);
            return None;
        }
        let line = solver.store.scratch.flex_lines[*li as usize];
        let (ls, le) = (line.start as usize, line.end as usize);

        if !*line_init {
            let gap = sum_axis_gaps(c.gap.main_axis(dir), le - ls);
            let items = &mut solver.store.scratch.flex_items[ls..le];
            let hyp_sum: f32 = items.iter().map(|it| it.hypothetical_outer_size.main_axis(dir)).sum();
            let uff = gap + hyp_sum;
            let target_inner = c.node_inner_size.main_axis(dir).unwrap_or(0.0);
            let g = uff < target_inner;
            let sh = uff > target_inner;
            let exact = !g && !sh;
            for it in items.iter_mut() {
                let inner_t = it.hypothetical_inner_size.main_axis(dir);
                it.target_size.set_main_axis(dir, inner_t);
                if exact
                    || (it.flex_grow == 0.0 && it.flex_shrink == 0.0)
                    || (g && it.flex_basis > inner_t)
                    || (sh && it.flex_basis < inner_t)
                {
                    it.set_frozen(true);
                    it.outer_target_size.set_main_axis(dir, inner_t + it.margin.main_axis_sum(dir));
                }
            }
            if exact {
                *li += 1;
                continue;
            }
            let used: f32 = gap
                + items
                    .iter()
                    .map(|it| if it.is_frozen() { it.outer_target_size.main_axis(dir) } else { it.flex_basis + it.margin.main_axis_sum(dir) })
                    .sum::<f32>();
            *total_main_gap = gap;
            *used_flex_factor = uff;
            *growing = g;
            *shrinking = sh;
            *initial_free_space = c.node_inner_size.main_axis(dir).maybe_sub(used).unwrap_or(0.0);
            *unfrozen_end = *unfrozen_base;
            *u = *unfrozen_base;
            *waiting = false;
            *line_init = true;
        }

        if *u == *unfrozen_end && !*waiting {
            let ub = *unfrozen_base as usize;
            let sc = &mut solver.store.scratch;
            if *unfrozen_end > *unfrozen_base {
                let ue = *unfrozen_end as usize;
                let tv = *total_violation;
                let items = &mut sc.flex_items[ls..le];
                for &idx in &sc.flex_unfrozen[ub..ue] {
                    let it = &mut items[idx as usize];
                    it.set_frozen(if tv > 0.0 {
                        it.violation > 0.0
                    } else if tv < 0.0 {
                        it.violation < 0.0
                    } else {
                        true
                    });
                }
            }
            sc.flex_unfrozen.truncate(ub);
            let items = &mut sc.flex_items[ls..le];
            let mut used_items = 0.0f32;
            let mut sum_g = 0.0f32;
            let mut sum_s = 0.0f32;
            for (k, it) in items.iter().enumerate() {
                if it.is_frozen() {
                    used_items += it.outer_target_size.main_axis(dir);
                } else {
                    used_items += it.flex_basis + it.margin.main_axis_sum(dir);
                    sum_g += it.flex_grow;
                    sum_s += it.flex_shrink;
                    sc.flex_unfrozen.push(k as u32);
                }
            }
            let ue = sc.flex_unfrozen.len();
            sc.peak_flex_unfrozen = sc.peak_flex_unfrozen.max(ue);
            if ue == ub {
                *line_init = false;
                *li += 1;
                continue;
            }
            let used = *total_main_gap + used_items;
            let unfrozen = &sc.flex_unfrozen[ub..ue];
            // `initial_free_space` already excludes `total_main_gap`; per CSS Flexbox §9.7.4.c,
            // do not subtract gaps a second time when `sum_g < 1` or `sum_s < 1`.
            let free = if *growing && sum_g < 1.0 {
                (*initial_free_space * sum_g)
                    .maybe_min(c.node_inner_size.main_axis(dir).maybe_sub(used))
            } else if *shrinking && sum_s < 1.0 {
                (*initial_free_space * sum_s)
                    .maybe_max(c.node_inner_size.main_axis(dir).maybe_sub(used))
            } else {
                c.node_inner_size.main_axis(dir).maybe_sub(used).unwrap_or(*used_flex_factor - used)
            };
            if free.is_normal() {
                if *growing && sum_g > 0.0 {
                    for &k in unfrozen {
                        let it = &mut items[k as usize];
                        it.target_size.set_main_axis(dir, it.flex_basis + free * (it.flex_grow / sum_g));
                    }
                } else if *shrinking && sum_s > 0.0 {
                    let sum_scaled: f32 = unfrozen.iter().map(|&k| items[k as usize].inner_flex_basis * items[k as usize].flex_shrink).sum();
                    if sum_scaled > 0.0 {
                        for &k in unfrozen {
                            let it = &mut items[k as usize];
                            it.target_size.set_main_axis(dir, it.flex_basis + free * (it.inner_flex_basis * it.flex_shrink / sum_scaled));
                        }
                    }
                }
            }
            *unfrozen_end = ue as u32;
            *u = *unfrozen_base;
            *total_violation = 0.0;
        }

        let item_idx = ls + solver.store.scratch.flex_unfrozen[*u as usize] as usize;
        let (target_main, mut min_main, max_main, fb, pb_main) = {
            let it = &solver.store.scratch.flex_items[item_idx];
            (it.target_size.main_axis(dir), it.resolved_minimum_main_size, it.max_size.main_axis(dir).to_option(), it.flex_basis, (it.padding + it.border).main_axis_sum(dir))
        };
        if *waiting {
            *waiting = false;
            let mc = child_out.take().expect("deferred min-content").size.get_abs(main_axis);
            let (sz, max_sz, ar) = {
                let it = &solver.store.scratch.flex_items[item_idx];
                (it.size.to_option(), it.max_size.to_option(), it.aspect_ratio.to_option())
            };
            let t_max = max_sz.maybe_apply_aspect_ratio(ar);
            min_main = mc.maybe_min(sz.main_axis(dir)).maybe_min(t_max.main_axis(dir)).max(pb_main);
            solver.store.scratch.flex_items[item_idx].resolved_minimum_main_size = min_main;
        } else if min_main.is_nan() {
            if target_main.maybe_min(max_main) < fb {
                let (node, sz, sz_style, min_sz, max_sz, ar, aself, m, ma) = {
                    let it = &solver.store.scratch.flex_items[item_idx];
                    (it.node, it.size.to_option(), it.size_style, it.min_size.to_option(), it.max_size.to_option(), it.aspect_ratio.to_option(), it.align_self, it.margin, it.margin_is_auto())
                };
                let (_, t_max, cross_avail, ckd, _) = child_cross_avail_and_known_dims(c, s.available_space, sz, sz_style, min_sz, max_sz, ar, aself, m, ma);
                let slot = SlotId::from_node(node);
                let inp = measure_input(ckd, child_parent, Size::MIN_CONTENT.with_cross_axis(dir, cross_avail), SizingMode::ContentSize, main_axis.into());
                if let Some(out) = solver.try_eval_immediate(slot, inp, s.in_whole_rows_col) {
                    min_main = out.size.get_abs(main_axis).maybe_min(sz.main_axis(dir)).maybe_min(t_max.main_axis(dir)).max(pb_main);
                    solver.store.scratch.flex_items[item_idx].resolved_minimum_main_size = min_main;
                } else {
                    *waiting = true;
                    return Some(StepOutcome::PushUncachedChild { slot, input: inp, round_for_parent: s.in_whole_rows_col });
                }
            } else {
                min_main = pb_main;
            }
        }
        let it = &mut solver.store.scratch.flex_items[item_idx];
        let clamped = target_main.maybe_clamp(Some(min_main), max_main).max(0.0);
        it.violation = clamped - target_main;
        it.target_size.set_main_axis(dir, clamped);
        it.outer_target_size.set_main_axis(dir, clamped + it.margin.main_axis_sum(dir));
        *total_violation += it.violation;
        *u += 1;
    }
}

#[inline]
pub(super) fn can_remeasure_clamped_cross(c: &AlgoConstants, it: &FlexItem) -> bool {
    let dir = c.dir;
    if !c.is_column
        || c.is_wrap
        || it.flex_basis_is_definite()
        || it.size.main_axis(dir).is_some()
        || it.size.cross_axis(dir).is_some()
        || it.size_style.main_axis(dir).is_sizing_keyword()
    {
        return false;
    }
    let ar = it.aspect_ratio.to_option();
    let t_min_c = it.min_size.to_option().maybe_apply_aspect_ratio(ar).cross_axis(dir);
    let t_max_c = it.max_size.to_option().maybe_apply_aspect_ratio(ar).cross_axis(dir);
    if !t_max_c.is_some_and(|mx| mx.is_finite() && t_min_c.is_none_or(|mn| mx > mn)) {
        return false;
    }
    stretched_cross_size(
        c,
        it.align_self,
        it.size_style.cross_axis(dir),
        it.margin_is_auto(),
        it.margin.cross_axis_sum(dir),
        t_min_c,
        t_max_c,
    )
    .is_none()
}

#[inline]
fn can_remeasure_stretched_cross(store: &LayoutStore, c: &AlgoConstants, it: &FlexItem) -> bool {
    let dir = c.dir;
    if !c.is_column
        || c.is_wrap
        || c.has_definite_cross_size
        || it.flex_basis_is_definite()
        || it.size.main_axis(dir).is_some()
        || it.size.cross_axis(dir).is_some()
        || it.size_style.main_axis(dir).is_sizing_keyword()
    {
        return false;
    }
    let m_auto = it.margin_is_auto();
    let cross_sz = it.size_style.cross_axis(dir);
    let stretched = !m_auto.cross_start(dir)
        && !m_auto.cross_end(dir)
        && (cross_sz.is_stretch()
            || (it.align_self.keyword == AlignItemsKeyword::Stretch && cross_sz.is_auto()));
    stretched && store.meta[SlotId::from_node(it.node).0 as usize].child_len() > 0
}

#[inline]
pub(super) fn needs_stretch_remeasure_check(store: &LayoutStore, s: &FlexResumeState) -> bool {
    let c = &s.constants;
    let dir = c.dir;
    !s.cross_remeasured
        && c.is_column
        && !c.is_wrap
        && s.input.known_dimensions.cross_axis(dir).is_none()
        && s.line_end > s.line_base
        && (s.item_end - s.item_base > 1 || c.min_size.cross_axis(dir).is_some())
        && store.scratch.flex_items[s.item_base as usize..s.item_end as usize]
            .iter()
            .any(|it| can_remeasure_stretched_cross(store, c, it))
}

#[inline]
pub(super) fn single_line_column_cross(store: &LayoutStore, s: &FlexResumeState) -> f32 {
    let c = &s.constants;
    let dir = c.dir;
    let pb = c.content_box_inset.cross_axis_sum(dir);
    let raw = store.scratch.flex_items[s.item_base as usize..s.item_end as usize]
        .iter()
        .map(|it| it.hypothetical_outer_size.cross_axis(dir))
        .fold(0.0f32, f32::max);
    raw.maybe_clamp(
        c.min_size.cross_axis(dir).maybe_sub(pb),
        c.max_size.cross_axis(dir).maybe_sub(pb),
    )
}

#[inline]
fn apply_remeasured_main(
    c: &AlgoConstants,
    it: &mut FlexItem,
    new_raw_main: f32,
    new_min_main: Option<f32>,
) -> bool {
    let dir = c.dir;
    let pb_main = (it.padding + it.border).main_axis_sum(dir);
    let mm = it.margin.main_axis_sum(dir);
    let new_fb = new_raw_main.max(pb_main);
    let new_ifb = new_fb - pb_main;
    let (min_sz, max_sz, ar) = (it.min_size.to_option(), it.max_size.to_option(), it.aspect_ratio.to_option());
    let (style_min, style_max) = (min_sz.main_axis(dir), max_sz.main_axis(dir));
    let t_min_m = min_sz.maybe_apply_aspect_ratio(ar).main_axis(dir);
    let t_max_m = max_sz.maybe_apply_aspect_ratio(ar).main_axis(dir);
    let style_min_main = min_sz.or(it.overflow.map(overflow_auto_min).into()).main_axis(dir);
    let resolved_min = match style_min_main {
        Some(mn) => mn,
        None => new_min_main
            .unwrap_or(new_fb)
            .maybe_min(it.size.main_axis(dir).to_option())
            .maybe_min(t_max_m)
            .max(pb_main),
    };
    let hyp_min = resolved_min.maybe_max(t_min_m).max(pb_main);
    let hyp_inner = new_fb.maybe_clamp(Some(hyp_min), t_max_m);
    let min_changed = if it.resolved_minimum_main_size.is_nan() {
        resolved_min > it.target_size.main_axis(dir)
    } else {
        resolved_min != it.resolved_minimum_main_size
    };
    let changed = new_fb != it.flex_basis
        || min_changed
        || hyp_inner != it.hypothetical_inner_size.main_axis(dir);
    it.flex_basis = new_fb;
    it.inner_flex_basis = new_ifb;
    it.resolved_minimum_main_size = resolved_min;
    it.hypothetical_inner_size.set_main_axis(dir, hyp_inner);
    it.hypothetical_outer_size.set_main_axis(dir, hyp_inner + mm);
    if !c.has_definite_main_size {
        let fb_min = (it.flex_shrink == 0.0).then_some(new_fb);
        let fb_max = (it.flex_grow == 0.0).then_some(new_fb);
        let min_m = style_min.maybe_max(fb_min).or(fb_min).unwrap_or(resolved_min).max(resolved_min);
        let max_m = style_max.maybe_min(fb_max).or(fb_max).unwrap_or(f32::INFINITY);
        let contrib = if max_m <= min_m {
            min_m.maybe_clamp(style_min, style_max).max(pb_main) + mm
        } else if it.is_scroll_container() {
            new_fb.maybe_clamp(style_min, style_max).max(pb_main) + mm
        } else {
            (new_fb + mm).maybe_clamp(style_min, style_max)
        };
        it.content_flex_fraction =
            compute_flex_fraction(contrib - new_fb, it.flex_grow, it.flex_shrink, new_ifb);
    }
    changed
}

#[allow(clippy::too_many_arguments)]
fn finish_remeasure_main(
    solver: &mut LayoutSolver<'_, '_>,
    c: &AlgoConstants,
    is_min_main: bool,
    in_whole_rows_col: bool,
    idx: usize,
    remeasure_cross: f32,
    new_raw_main: f32,
    wait: &mut HypCrossWait,
    any_main_changed: &mut bool,
) -> Option<StepOutcome> {
    let dir = c.dir;
    let main_axis = dir_main_axis(dir);
    let (node, style_min_main) = {
        let it = &solver.store.scratch.flex_items[idx];
        (
            it.node,
            it.min_size.to_option().or(it.overflow.map(overflow_auto_min).into()).main_axis(dir),
        )
    };
    let new_min_main = if style_min_main.is_some() {
        None
    } else if is_min_main {
        Some(new_raw_main)
    } else {
        let slot = SlotId::from_node(node);
        let child_parent = Size::from_cross(dir, c.node_inner_size.cross_axis(dir));
        let ckd = Size::from_cross(dir, Some(remeasure_cross));
        let c_avail =
            Size::MIN_CONTENT.with_cross_axis(dir, AvailableSpace::Definite(remeasure_cross));
        let inp =
            measure_input(ckd, child_parent, c_avail, SizingMode::ContentSize, main_axis.into());
        if let Some(out) = solver.try_eval_immediate(slot, inp, in_whole_rows_col) {
            Some(out.size.get_abs(main_axis))
        } else {
            *wait = HypCrossWait::ReMeasureMin(new_raw_main);
            return Some(StepOutcome::PushUncachedChild {
                slot,
                input: inp,
                round_for_parent: in_whole_rows_col,
            });
        }
    };
    let it = &mut solver.store.scratch.flex_items[idx];
    *any_main_changed |= apply_remeasured_main(c, it, new_raw_main, new_min_main);
    None
}

pub(super) fn step_hypothetical_cross_size(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FlexResumeState,
    child_out: &mut Option<LayoutOutput>,
) -> Option<StepOutcome> {
    let c = &s.constants;
    let dir = c.dir;
    let main_axis = dir_main_axis(dir);
    let cross_axis = dir_cross_axis(dir);
    let line_end = s.line_end;
    let definite_single_line_cross = !c.is_wrap && s.input.known_dimensions.cross_axis(dir).is_some();
    let want_main =
        !(s.input.run_mode == RunMode::ComputeSize && s.input.axis == RequestedAxis::Horizontal);
    loop {
        let FlexStep::HypCross { li, i, wait, any_main_changed } = &mut s.step else { unreachable!() };
        if *li >= line_end {
            return None;
        }
        let line = solver.store.scratch.flex_lines[*li as usize];
        if *i >= line.end {
            *li += 1;
            if *li < line_end {
                *i = solver.store.scratch.flex_lines[*li as usize].start;
            }
            continue;
        }
        let idx = *i as usize;
        match *wait {
            HypCrossWait::ReMeasureMain => {
                *wait = HypCrossWait::None;
                let new_raw_main =
                    child_out.take().expect("clamped main output").size.get_abs(main_axis);
                let is_min_main = s.available_space.main_axis(dir) == AvailableSpace::MinContent;
                let inner_cross =
                    solver.store.scratch.flex_items[idx].hypothetical_inner_size.cross_axis(dir);
                if let Some(push) = finish_remeasure_main(
                    solver,
                    c,
                    is_min_main,
                    s.in_whole_rows_col,
                    idx,
                    inner_cross,
                    new_raw_main,
                    wait,
                    any_main_changed,
                ) {
                    return Some(push);
                }
                *i += 1;
                continue;
            }
            HypCrossWait::ReMeasureMin(new_raw_main) => {
                *wait = HypCrossWait::None;
                let new_min_main =
                    child_out.take().expect("clamped min output").size.get_abs(main_axis);
                let it = &mut solver.store.scratch.flex_items[idx];
                *any_main_changed |=
                    apply_remeasured_main(c, it, new_raw_main, Some(new_min_main));
                *i += 1;
                continue;
            }
            HypCrossWait::None | HypCrossWait::Cross => {}
        }
        let (
            node, pb_cross, mm, mc, min_sz, max_sz, ar, sz, sz_style, target_sz, known_def,
            no_auto_cross, align_kw, baseline_part, can_remeasure,
        ) = {
            let it = &solver.store.scratch.flex_items[idx];
            let m_auto = it.margin_is_auto();
            (it.node, (it.padding + it.border).cross_axis_sum(dir), it.margin.main_axis_sum(dir),
             it.margin.cross_axis_sum(dir), it.min_size.to_option(), it.max_size.to_option(), it.aspect_ratio.to_option(), it.size.to_option(),
             it.size_style, it.target_size, item_known_dimension_definiteness(c, it),
             !m_auto.cross_start(dir) && !m_auto.cross_end(dir),
             it.align_self.keyword, it.participates_in_baseline_alignment(dir),
             !s.cross_remeasured && want_main && can_remeasure_clamped_cross(c, it))
        };
        let t_min_c = min_sz.maybe_apply_aspect_ratio(ar).cross_axis(dir);
        let t_max_c = max_sz.maybe_apply_aspect_ratio(ar).cross_axis(dir);
        let (raw_cross, inner_cross, probed) = if *wait == HypCrossWait::Cross {
            *wait = HypCrossWait::None;
            let raw = child_out.take().expect("hyp cross output").size.get_abs(cross_axis);
            (raw, raw.maybe_clamp(t_min_c, t_max_c).max(pb_cross), true)
        } else {
            let child_cross = sz.cross_axis(dir).maybe_clamp(t_min_c, t_max_c).maybe_max(pb_cross);
            if let Some(cc) = child_cross {
                (cc, cc, false)
            } else {
                let slot = SlotId::from_node(node);
                // When the container is single-line with a definite cross size (`align::calculate_cross_size`
                // ignores child hypothetical cross sizes), the item will be stretched with no auto cross
                // margins (`align::determine_used_cross_size` overwrites `target_size` from `line.cross_size`),
                // has no aspect ratio, and does not participate in row baseline alignment
                // (`align::step_children_baselines`), `hypothetical_{inner,outer}_size` on the cross axis
                // is never read; skip the probe to avoid cascading `known.width == None` passes.
                let skip_dead_probe = definite_single_line_cross
                    && no_auto_cross
                    && ar.is_none()
                    && (!c.is_row || !baseline_part)
                    && (sz_style.cross_axis(dir).is_stretch()
                        || (align_kw == AlignItemsKeyword::Stretch && sz_style.cross_axis(dir).is_auto()));
                if skip_dead_probe {
                    (pb_cross, pb_cross, false)
                } else {
                    let avail_main: AvailableSpace = (c.container_size.main_axis(dir) - mm).max(0.0).into();
                    let mut avail_cross = s.available_space
                        .cross_axis(dir)
                        .map_definite_value(|v| (v - mc).max(0.0))
                        .maybe_clamp(t_min_c, t_max_c)
                        .maybe_max(pb_cross);
                    let stretch = c.node_inner_size.cross_axis(dir).maybe_sub(mc).maybe_max(0.0);
                    if let Some(SizingKeywordResolution::Measure(a)) =
                        resolve_sizing_keyword(sz_style.cross_axis(dir), stretch, c.node_inner_size.cross_axis(dir))
                    {
                        avail_cross = a;
                    }
                    let inp = LayoutInput {
                        run_mode: RunMode::ComputeSize,
                        sizing_mode: SizingMode::ContentSize,
                        axis: cross_axis.into(),
                        known_dimensions: Size {
                            width: if c.is_row { Some(target_sz.width) } else { None },
                            height: if c.is_row { None } else { Some(target_sz.height) },
                        },
                        known_dimensions_are_definite: known_def,
                        parent_size: c.node_inner_size,
                        available_space: Size {
                            width: if c.is_row { avail_main } else { avail_cross },
                            height: if c.is_row { avail_cross } else { avail_main },
                        },
                        vertical_margins_are_collapsible: Line::FALSE,
                    };
                    if let Some(out) = solver.try_eval_immediate(slot, inp, s.in_whole_rows_col) {
                        let raw = out.size.get_abs(cross_axis);
                        (raw, raw.maybe_clamp(t_min_c, t_max_c).max(pb_cross), true)
                    } else {
                        *wait = HypCrossWait::Cross;
                        return Some(StepOutcome::PushUncachedChild { slot, input: inp, round_for_parent: s.in_whole_rows_col });
                    }
                }
            }
        };
        {
            let it = &mut solver.store.scratch.flex_items[idx];
            it.hypothetical_inner_size.set_cross_axis(dir, inner_cross);
            it.hypothetical_outer_size.set_cross_axis(dir, inner_cross + mc);
        }
        if probed && can_remeasure && raw_cross - inner_cross > 1e-4 {
            let slot = SlotId::from_node(node);
            let is_min_main = s.available_space.main_axis(dir) == AvailableSpace::MinContent;
            let main_avail = if is_min_main {
                AvailableSpace::MinContent
            } else {
                AvailableSpace::MaxContent
            };
            let child_parent = Size::from_cross(dir, c.node_inner_size.cross_axis(dir));
            let ckd = Size::from_cross(dir, Some(inner_cross));
            let c_avail = Size::MAX_CONTENT
                .with_main_axis(dir, main_avail)
                .with_cross_axis(dir, AvailableSpace::Definite(inner_cross));
            let inp = measure_input(ckd, child_parent, c_avail, SizingMode::ContentSize, main_axis.into());
            if let Some(out) = solver.try_eval_immediate(slot, inp, s.in_whole_rows_col) {
                let new_raw_main = out.size.get_abs(main_axis);
                if let Some(push) = finish_remeasure_main(
                    solver,
                    c,
                    is_min_main,
                    s.in_whole_rows_col,
                    idx,
                    inner_cross,
                    new_raw_main,
                    wait,
                    any_main_changed,
                ) {
                    return Some(push);
                }
            } else {
                *wait = HypCrossWait::ReMeasureMain;
                return Some(StepOutcome::PushUncachedChild { slot, input: inp, round_for_parent: s.in_whole_rows_col });
            }
        }
        *i += 1;
    }
}

/// Re-measures auto-height stretched container children of an auto-width single-line column once
/// the line's cross width is known, so a row widened by a sibling or `min-width` does not leave
/// the column sized to its narrower (e.g. zero-width) wrapped height.
pub(super) fn step_stretch_remeasure(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FlexResumeState,
    child_out: &mut Option<LayoutOutput>,
) -> Option<StepOutcome> {
    let c = &s.constants;
    let dir = c.dir;
    let main_axis = dir_main_axis(dir);
    let item_end = s.item_end;
    let is_min_main = s.available_space.main_axis(dir) == AvailableSpace::MinContent;
    let main_avail =
        if is_min_main { AvailableSpace::MinContent } else { AvailableSpace::MaxContent };
    let child_parent = Size::from_cross(dir, c.node_inner_size.cross_axis(dir));
    loop {
        let FlexStep::StretchRemeasure { i, line_cross, wait, any_main_changed } = &mut s.step
        else {
            unreachable!()
        };
        if *i >= item_end {
            return None;
        }
        let idx = *i as usize;
        let (node, target_c, hyp_c, eligible) = {
            let it = &solver.store.scratch.flex_items[idx];
            let mc = it.margin.cross_axis_sum(dir);
            let tc = (*line_cross - mc).max(0.0).maybe_clamp(
                it.min_size.cross_axis(dir).to_option(),
                it.max_size.cross_axis(dir).to_option(),
            );
            (
                it.node,
                tc,
                it.hypothetical_inner_size.cross_axis(dir),
                can_remeasure_stretched_cross(solver.store, c, it),
            )
        };
        match *wait {
            HypCrossWait::ReMeasureMain => {
                *wait = HypCrossWait::None;
                let Some(out) = child_out.take() else { unreachable!("stretched main output") };
                let new_raw_main = out.size.get_abs(main_axis);
                if let Some(push) = finish_remeasure_main(
                    solver,
                    c,
                    is_min_main,
                    s.in_whole_rows_col,
                    idx,
                    target_c,
                    new_raw_main,
                    wait,
                    any_main_changed,
                ) {
                    return Some(push);
                }
                *i += 1;
                continue;
            }
            HypCrossWait::ReMeasureMin(new_raw_main) => {
                *wait = HypCrossWait::None;
                let Some(out) = child_out.take() else { unreachable!("stretched min output") };
                let new_min_main = out.size.get_abs(main_axis);
                let it = &mut solver.store.scratch.flex_items[idx];
                *any_main_changed |=
                    apply_remeasured_main(c, it, new_raw_main, Some(new_min_main));
                *i += 1;
                continue;
            }
            HypCrossWait::None | HypCrossWait::Cross => {}
        }
        if eligible && target_c - hyp_c > 1e-4 {
            let slot = SlotId::from_node(node);
            let ckd = Size::from_cross(dir, Some(target_c));
            let c_avail = Size::MAX_CONTENT
                .with_main_axis(dir, main_avail)
                .with_cross_axis(dir, AvailableSpace::Definite(target_c));
            let inp = measure_input(
                ckd,
                child_parent,
                c_avail,
                SizingMode::ContentSize,
                main_axis.into(),
            );
            if let Some(out) = solver.try_eval_immediate(slot, inp, s.in_whole_rows_col) {
                let new_raw_main = out.size.get_abs(main_axis);
                if let Some(push) = finish_remeasure_main(
                    solver,
                    c,
                    is_min_main,
                    s.in_whole_rows_col,
                    idx,
                    target_c,
                    new_raw_main,
                    wait,
                    any_main_changed,
                ) {
                    return Some(push);
                }
            } else {
                *wait = HypCrossWait::ReMeasureMain;
                return Some(StepOutcome::PushUncachedChild {
                    slot,
                    input: inp,
                    round_for_parent: s.in_whole_rows_col,
                });
            }
        }
        *i += 1;
    }
}
