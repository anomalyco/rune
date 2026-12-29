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
    pub hold_windows: bool,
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

/// Returns `true` when `slot` and every ancestor in `m.tree` are live, present, mounted,
/// non-hidden, non-exiting nodes matching `m.layout`'s mounted slot mapping (without cycles).
fn is_live_mounted_node(m: &Measurement<'_>, limit: usize, mut slot: usize) -> bool {
    for _ in 0..limit {
        if !m.tree.is_present(slot) {
            return false;
        }
        let node = m.tree.node(slot);
        if node.hidden()
            || m.tree.exiting_boxes.contains_key(&node.id)
            || m.layout.mounted_node_index(node.id.0) != Some(slot)
        {
            return false;
        }
        match node.parent() {
            Some(parent) => slot = parent,
            None => return true,
        }
    }
    false
}

/// Returns `true` when unescaped single-segment `scope` and `key` each resolve uniquely among
/// present nodes in `m.tree`, with `key` strictly descending from `scope`, both live/mounted, and
/// no horizontal or column-windowed virtual list in `scope` reachable via `reveal_row_x`'s
/// fallback when `key` lacks an in-scope horizontal scrollport ancestor (hydrated ones included,
/// since an earlier unhydrated vertical list can shadow them in `resolve_virtual_row_in`).
fn is_live_scoped_short_key_target(
    m: &Measurement<'_>,
    limit: usize,
    scope: &str,
    key: &str,
) -> bool {
    use crate::runtime::element_path;

    if element_path::key_needs_escape(scope) || element_path::key_needs_escape(key) {
        return false;
    }
    let mut scope_idx: Option<usize> = None;
    let mut target_idx: Option<usize> = None;
    for (idx, n) in m.tree.iter_present_slot_nodes() {
        let node_key = n.key.as_deref();
        if node_key == Some(scope) && scope_idx.replace(idx).is_some() {
            return false;
        }
        if node_key == Some(key) {
            // `live_named` uses `is_none_or` on `parent()`, so a root matching `key` would win
            // over descendants; count it here so it fails closed as duplicate or non-descendant.
            let in_scope_match = n.parent().is_none_or(|p| {
                m.tree.is_present(p)
                    && element_path::in_scope(m.tree.node(p).path.as_str(), Some(scope))
            });
            if in_scope_match && target_idx.replace(idx).is_some() {
                return false;
            }
        }
    }
    let (Some(scope_idx), Some(target_idx)) = (scope_idx, target_idx) else {
        return false;
    };
    if !is_live_mounted_node(m, limit, scope_idx)
        || !is_live_mounted_node(m, limit, target_idx)
    {
        return false;
    }
    // Confirm `scope_idx` is a strict in-scope ancestor of `target_idx` (ruling out relocated
    // portals whose path mentions `scope`) and mirror `reveal_row_x`'s `take_while` walk.
    let mut cur = m.tree.node(target_idx).parent();
    let mut descends_from_scope = false;
    let mut has_in_scope_scroll_x = false;
    for _ in 0..limit {
        let Some(p) = cur.filter(|&p| m.tree.is_present(p)) else {
            break;
        };
        let pn = m.tree.node(p);
        if !element_path::in_scope(pn.path.as_str(), Some(scope)) {
            break;
        }
        if p == scope_idx {
            descends_from_scope = true;
        }
        if pn.scroll.is_some() && pn.scroll_axes.x() {
            has_in_scope_scroll_x = true;
        }
        cur = pn.parent();
    }
    if !descends_from_scope {
        return false;
    }
    if !has_in_scope_scroll_x
        && m.virtuals.iter().any(|(lp, v)| {
            element_path::in_scope(lp.as_str(), Some(scope))
                && element_path::in_scope(v.scroll_path.as_str(), Some(scope))
                && (v.horizontal || v.is_col_windowed())
        })
    {
        return false;
    }
    true
}

/// Returns `true` when `key` (within optional ancestor `scope` and without a subtree highlight)
/// names a live, mounted committed node in `m`'s previous tree—either by exact full path or by an
/// unambiguous scoped single-segment short key.
fn is_live_committed_reveal_target(
    m: &Measurement<'_>,
    scope: Option<&str>,
    key: &str,
    highlight: Option<&str>,
) -> bool {
    if key.is_empty() || highlight.is_some() {
        return false;
    }
    let present_count = m.tree.present_count();
    if present_count == 0 {
        return false;
    }
    if let Some(idx) = m.committed_node(key).filter(|&i| m.tree.is_present(i)) {
        let n = m.tree.node(idx);
        return n.path.as_str() == key
            && is_live_mounted_node(m, present_count, idx)
            && (scope.is_none()
                || n.parent().is_some_and(|p| {
                    m.tree.is_present(p)
                        && crate::runtime::element_path::in_scope(m.tree.node(p).path.as_str(), scope)
                }));
    }
    let Some(scope) = scope.filter(|s| !s.is_empty()) else {
        return false;
    };
    is_live_scoped_short_key_target(m, present_count, scope, key)
}

