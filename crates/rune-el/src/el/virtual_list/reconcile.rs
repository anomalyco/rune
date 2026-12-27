//! Viewport-first lazy resize invalidation and bounded incremental offscreen reconciliation for
//! [`VirtualList`].
//!
//! When a large, non-grid, LTR virtual list (`rows > LAZY_RECONCILE_THRESHOLD`) experiences a
//! cross-axis width or display/layout environment change, we advance `RowExtentIndex::generation()`
//! in `O(1)` rather than scanning `0..rows`. Offscreen rows remain as old-generation blocks inside
//! the existing `RowExtentIndex` (zero second index, zero idle wakes), using their previous extent
//! as a continuous placeholder ([`StaleApprox::PriorExtent`]) while the visible range, overscan,
//! mounted window, pinned sticky header, read anchor, focused row, and selection pins reconcile
//! immediately in `O(viewport + overscan)`.

use std::num::NonZeroU64;

use super::VirtualList;
use super::heights::{KnownHeightsKey, StampSlot};
use crate::el::virtual_rows::RowHeights;
use crate::states::StatesRef;

mod apply;

/// Minimum row count before lazy viewport-first invalidation activates. Smaller lists reconcile
/// eagerly in a few microseconds and never split into mixed generations.
#[doc(hidden)] pub const LAZY_RECONCILE_THRESHOLD: usize = 256;

/// Maximum stale offscreen rows reconciled incrementally per non-resize commit.
#[doc(hidden)] pub const OFFSCREEN_RECONCILE_BUDGET: usize = 64;

/// Shifted leading rows (`by..by + 2`, i.e. former rows `0` and `1`) re-queried alongside a pure
/// prepend's `0..by` prefix so first-row margin/gap transitions stay exact without bumping
/// `virtual_row_heights_version` or `virtual_row_estimates_version`.
pub(crate) const PREPEND_SEAM_ROWS: usize = 2;

/// Explicit approximation policy used for offscreen rows still at an older generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum StaleApprox {
    /// Retain the previous generation's resolved extent (or `default_extent` when missing) as a
    /// continuous, monotonic placeholder until the block is reconciled.
    PriorExtent,
}

/// Whether a height layer (`known` or `estimates`) still needs callback queries for old-generation
/// blocks in the current [`PendingReconcile`] generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LayerSyncMode {
    /// Layer is already up-to-date for the active generation (or has no callback).
    UpToDate,
    /// Layer has an active callback whose offscreen rows still hold old-generation values.
    Deferred,
}

/// Policy for stale offscreen `measured[r]` entries when a block is reconciled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MeasuredStalePolicy {
    /// Keep existing `measured[r]` (e.g. `virtual_row_estimates` changes never clear `measured`).
    Keep,
    /// Clear `measured[r]` only for rows whose `RowExtentIndex` run generation is strictly older
    /// than the cutoff (`run_gen < cutoff`). Rows freshly measured at `>= cutoff` stay preserved
    /// even if a subsequent commit advances `extents.generation()` to resync `known` / `estimates`.
    ClearOlderThan(u32),
}

/// Exact prefix resolution requested before returning from [`VirtualList::sync_extents_checked`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum ExactNeed {
    /// No exact offscreen prefix required on this commit.
    #[default]
    None,
    /// Resolve all stale rows in `0..=row` so `prefix(row)` and `extent_of(row)` are exact.
    PrefixThrough(usize),
    /// Resolve every remaining stale row in the list (e.g. `scroll_to_bottom` or absolute jump).
    All,
}

impl ExactNeed {
    #[inline]
    #[doc(hidden)] pub fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::All, _) | (_, Self::All) => Self::All,
            (Self::PrefixThrough(a), Self::PrefixThrough(b)) => Self::PrefixThrough(a.max(b)),
            (Self::PrefixThrough(a), Self::None) | (Self::None, Self::PrefixThrough(a)) => {
                Self::PrefixThrough(a)
            }
            (Self::None, Self::None) => Self::None,
        }
    }
}

