//! Auto-cross measurement, optimistic single-pass cross-axis layout, and 2-child single-shrink
//! helpers for `fast_row`.

#![forbid(unsafe_code)]

use crate::geom::{AvailableSpace, Line, MaybeMath, MaybeResolve, Size};
use crate::solver::{LayoutSolver, StepOutcome};
use crate::store::{LayoutStore, SlotId};
use crate::types::{
    AlignItemsKeyword, BoxGenerationMode, LayoutInput, LayoutOutput, RequestedAxis, RunMode,
    SizingMode,
};

use super::fast_row::{FastChild, FastRowResumeState, PendingFastChild, resolve_fast_child};
use super::setup::{
    EXTREME_LAYOUT_COORD, FastContainerBox, cleanup_fast_slice, is_finite_non_neg_rect,
    opt_is_finite,
};

/// Closed-form single-shrink for an overflowing 2-active-child `Row`, matching `flexible.rs`.
pub(super) fn try_shrink_two_child_row(
    store: &mut LayoutStore,
    bx: &FastContainerBox,
    pair_idx: [usize; 2],
    shrink_active: usize,
    total_gap: f32,
    iw: f32,
    auto_cross_eligible: bool,
    fast_base: usize,
) -> Option<f32> {
    if !iw.is_finite() || iw < 0.0 || iw > EXTREME_LAYOUT_COORD {
        return None;
    }
    if !auto_cross_eligible {
        let resolve = |ci: usize| {
            resolve_fast_child(
                &store.styles[ci],
                store.meta[ci],
                bx.inner_w,
                bx.main_pct,
                bx.inner_h,
                bx.inner_h,
                bx.align_items,
                false,
                false,
                false,
                false,
                true,
                false,
            )
        };
        let (fc0, fc1) = (resolve(pair_idx[0])?, resolve(pair_idx[1])?);
        store.scratch.fast_children.truncate(fast_base);
        store.scratch.fast_children.extend_from_slice(&[fc0, fc1]);
    }
    debug_assert_eq!(store.scratch.fast_children.len(), fast_base + 2);
    let (s_pos, o_pos) = (shrink_active, 1 - shrink_active);
    let (fc_s, fc_o) = (
        store.scratch.fast_children[fast_base + s_pos],
        store.scratch.fast_children[fast_base + o_pos],
    );
    let cs_s = &store.styles[pair_idx[s_pos]];
    let (fs_s, min_raw) = (cs_s.flex_shrink(), cs_s.min_size().width.into_raw());
    let min_w_s = min_raw.value();
    let rects_ok = |f: &FastChild| {
        is_finite_non_neg_rect(f.padding)
            && is_finite_non_neg_rect(f.border)
            && is_finite_non_neg_rect(f.margin)
    };
    if !fs_s.is_finite()
        || fs_s < 1.0
        || cs_s.flex_grow() != 0.0
        || !cs_s.flex_basis().is_auto()
        || !min_raw.is_length()
        || !min_w_s.is_finite()
        || min_w_s < 0.0
        || !fc_s.flex_shrink_pos
        || fc_o.flex_shrink_pos
        || !rects_ok(&fc_s)
        || !rects_ok(&fc_o)
    {
        return None;
    }
    let (main_val_s, cmax_s) =
        (cs_s.size().width.maybe_resolve(Some(iw))?, cs_s.max_size().width.maybe_resolve(Some(iw)));
    if !main_val_s.is_finite() || !opt_is_finite(cmax_s) {
        return None;
    }
    let fb_s = main_val_s.max(fc_s.cpb_main);
    let ifb_s = fb_s - fc_s.cpb_main;
    if !fb_s.is_finite()
        || fb_s > EXTREME_LAYOUT_COORD
        || fb_s < fc_s.main
        || !ifb_s.is_finite()
        || ifb_s < 0.0
        || !(ifb_s * fs_s).is_finite()
    {
        return None;
    }
    let (mh_s, outer_o) =
        (fc_s.margin.horizontal_axis_sum(), fc_o.main + fc_o.margin.horizontal_axis_sum());
    let free = iw - (total_gap + ((fb_s + mh_s) + outer_o));
    let target = if free.is_normal() && ifb_s > 0.0 { fb_s + free } else { fc_s.main };
    if !free.is_finite() || !target.is_finite() {
        return None;
    }
    let shrunk_s = target.maybe_clamp(Some(min_w_s), cmax_s).max(0.0);
    let (outer_s, used_after) = (shrunk_s + mh_s, total_gap + ((shrunk_s + mh_s) + outer_o));
    if !shrunk_s.is_finite()
        || shrunk_s > fc_s.main
        || shrunk_s < fc_s.cpb_main
        || shrunk_s > EXTREME_LAYOUT_COORD
        || !outer_s.is_finite()
        || !used_after.is_finite()
        || used_after > EXTREME_LAYOUT_COORD
    {
        return None;
    }
    store.scratch.fast_children[fast_base + s_pos].main = shrunk_s;
    Some(used_after)
}

