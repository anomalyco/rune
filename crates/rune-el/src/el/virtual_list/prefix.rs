//! Demand-driven prefix bootstrap geometry and incremental key hydration for [`VirtualList`].

use super::*;
use crate::el::virtual_rows::RowSource;
use crate::states::StatesRef;

/// Unhydrated tail metadata kept while a prefix-bootstrapped uniform virtual list or grid holds
/// `0..keys.len()` out of `total_items` pending demand-driven hydration.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)]
pub struct PrefixBootstrap {
    pub total_items: usize,
    #[doc(hidden)]
    pub tail_extent: f64,
    /// Snapshot of `(total_items / 2, total_items - 1)` keys taken when Frame-0 prefix bootstrap
    /// activates on an `append_only` list, so broken-promise mutations past `keys.len()` are
    /// detected with their original key even before full hydration runs.
    #[doc(hidden)]
    pub append_probes: Option<Box<[(usize, RowKey); 2]>>,
}

impl VirtualList {
    /// Whether this list still holds a prefix subset of keys awaiting demand-driven hydration.
    #[inline]
    #[doc(hidden)]
    pub fn has_unhydrated_prefix(&self) -> bool {
        self.prefix_bootstrap.is_some()
    }

    /// Full logical item count, preserving the true `rows.count` while prefix-bootstrapped.
    #[inline]
    #[doc(hidden)]
    pub fn logical_item_count(&self) -> usize {
        self.prefix_bootstrap
            .as_ref()
            .map_or(self.keys.len(), |p| p.total_items)
    }

    /// Full logical visual row count, accounting for `grid_cols` while prefix-bootstrapped.
    #[inline]
    #[doc(hidden)]
    pub fn logical_row_count(&self) -> usize {
        match self.prefix_bootstrap.as_ref() {
            Some(pb) if self.grid_cols > 0 => pb.total_items.div_ceil(self.grid_cols),
            Some(pb) => pb.total_items,
            None => self.row_count(),
        }
    }

    /// Estimated unhydrated trailing extent (points), including the gap before the first
    /// unhydrated row when `loaded_rows > 0`, or `0.0` once fully hydrated.
    #[inline]
    #[doc(hidden)]
    pub fn tail_extent(&self) -> f64 {
        self.prefix_bootstrap
            .as_ref()
            .map_or(0.0, |p| p.tail_extent)
    }

    /// The rows' extent, their padding (and any unhydrated uniform tail) included.
    #[doc(hidden)]
    pub fn extent(&self) -> f64 {
        f64::from(self.pad_start())
            + self.prefix(self.row_count())
            + self.tail_extent()
            + f64::from(self.pad_end())
    }

    /// Computes the uniform estimated tail extent for `total_items` when `loaded_rows` visual rows
    /// are currently populated in `self.extents`.
    #[inline]
    #[doc(hidden)]
    pub fn prefix_tail_extent(
        total_items: usize,
        loaded_rows: usize,
        grid_cols: usize,
        estimate: f32,
        gap: f32,
    ) -> f64 {
        let full_rows = if grid_cols > 0 {
            total_items.div_ceil(grid_cols)
        } else {
            total_items
        };
        let tail_rows = full_rows.saturating_sub(loaded_rows);
        if tail_rows == 0 {
            0.0
        } else {
            (tail_rows as f64) * (f64::from(estimate) + f64::from(gap))
        }
    }

    /// Target hydrated item count covering `overscan_bounds(offset.max(0.0)).1` plus 2 guard rows
    /// (aligned to full grid rows when `grid_cols > 0`), clamped to `self.keys.len()..=total_items`.
    #[inline]
    #[doc(hidden)]
    pub fn prefix_hydration_target(&self, offset: f64) -> usize {
        self.prefix_hydration_target_with_estimate(offset, self.estimate)
    }