/// Viewport and commit context passed to [`VirtualList::sync_extents_checked`].
#[doc(hidden)] pub struct SyncContext<'a> {
    pub offset: f64,
    pub pinned: bool,
    pub anchor_key: Option<&'a str>,
    pub same_keys: bool,
    pub appended_from: Option<usize>,
    /// Brand-new rows inserted at `0..prepended` by a pure prepend splice (`0` otherwise), with
    /// existing rows shifted intact from `0..old_len` to `prepended..len`.
    pub prepended: usize,
    pub allow_unchanged_skip: bool,
    /// Fall back to eager full rebuild (grid, RTL, `scroll_resize_proportion`, or `force_all`).
    pub force_eager: bool,
    /// Allow one bounded offscreen chunk (`OFFSCREEN_RECONCILE_BUDGET`) when the environment is
    /// unchanged on this commit. Disabled during `hold_windows` checks and retry passes.
    pub allow_offscreen_step: bool,
    /// Optional exact target/prefix resolution needed for navigation or `scroll_into_view`.
    pub exact_need: ExactNeed,
}

/// Per-commit row-visit counters for diagnostics and verification.
#[cfg(any(test, feature = "test-helpers"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct ReconcileStats {
    pub priority_visited: usize,
    pub offscreen_visited: usize,
    pub exact_visited: usize,
}

/// Explicit state machine governing viewport-first lazy invalidation and bounded offscreen
/// reconciliation. Zero heap bytes when [`Self::Clean`].
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub enum ReconcileState {
    /// Every row in `extents` matches the active layout environment (`!extents.has_stale()`).
    #[default]
    Clean,
    /// Offscreen rows remain at older generation(s) in `RowExtentIndex`; priority rows are
    /// reconciled immediately and offscreen blocks reconcile on demand or in bounded chunks.
    Pending(Box<PendingReconcile>),
}

/// Active state for an in-progress lazy reconciliation generation.
#[derive(Clone, Debug)]
#[doc(hidden)] pub struct PendingReconcile {
    pub generation: u32,
    #[doc(hidden)] pub approx: StaleApprox,
    pub known_mode: LayerSyncMode,
    #[doc(hidden)] pub estimates_mode: LayerSyncMode,
    pub measured_policy: MeasuredStalePolicy,
    #[doc(hidden)] pub known_key: Option<KnownHeightsKey>,
    pub estimates_key: Option<KnownHeightsKey>,
    #[doc(hidden)] pub known_id: Option<NonZeroU64>,
    pub estimates_id: Option<NonZeroU64>,
    #[doc(hidden)] pub known_cb: Option<RowHeights>,
    pub estimates_cb: Option<RowHeights>,
    #[doc(hidden)] pub known_reads: crate::tracked::Reads,
    pub estimates_reads: crate::tracked::Reads,
    /// Alternates incremental offscreen reconciliation between blocks above and below the viewport.
    #[doc(hidden)] pub prefer_above_next: bool,
}

impl PendingReconcile {
    #[inline]
    #[doc(hidden)] pub fn note_cross(&mut self, prev_measured: Option<u32>, bits: u32) {
        for key in [&mut self.known_key, &mut self.estimates_key] {
            let Some(k) = key.as_mut() else { continue };
            if prev_measured.is_some_and(|prev| prev != bits) {
                *key = None;
            } else {
                match k.committed_cross_bits {
                    None => k.committed_cross_bits = Some(bits),
                    Some(c) if c != bits => *key = None,
                    Some(_) => {}
                }
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn drop_callbacks(&mut self) {
        self.known_cb = None;
        self.estimates_cb = None;
    }

    #[inline]
    #[doc(hidden)] pub fn invalidate_keys(&mut self) {
        self.known_key = None;
        self.estimates_key = None;
    }

    #[inline]
    #[doc(hidden)] pub fn clear_known_layer(&mut self) {
        self.known_mode = LayerSyncMode::UpToDate;
        self.known_key = None;
        self.known_id = None;
        self.known_cb = None;
        self.known_reads = Default::default();
    }

    #[inline]
    #[doc(hidden)] pub fn clear_estimates_layer(&mut self) {
        self.estimates_mode = LayerSyncMode::UpToDate;
        self.estimates_key = None;
        self.estimates_id = None;
        self.estimates_cb = None;
        self.estimates_reads = Default::default();
    }

    #[inline]
    fn layer_matches(
        stored_key: Option<KnownHeightsKey>,
        stored_id: Option<NonZeroU64>,
        reads: &crate::tracked::Reads,
        incoming_id: NonZeroU64,
        incoming_key: KnownHeightsKey,
        allow_unchanged_skip: bool,
    ) -> bool {
        let Some(prev) = stored_key else { return false };
        prev.whole_rows == incoming_key.whole_rows
            && prev.scale_bits == incoming_key.scale_bits
            && prev.zoom_bits == incoming_key.zoom_bits
            && prev.text_scale_bits == incoming_key.text_scale_bits
            && prev.languages_gen == incoming_key.languages_gen
            && prev.icon_swap == incoming_key.icon_swap
            && prev.text_epoch == incoming_key.text_epoch
            && prev.bound_bits == incoming_key.bound_bits
            && incoming_key
                .committed_cross_bits
                .is_none_or(|c| prev.committed_cross_bits.is_none_or(|p| p == c))
            && prev.version == incoming_key.version
            && (incoming_key.version.is_some()
                || (allow_unchanged_skip && stored_id == Some(incoming_id)))
            && !reads.changed()
    }
}

