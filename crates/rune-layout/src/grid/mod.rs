//! Lazy-hooked iterative CSS Grid solver (`UniformGrid` fast path -> general unnamed CSS Grid).

mod auto_place;
mod measure;
mod place;
mod setup;
mod track;
mod uniform;

#[cfg(test)]
pub(crate) use auto_place::Occupancy;
pub(crate) use setup::enter_grid;

use crate::geom::{AbstractAxis, AvailableSpace, Line, MaybeMath, Point, Rect, Size};
use crate::solver::root::clear_hidden_subtree;
use crate::solver::{LayoutSolver, StepOutcome};
use crate::store::SlotId;
use crate::types::{
    AlignContent, AlignItemsKeyword, AxisStaticAlign, AxisStaticEdge,
    AxisStaticPosition, Baselines, BoxGenerationMode, DetailedLayoutInfo, Direction,
    Layout, LayoutInput, LayoutOutput, OofCandidate, OofCandidates,
    OofPositioningArea, RequestedAxis, RunMode,
};

#[derive(Debug, Clone)]
pub(super) enum GridStep {
    Uniform(uniform::UniformResumeState),
    SizeTracks {
        axis: AbstractAxis,
        pass: u8,
        use_other_base: bool,
        stage: track::TrackStage,
        pending: Option<(u32, measure::MeasureKind, f32, Option<f32>)>,
        saved_col_sum: f32,
    },
    Baselines {
        cursor: u32,
        waiting: bool,
        baseline_base: u32,
    },
    FinalPlace {
        cursor: u32,
        waiting: bool,
        baseline_base: u32,
        overflow_rect: Rect<f32>,
        first_baseline: Option<f32>,
        first_baseline_row: u16,
        oof_candidates: OofCandidates,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct GridResumeState {
    pub(super) node: SlotId,
    pub(super) input: LayoutInput,
    pub(super) border: Rect<f32>,
    pub(super) content_inset: Rect<f32>,
    pub(super) scrollbar_gutter: Point<f32>,
    pub(super) min_size: Size<Option<f32>>,
    pub(super) max_size: Size<Option<f32>>,
    pub(super) known_outer: Size<Option<f32>>,
    pub(super) inner_size: Size<Option<f32>>,
    pub(super) avail_space: Size<AvailableSpace>,
    pub(super) align_content: AlignContent,
    pub(super) justify_content: AlignContent,
    pub(super) direction: Direction,
    pub(super) is_scroll: bool,
    pub(super) keep_detail: bool,
    pub(super) col_auto_fit: bool,
    pub(super) row_auto_fit: bool,
    pub(super) col_neg_implicit: u16,
    pub(super) col_explicit: u16,
    pub(super) col_count: u16,
    pub(super) row_neg_implicit: u16,
    pub(super) row_explicit: u16,
    pub(super) row_count: u16,
    pub(super) col_base: u32,
    pub(super) col_end: u32,
    pub(super) row_base: u32,
    pub(super) row_end: u32,
    pub(super) item_base: u32,
    pub(super) item_end: u32,
    pub(super) container_size: Size<f32>,
    pub(super) step: GridStep,
}


pub(crate) fn step_grid(
    solver: &mut LayoutSolver<'_, '_>,
    s: &mut GridResumeState,
    mut child_out: Option<LayoutOutput>,
) -> StepOutcome {
    loop {
        match &mut s.step {
            GridStep::Uniform(u) => return uniform::step_uniform_grid(solver, u, child_out.take()),
            GridStep::SizeTracks { axis, pass, use_other_base, stage, pending, saved_col_sum } => {
                let ax = *axis;
                let ps = *pass;
                let uob = *use_other_base;
                if let Some((item_idx, kind, extra_m, clamp)) = pending.take() {
                    let raw = child_out.take().expect("grid track measure").size.get(ax);
                    measure::record_measured(solver, item_idx as usize, ax, kind, raw, extra_m, clamp);
                }
                let align = match ax {
                    AbstractAxis::Inline => s.justify_content,
                    AbstractAxis::Block => s.align_content,
                };
                if let Err(req) = track::step_size_tracks(
                    solver,
                    ax,
                    stage,
                    (s.col_base as usize, s.col_end as usize),
                    (s.row_base as usize, s.row_end as usize),
                    (s.item_base as usize, s.item_end as usize),
                    s.inner_size,
                    s.avail_space,
                    uob,
                    if ax == AbstractAxis::Inline && s.col_auto_fit {
                        let st = s.col_neg_implicit as usize;
                        Some(st..st + s.col_explicit as usize)
                    } else if ax == AbstractAxis::Block && s.row_auto_fit {
                        let st = s.row_neg_implicit as usize;
                        Some(st..st + s.row_explicit as usize)
                    } else {
                        None
                    },
                    s.min_size.get(ax).maybe_sub(s.content_inset.grid_axis_sum(ax)),
                    s.max_size.get(ax).maybe_sub(s.content_inset.grid_axis_sum(ax)),
                    align,
                ) {
                    *pending = Some((req.item_idx, req.kind, req.extra_margin, req.clamp));
                    return StepOutcome::PushChild { slot: req.slot, input: req.input, round_for_parent: false };
                }
                if ax == AbstractAxis::Inline {
                    let col_sum: f32 = solver.store.scratch.grid_cols[s.col_base as usize..s.col_end as usize]
                        .iter()
                        .map(|t| t.base_size)
                        .sum();
                    if s.input.run_mode == RunMode::ComputeSize && s.input.axis == RequestedAxis::Horizontal {
                        let w = resolve_outer_axis(
                            s.known_outer.width,
                            col_sum,
                            s.content_inset.horizontal_axis_sum(),
                            s.min_size.width,
                            s.max_size.width,
                        );
                        cleanup_grid(solver, s, None);
                        return StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: w, height: 0.0 }));
                    }
                    if ps == 1 && (col_sum - *saved_col_sum).abs() <= 1e-3 {
                        if let Some(early) = maybe_finish_compute_size(solver, s) {
                            return early;
                        }
                        begin_placement(solver, s);
                    } else {
                        s.step = GridStep::SizeTracks {
                            axis: AbstractAxis::Block,
                            pass: ps,
                            use_other_base: true,
                            stage: track::TrackStage::Init,
                            pending: None,
                            saved_col_sum: col_sum,
                        };
                    }
                } else {
                    let need_recol = ps == 0
                        && solver.store.scratch.grid_cols[s.col_base as usize..s.col_end as usize]
                            .iter()
                            .any(|t| !t.is_gutter && t.has_intrinsic())
                        && solver.store.scratch.grid_items[s.item_base as usize..s.item_end as usize]
                            .iter()
                            .any(|it| it.aspect_ratio.is_some());
                    if need_recol {
                        let prev = *saved_col_sum;
                        s.step = GridStep::SizeTracks {
                            axis: AbstractAxis::Inline,
                            pass: 1,
                            use_other_base: true,
                            stage: track::TrackStage::Init,
                            pending: None,
                            saved_col_sum: prev,
                        };
                    } else {
                        if let Some(early) = maybe_finish_compute_size(solver, s) {
                            return early;
                        }
                        begin_placement(solver, s);
                    }
                }
            }
            GridStep::Baselines { cursor, waiting, baseline_base } => {
                let bb = *baseline_base as usize;
                let mut cur = *cursor;
                while cur < s.item_end {
                    let it = solver.store.scratch.grid_items[cur as usize];
                    if it.align_self.keyword != AlignItemsKeyword::Baseline {
                        cur += 1;
                        continue;
                    }
                    let lo = if *waiting {
                        *waiting = false;
                        child_out.take().expect("grid baseline child")
                    } else {
                        let area = place::item_grid_area(
                            &solver.store.scratch.grid_cols[s.col_base as usize..s.col_end as usize],
                            &solver.store.scratch.grid_rows[s.row_base as usize..s.row_end as usize],
                            &it,
                        );
                        let prep = place::prepare_item_placement(&it, area);
                        let slot = SlotId::from_node(it.node);
                        if let Some(out) = solver.try_eval_immediate(slot, prep.input, false) {
                            out
                        } else {
                            *cursor = cur;
                            *waiting = true;
                            return StepOutcome::PushChild { slot, input: prep.input, round_for_parent: false };
                        }
                    };
                    let b = place::grid_child_baseline(lo.baselines.first, lo.size.height, it.overflow.y);
                    solver.store.scratch.grid_items[cur as usize].baseline = Some(b);
                    let r = it.row_start as usize;
                    if bb + r < solver.store.scratch.grid_baselines.len() {
                        solver.store.scratch.grid_baselines[bb + r] =
                            solver.store.scratch.grid_baselines[bb + r].max(b);
                    }
                    cur += 1;
                }
                s.step = GridStep::FinalPlace {
                    cursor: s.item_base,
                    waiting: false,
                    baseline_base: bb as u32,
                    overflow_rect: Rect::ZERO,
                    first_baseline: None,
                    first_baseline_row: u16::MAX,
                    oof_candidates: OofCandidates::new(),
                };
            }
            GridStep::FinalPlace {
                cursor, waiting, baseline_base, overflow_rect, first_baseline,
                first_baseline_row, oof_candidates,
            } => {
                let bb = *baseline_base as usize;
                while *cursor < s.item_end {
                    let it = solver.store.scratch.grid_items[*cursor as usize];
                    let area = place::item_grid_area(
                        &solver.store.scratch.grid_cols[s.col_base as usize..s.col_end as usize],
                        &solver.store.scratch.grid_rows[s.row_base as usize..s.row_end as usize],
                        &it,
                    );
                    let prep = place::prepare_item_placement(&it, area);
                    let slot = SlotId::from_node(it.node);
                    let mut lo = if *waiting {
                        *waiting = false;
                        child_out.take().expect("grid final child")
                    } else if let Some(out) = solver.try_eval_immediate(slot, prep.input, false) {
                        out
                    } else {
                        *waiting = true;
                        return StepOutcome::PushChild { slot, input: prep.input, round_for_parent: false };
                    };
                    let aw = (area.right - area.left).max(0.0);
                    let ah = (area.bottom - area.top).max(0.0);
                    let (ins_h, ins_v) = {
                        let ins = solver.store.styles[slot.0 as usize].inset();
                        (
                            ins.horizontal_components()
                                .map(|v| v.resolve_to_option(Some(aw)).map(finite_or_zero)),
                            ins.vertical_components()
                                .map(|v| v.resolve_to_option(Some(ah)).map(finite_or_zero)),
                        )
                    };
                    let row_max_b = solver
                        .store
                        .scratch
                        .grid_baselines
                        .get(bb + it.row_start as usize)
                        .copied()
                        .filter(|v| v.is_finite());
                    let (layout, contrib, y_no_rel, base) = place::finalize_item_layout(
                        &it, &prep, ins_h, ins_v, row_max_b, s.border, s.is_scroll, &lo,
                    );
                    let mut cands = lo.oof_candidates.take();
                    if !cands.is_empty() {
                        cands.translate(layout.location);
                        oof_candidates.append(&mut cands);
                    }
                    solver.store.set_box_layout(slot.0 as usize, &layout);
                    solver.store.scratch.grid_items[*cursor as usize].y_position = y_no_rel;
                    *overflow_rect = overflow_rect.union(contrib);
                    if it.row_start < *first_baseline_row {
                        *first_baseline_row = it.row_start;
                        *first_baseline = Some(y_no_rel + base);
                    }
                    *cursor += 1;
                }
                let mut ov_rect = *overflow_rect;
                let fb = *first_baseline;
                let mut cands = oof_candidates.take();
                let is_rtl = s.direction.is_rtl();
                if s.is_scroll {
                    ov_rect.right += if is_rtl {
                        s.content_inset.left - s.border.left - s.scrollbar_gutter.x
                    } else {
                        s.content_inset.right - s.border.right - s.scrollbar_gutter.x
                    };
                    ov_rect.bottom += s.content_inset.bottom - s.border.bottom - s.scrollbar_gutter.y;
                }
                let abs_inset = s.border
                    + Rect {
                        left: if is_rtl { s.scrollbar_gutter.x } else { 0.0 },
                        right: if is_rtl { 0.0 } else { s.scrollbar_gutter.x },
                        top: 0.0,
                        bottom: s.scrollbar_gutter.y,
                    };
                let abs_area = s.container_size - abs_inset.sum_axes();
                let abs_offset = Point { x: abs_inset.left, y: abs_inset.top };
                let m = solver.store.meta[s.node.0 as usize];
                let c_start = m.child_start as usize;
                let c_len = m.child_len() as usize;
                for order in 0..c_len {
                    let child = SlotId(solver.store.curr_children[c_start + order]);
                    let cs = &solver.store.styles[child.0 as usize];
                    if cs.box_generation_mode() == BoxGenerationMode::None {
                        solver.store.set_box_layout(child.0 as usize, &Layout::with_order(order as u32));
                        clear_hidden_subtree(solver.store, child);
                        continue;
                    }
                    let pos = cs.position();
                    if pos.is_out_of_flow() {
                        cands.push(OofCandidate {
                            node: child.to_node(),
                            order: order as u32,
                            position: pos,
                            static_position: Point {
                                x: AxisStaticPosition {
                                    area: Line { start: abs_offset.x, end: abs_offset.x + abs_area.width },
                                    align: AxisStaticAlign::from_keyword(AxisStaticEdge::Start),
                                },
                                y: AxisStaticPosition {
                                    area: Line { start: abs_offset.y, end: abs_offset.y + abs_area.height },
                                    align: AxisStaticAlign::from_keyword(AxisStaticEdge::Start),
                                },
                            },
                        });
                    }
                }
                let node_key = s.node.0 as u64;
                if s.keep_detail || !cands.is_empty() {
                    let store = &mut *solver.store;
                    let entry = store
                        .grid_infos
                        .entry(node_key)
                        .or_insert_with(|| DetailedLayoutInfo::Grid(Box::default()));
                    if matches!(entry, DetailedLayoutInfo::None) {
                        *entry = DetailedLayoutInfo::Grid(Box::default());
                    }
                    let DetailedLayoutInfo::Grid(info) = entry else { unreachable!() };
                    place::fill_detailed_grid_info(
                        info,
                        &store.scratch.grid_cols[s.col_base as usize..s.col_end as usize],
                        &store.scratch.grid_rows[s.row_base as usize..s.row_end as usize],
                        &store.scratch.grid_items[s.item_base as usize..s.item_end as usize],
                        s.col_neg_implicit,
                        s.col_explicit,
                        s.col_count,
                        s.row_neg_implicit,
                        s.row_explicit,
                        s.row_count,
                    );
                } else if !solver.store.grid_infos.is_empty() {
                    solver.store.grid_infos.remove(&node_key);
                }
                let mut out = LayoutOutput::from_sizes_and_baselines(
                    s.container_size,
                    ov_rect,
                    Baselines::from_first(fb),
                );
                out.oof_candidates = cands;
                out.oof_positioning_area = Some(OofPositioningArea { size: abs_area, offset: abs_offset });
                cleanup_grid(solver, s, Some(bb));
                return StepOutcome::Done(out);
            }
        }
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn finite_pos_or_zero(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
fn resolve_outer_axis(
    known: Option<f32>,
    track_sum: f32,
    inset: f32,
    min_size: Option<f32>,
    max_size: Option<f32>,
) -> f32 {
    let inset = finite_or_zero(inset);
    let track_sum = finite_or_zero(track_sum);
    let content = track_sum + inset;
    let fallback = if content.is_finite() { content } else { inset };
    let base = known.filter(|v| v.is_finite()).unwrap_or(fallback);
    let min = min_size.filter(|v| v.is_finite());
    let max = max_size.filter(|v| v.is_finite()).map(|v| min.map_or(v, |lo| v.max(lo)));
    base.maybe_clamp(min, max).max(inset)
}

fn maybe_finish_compute_size(solver: &mut LayoutSolver<'_, '_>, s: &mut GridResumeState) -> Option<StepOutcome> {
    if s.input.run_mode != RunMode::ComputeSize {
        return None;
    }
    let col_sum: f32 = solver.store.scratch.grid_cols[s.col_base as usize..s.col_end as usize].iter().map(|t| t.base_size).sum();
    let row_sum: f32 = solver.store.scratch.grid_rows[s.row_base as usize..s.row_end as usize].iter().map(|t| t.base_size).sum();
    let inset_sum = s.content_inset.sum_axes();
    let w = resolve_outer_axis(s.known_outer.width, col_sum, inset_sum.width, s.min_size.width, s.max_size.width);
    let h = resolve_outer_axis(s.known_outer.height, row_sum, inset_sum.height, s.min_size.height, s.max_size.height);
    cleanup_grid(solver, s, None);
    Some(StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: w, height: h })))
}

