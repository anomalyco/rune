//! Known per-row main-axis extents ([`crate::El::virtual_row_heights`]) and unmeasured-only
//! per-row estimates ([`crate::El::virtual_row_estimates`]) for [`VirtualList`], including
//! unchanged-scan skipping and parked-measurement invalidation helpers.

use super::{OptExtent, VirtualList};
use super::anchor::DirtyExtents;

mod env;
mod known;
mod stamp;

#[doc(hidden)] pub use env::{KnownHeightsKey, VirtualParkEnv, norm_f32_bits, norm_f64_bits};
pub use env::normalize_known_height;
#[doc(hidden)] pub use stamp::StampSlot;

/// Per-list cached metadata for skipping unchanged `sync_known_heights` / `sync_row_estimates`
/// scans and verifying environment and cross-axis geometry when a parked [`VirtualList`] is
/// restored after a tab switch (including across multi-pass retries and `discard_measured`).
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct HeightsCache {
    pub known: StampSlot,
    #[doc(hidden)] pub estimates: StampSlot,
    pub reconcile: super::reconcile::ReconcileState,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_stats: super::reconcile::ReconcileStats,
    pub measured_count: usize,
    #[doc(hidden)] pub known_count: usize,
    pub estimates_count: usize,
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
    /// Pending clean non-prepend splice `(prev_len, start, end)` recorded by
    /// `VirtualList::try_splice_rekey` for the next `sync_extents_checked` call.
    #[doc(hidden)] pub pending_splice: Option<(usize, usize, usize)>,
}

impl HeightsCache {
    #[inline]
    #[doc(hidden)] pub fn is_pending(&self) -> bool {
        matches!(self.reconcile, super::reconcile::ReconcileState::Pending(_))
    }

    #[inline]
    #[doc(hidden)] pub fn clear_stamp(&mut self) {
        self.known.clear_stamp();
        self.estimates.clear_stamp();
        self.pending_splice = None;
        if let super::reconcile::ReconcileState::Pending(p) = &mut self.reconcile {
            p.invalidate_keys();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn clear_reconcile(&mut self) {
        self.reconcile = super::reconcile::ReconcileState::Clean;
    }

    #[inline]
    #[doc(hidden)] pub fn drop_reconcile_callbacks(&mut self) {
        if let super::reconcile::ReconcileState::Pending(p) = &mut self.reconcile {
            p.drop_callbacks();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn commit_restored(&mut self) {
        self.restored_pending = false;
        self.restored_check_cross = None;
    }

    /// Heap bytes owned by boxed known-height and estimate invalidation stamps.
    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        self.known
            .heap_bytes()
            .saturating_add(self.estimates.heap_bytes())
    }
}

impl VirtualList {
    #[inline]
    #[doc(hidden)] pub fn clear_heights_stamp(&mut self) {
        self.heights_cache.clear_stamp();
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn has_heights_stamp(&self) -> bool {
        self.heights_cache.known.has_stamp()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn measured_height(&self, row: usize) -> Option<f32> {
        self.measured.get(row).copied().and_then(OptExtent::to_option)
    }

    /// Whether a nested list's known per-row heights (`El::virtual_row_heights`) and unmeasured
    /// estimates (`El::virtual_row_estimates`) are guaranteed unchanged without re-running sync.
    /// Returns `false` conservatively when a callback was present on the last window pass and its
    /// stamp is absent, expired, or unversioned while app state changed.
    #[doc(hidden)] pub fn nested_heights_hold(
        &self,
        env: VirtualParkEnv,
        committed_cross: Option<f32>,
        shared_scroll_cross_bound: Option<f32>,
        state_unchanged: bool,
    ) -> bool {
        if self.heights_cache.is_pending()
            || self.extents.has_stale()
            || self.heights_cache.pending_splice.is_some()
        {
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
    #[doc(hidden)] pub fn replay_heights_reads(&self) {
        self.heights_cache.known.replay_reads();
        self.heights_cache.estimates.replay_reads();
    }

    /// The uniform environment under which every currently recorded `measured` row height was
    /// laid out, or `None` if unmeasured or mixed across multiple environments.
    #[inline]
    #[doc(hidden)] pub fn measured_env(&self) -> Option<VirtualParkEnv> {
        (!self.heights_cache.measured_env_mixed)
            .then_some(self.heights_cache.measured_env)
            .flatten()
    }

    #[inline]
    #[doc(hidden)] pub fn is_restored_pending(&self) -> bool {
        self.heights_cache.restored_pending
    }

    /// Marks this table as freshly restored for the current commit (cleared only once
    /// `commit_mounted()` commits it in `apply()`), invalidating stale `measured` heights if
    /// orientation or display/cross-axis metrics differ, or arming the cross-axis width check.
    #[doc(hidden)] pub fn mark_restored(&mut self, horizontal: bool, env: VirtualParkEnv) {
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
    #[doc(hidden)] pub fn revalidate_restored(&mut self, horizontal: bool, env: VirtualParkEnv) {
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
        let mut mounted_measured = 0usize;
        for r in mounted_rows.start.min(len)..mounted_rows.end.min(len) {
            if self.measured[r].is_some() {
                mounted_measured += 1;
            }
        }
        let mut prev_p = None;
        for h in self.pinned_headers.iter() {
            let p = self.row_of_item(h);
            if prev_p == Some(p) {
                continue;
            }
            prev_p = Some(p);
            if !mounted_rows.contains(&p) && self.measured.get(p).is_some_and(|m| m.is_some()) {
                mounted_measured += 1;
            }
        }
        mounted_measured < self.heights_cache.measured_count
    }

    /// Records the laid-out cross-axis extent (`local.w` for vertical, `local.h` for horizontal)
    /// and updates cached height/estimate stamps + restored cross-axis check. Does NOT consume
    /// `restored_check_cross` so multi-pass retries and `discard_measured()` stay protected until
    /// `commit_mounted()` commits the applied frame.
    #[doc(hidden)] pub fn note_measured_cross(&mut self, cross: f32) {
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
    #[doc(hidden)] pub fn note_measured_layout(&mut self, cross: f32, env: VirtualParkEnv) {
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
    #[doc(hidden)] pub fn invalidate_measured(&mut self, clear_known: bool) {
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
            let (a, b) = self.measured.as_mut_slices();
            a.fill(OptExtent::NONE);
            b.fill(OptExtent::NONE);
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
        let pinned_rows = self.pinned_headers.map(|&h| self.row_of_item(h));
        let mut dirty = DirtyExtents::new(self.measured.len());
        for r in 0..self.measured.len() {
            if mounted_rows.contains(&r) || pinned_rows.contains(r) {
                continue;
            }
            if self.set_measured_slot(r, None).is_some() {
                dirty.push(r);
            }
        }
        dirty.flush(self);
    }
}