#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct ChunkOutcome {
    pub known_changed: bool,
    #[doc(hidden)] pub estimates_changed: bool,
    pub visited: usize,
}

impl ChunkOutcome {
    #[inline]
    #[doc(hidden)] pub fn merge(&mut self, other: Self) {
        self.known_changed |= other.known_changed;
        self.estimates_changed |= other.estimates_changed;
        self.visited += other.visited;
    }
}

impl VirtualList {
    /// Whether this list currently has any old-generation offscreen blocks pending reconciliation.
    #[inline]
    #[doc(hidden)] pub fn has_stale_extents(&self) -> bool {
        self.extents.has_stale()
    }

    /// Whether the prefix `0..end` has zero stale blocks (exact aggregate, certified error `0.0`).
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn is_prefix_exact(&self, end: usize) -> bool {
        !self.extents.has_stale_in(0..end.min(self.row_count()))
    }

    /// Active approximation policy for stale offscreen blocks, when pending.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn stale_approx(&self) -> Option<StaleApprox> {
        match &self.heights_cache.reconcile {
            ReconcileState::Clean => None,
            ReconcileState::Pending(p) => Some(p.approx),
        }
    }

    /// Last commit's lazy reconciliation row-visit breakdown (for tests and telemetry).
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn last_reconcile_stats(&self) -> ReconcileStats {
        self.heights_cache.last_stats
    }

    /// Resolves a candidate scroll selector `key` against this list (matching plain row keys,
    /// `#!`-encoded segments, `list_path/row`, or `row/mark`) to its 0-based row index.
    #[doc(hidden)] pub fn path_matches_selector(path: &str, selector: &str) -> bool {
        !selector.is_empty()
            && (path == selector
                || path
                    .strip_suffix(selector)
                    .is_some_and(|head| head.ends_with('/'))
                || crate::runtime::element_path::keyed_suffix_matches(path, selector))
    }

    #[doc(hidden)] pub fn resolve_selector_row(&self, list_path: &str, key: &str) -> Option<usize> {
        let find_item = |cand: &str| -> Option<usize> {
            self.index_of(cand).or_else(|| {
                cand.starts_with("#!")
                    .then(|| crate::runtime::element_path::decode_key_segment(cand))
                    .flatten()
                    .and_then(|decoded| self.index_of(&decoded))
            })
        };
        if key.is_empty() {
            return None;
        }
        if let Some(i) = find_item(key) {
            return Some(self.row_of_item(i));
        }
        key.rmatch_indices('/').find_map(|(at, _)| {
            let (prefix, after) = (&key[..at], &key[at + 1..]);
            if Self::path_matches_selector(list_path, prefix) {
                find_item(after)
                    .or_else(|| {
                        after
                            .rmatch_indices('/')
                            .find_map(|(end, _)| find_item(&after[..end]))
                    })
                    .map(|i| self.row_of_item(i))
            } else {
                find_item(prefix).map(|i| self.row_of_item(i))
            }
        })
    }

    /// Synchronizes `El::virtual_row_heights` and `El::virtual_row_estimates` with viewport-first
    /// lazy invalidation on large non-grid LTR lists, falling back cleanly to eager full sync for
    /// tiny/small lists (`<= LAZY_RECONCILE_THRESHOLD`), grids, RTL, `scroll_resize_proportion`,
    /// `force_all`, and initial loads. Returns `(known_changed, estimates_changed)`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn sync_extents_checked(
        &mut self,
        heights: Option<&RowHeights>,
        heights_key: KnownHeightsKey,
        estimates: Option<&RowHeights>,
        estimates_key: KnownHeightsKey,
        state: StatesRef<'_>,
        ctx: SyncContext<'_>,
    ) -> (bool, bool) {
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.heights_cache.last_stats = ReconcileStats::default();
        }
        let pending_splice = self.heights_cache.pending_splice.take();
        if pending_splice.is_some()
            && (ctx.same_keys || ctx.appended_from.is_some() || ctx.prepended > 0)
        {
            self.heights_cache.clear_stamp();
        }
        let rows = self.row_count();

        if heights.is_none() && estimates.is_none() {
            let kc = self.clear_known_heights();
            let ec = self.clear_row_estimates();
            if self.heights_cache.is_pending() {
                if ctx.force_eager || self.grid_cols > 0 || rows <= LAZY_RECONCILE_THRESHOLD {
                    let changed = self.resolve_all_stale(state);
                    debug_assert_eq!(self.extents.has_stale(), self.heights_cache.is_pending());
                    return (kc || changed, ec);
                }
                let (pk, pe) = self.reconcile_measured_only(state, &ctx);
                debug_assert_eq!(self.extents.has_stale(), self.heights_cache.is_pending());
                return (kc || pk, ec || pe);
            }
            debug_assert_eq!(self.extents.has_stale(), self.heights_cache.is_pending());
            return (kc, ec);
        }

        let len = self.keys.len();
        let grid_cols = self.grid_cols;
        if pending_splice.is_none() && !self.heights_cache.is_pending() && !self.extents.has_stale() {
            let known_ok = match heights {
                None => self.known.is_empty() && !self.heights_cache.known.has_callback,
                Some(h) => self.heights_cache.known.try_skip(
                    h.id(),
                    heights_key,
                    len,
                    grid_cols,
                    ctx.same_keys,
                    ctx.allow_unchanged_skip,
                ),
            };
            let est_ok = match estimates {
                None => self.estimates.is_empty() && !self.heights_cache.estimates.has_callback,
                Some(e) => self.heights_cache.estimates.try_skip(
                    e.id(),
                    estimates_key,
                    len,
                    grid_cols,
                    ctx.same_keys,
                    ctx.allow_unchanged_skip,
                ),
            };
            if known_ok && est_ok {
                return (false, false);
            }
        }

        let has_prior = !self.known.is_empty()
            || !self.estimates.is_empty()
            || self.heights_cache.known.has_stamp()
            || self.heights_cache.estimates.has_stamp()
            || self.heights_cache.is_pending()
            || self.heights_cache.measured_count > 0;
        let pending_prefix_matches = match &self.heights_cache.reconcile {
            ReconcileState::Pending(p) => {
                heights.is_none_or(|h| {
                    p.known_mode == LayerSyncMode::Deferred
                        && PendingReconcile::layer_matches(
                            p.known_key,
                            p.known_id,
                            &p.known_reads,
                            h.id(),
                            heights_key,
                            ctx.allow_unchanged_skip,
                        )
                }) && estimates.is_none_or(|e| {
                    p.estimates_mode == LayerSyncMode::Deferred
                        && PendingReconcile::layer_matches(
                            p.estimates_key,
                            p.estimates_id,
                            &p.estimates_reads,
                            e.id(),
                            estimates_key,
                            ctx.allow_unchanged_skip,
                        )
                })
            }
            ReconcileState::Clean => false,
        };
        let prepended =
            (ctx.prepended > 0 && ctx.prepended < len && grid_cols == 0).then_some(ctx.prepended);
        let prepend_clean_match = prepended.is_some_and(|by| {
            !self.heights_cache.is_pending()
                && !self.extents.has_stale()
                && heights
                    .is_none_or(|_| self.heights_cache.known.would_suffix(len - by, heights_key, 0))
                && estimates.is_none_or(|_| {
                    self.heights_cache
                        .estimates
                        .would_suffix(len - by, estimates_key, 0)
                })
        });
        let use_lazy = (ctx.same_keys
            || (ctx.appended_from.is_some() && pending_prefix_matches)
            || (prepended.is_some() && !prepend_clean_match))
            && !ctx.force_eager
            && grid_cols == 0
            && rows > LAZY_RECONCILE_THRESHOLD
            && has_prior;

        if !use_lazy {
            let eager_prepended = if self.heights_cache.is_pending() || self.extents.has_stale() {
                0
            } else {
                prepended.unwrap_or(0)
            };
            let eager_spliced = if self.heights_cache.is_pending()
                || self.extents.has_stale()
                || grid_cols != 0
                || ctx.same_keys
                || ctx.appended_from.is_some()
                || eager_prepended > 0
            {
                None
            } else {
                pending_splice.map(|(prev_len, start, end)| {
                    (prev_len, start.saturating_sub(1)..end.saturating_add(1).min(len))
                })
            };
            self.materialize_pending();
            let kc = self.sync_known_heights_checked_inner(
                heights,
                state,
                heights_key,
                ctx.same_keys,
                ctx.appended_from,
                eager_prepended,
                eager_spliced.clone(),
                ctx.allow_unchanged_skip,
            );
            let ec = self.sync_row_estimates_checked_inner(
                estimates,
                state,
                estimates_key,
                ctx.same_keys,
                ctx.appended_from,
                eager_prepended,
                eager_spliced,
                ctx.allow_unchanged_skip,
            );
            debug_assert_eq!(self.extents.has_stale(), self.heights_cache.is_pending());
            return (kc, ec);
        }

        self.sync_extents_lazy(heights, heights_key, estimates, estimates_key, state, &ctx)
    }

    fn sync_extents_lazy(
        &mut self,
        heights: Option<&RowHeights>,
        heights_key: KnownHeightsKey,
        estimates: Option<&RowHeights>,
        estimates_key: KnownHeightsKey,
        state: StatesRef<'_>,
        ctx: &SyncContext<'_>,
    ) -> (bool, bool) {
        let mut known_changed = false;
        let mut estimates_changed = false;
        if heights.is_none() {
            known_changed |= self.clear_known_heights();
        } else {
            self.heights_cache.known.has_callback = true;
        }
        if estimates.is_none() {
            estimates_changed |= self.clear_row_estimates();
        } else {
            self.heights_cache.estimates.has_callback = true;
        }

        let len = self.keys.len();
        let (need_new_gen, next_known_mode, next_est_mode, mut carried_measured_policy) = self
            .classify_lazy_transition(
                heights,
                heights_key,
                estimates,
                estimates_key,
                len,
                ctx.allow_unchanged_skip,
            );

        if need_new_gen {
            if self.extents.generation() >= u32::MAX - 2 {
                self.materialize_pending();
                carried_measured_policy = MeasuredStalePolicy::Keep;
            }
            let generation = self.extents.invalidate_generation();
            if next_known_mode == LayerSyncMode::Deferred {
                self.heights_cache.known.clear_stamp();
            }
            if next_est_mode == LayerSyncMode::Deferred {
                self.heights_cache.estimates.clear_stamp();
            }
            self.heights_cache.reconcile = ReconcileState::Pending(Box::new(PendingReconcile {
                generation,
                approx: StaleApprox::PriorExtent,
                known_mode: next_known_mode,
                estimates_mode: next_est_mode,
                measured_policy: carried_measured_policy,
                known_key: (next_known_mode == LayerSyncMode::Deferred).then_some(heights_key),
                estimates_key: (next_est_mode == LayerSyncMode::Deferred).then_some(estimates_key),
                known_id: heights.map(RowHeights::id),
                estimates_id: estimates.map(RowHeights::id),
                known_cb: heights.cloned(),
                estimates_cb: estimates.cloned(),
                known_reads: Default::default(),
                estimates_reads: Default::default(),
                prefer_above_next: true,
            }));
        }

        if ctx.prepended > 0 && self.heights_cache.is_pending() {
            let rows = self.row_count();
            let by = ctx.prepended.min(rows);
            let seam_end = by.saturating_add(PREPEND_SEAM_ROWS).min(rows);
            let fresh_seam = if need_new_gen {
                [false; PREPEND_SEAM_ROWS]
            } else {
                std::array::from_fn(|k| {
                    let r = by + k;
                    r < seam_end && self.extents.first_stale_in(r..r + 1).is_none()
                })
            };
            let mut pre = self.reconcile_range(0..seam_end, state, usize::MAX);
            for (k, was_fresh) in fresh_seam.into_iter().enumerate() {
                if was_fresh {
                    let r = by + k;
                    pre.merge(self.refresh_range(r..r + 1, state));
                }
            }
            known_changed |= pre.known_changed;
            estimates_changed |= pre.estimates_changed;
            #[cfg(any(test, feature = "test-helpers"))]
            {
                self.heights_cache.last_stats.priority_visited += pre.visited;
            }
        }

        let prio = self.reconcile_priority_window(state, ctx);
        known_changed |= prio.known_changed;
        estimates_changed |= prio.estimates_changed;
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.heights_cache.last_stats.priority_visited += prio.visited;
        }

        let exact = match ctx.exact_need {
            ExactNeed::None => ChunkOutcome::default(),
            ExactNeed::PrefixThrough(row) => self.reconcile_exact_prefix(row, state),
            ExactNeed::All => {
                self.reconcile_exact_prefix(self.row_count().saturating_sub(1), state)
            }
        };
        known_changed |= exact.known_changed;
        estimates_changed |= exact.estimates_changed;
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.heights_cache.last_stats.exact_visited = exact.visited;
        }

        if !need_new_gen
            && ctx.prepended == 0
            && ctx.allow_offscreen_step
            && ctx.exact_need == ExactNeed::None
            && self.extents.has_stale()
        {
            let off = self.reconcile_offscreen_step(
                state,
                ctx.offset,
                ctx.pinned,
                OFFSCREEN_RECONCILE_BUDGET,
            );
            known_changed |= off.known_changed;
            estimates_changed |= off.estimates_changed;
            #[cfg(any(test, feature = "test-helpers"))]
            {
                self.heights_cache.last_stats.offscreen_visited = off.visited;
            }
        }

        self.finish_reconcile_if_clean();
        debug_assert_eq!(self.extents.has_stale(), self.heights_cache.is_pending());
        (known_changed, estimates_changed)
    }

    #[allow(clippy::too_many_arguments)]
    fn classify_lazy_transition(
        &mut self,
        heights: Option<&RowHeights>,
        heights_key: KnownHeightsKey,
        estimates: Option<&RowHeights>,
        estimates_key: KnownHeightsKey,
        len: usize,
        allow_unchanged_skip: bool,
    ) -> (bool, LayerSyncMode, LayerSyncMode, MeasuredStalePolicy) {
        let cache = &mut self.heights_cache;
        let (policy, known, est) = match &mut cache.reconcile {
            ReconcileState::Clean => (MeasuredStalePolicy::Keep, None, None),
            ReconcileState::Pending(p) => {
                let known = (&mut p.known_mode, &mut p.known_key, p.known_id);
                let est = (&mut p.estimates_mode, &mut p.estimates_key, p.estimates_id);
                (
                    p.measured_policy,
                    Some((known, &mut p.known_reads, &mut p.known_cb)),
                    Some((est, &mut p.estimates_reads, &mut p.estimates_cb)),
                )
            }
        };
        let skip = (len, allow_unchanged_skip);
        let (known_gen, next_known) =
            classify_layer(&mut cache.known, known, heights, heights_key, skip);
        let (est_gen, next_est) =
            classify_layer(&mut cache.estimates, est, estimates, estimates_key, skip);
        (known_gen || est_gen, next_known, next_est, policy)
    }
}

