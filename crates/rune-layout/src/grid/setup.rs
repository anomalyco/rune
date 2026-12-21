//! CSS Grid entry dispatcher and container setup (`UniformGrid` -> general unnamed Grid).

use crate::geom::{
    AbstractAxis, AvailableSpace, MaybeMath, MaybeResolve, Point, Rect, ResolveOrZero, Size,
};
use crate::length::GridTrack;
use crate::solver::aspect::{ContainerCtx, resolve_container_size_and_ratio};
use crate::solver::{LayoutSolver, StepOutcome};
use crate::store::{LayoutStore, SlotId};
use crate::types::{
    AlignContent, BoxSizing, Direction, LayoutInput, LayoutOutput, Overflow, RequestedAxis,
    RunMode, SizingMode,
};

use super::{
    GridResumeState, GridStep, auto_place, finite_or_zero, finite_pos_or_zero, step_grid, track,
    uniform,
};

#[derive(Clone, Copy)]
struct GridBoxMetrics {
    border: Rect<f32>,
    content_inset: Rect<f32>,
    scrollbar_gutter: Point<f32>,
    min_size: Size<Option<f32>>,
    max_size: Size<Option<f32>>,
    known_outer: Size<Option<f32>>,
    align_content: AlignContent,
    justify_content: AlignContent,
    direction: Direction,
    is_scroll: bool,
}

#[cold]
#[inline(never)]
fn evict_uniform_grid(store: &mut LayoutStore, key: u64) {
    store.uniform_grids.remove(&key);
}

#[cold]
#[inline(never)]
fn evict_uniform_grid_and_scan_oof(
    store: &mut LayoutStore,
    key: u64,
    start: usize,
    len: usize,
) -> bool {
    evict_uniform_grid(store, key);
    store.curr_children[start..start + len]
        .iter()
        .any(|&c| store.styles[c as usize].position().is_out_of_flow())
}

fn grid_has_oof_children(solver: &mut LayoutSolver<'_, '_>, node: SlotId) -> bool {
    let m = solver.store.meta[node.0 as usize];
    let start = m.child_start as usize;
    let len = m.child_len() as usize;
    let key = node.0 as u64;
    if !solver.store.uniform_grids.is_empty()
        && let Some(ug) = solver.store.uniform_grids.get(&key)
        && ug.sig.child_count == len
        && let Some(dirty) = ug.dirty.dirty_slice()
    {
        let mut has_oof = false;
        for &ord in dirty {
            if (ord as usize) >= len {
                has_oof = true;
                break;
            }
            let c = solver.store.curr_children[start + ord as usize] as usize;
            if solver.store.styles[c].position().is_out_of_flow() {
                has_oof = true;
                break;
            }
        }
        if has_oof {
            return evict_uniform_grid_and_scan_oof(solver.store, key, start, len);
        }
        return false;
    }
    let has_oof = solver.store.curr_children[start..start + len]
        .iter()
        .any(|&c| solver.store.styles[c as usize].position().is_out_of_flow());
    if has_oof && !solver.store.uniform_grids.is_empty() {
        evict_uniform_grid(solver.store, key);
    }
    has_oof
}

