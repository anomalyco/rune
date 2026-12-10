//! Known per-row main-axis extents ([`crate::El::virtual_row_heights`]) on a [`VirtualList`]:
//! per-row lookups, full and append-only suffix application, and the unchanged-scan skipping
//! `sync_known_heights_checked` entry point.

use super::super::anchor::DirtyExtents;
use super::super::{OptExtent, VirtualList};
use super::{KnownHeightsKey, normalize_known_height};

impl VirtualList {
    #[inline]
    pub(crate) fn known_height(&self, row: usize) -> Option<f32> {
        self.known.get(row).copied().and_then(OptExtent::to_option)
    }

    #[inline]
    pub(crate) fn row_estimate(&self, row: usize) -> Option<f32> {
        self.estimates.get(row).copied().and_then(OptExtent::to_option)
    }

    /// Whether at least one row currently has an app-supplied known height
    /// (`El::virtual_row_heights`). Unmeasured estimates (`El::virtual_row_estimates`) do not
    /// count as known heights.
    #[inline]
    pub(crate) fn has_known_heights(&self) -> bool {
        !self.known.is_empty()
    }

    /// Applies known per-item heights from `height_at` (`0..self.keys.len()`).
    pub(crate) fn set_known_heights(
        &mut self,
        whole_rows: bool,
        mut height_at: impl FnMut(usize) -> Option<f32>,
    ) -> bool {
        self.heights_cache.known.clear_stamp();
        let rows = self.row_count();
        if rows == 0 {
            let changed = !self.known.is_empty();
            self.known.clear();
            return changed;
        }
        let cols = self.grid_cols;
        let len = self.keys.len();
        let mut changed = false;
        let mut any_known = false;
        let mut dirty = DirtyExtents::new(rows);
        if !self.known.is_empty() && self.known.len() != rows {
            self.known.resize(rows, OptExtent::NONE);
        }
        for r in 0..rows {
            let new_h = if cols > 0 {
                let lo = r * cols;
                let hi = (lo + cols).min(len);
                let mut max_h: Option<f32> = None;
                for i in lo..hi {
                    if let Some(h) = normalize_known_height(height_at(i), whole_rows) {
                        max_h = Some(max_h.map_or(h, |acc| acc.max(h)));
                    }
                }
                max_h
            } else {
                normalize_known_height(height_at(r), whole_rows)
            };
            if new_h.is_some() {
                any_known = true;
            }
            let old_h = self.known_height(r);
            if new_h == old_h {
                continue;
            }
            changed = true;
            self.set_known_slot(r, new_h, rows);
            match new_h {
                Some(_) => {
                    self.set_measured_slot(r, None);
                    dirty.push(r);
                }
                None => {
                    if self.measured[r].is_none() {
                        if self.row_estimate(r).is_none() {
                            self.heights_cache.estimates.clear_stamp();
                        }
                        dirty.push(r);
                    }
                }
            }
        }
        if !any_known {
            self.known.clear();
            self.heights_cache.known_count = 0;
        }
        dirty.flush(self);
        changed
    }

    /// Drops any previously supplied known heights, reverting unmeasured rows to `estimates[r]`
    /// (or `self.estimate`) while preserving measured layout heights.
    pub(crate) fn clear_known_heights(&mut self) -> bool {
        self.heights_cache.known.clear_all();
        self.heights_cache.known_count = 0;
        if let super::super::reconcile::ReconcileState::Pending(p) = &mut self.heights_cache.reconcile {
            p.clear_known_layer();
        }
        if self.known.is_empty() {
            self.finish_reconcile_if_clean();
            return false;
        }
        let mut changed = false;
        let mut dirty = DirtyExtents::new(self.measured.len());
        for (r, old) in std::mem::take(&mut self.known).into_iter().enumerate() {
            if old.is_some() {
                changed = true;
                if self.measured.get(r).is_none_or(|m| m.is_none()) {
                    if self.estimates.get(r).is_none_or(|e| e.is_none()) {
                        self.heights_cache.estimates.clear_stamp();
                    }
                    dirty.push(r);
                }
            }
        }
        dirty.flush(self);
        self.finish_reconcile_if_clean();
        changed
    }

    /// Applies known heights for `start..rows` on a non-grid append-only growth where `0..start`
    /// are guaranteed unchanged by a matching explicit `virtual_row_heights_version`.
    fn sync_known_heights_suffix(
        &mut self,
        start: usize,
        whole_rows: bool,
        mut height_at: impl FnMut(usize) -> Option<f32>,
    ) -> bool {
        let rows = self.keys.len();
        if !self.known.is_empty() && self.known.len() != rows {
            self.known.resize(rows, OptExtent::NONE);
        }
        let mut changed = false;
        let mut dirty = DirtyExtents::new(rows);
        for r in start..rows {
            let Some(h) = normalize_known_height(height_at(r), whole_rows) else {
                continue;
            };
            changed = true;
            self.set_known_slot(r, Some(h), rows);
            self.set_measured_slot(r, None);
            dirty.push(r);
        }
        dirty.flush(self);
        changed
    }

    /// Syncs `El::virtual_row_heights`, skipping the `0..rows` scan when unchanged.
    pub(crate) fn sync_known_heights_checked(
        &mut self,
        heights: Option<&crate::el::virtual_rows::RowHeights>,
        state: crate::states::StatesRef<'_>,
        key: KnownHeightsKey,
        same_keys: bool,
        appended_from: Option<usize>,
        allow_unchanged_skip: bool,
    ) -> bool {
        let Some(heights) = heights else {
            return self.clear_known_heights();
        };
        self.heights_cache.known.has_callback = true;
        let len = self.keys.len();
        let grid_cols = self.grid_cols;
        let heights_id = heights.id();
        if self.heights_cache.known.try_skip(heights_id, key, len, grid_cols, same_keys, allow_unchanged_skip) {
            return false;
        }
        if let Some(start) = appended_from
            && let Some(stamp) = self.heights_cache.known.take_for_suffix(start, key, grid_cols)
        {
            stamp.replay_reads();
            let (changed, suffix_reads) =
                crate::tracked_reads(|| self.sync_known_heights_suffix(start, key.whole_rows, |i| heights.get(state, i)));
            self.heights_cache.known.finish_suffix(stamp, heights_id, len, key.committed_cross_bits, suffix_reads);
            return changed;
        }
        let (changed, reads) =
            crate::tracked_reads(|| self.set_known_heights(key.whole_rows, |i| heights.get(state, i)));
        self.heights_cache.known.record_full(heights_id, key, len, grid_cols, reads);
        changed
    }
}