    /// Like [`Self::prefix_hydration_target`], using `estimate` before `self.set_estimate` runs.
    #[doc(hidden)]
    pub fn prefix_hydration_target_with_estimate(&self, offset: f64, estimate: f32) -> usize {
        let Some(pb) = self.prefix_bootstrap.as_ref() else {
            return self.keys.len();
        };
        let loaded = self.keys.len();
        let total = pb.total_items;
        if loaded >= total {
            return loaded;
        }
        let cols = self.grid_cols.max(1);
        let rows = self.row_count();
        let covered = self.pad_start_f64() + self.prefix(rows);
        let off = if offset.is_finite() {
            offset.max(0.0)
        } else {
            0.0
        };
        let want_end = self.overscan_bounds(off).1;
        let stride = (f64::from(estimate) + f64::from(self.gap.max(0.0))).max(1.0);
        let extra_rows = if want_end > covered {
            let needed = ((want_end - covered) / stride).ceil();
            if !needed.is_finite() || needed >= total as f64 {
                return total;
            }
            (needed as usize).saturating_add(2)
        } else {
            0
        };
        let needed_items = rows.saturating_add(extra_rows).saturating_mul(cols);
        needed_items.clamp(loaded, total)
    }

    /// Extends an unhydrated contiguous key prefix up to `target_items` (clamped to
    /// `self.keys.len()..=rows.count`) without touching `keys_fresh` or `reported_visible`.
    ///
    /// If any newly hydrated key duplicates an earlier key, rolls back the partial tail cleanly
    /// and falls back to full [`Self::set_keys_deduping_notifying`] over `0..rows.count` so
    /// `#dupN` renaming and duplicate diagnostics match eager hydration bit-for-bit.
    #[doc(hidden)]
    pub fn extend_prefix_to_with_source(
        &mut self,
        target_items: usize,
        rows: &RowSource,
        state: StatesRef<'_>,
    ) -> Vec<(usize, String)> {
        let Some(pb) = self.prefix_bootstrap.as_ref() else {
            return Vec::new();
        };
        let prev_len = self.keys.len();
        let total = pb.total_items.min(rows.count);
        if prev_len >= total || target_items <= prev_len {
            if prev_len >= rows.count {
                self.prefix_bootstrap = None;
            }
            return Vec::new();
        }
        let mut target = target_items.min(total);
        if self.grid_cols > 0 && target < total {
            target = target
                .div_ceil(self.grid_cols)
                .saturating_mul(self.grid_cols)
                .min(total);
        }
        let added = target - prev_len;
        places::assert_row_count_fits_u32(target);
        let prev_rows = self.measured.len();
        let partial_grid_row = self.grid_cols > 0
            && prev_rows > 0
            && prev_len > 0
            && !self.is_grid_full_row(prev_len - 1)
            && self.row_item_range(prev_rows - 1).len() < self.grid_cols;
        let extra = rows.collect_keys_range(state, prev_len..target);
        let prefix_born = self.born.front().copied().unwrap_or(0);
        self.places.reserve(added);
        self.keys.reserve(added);
        self.born.reserve(added);
        let mut dup_found = false;
        for key in extra {
            let idx = self.keys.len();
            let hash = Places::hash(&key);
            if !self.places.insert_or_dup(&self.keys, &key, hash, idx) {
                dup_found = true;
                break;
            }
            self.keys.push_back(key);
            self.born.push_back(prefix_born);
        }
        if dup_found {
            if self.keys.len() > prev_len {
                self.places.remove_tail(&self.keys, prev_len);
                self.keys.truncate(prev_len);
                self.born.truncate(prev_len);
            }
            self.prefix_bootstrap = None;
            let all_keys = rows.collect_keys(state);
            let (_, renamed) =
                self.set_keys_deduping_notifying(all_keys, prefix_born, None, false, |_| {});
            return renamed;
        }
        let new_len = self.keys.len();
        let new_row_map = if self.grid_cols > 0 && self.grid_full_rows.is_some() {
            Some(GridRowMap::build(
                new_len,
                self.grid_cols,
                self.grid_full_rows.as_deref(),
            ))
        } else {
            None
        };
        let new_rows = if let Some(ref map) = new_row_map {
            map.row_count(new_len, self.grid_cols)
        } else if self.grid_cols > 0 {
            new_len.div_ceil(self.grid_cols)
        } else {
            new_len
        };
        let added_rows = new_rows.saturating_sub(prev_rows);
        if !self.row_no_anchor.is_empty() {
            self.row_no_anchor.resize(new_len, false);
        }
        if partial_grid_row {
            let last_row = prev_rows - 1;
            self.set_measured_slot(last_row, None);
            self.sync_row_extent(last_row);
            self.heights_cache.clear_stamp();
        }
        self.measured.resize(new_rows, OptExtent::NONE);
        if !self.known.is_empty() {
            self.known.resize(new_rows, OptExtent::NONE);
        }
        if !self.estimates.is_empty() {
            self.estimates.resize(new_rows, OptExtent::NONE);
        }
        if let Some(map) = new_row_map {
            self.grid_row_map = map;
        }
        if self.extents.has_stale() {
            self.extents.append_stale(added_rows);
        } else {
            self.extents.append_default(added_rows);
        }
        if self.grid_row_map.is_active() {
            for r in prev_rows..new_rows {
                if let Some(h) = self.grid_full_row_height(r) {
                    self.extents.set_extent(r, f64::from(h));
                }
            }
        }
        self.keys_gen = self.keys_gen.wrapping_add(1);
        if new_len >= rows.count {
            self.prefix_bootstrap = None;
        } else {
            let tail_extent = Self::prefix_tail_extent(
                rows.count,
                self.row_count(),
                self.grid_cols,
                self.estimate,
                self.gap,
            );
            if let Some(pb) = self.prefix_bootstrap.as_mut() {
                pb.total_items = rows.count;
                pb.tail_extent = tail_extent;
            }
        }
        Vec::new()
    }