fn finish_single_pass_row_child(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FastRowResumeState,
    fc: FastChild,
    lo: LayoutOutput,
) -> Option<StepOutcome> {
    debug_assert!(!s.compute_only);
    let hyp_h = lo.size.height.max(fc.cpb_cross);
    let mv = fc.margin.vertical_axis_sum();
    let outer_c = hyp_h + mv;
    let stretch_ok = fc.aself.keyword != AlignItemsKeyword::Stretch
        || (outer_c - mv).max(0.0).to_bits() == hyp_h.to_bits();
    solver.store.scratch.fast_children[(s.fast_base + s.single_pass_active) as usize].cross = hyp_h;
    if hyp_h.is_finite()
        && outer_c.is_finite()
        && outer_c >= s.max_h
        && lo.size.height.to_bits() == hyp_h.to_bits()
        && stretch_ok
        && lo.oof_candidates.is_empty()
    {
        s.max_h = outer_c;
        s.single_pass_done = true;
        s.single_pass_size = lo.size;
        s.single_pass_overflow = lo.scrollable_overflow_rect;
        s.single_pass_baseline = lo.baselines.first;
    } else {
        s.max_h = s.max_h.max(outer_c);
    }
    s.eff_inner_h = s.max_h;
    s.outer_h = (s.max_h + s.inset_sum_h).max(s.inset_sum_h - s.scrollbar_gutter.y);
    s.measuring_cross = false;
    s.dom_cursor = 0;
    s.active_cursor = 0;
    None
}

