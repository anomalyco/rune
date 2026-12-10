//! Known per-row main-axis extents ([`crate::El::virtual_row_heights`]) and unmeasured-only
//! per-row estimates ([`crate::El::virtual_row_estimates`]) for [`VirtualList`], including
//! unchanged-scan skipping and parked-measurement invalidation helpers.

use std::num::NonZeroU64;

use super::{OptExtent, VirtualList};
use super::anchor::DirtyExtents;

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
pub(super) fn normalize_known_height(h: Option<f32>, whole_rows: bool) -> Option<f32> {
    let h = h.filter(|v| v.is_finite())?.max(0.0);
    Some(if whole_rows { (h + 0.5).floor() } else { h })
}

/// Display/layout environment snapshot under which a [`VirtualList`]'s `measured` row heights
/// were laid out. Used to invalidate parked measurements when DPI scale, zoom, OS text scale,
/// languages, icon swap size, text shaping epoch, or cross-axis viewport dimension changed while
/// unmounted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VirtualParkEnv {
    pub scale_bits: u32,
    pub zoom_bits: u32,
    pub text_scale_bits: u32,
    pub languages_gen: u64,
    pub icon_swap: u64,
    pub text_epoch: u64,
    pub viewport_bits: (u32, u32),
}

impl VirtualParkEnv {
    #[inline]
    pub(crate) fn new(
        scale: f32,
        zoom: f32,
        text_scale: f32,
        languages_gen: u64,
        icon_swap: u64,
        text_epoch: u64,
        viewport: (f32, f32),
    ) -> Self {
        Self {
            scale_bits: norm_f32_bits(scale),
            zoom_bits: norm_f32_bits(zoom),
            text_scale_bits: norm_f32_bits(text_scale),
            languages_gen,
            icon_swap,
            text_epoch,
            viewport_bits: (norm_f32_bits(viewport.0), norm_f32_bits(viewport.1)),
        }
    }

    #[inline]
    pub(crate) fn metrics_match(self, other: Self, horizontal: bool) -> bool {
        self.scale_bits == other.scale_bits
            && self.zoom_bits == other.zoom_bits
            && self.text_scale_bits == other.text_scale_bits
            && self.languages_gen == other.languages_gen
            && self.icon_swap == other.icon_swap
            && self.text_epoch == other.text_epoch
            && if horizontal {
                self.viewport_bits.1 == other.viewport_bits.1
            } else {
                self.viewport_bits.0 == other.viewport_bits.0
            }
    }
}

/// Every external input that can affect per-row heights or estimates on a commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct KnownHeightsKey {
    pub(crate) version: Option<u64>,
    pub(crate) whole_rows: bool,
    pub(crate) scale_bits: u32,
    pub(crate) zoom_bits: u32,
    pub(crate) text_scale_bits: u32,
    pub(crate) languages_gen: u64,
    pub(crate) icon_swap: u64,
    pub(crate) text_epoch: u64,
    pub(crate) bound_bits: (u32, u32, u32),
    pub(crate) committed_cross_bits: Option<u32>,
}

/// Cap on incremental append-only `Tracked` read slices kept before a full compacting re-scan.
const MAX_SUFFIX_READS: usize = 16;

#[derive(Clone, Debug)]
pub(super) struct KnownHeightsStamp {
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
    text_epoch: u64,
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
            && self.text_epoch == key.text_epoch
            && self.bound_bits == key.bound_bits
            && key
                .committed_cross_bits
                .is_none_or(|c| self.committed_cross_bits.is_none_or(|prev| prev == c))
            && !self.reads.changed()
            && self.suffix_reads.iter().all(|r| !r.changed())
    }

    #[inline]
    pub(super) fn replay_reads(&self) {
        self.reads.read();
        for r in &self.suffix_reads {
            r.read();
        }
    }
}

/// Cached scan stamp for either `El::virtual_row_heights` or `El::virtual_row_estimates`.
#[derive(Debug, Default)]
pub(super) struct StampSlot {
    stamp: Option<KnownHeightsStamp>,
    /// `true` when the last checked sync received a callback (even if every row returned `None`,
    /// leaving the per-row vec empty, or if a subsequent cross-axis change cleared `stamp`).
    pub(super) has_callback: bool,
}