    /// Hydrates an unhydrated prefix to at least `target_items` using the retained [`RowSource`].
    #[doc(hidden)]
    pub fn ensure_prefix_hydrated_to(
        &mut self,
        target_items: usize,
        state: StatesRef<'_>,
    ) -> Vec<(usize, String)> {
        if !self.has_unhydrated_prefix() || target_items <= self.keys.len() {
            return Vec::new();
        }
        let Some(rows) = self
            .selection
            .pins
            .source()
            .and_then(|s| s.rebuild())
            .map(Rc::clone)
        else {
            return Vec::new();
        };
        self.extend_prefix_to_with_source(target_items, &rows, state)
    }

    /// Hydrates all remaining keys of an unhydrated prefix using the retained [`RowSource`].
    #[inline]
    #[doc(hidden)]
    pub fn ensure_all_keys_hydrated(&mut self, state: StatesRef<'_>) -> Vec<(usize, String)> {
        self.ensure_prefix_hydrated_to(usize::MAX, state)
    }

    /// Resolves the row key at logical index `index`, reading from the retained [`RowSource`]
    /// without mutating `self` when `index >= self.keys.len()` while prefix-bootstrapped.
    #[doc(hidden)]
    pub fn key_at_with_source(&self, index: usize, state: StatesRef<'_>) -> Option<RowKey> {
        if let Some(k) = self.keys.get(index) {
            return Some(k.clone());
        }
        if !self.has_unhydrated_prefix() || index >= self.logical_item_count() {
            return None;
        }
        let rows = self.selection.pins.source()?.rebuild()?;
        if index >= rows.count {
            return None;
        }
        rows.collect_keys_range(state, index..index + 1).pop()
    }

    /// Resolves `key` to its logical item index, scanning the retained [`RowSource`] tail without
    /// mutating `self` when `key` misses the loaded prefix while prefix-bootstrapped. Falls back
    /// to full deduping when `key` contains `#dup` so renamed duplicates match eager hydration.
    #[doc(hidden)]
    pub fn index_of_with_source(&self, key: &str, state: StatesRef<'_>) -> Option<usize> {
        if let Some(i) = self.index_of(key) {
            return Some(i);
        }
        if !self.has_unhydrated_prefix() {
            return None;
        }
        let rows = self.selection.pins.source()?.rebuild()?;
        let total = self.logical_item_count().min(rows.count);
        if key.contains("#dup") {
            let mut all = rows.collect_keys_range(state, 0..total);
            let (places, _) = Places::from_keys_deduping(&mut all);
            return places.get(&all, key);
        }
        for i in self.keys.len()..total {
            if rows.key_mismatch(state, i, key).is_none() {
                return Some(i);
            }
        }
        None
    }
}
