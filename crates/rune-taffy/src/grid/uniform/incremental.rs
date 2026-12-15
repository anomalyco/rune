//! `O(dirty)` incremental validation and placement for cached uniform fixed-track CSS Grids.

#![forbid(unsafe_code)]

use taffy::geometry::Rect;
use taffy::tree::{
    LayoutGridContainer, LayoutInput, LayoutOutput, NodeId, OofCandidates, RunMode,
    TraversePartialTree,
};

use crate::store::{MAX_UNIFORM_GRID_DIRTY, UniformDirtyEvent};
use crate::style::CompactStyle;
use crate::view::LayoutStoreView;

#[cfg(test)]
use super::UNIFORM_GRID_INCREMENTAL_HITS;
use super::{
    UniformGridCtx, UniformRowSpec, build_uniform_sig, compute_uniform_size_output,
    finish_uniform_output, place_uniform_child, validate_child_counted,
};

pub(super) enum IncrementalOutcome {
    Done(LayoutOutput),
    NonUniform,
    FallbackFull,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn try_incremental_uniform_grid<F>(
    view: &mut LayoutStoreView<'_, F>,
    node: NodeId,
    ctx: &UniformGridCtx,
    cols: usize,
    rows: usize,
    child_count: usize,
    col_w: f32,
    col_gap: f32,
    row_gap: f32,
    row_spec: UniformRowSpec,
) -> IncrementalOutcome
where
    F: FnMut(LayoutInput, Option<usize>, &CompactStyle) -> LayoutOutput,
{
    let node_key = u64::from(node);
    let Some(cached_ref) = view.store.uniform_grids.get(&node_key) else {
        return IncrementalOutcome::FallbackFull;
    };
    let (expected_auto, expected_row_h) = match row_spec {
        UniformRowSpec::Fixed { row_h, .. } => (false, row_h.to_bits()),
        UniformRowSpec::AutoFromItems => (true, cached_ref.sig.row_h),
    };
    if cached_ref.sig.cols != cols
        || cached_ref.sig.rows != rows
        || cached_ref.sig.child_count != child_count
        || cached_ref.sig.col_w != col_w.to_bits()
        || cached_ref.sig.col_gap != col_gap.to_bits()
        || cached_ref.sig.row_gap != row_gap.to_bits()
        || cached_ref.sig.rows_are_auto != expected_auto
        || cached_ref.sig.row_h != expected_row_h
        || cached_ref.sig.align_items != ctx.align_items
    {
        return IncrementalOutcome::FallbackFull;
    }
    let Some(dirty_slice) = cached_ref.dirty.dirty_slice() else {
        return IncrementalOutcome::FallbackFull;
    };
    let dirty_len = dirty_slice.len();
    let mut dirty_indices = [0u32; MAX_UNIFORM_GRID_DIRTY];
    dirty_indices[..dirty_len].copy_from_slice(dirty_slice);
    let row_h = f32::from_bits(cached_ref.sig.row_h);
    let rows_are_auto = cached_ref.sig.rows_are_auto;
    if ctx.inputs.run_mode == RunMode::PerformLayout
        && cached_ref.sig
            != build_uniform_sig(
                ctx,
                cols,
                rows,
                child_count,
                col_w,
                row_h,
                col_gap,
                row_gap,
                rows_are_auto,
            )
    {
        return IncrementalOutcome::FallbackFull;
    }

    for &ord in &dirty_indices[..dirty_len] {
        let order = ord as usize;
        if order >= child_count {
            return IncrementalOutcome::FallbackFull;
        }
        let child = view.get_child_id(node, order);
        let cs = view.get_grid_child_style(child);
        let Some(eff_h) = validate_child_counted(&cs, ctx.align_items) else {
            return IncrementalOutcome::NonUniform;
        };
        if rows_are_auto && eff_h.to_bits() != row_h.to_bits() {
            return if child_count == 1 {
                IncrementalOutcome::FallbackFull
            } else {
                IncrementalOutcome::NonUniform
            };
        }
    }

    if ctx.inputs.run_mode == RunMode::ComputeSize {
        let Some((_, _, _, Some(out))) = compute_uniform_size_output(
            ctx,
            cols,
            rows,
            col_w,
            row_h,
            col_gap,
            row_gap,
            rows_are_auto,
        ) else {
            return IncrementalOutcome::NonUniform;
        };
        #[cfg(test)]
        UNIFORM_GRID_INCREMENTAL_HITS.with(|c| c.set(c.get().wrapping_add(1)));
        return IncrementalOutcome::Done(out);
    }

    debug_assert!(!view.in_whole_rows_col);
    let Some(mut cached) = view.store.uniform_grids.remove(&node_key) else {
        return IncrementalOutcome::FallbackFull;
    };
    let mut dirty_contribs = [(0u32, Rect::ZERO); MAX_UNIFORM_GRID_DIRTY];
    for (slot_idx, &ord) in dirty_indices[..dirty_len].iter().enumerate() {
        let order = ord as usize;
        let col_left = cached.col_offsets[order % cols];
        let row_top = cached.row_offsets[order / cols];
        let child = view.get_child_id(node, order);
        let (y_without_rel, baseline, contrib, item_cands) = place_uniform_child(
            view,
            ctx,
            order,
            child,
            col_left,
            col_left + col_w,
            row_top,
            row_top + row_h,
        );
        if !item_cands.is_empty() {
            return IncrementalOutcome::NonUniform;
        }
        if order == 0 {
            cached.first_y = y_without_rel;
            cached.first_h = baseline;
        }
        dirty_contribs[slot_idx] = (ord, contrib);
    }
    if !cached
        .overflow
        .apply_incremental(&dirty_contribs[..dirty_len])
    {
        return IncrementalOutcome::FallbackFull;
    }
    cached.dirty.step(UniformDirtyEvent::Solved);
    let out = finish_uniform_output(
        view,
        node,
        ctx,
        cached.container_border_box,
        cached.overflow.rect,
        cached.first_y,
        cached.first_h,
        OofCandidates::new(),
    );
    view.store.uniform_grids.insert(node_key, cached);
    #[cfg(test)]
    UNIFORM_GRID_INCREMENTAL_HITS.with(|c| c.set(c.get().wrapping_add(1)));
    IncrementalOutcome::Done(out)
}