/// One height layer's fields in the active [`PendingReconcile`]: `((mode, key, id), reads, cb)`.
type PendingLayer<'a> = (
    (
        &'a mut LayerSyncMode,
        &'a mut Option<KnownHeightsKey>,
        Option<NonZeroU64>,
    ),
    &'a mut crate::tracked::Reads,
    &'a mut Option<RowHeights>,
);

/// Classifies one height layer for a lazy transition: `(needs a new generation, next mode)`.
fn classify_layer(
    slot: &mut StampSlot,
    pending: Option<PendingLayer<'_>>,
    layer: Option<&RowHeights>,
    key: KnownHeightsKey,
    (len, allow_unchanged_skip): (usize, bool),
) -> (bool, LayerSyncMode) {
    let Some(h) = layer else {
        if let Some(((mode, stored_key, _), _, cb)) = pending {
            (*mode, *stored_key, *cb) = (LayerSyncMode::UpToDate, None, None);
        }
        return (false, LayerSyncMode::UpToDate);
    };
    let Some(((&mut LayerSyncMode::Deferred, stored_key, id), reads, cb)) = pending else {
        return match slot.try_skip(h.id(), key, len, 0, true, allow_unchanged_skip) {
            true => (false, LayerSyncMode::UpToDate),
            false => (true, LayerSyncMode::Deferred),
        };
    };
    let ok =
        PendingReconcile::layer_matches(*stored_key, id, reads, h.id(), key, allow_unchanged_skip);
    if ok {
        if let Some(pk) = stored_key.as_mut()
            && pk.committed_cross_bits.is_none()
            && key.committed_cross_bits.is_some()
        {
            pk.committed_cross_bits = key.committed_cross_bits;
        }
        reads.read();
        *cb = Some(h.clone());
    }
    (!ok, LayerSyncMode::Deferred)
}