pub(crate) fn enter_grid(
    solver: &mut LayoutSolver<'_, '_>,
    node: SlotId,
    inputs: LayoutInput,
    ctx: ContainerCtx,
) -> (Option<GridResumeState>, StepOutcome) {
    let idx = node.0 as usize;
    let st = &solver.store.styles[idx];
    let (eff_size, ratio) = resolve_container_size_and_ratio(st, ctx);
    let padding = st.padding().resolve_or_zero(inputs.parent_size.width).map(finite_or_zero);
    let border = st.border().resolve_or_zero(inputs.parent_size.width).map(finite_or_zero);
    let pb_sum = (padding + border).sum_axes().map(finite_or_zero);
    let adj = if st.box_sizing() == BoxSizing::ContentBox { pb_sum } else { Size::ZERO };
    let finite = |v: Option<f32>| v.filter(|x| x.is_finite());
    let min_size = st.min_size().maybe_resolve(inputs.parent_size).maybe_apply_aspect_ratio(ratio).maybe_add(adj).map(finite);
    let max_size = st.max_size().maybe_resolve(inputs.parent_size).maybe_apply_aspect_ratio(ratio).maybe_add(adj).map(finite);
    let clamped_style = if inputs.sizing_mode == SizingMode::InherentSize {
        eff_size.maybe_resolve(inputs.parent_size).maybe_apply_aspect_ratio(ratio).maybe_add(adj).map(finite).maybe_clamp(min_size, max_size)
    } else {
        Size::NONE
    };
    let mm_def = min_size.zip_map(max_size, |a, b| match (a, b) {
        (Some(a), Some(b)) if b <= a => Some(a),
        _ => None,
    });
    let known_outer = inputs.known_dimensions.map(finite).or(mm_def.or(clamped_style).maybe_max(pb_sum));
    if inputs.run_mode == RunMode::ComputeSize {
        if let Size { width: Some(w), height: Some(h) } = known_outer {
            return (None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: w, height: h })));
        }
        if inputs.axis == RequestedAxis::Horizontal && let Some(w) = known_outer.width {
            return (None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: w, height: 0.0 })));
        }
        if inputs.axis == RequestedAxis::Vertical && let Some(h) = known_outer.height {
            return (None, StepOutcome::Done(LayoutOutput::from_outer_size(Size { width: 0.0, height: h })));
        }
    }

    let overflow = st.overflow();
    let is_scroll = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
    let sw = finite_pos_or_zero(st.scrollbar_width());
    let direction = st.direction();
    let scrollbar_gutter = overflow.transpose().map(|o| if o == Overflow::Scroll { sw } else { 0.0 });
    let mut content_inset = (padding + border).map(finite_or_zero);
    content_inset.bottom = finite_or_zero(content_inset.bottom + scrollbar_gutter.y);
    match direction {
        Direction::Ltr => content_inset.right = finite_or_zero(content_inset.right + scrollbar_gutter.x),
        Direction::Rtl => content_inset.left = finite_or_zero(content_inset.left + scrollbar_gutter.x),
    }
    let bx = GridBoxMetrics {
        border,
        content_inset,
        scrollbar_gutter,
        min_size,
        max_size,
        known_outer,
        align_content: st.align_content(),
        justify_content: st.justify_content(),
        direction,
        is_scroll,
    };

    let has_oof = grid_has_oof_children(solver, node);
    let keep_detail = solver.store.retain_grid_info || has_oof;
    let eff_inputs = LayoutInput { known_dimensions: known_outer, ..inputs };

    if !keep_detail && let Some((ust, oc)) = uniform::try_enter_uniform_grid(solver, node, eff_inputs) {
        match (ust, oc) {
            (None, done @ StepOutcome::Done(_)) => return (None, done),
            (Some(u), push @ StepOutcome::PushChild { .. }) => {
                return (
                    Some(GridResumeState {
                        node,
                        input: eff_inputs,
                        border: bx.border,
                        content_inset: bx.content_inset,
                        scrollbar_gutter: bx.scrollbar_gutter,
                        min_size: bx.min_size,
                        max_size: bx.max_size,
                        known_outer: bx.known_outer,
                        inner_size: Size::NONE,
                        avail_space: inputs.available_space,
                        align_content: bx.align_content,
                        justify_content: bx.justify_content,
                        direction: bx.direction,
                        is_scroll: bx.is_scroll,
                        keep_detail: false,
                        col_auto_fit: false,
                        row_auto_fit: false,
                        col_neg_implicit: 0,
                        col_explicit: 0,
                        col_count: 0,
                        row_neg_implicit: 0,
                        row_explicit: 0,
                        row_count: 0,
                        col_base: 0,
                        col_end: 0,
                        row_base: 0,
                        row_end: 0,
                        item_base: 0,
                        item_end: 0,
                        container_size: Size::ZERO,
                        step: GridStep::Uniform(u),
                    }),
                    push,
                );
            }
            _ => unreachable!(),
        }
    }

    enter_general_grid(solver, node, eff_inputs, &bx, keep_detail)
}

