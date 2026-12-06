//! Known per-row main-axis extents ([`crate::El::virtual_row_heights`]) for [`VirtualList`],
//! including unchanged-scan skipping and parked-measurement invalidation helpers.

use std::num::NonZeroU64;

use super::VirtualList;

/// Normalizes an `f32` into canonical comparison bits (`-0.0` -> `0.0`, non-finite -> `u32::MAX`).
#[inline]
pub(crate) fn norm_f32_bits(v: f32) -> u32 {
    if !v.is_finite() {
        u32::MAX
    } else if v == 0.0 {
        0.0f32.to_bits()
    } else {
        v.to_bits()
    }
}

#[inline]
fn normalize_known_height(h: Option<f32>, whole_rows: bool) -> Option<f32> {
    let h = h.filter(|v| v.is_finite())?.max(0.0);
    Some(if whole_rows { (h + 0.5).floor() } else { h })
}

/// Every external input that can affect known per-row heights on a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KnownHeightsKey {
    pub(crate) version: Option<u64>,
    pub(crate) whole_rows: bool,
    pub(crate) scale_bits: u32,
    pub(crate) zoom_bits: u32,
    pub(crate) text_scale_bits: u32,
    pub(crate) languages_gen: u64,
    pub(crate) icon_swap: u64,
    pub(crate) bound_bits: (u32, u32, u32),
    pub(crate) committed_cross_bits: Option<u32>,
}

/// Cap on incremental append-only `Tracked` read slices kept before a full compacting re-scan.
const MAX_SUFFIX_READS: usize = 16;

#[derive(Clone, Debug)]
struct KnownHeightsStamp {
    heights_id: NonZeroU64,
    version: Option<u64>,
    item_count: usize,
    grid_cols: usize,
    whole_rows: bool,
    scale_bits: u32,
    zoom_bits: u32,
    text_scale_bits: u32,
    languages_gen: u64,
    icon_swap: u64,
    bound_bits: (u32, u32, u32),
    committed_cross_bits: Option<u32>,
    reads: crate::tracked::Reads,
    suffix_reads: Vec<crate::tracked::Reads>,
}

impl KnownHeightsStamp {
    #[inline]
    fn env_and_shape_match(&self, key: KnownHeightsKey, grid_cols: usize) -> bool {
        self.grid_cols == grid_cols
            && self.whole_rows == key.whole_rows
            && self.scale_bits == key.scale_bits
            && self.zoom_bits == key.zoom_bits
            && self.text_scale_bits == key.text_scale_bits
            && self.languages_gen == key.languages_gen
            && self.icon_swap == key.icon_swap
            && self.bound_bits == key.bound_bits
            && key
                .committed_cross_bits
                .is_none_or(|c| self.committed_cross_bits.is_none_or(|prev| prev == c))
            && !self.reads.changed()
            && self.suffix_reads.iter().all(|r| !r.changed())
    }

    #[inline]
    fn replay_reads(&self) {
        self.reads.read();
        for r in &self.suffix_reads {
            r.read();
        }
    }
}

/// Per-list cached metadata for skipping unchanged `sync_known_heights` scans and verifying
/// cross-axis geometry when a parked [`VirtualList`] is restored after a tab switch.
#[derive(Debug, Default)]
pub(crate) struct HeightsCache {
    stamp: Option<KnownHeightsStamp>,
    /// Last laid-out cross-axis extent (`local.w` for vertical, `local.h` for horizontal).
    measured_cross_bits: Option<u32>,
    /// Set when restoring a parked table so the first `measure_virtuals` drops stale offscreen
    /// measurements if a flex container's cross-axis width changed while unmounted.
    restored_check_cross: Option<u32>,
}

impl HeightsCache {
    #[inline]
    pub(crate) fn clear_stamp(&mut self) {
        self.stamp = None;
    }
}

impl VirtualList {
    #[inline]
    pub(crate) fn known_height(&self, row: usize) -> Option<f32> {
        self.known.get(row).copied().flatten()
    }

    /// Whether at least one row currently has an app-supplied known height
    /// (`El::virtual_row_heights`).
    #[inline]
    pub(crate) fn has_known_heights(&self) -> bool {
        !self.known.is_empty()
    }