/// Returns `true` when `scroll_requests` or `tx` holds a pending scroll request that may require
/// hydrating `scroll_path`, ignoring non-`at_end` placed reveals and full-path or unambiguous
/// scoped short-key `scroll_to` reveals whose target is already a live, mounted committed node
/// (inside or outside `scroll_path`).
///
/// Even if that node unmounts during this commit, `finish_scroll_requests` calls `reveal_row` and
/// `hydrate_virtual_prefixes_for_reveal` against the newly committed tree afterward; if a list is
/// unversioned, `keep_prefix_target` rejects continuation; on a `virtual_rows_version` bump, the
/// hydrated prefix keys are re-verified and any mismatch falls back to full hydration.
pub(super) fn has_pending_scroll_request(m: &Measurement<'_>, scroll_path: &str, tx: &Tx) -> bool {
    if m.scroll_requests.owns_anchor(scroll_path)
        || m.scroll_requests.reveals().any(|r| {
            r.viewport == scroll_path
                && (r.at_end
                    || !is_live_committed_reveal_target(
                        m,
                        r.scope.as_deref(),
                        &r.key,
                        r.highlight.as_deref(),
                    ))
        })
    {
        return true;
    }
    let Some(cold) = tx.cold().filter(|c| c.scrolls()) else {
        return false;
    };
    if cold.non_reveal_scrolls() {
        return true;
    }
    cold.scroll_to.iter().any(|r| {
        crate::runtime::element_path::in_scope(scroll_path, r.scope.as_deref())
            && !is_live_committed_reveal_target(
                m,
                r.scope.as_deref(),
                &r.key,
                r.highlight.as_deref(),
            )
    })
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
            let (mut sum, mut count) = (0.0_f64, 0usize);
            for r in ctx.v.mounted_row_range().take(64) {
                if let Some(h) = ctx.v.measured.get(r).and_then(|m| m.to_option())
                    && h.is_finite()
                {
                    sum += f64::from(h);
                    count += 1;
                }
            }
            let est = if count > 0 {
                ((sum / count as f64) as f32).clamp(ctx.estimate.min(4.0), ctx.estimate)
            } else {
                ctx.estimate
            };
            let max_step = ctx.v.keys.len().saturating_add(256 * ctx.target_grid_cols.max(1));
            ctx.v
                .prefix_hydration_target_with_estimate(ctx.offset, est)
                .min(max_step)
                .max(cap)
        } else {
            ctx.v.keys.len().max(cap)
        };
        return (target <= ctx.rows.count).then_some(target);
    }
    Some(cap)
}

/// Continuation prefix target for an already prefix-bootstrapped list when either state is
/// unchanged or the list carries `virtual_rows_version` with the same logical row count.
/// When `virtual_rows_version` changed, `keys_trusted` stays `false` so the caller verifies the
/// hydrated prefix keys in `O(prefix)` and falls back to full hydration if any prefix key changed.
pub(super) fn keep_prefix_target(ctx: &PrefixContext<'_>, has_frame0_cap: bool) -> Option<usize> {
    let total = ctx.prev_prefix_total?;
    let keep_eligible = !has_frame0_cap
        && (ctx.state_unchanged
            || ctx.hold_windows
            || (ctx.version.is_some() && ctx.prev_version.is_some()))
        && total == ctx.rows.count
        && !ctx.v.keys.is_empty()
        && ctx.v.keys.len() < ctx.rows.count
        && common_eligible(ctx);
    if !keep_eligible {
        return None;
    }
    if ctx.hold_windows {
        return Some(ctx.v.keys.len());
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

/// Attempts the `O(drop_front + added + log N)` evicted-front append fast path, promoting
/// `splice_undo` lazily and staging dropped virtual-row keys in `recent_virtuals` only after
/// validation.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_evict_append(
    v: &mut VirtualList,
    path: &str,
    el: &El,
    rows: &RowSource,
    state: StatesRef<'_>,
    drop_front: usize,
    commits: u64,
    committing: bool,
    anchor_offset: Option<f64>,
    splice_undo: &mut Option<retained::VirtualSpliceCheckpoint>,
    recent_virtuals: &mut parked_virtuals::RecentVirtuals,
) -> Option<Option<(RowKey, f64)>> {
    let has_height_callbacks =
        el.cold.virtual_row_heights.is_some() || el.cold.virtual_row_estimates.is_some();
    v.try_evict_append_rows(
        path,
        rows,
        state,
        drop_front,
        commits,
        anchor_offset,
        has_height_callbacks,
        |cur| {
            if let Some(undo) = splice_undo.as_mut() {
                undo.promote_full(path, cur);
            }
        },
        |dropped_key| {
            if committing {
                match dropped_key {
                    Some(key) => recent_virtuals.note_dropped_row(path, key),
                    None => recent_virtuals.note_dropped_rows_overflow(path),
                }
            }
        },
    )
}