#[cold]
#[inline(never)]
fn enter_general_grid(
    solver: &mut LayoutSolver<'_, '_>,
    node: SlotId,
    eff_inputs: LayoutInput,
    bx: &GridBoxMetrics,
    keep_detail: bool,
) -> (Option<GridResumeState>, StepOutcome) {
    let idx = node.0 as usize;
    let inset_sum = bx.content_inset.sum_axes().map(finite_or_zero);
    let inner_size = bx.known_outer.maybe_sub(inset_sum).maybe_max(Size::ZERO);
    let avail_space = Size {
        width: bx.known_outer
            .width
            .map(|w| AvailableSpace::Definite((w - inset_sum.width).max(0.0)))
            .unwrap_or_else(|| eff_inputs.available_space.width.maybe_sub(inset_sum.width).maybe_max(0.0))
            .maybe_clamp(bx.min_size.width.maybe_sub(inset_sum.width), bx.max_size.width.maybe_sub(inset_sum.width)),
        height: bx.known_outer
            .height
            .map(|h| AvailableSpace::Definite((h - inset_sum.height).max(0.0)))
            .unwrap_or_else(|| eff_inputs.available_space.height.maybe_sub(inset_sum.height).maybe_max(0.0))
            .maybe_clamp(bx.min_size.height.maybe_sub(inset_sum.height), bx.max_size.height.maybe_sub(inset_sum.height)),
    };
    let store = &mut *solver.store;
    let st = &store.styles[idx];
    let gap_style = st.gap();
    let flow = st.grid_auto_flow();
    let col_gap_px = gap_style.width.resolve_or_zero(inner_size.width.or(avail_space.width.into_option())).max(0.0);
    let row_gap_px = gap_style.height.resolve_or_zero(inner_size.height.or(avail_space.height.into_option())).max(0.0);

    let gs = st.grid_style();
    let exp_cols = auto_place::expand_axis(
        gs.and_then(|g| g.cols.as_ref()),
        inner_size.width,
        bx.min_size.width.maybe_sub(inset_sum.width),
        bx.max_size.width.maybe_sub(inset_sum.width).or(avail_space.width.into_option()),
        col_gap_px,
    );
    let exp_rows = auto_place::expand_axis(
        gs.and_then(|g| g.rows.as_ref()),
        inner_size.height,
        bx.min_size.height.maybe_sub(inset_sum.height),
        bx.max_size.height.maybe_sub(inset_sum.height).or(avail_space.height.into_option()),
        row_gap_px,
    );
    let (col_auto_fit, row_auto_fit) = (exp_cols.is_auto_fit, exp_rows.is_auto_fit);
    let auto_cols: &[GridTrack] = gs.map_or(&[], |g| g.auto_cols());
    let auto_rows: &[GridTrack] = gs.map_or(&[], |g| g.auto_rows());
    let col_base = store.scratch.grid_cols.len() as u32;
    let row_base = store.scratch.grid_rows.len() as u32;
    let item_base = store.scratch.grid_items.len() as u32;
    let counts = auto_place::collect_and_place(
        &store.meta,
        &store.styles,
        &store.curr_children,
        &mut store.scratch,
        node,
        exp_cols.tracks,
        exp_rows.tracks,
        auto_cols,
        auto_rows,
        flow,
        gap_style.width,
        gap_style.height,
    );
    let col_end = store.scratch.grid_cols.len() as u32;
    let row_end = store.scratch.grid_rows.len() as u32;
    let item_end = store.scratch.grid_items.len() as u32;

    let mut state = GridResumeState {
        node,
        input: eff_inputs,
        border: bx.border,
        content_inset: bx.content_inset,
        scrollbar_gutter: bx.scrollbar_gutter,
        min_size: bx.min_size,
        max_size: bx.max_size,
        known_outer: bx.known_outer,
        inner_size,
        avail_space,
        align_content: bx.align_content,
        justify_content: bx.justify_content,
        direction: bx.direction,
        is_scroll: bx.is_scroll,
        keep_detail,
        col_auto_fit,
        row_auto_fit,
        col_neg_implicit: counts.col_neg_implicit,
        col_explicit: counts.col_explicit,
        col_count: counts.col_count,
        row_neg_implicit: counts.row_neg_implicit,
        row_explicit: counts.row_explicit,
        row_count: counts.row_count,
        col_base,
        col_end,
        row_base,
        row_end,
        item_base,
        item_end,
        container_size: Size::ZERO,
        step: GridStep::SizeTracks {
            axis: AbstractAxis::Inline,
            pass: 0,
            use_other_base: false,
            stage: track::TrackStage::Init,
            pending: None,
            saved_col_sum: 0.0,
        },
    };
    match step_grid(solver, &mut state, None) {
        done @ StepOutcome::Done(_) => (None, done),
        push @ (StepOutcome::PushChild { .. } | StepOutcome::PushUncachedChild { .. }) => (Some(state), push),
    }
}