    /// Arms a one-shot cross-axis check for the first layout after restoring a parked table.
    #[inline]
    pub(crate) fn arm_restored_cross_check(&mut self) {
        self.heights_cache.restored_check_cross = self.heights_cache.measured_cross_bits;
    }

    /// Records the laid-out cross-axis extent (`local.w` for vertical, `local.h` for horizontal).
    /// Invalidates the known-heights skip stamp if it changed, and drops offscreen `measured`
    /// heights if a just-restored parked list returned at a different cross-axis size.
    pub(crate) fn note_measured_cross(&mut self, cross: f32) {
        if !(cross > 0.0 && cross.is_finite()) {
            self.heights_cache.restored_check_cross = None;
            return;
        }
        let bits = norm_f32_bits(cross);
        if let Some(prev) = self.heights_cache.restored_check_cross.take()
            && prev != bits
        {
            self.invalidate_offscreen_measured();
        }
        if self.heights_cache.measured_cross_bits.is_some_and(|prev| prev != bits)
            && self
                .heights_cache
                .stamp
                .as_ref()
                .is_some_and(|s| s.committed_cross_bits.is_some_and(|c| c != bits))
        {
            self.heights_cache.stamp = None;
        }
        self.heights_cache.measured_cross_bits = Some(bits);
    }

    /// Clears all `measured` row heights (and optionally `known` heights, e.g. when orientation
    /// flips), resetting `row_heights` back to `known[r]` or `self.estimate`.
    pub(crate) fn invalidate_measured(&mut self, clear_known: bool) {
        self.heights_cache.stamp = None;
        self.heights_cache.measured_cross_bits = None;
        self.heights_cache.restored_check_cross = None;
        if clear_known {
            self.known.clear();
        }
        let mut changed = false;
        for r in 0..self.row_heights.len() {
            if self.measured[r].take().is_some() || clear_known {
                let fallback = self.known_height(r).unwrap_or(self.estimate);
                if self.row_heights[r] != fallback {
                    self.row_heights[r] = fallback;
                    changed = true;
                }
            }
        }
        if changed {
            self.sums_stale.set(true);
        }
    }

    /// Clears `measured` heights for rows NOT currently mounted, keeping the fresh measurements
    /// just recorded by `measure_virtuals` for mounted rows.
    fn invalidate_offscreen_measured(&mut self) {
        self.heights_cache.stamp = None;
        let mounted_rows = self.mounted_row_range();
        let pinned_row = self.pinned_header.map(|h| self.row_of_item(h));
        let mut changed = false;
        for r in 0..self.row_heights.len() {
            if mounted_rows.contains(&r) || pinned_row == Some(r) {
                continue;
            }
            if self.measured[r].take().is_some() {
                let fallback = self.known_height(r).unwrap_or(self.estimate);
                if self.row_heights[r] != fallback {
                    self.row_heights[r] = fallback;
                    changed = true;
                }
            }
        }
        if changed {
            self.sums_stale.set(true);
        }
    }

    /// Applies known per-item heights from `height_at` (`0..self.keys.len()`).
    ///
    /// - A row whose known height did not change keeps any measured layout height.
    /// - A row whose known height changed invalidates its stale measurement so both mounted and
    ///   offscreen rows update immediately (for example after a zoom change).
    /// - A row returning `None` (or non-finite) falls back to `self.estimate` when unmeasured.
    /// - For a wrapped grid (`self.grid_cols > 0`), each grid row takes the maximum known height
    ///   among its items.
    pub(crate) fn set_known_heights(
        &mut self,
        whole_rows: bool,
        mut height_at: impl FnMut(usize) -> Option<f32>,
    ) -> bool {
        self.heights_cache.stamp = None;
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
        if !self.known.is_empty() && self.known.len() != rows {
            self.known.resize(rows, None);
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
            if self.known.is_empty() && new_h.is_some() {
                self.known.resize(rows, None);
            }
            if !self.known.is_empty() {
                self.known[r] = new_h;
            }
            match new_h {
                Some(h) => {
                    self.measured[r] = None;
                    if self.row_heights[r] != h {
                        self.row_heights[r] = h;
                        self.sums_stale.set(true);
                    }
                }
                None => {
                    if self.measured[r].is_none() && self.row_heights[r] != self.estimate {
                        self.row_heights[r] = self.estimate;
                        self.sums_stale.set(true);
                    }
                }
            }
        }
        if !any_known {
            self.known.clear();
        }
        changed
    }