fn begin_placement(solver: &mut LayoutSolver<'_, '_>, s: &mut GridResumeState) {
    let col_sum: f32 = solver.store.scratch.grid_cols[s.col_base as usize..s.col_end as usize].iter().map(|t| t.base_size).sum();
    let row_sum: f32 = solver.store.scratch.grid_rows[s.row_base as usize..s.row_end as usize].iter().map(|t| t.base_size).sum();
    let inset_sum = s.content_inset.sum_axes();
    let w = resolve_outer_axis(s.known_outer.width, col_sum, inset_sum.width, s.min_size.width, s.max_size.width);
    let h = resolve_outer_axis(s.known_outer.height, row_sum, inset_sum.height, s.min_size.height, s.max_size.height);
    s.container_size = Size { width: w, height: h };
    let iw = (w - inset_sum.width).max(0.0);
    let ih = (h - inset_sum.height).max(0.0);
    let sc = &mut solver.store.scratch;
    track::align_tracks(&mut sc.grid_cols[s.col_base as usize..s.col_end as usize], s.content_inset.left, iw, s.justify_content);
    track::align_tracks(&mut sc.grid_rows[s.row_base as usize..s.row_end as usize], s.content_inset.top, ih, s.align_content);
    let any_baseline = sc.grid_items[s.item_base as usize..s.item_end as usize]
        .iter()
        .any(|it| it.align_self.keyword == AlignItemsKeyword::Baseline);
    let bb = sc.grid_baselines.len();
    if any_baseline {
        sc.grid_baselines.resize(bb + s.row_count as usize, f32::NEG_INFINITY);
        s.step = GridStep::Baselines { cursor: s.item_base, waiting: false, baseline_base: bb as u32 };
    } else {
        s.step = GridStep::FinalPlace {
            cursor: s.item_base,
            waiting: false,
            baseline_base: bb as u32,
            overflow_rect: Rect::ZERO,
            first_baseline: None,
            first_baseline_row: u16::MAX,
            oof_candidates: OofCandidates::new(),
        };
    }
}

fn cleanup_grid(solver: &mut LayoutSolver<'_, '_>, s: &GridResumeState, baseline_base: Option<usize>) {
    solver.store.scratch.note_grid_peaks();
    solver.store.scratch.grid_cols.truncate(s.col_base as usize);
    solver.store.scratch.grid_rows.truncate(s.row_base as usize);
    solver.store.scratch.grid_items.truncate(s.item_base as usize);
    if let Some(bb) = baseline_base {
        solver.store.scratch.grid_baselines.truncate(bb);
    }
}
