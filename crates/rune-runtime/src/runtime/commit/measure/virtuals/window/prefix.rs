//! Demand-driven prefix bootstrap eligibility, sizing, and extension helpers for
//! [`Measurement::window`].

use super::*;
use crate::el::virtual_list::{PrefixBootstrap, RowKey, VirtualList};
use crate::el::virtual_rows::RowSource;
use crate::states::StatesRef;

/// Read-only snapshot of per-window inputs used to decide prefix bootstrap eligibility without
/// borrowing `self.virtuals` alongside `v`.
pub(super) struct PrefixContext<'a> {
    pub commits: u64,
    pub committing: bool,
    pub state_unchanged: bool,
    pub pass: Pass,
    pub focused: Option<&'a str>,
    pub path: &'a str,
    pub el: &'a El,
    pub v: &'a VirtualList,
    pub rows: &'a RowSource,
    pub estimate: f32,
    pub offset: f64,
    pub raw_scroll_offset: f64,
    pub target_grid_cols: usize,
    pub has_target_full_rows: bool,
    pub restored: bool,
    pub pinned: bool,
    pub held: bool,
    pub force_all: bool,
    pub eager_fill: bool,
    pub is_rtl: bool,
    pub resize_proportion: bool,
    pub has_pending_scroll_request: bool,
    pub prev_prefix_total: Option<usize>,
    pub version: Option<u64>,
    pub prev_version: Option<u64>,
    pub selected_row: Option<&'a str>,
}

/// Returns `true` only when `focused` points inside a direct row of the virtual list at `path`
/// whose decoded key is absent from `v.keys` (so focusing a sibling input does not disable
/// demand-driven prefix hydration).
#[inline]
pub(super) fn focus_under_path_missing_from_prefix(
    focused: Option<&str>,
    path: &str,
    v: &VirtualList,
) -> bool {
    let Some(rest) = focused
        .and_then(|f| f.strip_prefix(path))
        .and_then(|r| r.strip_prefix('/'))
    else {
        return false;
    };
    let seg = rest.split_once('/').map_or(rest, |(head, _)| head);
    match crate::runtime::commit::path::decode_key_segment(seg) {
        Some(key) => v.index_of(key.as_ref()).is_none(),
        None => true,
    }
}

/// Returns `true` when `selected_row` names a key not currently present in `v.keys`.
#[inline]
pub(super) fn selected_row_missing_from_prefix(
    selected_row: Option<&str>,
    v: &VirtualList,
) -> bool {
    selected_row.is_some_and(|key| v.index_of(key).is_none())
}

#[inline]
fn common_eligible(ctx: &PrefixContext<'_>) -> bool {
    !ctx.restored
        && ctx.v.grid_cols == ctx.target_grid_cols
        && !ctx.pinned
        && !ctx.held
        && !ctx.force_all
        && !ctx.eager_fill
        && (ctx.v.keep_mounted_up_to == 0 || !ctx.v.keeps_all_mounted_for(ctx.rows.count))
        && !ctx.is_rtl
        && !ctx.resize_proportion
        && !ctx.has_pending_scroll_request
        && (!ctx.v.no_anchor || ctx.v.fill_mode() == crate::el::VirtualFill::Lazy)
        && ctx.el.cold.virtual_row_heights.is_none()
        && ctx.el.cold.virtual_row_estimates.is_none()
        && ctx.v.sticky_headers.is_none()
        && !ctx.has_target_full_rows
        && !focus_under_path_missing_from_prefix(ctx.focused, ctx.path, ctx.v)
        && ctx.v.selection.pins.rows().is_empty()
        && !selected_row_missing_from_prefix(ctx.selected_row, ctx.v)
}