    /// Drops any previously supplied known heights, reverting unmeasured rows to `self.estimate`
    /// while preserving measured layout heights.
    pub(crate) fn clear_known_heights(&mut self) -> bool {
        self.heights_cache.stamp = None;
        if self.known.is_empty() {
            return false;
        }
        let mut changed = false;
        for (r, old) in self.known.drain(..).enumerate() {
            if old.is_some() {
                changed = true;
                if self.measured.get(r).copied().flatten().is_none()
                    && let Some(h) = self.row_heights.get_mut(r)
                    && *h != self.estimate
                {
                    *h = self.estimate;
                    self.sums_stale.set(true);
                }
            }
        }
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
            self.known.resize(rows, None);
        }
        let mut changed = false;
        for r in start..rows {
            let Some(h) = normalize_known_height(height_at(r), whole_rows) else {
                continue;
            };
            changed = true;
            if self.known.is_empty() {
                self.known.resize(rows, None);
            }
            self.known[r] = Some(h);
            self.measured[r] = None;
            if self.row_heights[r] != h {
                self.row_heights[r] = h;
                self.sums_stale.set(true);
            }
        }
        changed
    }

    /// Syncs `El::virtual_row_heights`, skipping the `0..rows` scan when unchanged:
    /// - Explicit `El::virtual_row_heights_version` matches the last scan (plus matching row
    ///   count, keys, `grid_cols`, `whole_rows`, display/text scale, zoom, languages, icon swap,
    ///   cross-axis bounds/committed size, and `Tracked` reads).
    /// - `allow_unchanged_skip` (`state_unchanged` or retry pass) with the exact same
    ///   `RowHeights::id()` and matching shape/env/`Tracked` reads.
    /// - On non-grid `virtual_rows_append_only` growth with a matching explicit version, scans
    ///   only the appended suffix `appended_from..rows`.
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
        let len = self.keys.len();
        let grid_cols = self.grid_cols;
        let heights_id = heights.id();
        if same_keys
            && let Some(stamp) = self.heights_cache.stamp.as_mut()
            && stamp.item_count == len
            && stamp.env_and_shape_match(key, grid_cols)
            && ((key.version.is_some() && key.version == stamp.version)
                || (allow_unchanged_skip && stamp.heights_id == heights_id))
        {
            if stamp.committed_cross_bits.is_none() && key.committed_cross_bits.is_some() {
                stamp.committed_cross_bits = key.committed_cross_bits;
            }
            stamp.replay_reads();
            return false;
        }
        if grid_cols == 0
            && let Some(start) = appended_from
            && key.version.is_some()
            && self.heights_cache.stamp.as_ref().is_some_and(|s| {
                s.version == key.version
                    && s.item_count == start
                    && s.suffix_reads.len() < MAX_SUFFIX_READS
                    && s.env_and_shape_match(key, 0)
            })
        {
            let mut stamp = self.heights_cache.stamp.take().expect("checked above");
            stamp.replay_reads();
            let (changed, suffix_reads) =
                crate::tracked_reads(|| self.sync_known_heights_suffix(start, key.whole_rows, |i| heights.get(state, i)));
            stamp.heights_id = heights_id;
            stamp.item_count = len;
            if stamp.committed_cross_bits.is_none() && key.committed_cross_bits.is_some() {
                stamp.committed_cross_bits = key.committed_cross_bits;
            }
            stamp.suffix_reads.push(suffix_reads);
            self.heights_cache.stamp = Some(stamp);
            return changed;
        }
        let (changed, reads) =
            crate::tracked_reads(|| self.set_known_heights(key.whole_rows, |i| heights.get(state, i)));
        self.heights_cache.stamp = Some(KnownHeightsStamp {
            heights_id,
            version: key.version,
            item_count: len,
            grid_cols,
            whole_rows: key.whole_rows,
            scale_bits: key.scale_bits,
            zoom_bits: key.zoom_bits,
            text_scale_bits: key.text_scale_bits,
            languages_gen: key.languages_gen,
            icon_swap: key.icon_swap,
            bound_bits: key.bound_bits,
            committed_cross_bits: key.committed_cross_bits,
            reads,
            suffix_reads: Vec::new(),
        });
        changed
    }
}