/// Measures auto-cross children of an auto-height `fast_row`, evaluating the optional
/// `single_pass_active` candidate last via optimistic `PerformLayout(known.height = None)` so
/// `step_fast_row` can reuse its output directly whenever it establishes the row's cross size.
pub(super) fn step_fast_row_measure_cross(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut FastRowResumeState,
    child_out: &mut Option<LayoutOutput>,
) -> Option<StepOutcome> {
    if s.single_pass_waiting {
        let p = s.pending.take().expect("fast row single-pass pending");
        let lo = child_out.take().expect("fast row single-pass output");
        s.single_pass_waiting = false;
        return finish_single_pass_row_child(solver, s, p.fc, lo);
    }
    if let Some(p) = s.pending.take() {
        let lo = child_out.take().expect("fast row cross output");
        let hyp_h = lo.size.height.max(p.fc.cpb_cross);
        solver.store.scratch.fast_children[(s.fast_base + s.active_cursor) as usize].cross = hyp_h;
        s.max_h = s.max_h.max(hyp_h + p.fc.margin.vertical_axis_sum());
        s.dom_cursor += 1;
        s.active_cursor += 1;
    }
    while s.dom_cursor < s.count {
        let child = SlotId(solver.store.curr_children[(s.child_start + s.dom_cursor) as usize]);
        if solver.store.styles[child.0 as usize].box_generation_mode() == BoxGenerationMode::None {
            s.dom_cursor += 1;
            continue;
        }
        if s.active_cursor == s.single_pass_active {
            s.dom_cursor += 1;
            s.active_cursor += 1;
            continue;
        }
        let fc = solver.store.scratch.fast_children[(s.fast_base + s.active_cursor) as usize];
        if fc.is_auto_cross || fc.unmeasured_auto_cross {
            let mh = fc.margin.horizontal_axis_sum();
            let mv = fc.margin.vertical_axis_sum();
            let inp = LayoutInput {
                run_mode: RunMode::ComputeSize,
                sizing_mode: SizingMode::ContentSize,
                axis: RequestedAxis::Vertical,
                known_dimensions: Size { width: Some(fc.main), height: None },
                known_dimensions_are_definite: Size {
                    width: true,
                    height: fc.aself.keyword == AlignItemsKeyword::Stretch,
                },
                parent_size: Size { width: Some(s.eff_inner_w), height: None },
                available_space: Size {
                    width: AvailableSpace::Definite((s.outer_w - mh).max(0.0)),
                    height: s
                        .row_avail_h
                        .map_definite_value(|v| (v - mv).max(0.0))
                        .maybe_max(fc.cpb_cross),
                },
                vertical_margins_are_collapsible: Line::FALSE,
            };
            let Some(lo) = solver.try_eval_immediate(child, inp, false) else {
                s.pending = Some(PendingFastChild {
                    fc,
                    off_m: 0.0,
                    cx: 0.0,
                    cy: 0.0,
                    measuring_main: false,
                });
                return Some(StepOutcome::PushUncachedChild {
                    slot: child,
                    input: inp,
                    round_for_parent: false,
                });
            };
            let hyp_h = lo.size.height.max(fc.cpb_cross);
            solver.store.scratch.fast_children[(s.fast_base + s.active_cursor) as usize].cross =
                hyp_h;
            s.max_h = s.max_h.max(hyp_h + mv);
        }
        s.dom_cursor += 1;
        s.active_cursor += 1;
    }
    if s.single_pass_active != u32::MAX {
        let fc = solver.store.scratch.fast_children[(s.fast_base + s.single_pass_active) as usize];
        let inp = LayoutInput {
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::ContentSize,
            axis: RequestedAxis::Both,
            known_dimensions: Size { width: Some(fc.main), height: None },
            known_dimensions_are_definite: Size { width: true, height: false },
            parent_size: Size { width: Some(s.eff_inner_w), height: None },
            available_space: Size {
                width: AvailableSpace::Definite(
                    (s.outer_w - fc.margin.horizontal_axis_sum()).max(0.0),
                ),
                height: AvailableSpace::MaxContent,
            },
            vertical_margins_are_collapsible: Line::FALSE,
        };
        if let Some(lo) = solver.try_eval_immediate(s.single_pass_slot, inp, false) {
            return finish_single_pass_row_child(solver, s, fc, lo);
        }
        s.pending = Some(PendingFastChild {
            fc,
            off_m: 0.0,
            cx: 0.0,
            cy: 0.0,
            measuring_main: false,
        });
        s.single_pass_waiting = true;
        return Some(StepOutcome::PushUncachedChild {
            slot: s.single_pass_slot,
            input: inp,
            round_for_parent: false,
        });
    }
    s.eff_inner_h = s.max_h;
    let outer_h = (s.max_h + s.inset_sum_h).max(s.inset_sum_h - s.scrollbar_gutter.y);
    s.outer_h = outer_h;
    if s.compute_only {
        cleanup_fast_slice(solver, s.fast_base);
        return Some(StepOutcome::Done(LayoutOutput::from_outer_size(Size {
            width: s.outer_w,
            height: outer_h,
        })));
    }
    s.measuring_cross = false;
    s.dom_cursor = 0;
    s.active_cursor = 0;
    None
}