impl StampSlot {
    #[inline]
    pub(super) fn has_stamp(&self) -> bool {
        self.stamp.is_some()
    }

    #[inline]
    pub(super) fn clear_stamp(&mut self) {
        self.stamp = None;
    }

    #[inline]
    pub(super) fn clear_all(&mut self) {
        self.stamp = None;
        self.has_callback = false;
    }

    #[inline]
    fn note_cross(&mut self, prev_measured: Option<u32>, bits: u32) {
        let Some(stamp) = self.stamp.as_mut() else {
            return;
        };
        if prev_measured.is_some_and(|prev| prev != bits) {
            self.stamp = None;
        } else {
            match stamp.committed_cross_bits {
                None => stamp.committed_cross_bits = Some(bits),
                Some(c) if c != bits => self.stamp = None,
                Some(_) => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn nested_holds(
        &self,
        vec_empty: bool,
        item_count: usize,
        grid_cols: usize,
        horizontal: bool,
        env: VirtualParkEnv,
        cross_bits: Option<u32>,
        shared_scroll_cross_bound: Option<f32>,
        state_unchanged: bool,
    ) -> bool {
        if !self.has_callback {
            return vec_empty && self.stamp.is_none();
        }
        let Some(stamp) = self.stamp.as_ref() else {
            return false;
        };
        let bounds_match = if horizontal {
            stamp.bound_bits.1 == env.viewport_bits.1
                && shared_scroll_cross_bound.is_none_or(|b| stamp.bound_bits.0 == norm_f32_bits(b))
        } else {
            stamp.bound_bits.2 == env.viewport_bits.0
                && shared_scroll_cross_bound.is_none_or(|b| stamp.bound_bits.1 == norm_f32_bits(b))
        };
        stamp.item_count == item_count
            && stamp.grid_cols == grid_cols
            && stamp.scale_bits == env.scale_bits
            && stamp.zoom_bits == env.zoom_bits
            && stamp.text_scale_bits == env.text_scale_bits
            && stamp.languages_gen == env.languages_gen
            && stamp.icon_swap == env.icon_swap
            && stamp.text_epoch == env.text_epoch
            && bounds_match
            && cross_bits.is_some()
            && stamp.committed_cross_bits == cross_bits
            && (stamp.version.is_some() || state_unchanged)
            && !stamp.reads.changed()
            && stamp.suffix_reads.iter().all(|r| !r.changed())
    }

    #[inline]
    fn replay_reads(&self) {
        if let Some(stamp) = self.stamp.as_ref() {
            stamp.replay_reads();
        }
    }

    #[inline]
    pub(super) fn try_skip(
        &mut self,
        heights_id: NonZeroU64,
        key: KnownHeightsKey,
        item_count: usize,
        grid_cols: usize,
        same_keys: bool,
        allow_unchanged_skip: bool,
    ) -> bool {
        if same_keys
            && let Some(stamp) = self.stamp.as_mut()
            && stamp.item_count == item_count
            && stamp.env_and_shape_match(key, grid_cols)
            && stamp.version == key.version
            && (key.version.is_some() || (allow_unchanged_skip && stamp.heights_id == heights_id))
        {
            if stamp.committed_cross_bits.is_none() && key.committed_cross_bits.is_some() {
                stamp.committed_cross_bits = key.committed_cross_bits;
            }
            stamp.replay_reads();
            return true;
        }
        false
    }

    #[inline]
    pub(super) fn take_for_suffix(
        &mut self,
        start: usize,
        key: KnownHeightsKey,
        grid_cols: usize,
    ) -> Option<KnownHeightsStamp> {
        if grid_cols == 0
            && key.version.is_some()
            && self.stamp.as_ref().is_some_and(|s| {
                s.version == key.version
                    && s.item_count == start
                    && s.suffix_reads.len() < MAX_SUFFIX_READS
                    && s.env_and_shape_match(key, 0)
            })
        {
            self.stamp.take()
        } else {
            None
        }
    }

    #[inline]
    pub(super) fn finish_suffix(
        &mut self,
        mut stamp: KnownHeightsStamp,
        heights_id: NonZeroU64,
        item_count: usize,
        committed_cross_bits: Option<u32>,
        suffix_reads: crate::tracked::Reads,
    ) {
        stamp.heights_id = heights_id;
        stamp.item_count = item_count;
        if stamp.committed_cross_bits.is_none() && committed_cross_bits.is_some() {
            stamp.committed_cross_bits = committed_cross_bits;
        }
        stamp.suffix_reads.push(suffix_reads);
        self.stamp = Some(stamp);
    }

    #[inline]
    pub(super) fn record_full(
        &mut self,
        heights_id: NonZeroU64,
        key: KnownHeightsKey,
        item_count: usize,
        grid_cols: usize,
        reads: crate::tracked::Reads,
    ) {
        self.stamp = Some(KnownHeightsStamp {
            heights_id,
            version: key.version,
            item_count,
            grid_cols,
            whole_rows: key.whole_rows,
            scale_bits: key.scale_bits,
            zoom_bits: key.zoom_bits,
            text_scale_bits: key.text_scale_bits,
            languages_gen: key.languages_gen,
            icon_swap: key.icon_swap,
            text_epoch: key.text_epoch,
            bound_bits: key.bound_bits,
            committed_cross_bits: key.committed_cross_bits,
            reads,
            suffix_reads: Vec::new(),
        });
    }
}

/// Per-list cached metadata for skipping unchanged `sync_known_heights` / `sync_row_estimates`
/// scans and verifying environment and cross-axis geometry when a parked [`VirtualList`] is
/// restored after a tab switch (including across multi-pass retries and `discard_measured`).
#[derive(Debug, Default)]
pub(crate) struct HeightsCache {
    pub(super) known: StampSlot,
    pub(super) estimates: StampSlot,
    pub(super) reconcile: super::reconcile::ReconcileState,
    #[cfg(test)]
    pub(super) last_stats: super::reconcile::ReconcileStats,
    pub(super) measured_count: usize,
    pub(super) known_count: usize,
    pub(super) estimates_count: usize,
    /// Environment under which all current `measured` row heights were recorded (`None` before
    /// first committed layout or after invalidation).
    measured_env: Option<VirtualParkEnv>,
    /// `true` when a live metric change left offscreen rows measured under an earlier env.
    measured_env_mixed: bool,
    /// Last laid-out cross-axis extent (`local.w` for vertical, `local.h` for horizontal).
    measured_cross_bits: Option<u32>,
    /// Cross-axis extent kept armed across all retries/re-measures of the restore commit until
    /// `commit_mounted()` commits the applied layout.
    restored_check_cross: Option<u32>,
    /// `true` from `RecentVirtuals::take` until `commit_mounted()` runs inside `apply()`.
    restored_pending: bool,
}

impl HeightsCache {
    #[inline]
    pub(super) fn is_pending(&self) -> bool {
        matches!(self.reconcile, super::reconcile::ReconcileState::Pending(_))
    }

    #[inline]
    pub(crate) fn clear_stamp(&mut self) {
        self.known.clear_stamp();
        self.estimates.clear_stamp();
        if let super::reconcile::ReconcileState::Pending(p) = &mut self.reconcile {
            p.invalidate_keys();
        }
    }

    #[inline]
    pub(super) fn clear_reconcile(&mut self) {
        self.reconcile = super::reconcile::ReconcileState::Clean;
    }

    #[inline]
    pub(super) fn drop_reconcile_callbacks(&mut self) {
        if let super::reconcile::ReconcileState::Pending(p) = &mut self.reconcile {
            p.drop_callbacks();
        }
    }

    #[inline]
    pub(crate) fn commit_restored(&mut self) {
        self.restored_pending = false;
        self.restored_check_cross = None;
    }
}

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

    #[inline]
    pub(crate) fn clear_heights_stamp(&mut self) {
        self.heights_cache.clear_stamp();
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn has_heights_stamp(&self) -> bool {
        self.heights_cache.known.stamp.is_some()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn measured_height(&self, row: usize) -> Option<f32> {
        self.measured.get(row).copied().and_then(OptExtent::to_option)
    }

    /// Whether a nested list's known per-row heights (`El::virtual_row_heights`) and unmeasured
    /// estimates (`El::virtual_row_estimates`) are guaranteed unchanged without re-running sync.
    /// Returns `false` conservatively when a callback was present on the last window pass and its
    /// stamp is absent, expired, or unversioned while app state changed.
    pub(crate) fn nested_heights_hold(
        &self,
        env: VirtualParkEnv,
        committed_cross: Option<f32>,
        shared_scroll_cross_bound: Option<f32>,
        state_unchanged: bool,
    ) -> bool {
        if self.heights_cache.is_pending() || self.extents.has_stale() {
            return false;
        }
        let cross_bits = committed_cross
            .filter(|&c| c > 0.0 && c.is_finite())
            .map(norm_f32_bits);
        let len = self.keys.len();
        self.heights_cache.known.nested_holds(
            self.known.is_empty(),
            len,
            self.grid_cols,
            self.horizontal,
            env,
            cross_bits,
            shared_scroll_cross_bound,
            state_unchanged,
        ) && self.heights_cache.estimates.nested_holds(
            self.estimates.is_empty(),
            len,
            self.grid_cols,
            self.horizontal,
            env,
            cross_bits,
            shared_scroll_cross_bound,
            state_unchanged,
        )
    }

    /// Replays the `Tracked` reads recorded by this list's cached `virtual_row_heights` and
    /// `virtual_row_estimates` stamps, if any, into the active read scope.
    #[inline]
    pub(crate) fn replay_heights_reads(&self) {
        self.heights_cache.known.replay_reads();
        self.heights_cache.estimates.replay_reads();
    }

    /// The uniform environment under which every currently recorded `measured` row height was
    /// laid out, or `None` if unmeasured or mixed across multiple environments.
    #[inline]
    pub(crate) fn measured_env(&self) -> Option<VirtualParkEnv> {
        (!self.heights_cache.measured_env_mixed)
            .then_some(self.heights_cache.measured_env)
            .flatten()
    }

    #[inline]
    pub(crate) fn is_restored_pending(&self) -> bool {
        self.heights_cache.restored_pending
    }

    /// Marks this table as freshly restored for the current commit (cleared only once
    /// `commit_mounted()` commits it in `apply()`), invalidating stale `measured` heights if
    /// orientation or display/cross-axis metrics differ, or arming the cross-axis width check.
    pub(crate) fn mark_restored(&mut self, horizontal: bool, env: VirtualParkEnv) {
        self.heights_cache.restored_pending = true;
        if self.horizontal != horizontal {
            self.invalidate_measured(true);
        } else if self.measured_env().is_none_or(|prev| !prev.metrics_match(env, horizontal)) {
            self.invalidate_measured(false);
        } else {
            self.heights_cache.restored_check_cross = self.heights_cache.measured_cross_bits;
        }
    }

    /// Re-checks a `restored_pending` table on a subsequent pass of the same commit (e.g. after
    /// `apply_zoom` / `discard_measured`). Keeps `restored_pending` and `restored_check_cross`
    /// armed until `commit_mounted()`.
    pub(crate) fn revalidate_restored(&mut self, horizontal: bool, env: VirtualParkEnv) {
        if self.horizontal != horizontal {
            self.invalidate_measured(true);
        } else if self.heights_cache.measured_env_mixed
            || self.heights_cache.measured_env.is_some_and(|prev| !prev.metrics_match(env, horizontal))
        {
            self.invalidate_measured(false);
        }
    }

    fn has_offscreen_measured(&self) -> bool {
        if self.heights_cache.measured_count == 0 {
            return false;
        }
        let len = self.measured.len();
        let mounted_rows = self.mounted_row_range();
        let pinned_row = self.pinned_header.map(|h| self.row_of_item(h));
        let mut mounted_measured = 0usize;
        for r in mounted_rows.start.min(len)..mounted_rows.end.min(len) {
            if self.measured[r].is_some() {
                mounted_measured += 1;
            }
        }
        if let Some(p) = pinned_row
            && !mounted_rows.contains(&p)
            && self.measured.get(p).is_some_and(|m| m.is_some())
        {
            mounted_measured += 1;
        }
        mounted_measured < self.heights_cache.measured_count
    }

    /// Records the laid-out cross-axis extent (`local.w` for vertical, `local.h` for horizontal)
    /// and updates cached height/estimate stamps + restored cross-axis check. Does NOT consume
    /// `restored_check_cross` so multi-pass retries and `discard_measured()` stay protected until
    /// `commit_mounted()` commits the applied frame.
    pub(crate) fn note_measured_cross(&mut self, cross: f32) {
        if !(cross > 0.0 && cross.is_finite()) {
            return;
        }
        let bits = norm_f32_bits(cross);
        if let Some(prev) = self.heights_cache.restored_check_cross
            && prev != bits
        {
            self.invalidate_offscreen_measured();
            // Re-arm against the new width in case a later retry in this commit changes width again.
            self.heights_cache.restored_check_cross = Some(bits);
        }
        let prev_measured = self.heights_cache.measured_cross_bits;
        self.heights_cache.known.note_cross(prev_measured, bits);
        self.heights_cache.estimates.note_cross(prev_measured, bits);
        if let super::reconcile::ReconcileState::Pending(p) = &mut self.heights_cache.reconcile {
            p.note_cross(prev_measured, bits);
        }
        if prev_measured != Some(bits) {
            self.layout_gen = self.layout_gen.wrapping_add(1);
        }
        self.heights_cache.measured_cross_bits = Some(bits);
    }

    /// Records both the laid-out cross-axis extent and the uniform layout environment for a
    /// committing measurement pass.
    pub(crate) fn note_measured_layout(&mut self, cross: f32, env: VirtualParkEnv) {
        let horizontal = self.horizontal;
        self.note_measured_cross(cross);
        match self.heights_cache.measured_env {
            None => {
                self.heights_cache.measured_env = Some(env);
                self.heights_cache.measured_env_mixed = false;
            }
            Some(prev) if prev.metrics_match(env, horizontal) => {
                self.heights_cache.measured_env = Some(env);
            }
            Some(_) => {
                if self.has_offscreen_measured() {
                    self.heights_cache.measured_env_mixed = true;
                } else {
                    self.heights_cache.measured_env = Some(env);
                    self.heights_cache.measured_env_mixed = false;
                }
            }
        }
    }

    /// Clears all `measured` row heights (and optionally `known` + `estimates`, e.g. when
    /// orientation flips), resetting `row_heights` back to `known[r]`, then `estimates[r]`, then
    /// `self.estimate`. Preserves `restored_pending` until `commit_mounted()`.
    pub(crate) fn invalidate_measured(&mut self, clear_known: bool) {
        self.layout_gen = self.layout_gen.wrapping_add(1);
        self.heights_cache.clear_stamp();
        self.heights_cache.measured_env = None;
        self.heights_cache.measured_env_mixed = false;
        self.heights_cache.measured_cross_bits = None;
        self.heights_cache.restored_check_cross = None;
        if clear_known {
            self.heights_cache.clear_reconcile();
            self.known.clear();
            self.estimates = Vec::new();
            self.measured.fill(OptExtent::NONE);
            self.heights_cache.measured_count = 0;
            self.heights_cache.known_count = 0;
            self.heights_cache.estimates_count = 0;
            self.extents.reset_all_to_default();
            return;
        }
        if self.heights_cache.measured_count == 0 {
            return;
        }
        if self.grid_cols == 0 && self.measured.len() > super::reconcile::LAZY_RECONCILE_THRESHOLD {
            self.invalidate_measured_lazy(false);
            return;
        }
        let mut dirty = DirtyExtents::new(self.measured.len());
        for r in 0..self.measured.len() {
            if self.set_measured_slot(r, None).is_some() {
                dirty.push(r);
            }
        }
        dirty.flush(self);
    }

    /// Clears `measured` heights for rows NOT currently mounted, keeping the fresh measurements
    /// just recorded by `measure_virtuals` for mounted rows.
    fn invalidate_offscreen_measured(&mut self) {
        self.heights_cache.clear_stamp();
        self.heights_cache.measured_env_mixed = false;
        if !self.has_offscreen_measured() {
            return;
        }
        if self.grid_cols == 0 && self.measured.len() > super::reconcile::LAZY_RECONCILE_THRESHOLD {
            self.invalidate_measured_lazy(true);
            return;
        }
        let mounted_rows = self.mounted_row_range();
        let pinned_row = self.pinned_header.map(|h| self.row_of_item(h));
        let mut dirty = DirtyExtents::new(self.measured.len());
        for r in 0..self.measured.len() {
            if mounted_rows.contains(&r) || pinned_row == Some(r) {
                continue;
            }
            if self.set_measured_slot(r, None).is_some() {
                dirty.push(r);
            }
        }
        dirty.flush(self);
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
        if let super::reconcile::ReconcileState::Pending(p) = &mut self.heights_cache.reconcile {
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
