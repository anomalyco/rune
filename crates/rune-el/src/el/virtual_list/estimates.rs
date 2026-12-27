//! Unmeasured-only per-row main-axis estimates ([`crate::El::virtual_row_estimates`]) for
//! [`VirtualList`]. Never clears `measured` heights and never overrides authoritative `known`
//! heights ([`crate::El::virtual_row_heights`]).

use super::{OptExtent, VirtualList};
use super::anchor::DirtyExtents;
use super::heights::KnownHeightsKey;

/// Upper bound on a single unmeasured row estimate in logical points. Rejecting larger finite
/// values prevents `f32` prefix-sum precision collapse (e.g. `1e9`) and `∞ - ∞ = NaN` overflow
/// (e.g. `f32::MAX`).
const MAX_ROW_ESTIMATE: f32 = 1_000_000.0;

#[inline]
#[doc(hidden)] pub fn normalize_row_estimate(h: Option<f32>, whole_rows: bool) -> Option<f32> {
    let h = h.filter(|v| v.is_finite() && *v > 0.0 && *v <= MAX_ROW_ESTIMATE)?;
    Some(if whole_rows { (h + 0.5).floor().max(1.0) } else { h })
}

impl VirtualList {
    /// Applies unmeasured-only per-item estimates from `estimate_at` (`0..self.keys.len()`).
    ///
    /// Never clears `self.measured[r]` and never overrides an authoritative `self.known[r]`.
    /// Returns `true` only when at least one row's effective `row_heights[r]` changed.
    #[doc(hidden)] pub fn set_row_estimates(
        &mut self,
        whole_rows: bool,
        mut estimate_at: impl FnMut(usize) -> Option<f32>,
    ) -> bool {
        self.heights_cache.estimates.clear_stamp();
        let rows = self.row_count();
        if rows == 0 {
            self.estimates = Vec::new();
            return false;
        }
        let cols = self.grid_cols;
        let mut heights_changed = false;
        let mut any_est = false;
        let mut dirty = DirtyExtents::new(rows);
        if !self.estimates.is_empty() && self.estimates.len() != rows {
            self.estimates.resize(rows, OptExtent::NONE);
        }
        for r in 0..rows {
            if self.measured[r].is_some() {
                self.set_estimate_slot(r, None, rows);
                continue;
            }
            let new_est = if cols > 0 {
                let mut max_h: Option<f32> = None;
                for i in self.row_item_range(r) {
                    if let Some(h) = normalize_row_estimate(estimate_at(i), whole_rows) {
                        max_h = Some(max_h.map_or(h, |acc| acc.max(h)));
                    }
                }
                max_h
            } else {
                normalize_row_estimate(estimate_at(r), whole_rows)
            };
            if new_est.is_some() {
                any_est = true;
            }
            let old_est = self.row_estimate(r);
            if new_est != old_est {
                self.set_estimate_slot(r, new_est, rows);
                if self.known_height(r).is_none() {
                    let old_eff = old_est.unwrap_or(self.estimate);
                    let new_eff = new_est.unwrap_or(self.estimate);
                    if old_eff.to_bits() != new_eff.to_bits() {
                        heights_changed = true;
                    }
                    dirty.push(r);
                }
            }
        }
        if !any_est {
            self.estimates = Vec::new();
            self.heights_cache.estimates_count = 0;
        }
        dirty.flush(self);
        heights_changed
    }

    /// Drops any previously supplied per-row estimates, reverting unmeasured rows without a
    /// known height to `self.estimate` while preserving measured and known heights.
    #[doc(hidden)] pub fn clear_row_estimates(&mut self) -> bool {
        self.heights_cache.estimates.clear_all();
        self.heights_cache.estimates_count = 0;
        if let super::reconcile::ReconcileState::Pending(p) = &mut self.heights_cache.reconcile {
            p.clear_estimates_layer();
        }
        if self.estimates.is_empty() {
            self.finish_reconcile_if_clean();
            return false;
        }
        let mut heights_changed = false;
        let mut dirty = DirtyExtents::new(self.measured.len());
        for (r, old) in std::mem::take(&mut self.estimates).into_iter().enumerate() {
            if let Some(prev) = old.to_option()
                && self.measured.get(r).is_none_or(|m| m.is_none())
                && self.known.get(r).is_none_or(|k| k.is_none())
            {
                if prev.to_bits() != self.estimate.to_bits() {
                    heights_changed = true;
                }
                dirty.push(r);
            }
        }
        dirty.flush(self);
        self.finish_reconcile_if_clean();
        heights_changed
    }

    /// Applies per-row estimates for a bounded `range` (`start..rows` on append or
    /// `0..(by + 2).min(rows)` on pure prepend, covering the shifted leading seam) when all other
    /// existing rows are guaranteed unchanged by a matching explicit
    /// `virtual_row_estimates_version`.
    fn sync_row_estimates_range(
        &mut self,
        range: std::ops::Range<usize>,
        whole_rows: bool,
        mut estimate_at: impl FnMut(usize) -> Option<f32>,
    ) -> bool {
        let rows = self.keys.len();
        if !self.estimates.is_empty() && self.estimates.len() != rows {
            self.estimates.resize(rows, OptExtent::NONE);
        }
        let mut heights_changed = false;
        let mut dirty = DirtyExtents::new(rows);
        for r in range {
            if self.measured[r].is_some() {
                self.set_estimate_slot(r, None, rows);
                continue;
            }
            let new_est = normalize_row_estimate(estimate_at(r), whole_rows);
            let old_est = self.row_estimate(r);
            if new_est != old_est {
                self.set_estimate_slot(r, new_est, rows);
                if self.known_height(r).is_none() {
                    let old_eff = old_est.unwrap_or(self.estimate);
                    let new_eff = new_est.unwrap_or(self.estimate);
                    if old_eff.to_bits() != new_eff.to_bits() {
                        heights_changed = true;
                    }
                    dirty.push(r);
                }
            }
        }
        if self.heights_cache.estimates_count == 0 && !self.estimates.is_empty() {
            self.estimates = Vec::new();
        }
        dirty.flush(self);
        heights_changed
    }

    /// Syncs `El::virtual_row_estimates`, skipping the `0..rows` scan when unchanged.
    /// Never clears `measured[r]` and never overrides an authoritative `known[r]`.
    #[doc(hidden)] pub fn sync_row_estimates_checked(
        &mut self,
        estimates: Option<&crate::el::virtual_rows::RowHeights>,
        state: crate::states::StatesRef<'_>,
        key: KnownHeightsKey,
        same_keys: bool,
        appended_from: Option<usize>,
        allow_unchanged_skip: bool,
    ) -> bool {
        if self.heights_cache.pending_splice.is_some() {
            self.heights_cache.clear_stamp();
        }
        self.sync_row_estimates_checked_inner(
            estimates,
            state,
            key,
            same_keys,
            appended_from,
            0,
            None,
            allow_unchanged_skip,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_row_estimates_checked_inner(
        &mut self,
        estimates: Option<&crate::el::virtual_rows::RowHeights>,
        state: crate::states::StatesRef<'_>,
        key: KnownHeightsKey,
        same_keys: bool,
        appended_from: Option<usize>,
        prepended: usize,
        spliced: Option<(usize, std::ops::Range<usize>)>,
        allow_unchanged_skip: bool,
    ) -> bool {
        let Some(estimates) = estimates else {
            return self.clear_row_estimates();
        };
        self.heights_cache.estimates.has_callback = true;
        let len = self.keys.len();
        let grid_cols = self.grid_cols;
        let heights_id = estimates.id();
        if self.heights_cache.estimates.try_skip(heights_id, key, len, grid_cols, same_keys, allow_unchanged_skip) {
            return false;
        }
        let incremental = if let Some(start) = appended_from {
            Some((start, start..len))
        } else if prepended > 0 && prepended < len {
            let end = prepended
                .saturating_add(super::reconcile::PREPEND_SEAM_ROWS)
                .min(len);
            Some((len - prepended, 0..end))
        } else if let Some((prev_len, range)) = spliced {
            Some((prev_len, range.start.min(len)..range.end.min(len)))
        } else {
            None
        };
        if let Some((prev_len, range)) = incremental
            && let Some(stamp) = self.heights_cache.estimates.take_for_suffix(prev_len, key, grid_cols)
        {
            stamp.replay_reads();
            let (changed, delta_reads) =
                crate::tracked_reads(|| self.sync_row_estimates_range(range, key.whole_rows, |i| estimates.get(state, i)));
            self.heights_cache.estimates.finish_suffix(stamp, heights_id, len, key.committed_cross_bits, delta_reads);
            return changed;
        }
        let (changed, reads) =
            crate::tracked_reads(|| self.set_row_estimates(key.whole_rows, |i| estimates.get(state, i)));
        self.heights_cache.estimates.record_full(heights_id, key, len, grid_cols, reads);
        changed
    }
}