/// Initial Frame-0 prefix item cap (or retry extension target when rows measure shorter than
/// estimated on `Pass::Retry { n: ..=4 }`).
pub(super) fn frame0_prefix_cap(ctx: &PrefixContext<'_>) -> Option<usize> {
    let allow_pass = ctx.pass.spreads_rows()
        || (matches!(ctx.pass, Pass::Retry { n: ..=4 })
            && !ctx.v.keys.is_empty()
            && ctx.v.keys.len() < ctx.rows.count);
    let eligible = ctx.commits == 0
        && ctx.committing
        && allow_pass
        && ctx.v.shown.is_empty()
        && ctx.offset == 0.0
        && ctx.raw_scroll_offset == 0.0
        && common_eligible(ctx);
    if !eligible {
        return None;
    }
    let cap = crate::el::virtual_rows::frame0_prefix_cap(
        ctx.rows.count,
        ctx.v.viewport,
        ctx.v.overscan_vp(),
        ctx.estimate,
        ctx.v.gap_val(),
        ctx.target_grid_cols,
    )?;
    if !ctx.pass.spreads_rows() {
        let target = if ctx.v.viewport_uncovered(ctx.offset, ctx.pinned) {
            ctx.v
                .prefix_hydration_target_with_estimate(ctx.offset, ctx.estimate)
                .max(cap)
        } else {
            ctx.v.keys.len().max(cap)
        };
        return (target <= ctx.rows.count).then_some(target);
    }
    Some(cap)
}

/// Continuation prefix target for an already prefix-bootstrapped list when either state is
/// unchanged or `virtual_rows_version` matches the previous commit.
pub(super) fn keep_prefix_target(ctx: &PrefixContext<'_>, has_frame0_cap: bool) -> Option<usize> {
    let total = ctx.prev_prefix_total?;
    let keep_eligible = !has_frame0_cap
        && (ctx.state_unchanged || (ctx.version.is_some() && ctx.version == ctx.prev_version))
        && total == ctx.rows.count
        && !ctx.v.keys.is_empty()
        && ctx.v.keys.len() < ctx.rows.count
        && common_eligible(ctx);
    if !keep_eligible {
        return None;
    }
    let target = ctx
        .v
        .prefix_hydration_target_with_estimate(ctx.offset, ctx.estimate);
    Some(target.min(ctx.rows.count))
}

/// Captures the scroll anchor for `offset` before extending a prefix in place.
#[inline]
pub(super) fn prefix_anchor(v: &VirtualList, offset: Option<f64>) -> Option<(RowKey, f64)> {
    let vp = f64::from(v.viewport);
    offset
        .filter(|&o| v.anchors_at(o))
        .and_then(|o| v.first_visible(o, |_| true))
        .filter(|(_, top)| offset.is_some_and(|o| *top < o + vp))
}

/// Builds the updated [`PrefixBootstrap`] metadata (reusing captured `append_only` probes when
/// the logical count matches).
pub(super) fn build_prefix_bootstrap(
    v: &VirtualList,
    rows: &RowSource,
    state: StatesRef<'_>,
    estimate: f32,
    append_only: bool,
    prev_prefix_total: Option<usize>,
    prev_append_probes: Option<Box<[(usize, RowKey); 2]>>,
) -> PrefixBootstrap {
    let tail_extent = VirtualList::prefix_tail_extent(
        rows.count,
        v.row_count(),
        v.grid_cols,
        estimate,
        v.gap_val(),
    );
    let append_probes = if append_only {
        prev_append_probes
            .filter(|_| prev_prefix_total == Some(rows.count))
            .or_else(|| {
                let mid = rows.count / 2;
                let last = rows.count - 1;
                let mid_key = v
                    .keys
                    .get(mid)
                    .cloned()
                    .or_else(|| rows.collect_keys_range(state, mid..mid + 1).pop())?;
                let last_key = v
                    .keys
                    .get(last)
                    .cloned()
                    .or_else(|| rows.collect_keys_range(state, last..last + 1).pop())?;
                Some(Box::new([(mid, mid_key), (last, last_key)]))
            })
    } else {
        None
    };
    PrefixBootstrap {
        total_items: rows.count,
        tail_extent,
        append_probes,
    }
}
