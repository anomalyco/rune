//! Priority-window, bounded offscreen, and exact-prefix reconciliation execution for
//! [`super::VirtualList`].

use std::ops::Range;

use super::super::{OptExtent, VirtualList};
use super::super::estimates::normalize_row_estimate;
use super::super::heights::normalize_known_height;
use super::{
    ChunkOutcome, ExactNeed, LayerSyncMode, MeasuredStalePolicy, OFFSCREEN_RECONCILE_BUDGET,
    PendingReconcile, ReconcileState, StaleApprox, SyncContext,
};
use crate::states::StatesRef;

/// Maximum chunk size for a single batched `replace_range_fresh` write during prefix resolution.
const RESOLVE_BATCH_CAP: usize = 1024;

impl VirtualList {
    #[inline]
    #[doc(hidden)] pub fn set_measured_slot(
        &mut self,
        row: usize,
        val: Option<f32>,
    ) -> Option<f32> {
        let packed = OptExtent::from_option(val);
        let old = std::mem::replace(&mut self.measured[row], packed);
        match (old.is_some(), packed.is_some()) {
            (false, true) => self.heights_cache.measured_count += 1,
            (true, false) => {
                self.heights_cache.measured_count =
                    self.heights_cache.measured_count.saturating_sub(1);
            }
            _ => {}
        }
        old.to_option()
    }

    #[inline]
    #[doc(hidden)] pub fn set_known_slot(
        &mut self,
        row: usize,
        val: Option<f32>,
        rows: usize,
    ) {
        let packed = OptExtent::from_option(val);
        if self.known.is_empty() {
            if packed.is_none() {
                return;
            }
            self.known.resize(rows, OptExtent::NONE);
        }
        let old = std::mem::replace(&mut self.known[row], packed);
        match (old.is_some(), packed.is_some()) {
            (false, true) => self.heights_cache.known_count += 1,
            (true, false) => {
                self.heights_cache.known_count = self.heights_cache.known_count.saturating_sub(1);
            }
            _ => {}
        }
    }

    #[inline]
    #[doc(hidden)] pub fn set_estimate_slot(
        &mut self,
        row: usize,
        val: Option<f32>,
        rows: usize,
    ) {
        let packed = OptExtent::from_option(val);
        if self.estimates.is_empty() {
            if packed.is_none() {
                return;
            }
            self.estimates.resize(rows, OptExtent::NONE);
        }
        let old = std::mem::replace(&mut self.estimates[row], packed);
        match (old.is_some(), packed.is_some()) {
            (false, true) => self.heights_cache.estimates_count += 1,
            (true, false) => {
                self.heights_cache.estimates_count =
                    self.heights_cache.estimates_count.saturating_sub(1);
            }
            _ => {}
        }
    }

    #[inline]
    #[doc(hidden)] pub fn recount_height_layers(&mut self) {
        self.heights_cache.measured_count = self.measured.iter().filter(|m| m.is_some()).count();
        self.heights_cache.known_count = self.known.iter().filter(|k| k.is_some()).count();
        self.heights_cache.estimates_count = self.estimates.iter().filter(|e| e.is_some()).count();
    }

    #[doc(hidden)] pub fn reconcile_measured_only(
        &mut self,
        state: StatesRef<'_>,
        ctx: &SyncContext<'_>,
    ) -> (bool, bool) {
        let pre = if ctx.prepended > 0 && self.extents.has_stale() {
            self.reconcile_range(0..ctx.prepended, state, usize::MAX)
        } else {
            ChunkOutcome::default()
        };
        let prio = self.reconcile_priority_window(state, ctx);
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.heights_cache.last_stats.priority_visited = pre.visited + prio.visited;
        }
        let exact = match ctx.exact_need {
            ExactNeed::None => ChunkOutcome::default(),
            ExactNeed::PrefixThrough(row) => self.reconcile_exact_prefix(row, state),
            ExactNeed::All => {
                self.reconcile_exact_prefix(self.row_count().saturating_sub(1), state)
            }
        };
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.heights_cache.last_stats.exact_visited = exact.visited;
        }
        if ctx.prepended == 0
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
            #[cfg(any(test, feature = "test-helpers"))]
            {
                self.heights_cache.last_stats.offscreen_visited = off.visited;
            }
            self.finish_reconcile_if_clean();
            return (
                pre.known_changed || prio.known_changed || exact.known_changed || off.known_changed,
                pre.estimates_changed
                    || prio.estimates_changed
                    || exact.estimates_changed
                    || off.estimates_changed,
            );
        }
        self.finish_reconcile_if_clean();
        (
            pre.known_changed || prio.known_changed || exact.known_changed,
            pre.estimates_changed || prio.estimates_changed || exact.estimates_changed,
        )
    }

    /// Resolves every stale block in `0..=target_row` before exact navigation, accessibility, or
    /// `scroll_into_view` queries `prefix(target_row)` or `extent_of(target_row)`.
    #[doc(hidden)] pub fn resolve_prefix_through(
        &mut self,
        target_row: usize,
        state: StatesRef<'_>,
    ) -> bool {
        if !self.extents.has_stale() {
            self.finish_reconcile_if_clean();
            debug_assert_eq!(self.extents.has_stale(), self.heights_cache.is_pending());
            return false;
        }
        let out = self.reconcile_exact_prefix(target_row, state);
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.heights_cache.last_stats.exact_visited += out.visited;
        }
        self.finish_reconcile_if_clean();
        debug_assert_eq!(self.extents.has_stale(), self.heights_cache.is_pending());
        out.known_changed || out.estimates_changed
    }

    /// Resolves every remaining stale block in the list (e.g. for exact `extent()` / bottom jumps).
    #[doc(hidden)] pub fn resolve_all_stale(&mut self, state: StatesRef<'_>) -> bool {
        let rows = self.row_count();
        if rows == 0 {
            self.finish_reconcile_if_clean();
            return false;
        }
        self.resolve_prefix_through(rows - 1, state)
    }

    /// Clears stale `self.measured[r]` rows under `MeasuredStalePolicy::ClearOlderThan(cutoff)`
    /// without touching freshly measured rows at `run_gen >= cutoff`.
    #[doc(hidden)] pub fn clear_stale_measured_if_pending(&mut self) {
        let cutoff = match &self.heights_cache.reconcile {
            ReconcileState::Pending(p) => match p.measured_policy {
                MeasuredStalePolicy::ClearOlderThan(c) => c,
                MeasuredStalePolicy::Keep => return,
            },
            ReconcileState::Clean => return,
        };
        let rows = self.row_count();
        let mut cursor = 0usize;
        while cursor < rows
            && let Some((stale, run_gen)) = self.extents.first_stale_with_gen(cursor..rows)
        {
            if run_gen < cutoff {
                for r in stale.start..stale.end {
                    self.set_measured_slot(r, None);
                }
            }
            cursor = stale.end;
        }
    }

    /// Canonical exit transition from `ReconcileState::Pending` -> `ReconcileState::Clean`.
    ///
    /// Clears stale `measured[r]` rows under `ClearOlderThan(cutoff)`, rebuilds `self.extents`
    /// cleanly if any old-generation runs remain, and establishes `!has_stale() && !is_pending()`.
    #[doc(hidden)] pub fn materialize_pending(&mut self) {
        if !self.heights_cache.is_pending() && !self.extents.has_stale() {
            return;
        }
        self.clear_stale_measured_if_pending();
        self.heights_cache.reconcile = ReconcileState::Clean;
        if self.extents.has_stale() {
            self.rebuild_extents();
        }
        debug_assert_eq!(self.extents.has_stale(), self.heights_cache.is_pending());
    }

    #[doc(hidden)] pub fn reconcile_exact_prefix(
        &mut self,
        target_row: usize,
        state: StatesRef<'_>,
    ) -> ChunkOutcome {
        let rows = self.row_count();
        if rows == 0 || !self.extents.has_stale() {
            return ChunkOutcome::default();
        }
        let end = target_row.saturating_add(1).min(rows);
        self.reconcile_range(0..end, state, usize::MAX)
    }

    #[doc(hidden)] pub fn reconcile_priority_window(
        &mut self,
        state: StatesRef<'_>,
        ctx: &SyncContext<'_>,
    ) -> ChunkOutcome {
        let rows = self.row_count();
        if rows == 0 || !self.extents.has_stale() {
            return ChunkOutcome::default();
        }
        let mut total = ChunkOutcome::default();
        let anchor_row = ctx
            .anchor_key
            .and_then(|k| self.index_of(k))
            .or_else(|| self.anchor.as_ref().and_then(|(k, _)| self.index_of(k)))
            .map(|i| self.row_of_item(i));
        let anchor_old_top = anchor_row.map(|r| self.prefix(r));
        let base_offset = if ctx.prepended > 0 && ctx.anchor_key.is_some() {
            ctx.offset + self.prefix(ctx.prepended.min(rows))
        } else {
            ctx.offset
        };

        if let Some(r) = anchor_row {
            total.merge(self.reconcile_range(r..r + 1, state, 1));
        }
        let pinned_rows = self.pinned_headers.map(|&i| self.row_of_item(i));
        for h in pinned_rows.iter() {
            if h < rows {
                total.merge(self.reconcile_range(h..h + 1, state, 1));
            }
        }
        if let Some(r) = self
            .focused_row
            .as_deref()
            .and_then(|k| self.index_of(k))
            .map(|i| self.row_of_item(i))
        {
            total.merge(self.reconcile_range(r..r + 1, state, 1));
        }
        let sel_rows: Vec<usize> = self
            .selection
            .pins
            .rows()
            .iter()
            .filter_map(|k| self.index_of(k))
            .map(|i| self.row_of_item(i))
            .collect();
        for r in sel_rows {
            total.merge(self.reconcile_range(r..r + 1, state, 1));
        }

        let mounted = self.mounted_row_range();
        if !mounted.is_empty() {
            total.merge(self.reconcile_range(
                mounted.start.min(rows)..mounted.end.min(rows),
                state,
                usize::MAX,
            ));
        }

        for _ in 0..3 {
            let max = self.camera_max_offset();
            let eff_offset = if ctx.pinned {
                max
            } else {
                let shift = match (anchor_row, anchor_old_top) {
                    (Some(r), Some(old)) => self.prefix(r) - old,
                    _ => 0.0,
                };
                (base_offset + shift).clamp(0.0, max)
            };
            let (mut lo, hi) = self.overscan(eff_offset);
            if ctx.pinned {
                lo = self.pinned_window_start(lo, hi);
            }
            let lo = lo.min(rows);
            let hi = hi.max(lo).min(rows);
            if lo < hi {
                let lo_item = self.row_item_range(lo).start;
                let above = self.compute_pinned_headers_for(lo_item, true).map(|&i| self.row_of_item(i));
                for h in above.iter() {
                    if h < rows {
                        total.merge(self.reconcile_range(h..h + 1, state, 1));
                    }
                }
            }
            if !self.extents.has_stale_in(lo..hi) {
                break;
            }
            let pass = self.reconcile_range(lo..hi, state, usize::MAX);
            total.merge(pass);
            if pass.visited == 0 {
                break;
            }
        }
        total
    }

    #[doc(hidden)] pub fn reconcile_offscreen_step(
        &mut self,
        state: StatesRef<'_>,
        offset: f64,
        pinned: bool,
        budget: usize,
    ) -> ChunkOutcome {
        let rows = self.row_count();
        if budget == 0 || rows == 0 || !self.extents.has_stale() {
            return ChunkOutcome::default();
        }
        let max = self.camera_max_offset();
        let eff_offset = if pinned {
            max
        } else {
            offset.clamp(0.0, max)
        };
        let (vis_lo, vis_hi) = self.overscan(eff_offset);
        let vis_lo = vis_lo.min(rows);
        let vis_hi = vis_hi.max(vis_lo).min(rows);

        let prefer_above = match &mut self.heights_cache.reconcile {
            ReconcileState::Pending(p) => {
                let cur = p.prefer_above_next;
                p.prefer_above_next = !cur;
                cur
            }
            ReconcileState::Clean => return ChunkOutcome::default(),
        };

        let mut remaining = budget;
        let mut total = ChunkOutcome::default();
        let sides = if prefer_above {
            [true, false]
        } else {
            [false, true]
        };
        for above in sides {
            if remaining == 0 {
                break;
            }
            if above {
                while remaining > 0
                    && let Some(stale) = self.extents.last_stale_in(0..vis_lo)
                {
                    let take = remaining.min(stale.len());
                    let lo = stale.end - take;
                    let out = self.reconcile_range(lo..stale.end, state, take);
                    remaining = remaining.saturating_sub(out.visited);
                    total.merge(out);
                    if out.visited == 0 {
                        break;
                    }
                }
            } else {
                while remaining > 0
                    && let Some(stale) = self.extents.first_stale_in(vis_hi..rows)
                {
                    let take = remaining.min(stale.len());
                    let hi = stale.start + take;
                    let out = self.reconcile_range(stale.start..hi, state, take);
                    remaining = remaining.saturating_sub(out.visited);
                    total.merge(out);
                    if out.visited == 0 {
                        break;
                    }
                }
            }
        }
        total
    }

    pub(super) fn reconcile_range(
        &mut self,
        range: Range<usize>,
        state: StatesRef<'_>,
        max_rows: usize,
    ) -> ChunkOutcome {
        self.reconcile_range_inner(range, state, max_rows, false)
    }

    /// Re-queries active deferred callbacks across already-fresh rows in `range` (used for the
    /// bounded prepend seam `by..by + 2`) without treating them as older than `ClearOlderThan`.
    pub(super) fn refresh_range(
        &mut self,
        range: Range<usize>,
        state: StatesRef<'_>,
    ) -> ChunkOutcome {
        self.reconcile_range_inner(range, state, usize::MAX, true)
    }

    fn reconcile_range_inner(
        &mut self,
        range: Range<usize>,
        state: StatesRef<'_>,
        max_rows: usize,
        force_fresh: bool,
    ) -> ChunkOutcome {
        let rows = self.row_count();
        let hi = range.end.min(rows);
        let mut cursor = range.start.min(hi);
        if cursor >= hi || max_rows == 0 || (!force_fresh && !self.extents.has_stale()) {
            return ChunkOutcome::default();
        }
        let ReconcileState::Pending(p) = &self.heights_cache.reconcile else {
            return ChunkOutcome::default();
        };
        let StaleApprox::PriorExtent = p.approx;
        let current_gen = p.generation;
        debug_assert_eq!(current_gen, self.extents.generation());
        let known_mode = p.known_mode;
        let est_mode = p.estimates_mode;
        let measured_policy = p.measured_policy;
        let known_whole = p
            .known_key
            .or(p.estimates_key)
            .is_some_and(|k| k.whole_rows);
        let est_whole = p
            .estimates_key
            .or(p.known_key)
            .is_some_and(|k| k.whole_rows);
        let known_cb = p.known_cb.clone();
        let est_cb = p.estimates_cb.clone();
        if (known_mode == LayerSyncMode::Deferred && known_cb.is_none())
            || (est_mode == LayerSyncMode::Deferred && est_cb.is_none())
        {
            return ChunkOutcome::default();
        }
        let prev_known_reads = p.known_reads.clone();
        let prev_est_reads = p.estimates_reads.clone();

        let mut outcome = ChunkOutcome::default();
        let mut remaining = max_rows;
        let mut batch: Vec<Option<f64>> = Vec::new();
        let mut new_known_reads: Option<crate::tracked::Reads> = None;
        let mut new_est_reads: Option<crate::tracked::Reads> = None;

        while cursor < hi && remaining > 0 {
            let (stale, run_gen) = if force_fresh {
                let end = cursor
                    .saturating_add(remaining.min(RESOLVE_BATCH_CAP))
                    .min(hi);
                (cursor..end, current_gen)
            } else {
                let Some(found) = self.extents.first_stale_with_gen(cursor..hi) else {
                    break;
                };
                found
            };
            let chunk_len = stale.len().min(remaining).min(RESOLVE_BATCH_CAP);
            let chunk_end = stale.start + chunk_len;
            batch.clear();
            batch.reserve(chunk_len);

            if let MeasuredStalePolicy::ClearOlderThan(cutoff) = measured_policy
                && run_gen < cutoff
            {
                for r in stale.start..chunk_end {
                    if self.set_measured_slot(r, None).is_some() {
                        outcome.known_changed = true;
                    }
                }
            }

            let mut cleared_known_rows: Vec<usize> = Vec::new();
            if known_mode == LayerSyncMode::Deferred
                && let Some(cb) = known_cb.as_ref()
            {
                let prev = new_known_reads.as_ref().unwrap_or(&prev_known_reads);
                let (kc, reads) = crate::tracked_reads(|| {
                    prev.read();
                    let mut changed = false;
                    for r in stale.start..chunk_end {
                        let new_h = normalize_known_height(cb.get(state, r), known_whole);
                        let old_h = self.known_height(r);
                        if new_h != old_h {
                            changed = true;
                            self.set_known_slot(r, new_h, rows);
                            match new_h {
                                Some(_) => {
                                    self.set_measured_slot(r, None);
                                }
                                None => {
                                    if self.measured[r].is_none() && self.row_estimate(r).is_none()
                                    {
                                        cleared_known_rows.push(r);
                                    }
                                }
                            }
                        }
                    }
                    changed
                });
                outcome.known_changed |= kc;
                new_known_reads = Some(reads);
            }

            if est_mode == LayerSyncMode::Deferred
                && let Some(cb) = est_cb.as_ref()
            {
                let prev = new_est_reads.as_ref().unwrap_or(&prev_est_reads);
                let (ec, reads) = crate::tracked_reads(|| {
                    prev.read();
                    let mut changed = false;
                    for r in stale.start..chunk_end {
                        if self.measured[r].is_some() {
                            self.set_estimate_slot(r, None, rows);
                            continue;
                        }
                        let new_est = normalize_row_estimate(cb.get(state, r), est_whole);
                        let old_est = self.row_estimate(r);
                        if new_est != old_est {
                            self.set_estimate_slot(r, new_est, rows);
                            if self.known_height(r).is_none()
                                && old_est.unwrap_or(self.estimate).to_bits()
                                    != new_est.unwrap_or(self.estimate).to_bits()
                            {
                                changed = true;
                            }
                        }
                    }
                    changed
                });
                outcome.estimates_changed |= ec;
                new_est_reads = Some(reads);
            } else if !cleared_known_rows.is_empty()
                && let Some(cb) = est_cb.as_ref()
            {
                let prev = new_est_reads.as_ref().unwrap_or(&prev_est_reads);
                let (ec, reads) = crate::tracked_reads(|| {
                    prev.read();
                    let mut changed = false;
                    for r in cleared_known_rows {
                        if self.measured[r].is_some() {
                            continue;
                        }
                        let new_est = normalize_row_estimate(cb.get(state, r), est_whole);
                        if new_est.is_some() {
                            self.set_estimate_slot(r, new_est, rows);
                            changed = true;
                        }
                    }
                    changed
                });
                outcome.estimates_changed |= ec;
                new_est_reads = Some(reads);
            }

            for r in stale.start..chunk_end {
                let resolved = self.measured[r]
                    .to_option()
                    .or_else(|| self.known_height(r))
                    .or_else(|| self.row_estimate(r))
                    .map(f64::from);
                batch.push(resolved);
            }
            self.extents
                .replace_range_fresh(stale.start..chunk_end, batch.iter().copied());
            outcome.visited += chunk_len;
            remaining = remaining.saturating_sub(chunk_len);
            cursor = chunk_end;
        }

        if let ReconcileState::Pending(p) = &mut self.heights_cache.reconcile {
            if let Some(r) = new_known_reads {
                p.known_reads = r;
            }
            if let Some(r) = new_est_reads {
                p.estimates_reads = r;
            }
        }
        outcome
    }

    #[doc(hidden)] pub fn finish_reconcile_if_clean(&mut self) {
        if !self.heights_cache.is_pending() || self.extents.has_stale() {
            return;
        }
        let prev = std::mem::replace(&mut self.heights_cache.reconcile, ReconcileState::Clean);
        let ReconcileState::Pending(p) = prev else {
            return;
        };
        let len = self.keys.len();
        let grid_cols = self.grid_cols;
        if p.known_mode == LayerSyncMode::Deferred
            && let (Some(id), Some(key)) = (p.known_id, p.known_key)
        {
            self.heights_cache
                .known
                .record_full(id, key, len, grid_cols, p.known_reads);
        }
        if p.estimates_mode == LayerSyncMode::Deferred
            && let (Some(id), Some(key)) = (p.estimates_id, p.estimates_key)
        {
            self.heights_cache
                .estimates
                .record_full(id, key, len, grid_cols, p.estimates_reads);
        }
        if self.heights_cache.known_count == 0 && !self.known.is_empty() {
            self.known.clear();
        }
        if self.heights_cache.estimates_count == 0 && !self.estimates.is_empty() {
            self.estimates = Vec::new();
        }
    }

    /// Initiates lazy `ClearOlderThan(cutoff)` invalidation of offscreen `measured` rows on large
    /// lists. When `keep_mounted` is true, mounted measured rows (and `pinned_headers`) are tagged at
    /// `cutoff` in `O(mounted_rows)` so neither this pass nor a subsequent callback resync wipes
    /// their fresh layout measurements; if a callback layer is already `Deferred`, one additional
    /// generation bump keeps mounted rows eligible for callback reconciliation while preserving
    /// their `measured[r]` against `ClearOlderThan(cutoff)`.
    #[doc(hidden)] pub fn invalidate_measured_lazy(&mut self, keep_mounted: bool) {
        if self.extents.generation() >= u32::MAX - 2 {
            self.materialize_pending();
        }
        let has_deferred = matches!(
            &self.heights_cache.reconcile,
            ReconcileState::Pending(p)
                if p.known_mode == LayerSyncMode::Deferred
                    || p.estimates_mode == LayerSyncMode::Deferred
        );
        let cutoff = self.extents.invalidate_generation();
        if keep_mounted {
            let mounted = self.mounted_row_range();
            let rows = self.row_count();
            let lo = mounted.start.min(rows);
            let hi = mounted.end.min(rows);
            if has_deferred {
                for r in lo..hi {
                    if let Some(h) = self.measured[r].to_option() {
                        self.extents.set_extent(r, f64::from(h));
                    }
                }
                for i in self.pinned_headers.iter() {
                    let h = self.row_of_item(i);
                    if h < rows
                        && let Some(mh) = self.measured[h].to_option()
                    {
                        self.extents.set_extent(h, f64::from(mh));
                    }
                }
            } else {
                if lo < hi {
                    let fresh: Vec<Option<f64>> = (lo..hi)
                        .map(|r| {
                            self.measured[r]
                                .to_option()
                                .or_else(|| self.known_height(r))
                                .or_else(|| self.row_estimate(r))
                                .map(f64::from)
                        })
                        .collect();
                    self.extents.replace_range_fresh(lo..hi, fresh);
                }
                let pinned_rows = self.pinned_headers.map(|&i| self.row_of_item(i));
                for h in pinned_rows.iter() {
                    if h < rows {
                        self.sync_row_extent(h);
                    }
                }
            }
        }
        let generation = if keep_mounted && has_deferred {
            self.extents.invalidate_generation()
        } else {
            cutoff
        };
        match &mut self.heights_cache.reconcile {
            ReconcileState::Pending(p) => {
                p.generation = generation;
                p.measured_policy = match p.measured_policy {
                    MeasuredStalePolicy::Keep => MeasuredStalePolicy::ClearOlderThan(cutoff),
                    MeasuredStalePolicy::ClearOlderThan(prev) => {
                        MeasuredStalePolicy::ClearOlderThan(prev.max(cutoff))
                    }
                };
            }
            ReconcileState::Clean => {
                self.heights_cache.reconcile =
                    ReconcileState::Pending(Box::new(PendingReconcile {
                        generation,
                        approx: StaleApprox::PriorExtent,
                        known_mode: LayerSyncMode::UpToDate,
                        estimates_mode: LayerSyncMode::UpToDate,
                        measured_policy: MeasuredStalePolicy::ClearOlderThan(cutoff),
                        known_key: None,
                        estimates_key: None,
                        known_id: None,
                        estimates_id: None,
                        known_cb: None,
                        estimates_cb: None,
                        known_reads: Default::default(),
                        estimates_reads: Default::default(),
                        prefer_above_next: true,
                    }));
            }
        }
        self.finish_reconcile_if_clean();
        debug_assert_eq!(self.extents.has_stale(), self.heights_cache.is_pending());
    }
}
