//! Generation-bucketed cold-memo timing wheel and incremental retention counters for [`MemoCache`].
//!
//! Keeps steady-state `Rebuild` commits (where every previously live entry was touched) and
//! `Retained` commits that unmount a subset of dirty-region entries from scanning all live and
//! cold entries (up to `8,192` cold entries on desktop). Any custom budget, non-empty dropped
//! virtual-row tag set, shrinking virtual-row budget, prefix eviction, direct removal, region
//! reassignment, cold-entry shrink, stray unkept build, or non-monotonic epoch invalidates
//! `counters_exact` and falls back to the full `retain` pass, which rebuilds both the counters
//! and the wheel.

use super::super::{ColdEvictItem, Entry, EntryKey, MemoCache};
use super::{
    COLD_GRACE_COMMITS, COLD_MAX_BYTES, COLD_MAX_ENTRIES, DroppedVirtualRows, MemoGauges,
    built_has_secure, entry_cold_bytes, vec_cap_bytes,
};

const COLD_WHEEL_LEN: usize = COLD_GRACE_COMMITS as usize;
const COLD_WHEEL_MASK: usize = COLD_WHEEL_LEN - 1;
const COLD_WHEEL_BUCKET_SHRINK_CAP: usize = 64;
const _: () = assert!(COLD_GRACE_COMMITS > 0 && COLD_GRACE_COMMITS.is_power_of_two());

pub(super) enum ColdOutcome {
    Keep(u64),
    Drop,
    DropOversized,
}

#[derive(Default)]
pub(in crate::memo) struct RetentionTrack {
    /// Lazily allocated power-of-two timing wheel (`COLD_GRACE_COMMITS` buckets) indexed by
    /// `cold_since & (COLD_GRACE_COMMITS - 1)`. Keys revived or evicted early are skipped lazily
    /// when their bucket drains.
    pub(in crate::memo) cold_wheel: Option<Box<[Vec<EntryKey>]>>,
    /// `keep_epoch` at which `cold_wheel` was last synchronized.
    pub(in crate::memo) wheel_last_epoch: u64,
    /// Exact count of entries with `e.cold.cold_since == 0` while `counters_exact` is true.
    pub(in crate::memo) live_count: usize,
    /// First `MemoCache::pass` of the active open commit window, or `0` between commits.
    pub(in crate::memo) touched_since: u64,
    /// Exact count of entries with `e.cold.cold_since == 0 && e.pass >= touched_since` while
    /// `counters_exact && touched_since != 0`.
    pub(in crate::memo) touched_count: usize,
    pub(in crate::memo) view_cold_count: usize,
    pub(in crate::memo) view_cold_bytes: u64,
    pub(in crate::memo) vrow_cold_count: usize,
    pub(in crate::memo) vrow_cold_bytes: u64,
    /// True when the counters above and `cold_wheel` match `entries ∪ digest_entries` under the
    /// default `(COLD_GRACE_COMMITS, COLD_MAX_ENTRIES, COLD_MAX_BYTES)` budget and
    /// `virtual_row_cold_budget` has not shrunk since the last full scan.
    pub(in crate::memo) counters_exact: bool,
    #[cfg(test)]
    pub(in crate::memo) full_retain_scans: u64,
}

impl RetentionTrack {
    #[inline]
    pub(in crate::memo) fn begin_touch_window(&mut self, pass: u64) {
        if self.touched_since == 0 {
            self.touched_since = pass;
            self.touched_count = 0;
        }
    }

    #[inline]
    pub(super) fn reset_touch_window(&mut self) {
        self.touched_since = 0;
        self.touched_count = 0;
    }

    #[inline]
    pub(in crate::memo) fn invalidate(&mut self) {
        self.counters_exact = false;
        self.cold_wheel = None;
    }

    #[inline]
    pub(in crate::memo) fn clear(&mut self) {
        self.cold_wheel = None;
        self.wheel_last_epoch = 0;
        self.live_count = 0;
        self.touched_since = 0;
        self.touched_count = 0;
        self.view_cold_count = 0;
        self.view_cold_bytes = 0;
        self.vrow_cold_count = 0;
        self.vrow_cold_bytes = 0;
        self.counters_exact = false;
    }

    #[inline]
    pub(super) fn add_cold(&mut self, virtual_row: u64, bytes: u64) {
        if virtual_row != 0 {
            self.vrow_cold_count += 1;
            self.vrow_cold_bytes = self.vrow_cold_bytes.saturating_add(bytes);
        } else {
            self.view_cold_count += 1;
            self.view_cold_bytes = self.view_cold_bytes.saturating_add(bytes);
        }
    }

    #[inline]
    pub(super) fn sub_cold(&mut self, virtual_row: u64, bytes: u64) {
        if virtual_row != 0 {
            self.vrow_cold_count -= 1;
            self.vrow_cold_bytes = self.vrow_cold_bytes.saturating_sub(bytes);
        } else {
            self.view_cold_count -= 1;
            self.view_cold_bytes = self.view_cold_bytes.saturating_sub(bytes);
        }
    }

    #[inline]
    pub(in crate::memo) fn heap_bytes(&self) -> usize {
        let Some(wheel) = &self.cold_wheel else {
            return 0;
        };
        let mut bytes = wheel
            .len()
            .saturating_mul(std::mem::size_of::<Vec<EntryKey>>());
        for bucket in wheel.iter() {
            bytes = bytes.saturating_add(vec_cap_bytes(bucket));
        }
        bytes
    }

    pub(super) fn shrink_sparse(&mut self) {
        if !self.counters_exact {
            self.cold_wheel = None;
            return;
        }
        let Some(wheel) = &mut self.cold_wheel else {
            return;
        };
        let mut any = false;
        for bucket in wheel.iter_mut() {
            let cap = bucket.len().saturating_mul(2);
            if bucket.capacity() > cap {
                bucket.shrink_to(cap);
            }
            any |= !bucket.is_empty();
        }
        if !any {
            self.cold_wheel = None;
        }
    }

    #[inline]
    pub(super) fn note_insert(
        &mut self,
        prev: Option<&Entry>,
        old_bytes: u64,
        new_pass: u64,
        new_is_cold_or_stamped: bool,
    ) {
        if !self.counters_exact {
            return;
        }
        if new_is_cold_or_stamped {
            self.invalidate();
            return;
        }
        let ts = self.touched_since;
        match prev {
            None => {
                self.live_count += 1;
                if ts != 0 && new_pass >= ts {
                    self.touched_count += 1;
                }
            }
            Some(old) if old.cold.cold_since != 0 => {
                self.sub_cold(old.virtual_row, old_bytes);
                self.live_count += 1;
                if ts != 0 && new_pass >= ts {
                    self.touched_count += 1;
                }
            }
            Some(old) => {
                if ts != 0 {
                    let was_touched = old.pass >= ts;
                    let now_touched = new_pass >= ts;
                    if !was_touched && now_touched {
                        self.touched_count += 1;
                    } else if was_touched && !now_touched {
                        self.touched_count -= 1;
                    }
                }
            }
        }
    }
}

#[inline]
pub(super) fn take_cleared_wheel(
    wheel: &mut Option<Box<[Vec<EntryKey>]>>,
) -> Option<Box<[Vec<EntryKey>]>> {
    let mut w = wheel.take();
    if let Some(buckets) = w.as_mut() {
        for bucket in buckets.iter_mut() {
            bucket.clear();
            if bucket.capacity() > COLD_WHEEL_BUCKET_SHRINK_CAP {
                bucket.shrink_to(0);
            }
        }
    }
    w
}

#[inline]
pub(super) fn push_cold_wheel(
    wheel: &mut Option<Box<[Vec<EntryKey>]>>,
    cold_since: u64,
    key: EntryKey,
) {
    debug_assert!(COLD_GRACE_COMMITS.is_power_of_two());
    let buckets = wheel.get_or_insert_with(|| vec![Vec::new(); COLD_WHEEL_LEN].into_boxed_slice());
    buckets[(cold_since as usize) & COLD_WHEEL_MASK].push(key);
}

/// Updates `e.pass = pass` and marks `e` live (`cold_since = 0`, cold clock stamp cleared),
/// keeping `MemoGauges` and exact `RetentionTrack` counters in sync. Call before updating
/// `e.virtual_row` so a revived entry subtracts from its previous cold pool.
#[inline]
pub(in crate::memo) fn touch_and_revive(
    gauges: &mut MemoGauges,
    track: &mut RetentionTrack,
    e: &mut Entry,
    pass: u64,
) {
    let old_pass = e.pass;
    let was_cold = e.cold.cold_since != 0;
    let track_on = track.counters_exact;
    e.pass = pass;
    if was_cold {
        let gauges_on = procwatch::gauges_enabled();
        let cold_before = if gauges_on || track_on {
            entry_cold_bytes(e)
        } else {
            0
        };
        let old_vrow = e.virtual_row;
        e.clear_cold_state();
        if track_on {
            track.sub_cold(old_vrow, cold_before);
            track.live_count += 1;
            if track.touched_since != 0 && pass >= track.touched_since {
                track.touched_count += 1;
            }
        }
        if gauges_on {
            let live_after = entry_cold_bytes(e);
            let cold = (gauges.cold.bytes() as u64).saturating_sub(cold_before);
            let live = (gauges.live.bytes() as u64).saturating_add(live_after);
            gauges.set(live, cold);
            let extra = e.built.closure_extra_bytes;
            if extra > 0 {
                gauges.cold_closures = gauges.cold_closures.saturating_sub(extra);
                gauges.live_closures = gauges.live_closures.saturating_add(extra);
            }
        }
    } else if track_on
        && track.touched_since != 0
        && old_pass < track.touched_since
        && pass >= track.touched_since
    {
        track.touched_count += 1;
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn classify_cold_entry(
    e: &mut Entry,
    epoch: u64,
    now_s: f64,
    grace: u64,
    max_cold: usize,
    max_cold_bytes: u64,
    vrow_max_entries: usize,
    vrow_max_bytes: u64,
    dropped_tags: Option<&DroppedVirtualRows>,
) -> ColdOutcome {
    if grace == 0
        || max_cold == 0
        || max_cold_bytes == 0
        || e.built.has_pixels
        || e.built.has_surface
    {
        return ColdOutcome::Drop;
    }
    let is_vrow = e.virtual_row != 0;
    if is_vrow
        && (vrow_max_entries == 0
            || vrow_max_bytes == 0
            || dropped_tags.is_some_and(|tags| tags.contains(e.virtual_row)))
    {
        return ColdOutcome::Drop;
    }
    let cap_bytes = if is_vrow {
        vrow_max_bytes
    } else {
        max_cold_bytes
    };
    if e.cold.cold_since == 0 {
        if !e.built.reusable && built_has_secure(&e.built) {
            return ColdOutcome::Drop;
        }
        // Release Vec doubling slack once on cold parking instead of on every hot build.
        if let Some(r) = e.reads.get_mut_if_some() {
            r.shrink_to_fit();
        }
        if let Some(c) = e.cold.get_mut_if_some()
            && c.nested.capacity() > c.nested.len()
        {
            c.nested.shrink_to_fit();
        }
        e.cold.cold_since = epoch;
        // First live -> cold transition only: a still-cold entry keeps its stamp.
        super::super::cold_age::stamp(e, now_s);
    }
    let bytes = entry_cold_bytes(e);
    if bytes > cap_bytes || (e.built.max_subtree_bytes as u64) > cap_bytes {
        return ColdOutcome::DropOversized;
    }
    if epoch.saturating_sub(e.cold.cold_since) >= grace {
        return ColdOutcome::Drop;
    }
    ColdOutcome::Keep(bytes)
}

impl MemoCache {
    fn drain_cold_wheel_bucket(
        &mut self,
        bucket: &mut Vec<EntryKey>,
        epoch: u64,
        grace: u64,
        gauges_on: bool,
        cold_closures: &mut usize,
    ) {
        if bucket.is_empty() {
            return;
        }
        for key in bucket.drain(..) {
            let expired = self.entry_ref(&key).is_some_and(|e| {
                e.cold.cold_since != 0 && epoch.saturating_sub(e.cold.cold_since) >= grace
            });
            if expired && let Some(removed) = self.remove_entry_untracked(&key) {
                let rb = entry_cold_bytes(&removed);
                self.retention.sub_cold(removed.virtual_row, rb);
                if gauges_on {
                    *cold_closures =
                        cold_closures.saturating_sub(removed.built.closure_extra_bytes);
                }
            }
        }
        if bucket.capacity() > COLD_WHEEL_BUCKET_SHRINK_CAP {
            bucket.shrink_to(0);
        }
    }

    fn drain_cold_wheel(&mut self, epoch: u64, gauges_on: bool, cold_closures: &mut usize) {
        let grace = COLD_GRACE_COMMITS;
        debug_assert!(grace.is_power_of_two());
        let prev = self.retention.wheel_last_epoch;
        debug_assert!(epoch > prev);
        self.retention.wheel_last_epoch = epoch;
        if epoch <= grace {
            return;
        }
        let Some(mut wheel) = self.retention.cold_wheel.take() else {
            return;
        };
        debug_assert_eq!(wheel.len(), COLD_WHEEL_LEN);
        let gap = epoch - prev;
        if gap >= grace {
            for bucket in wheel.iter_mut() {
                self.drain_cold_wheel_bucket(bucket, epoch, grace, gauges_on, cold_closures);
            }
        } else {
            let start = prev.saturating_add(1).max(grace + 1);
            for t in start..=epoch {
                let slot = (t.wrapping_sub(grace) as usize) & COLD_WHEEL_MASK;
                self.drain_cold_wheel_bucket(
                    &mut wheel[slot],
                    epoch,
                    grace,
                    gauges_on,
                    cold_closures,
                );
            }
        }
        self.retention.cold_wheel = Some(wheel);
    }

    /// Cascade-evicts any cold parent whose `nested` references a dropped oversized entry
    /// (covers exact-boundary cases where a child's `Entry` overhead pushed it over cap
    /// while `Built::max_subtree_bytes` alone was `<= cap_bytes`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn cascade_evict_oversized(
        &mut self,
        mut dropped: rune_core::HashSet<EntryKey>,
        view_cold_count: &mut usize,
        view_cold_bytes: &mut u64,
        vrow_cold_count: &mut usize,
        vrow_cold_bytes: &mut u64,
        gauges_on: bool,
        cold_closures: &mut usize,
    ) {
        loop {
            self.cold_evict_scratch.clear();
            self.cold_evict_scratch.extend(
                self.entries
                    .values()
                    .chain(self.digest_entries.values())
                    .filter(|e| {
                        e.cold.cold_since != 0
                            && e.cold.nested.iter().any(|nid| dropped.contains(nid))
                    })
                    .map(|e| ColdEvictItem {
                        cold_since: e.cold.cold_since,
                        pass: e.pass,
                        depth: e.depth,
                        sort_len: e.id.sort_len(),
                        id: e.id.clone(),
                    }),
            );
            if self.cold_evict_scratch.is_empty() {
                break;
            }
            let mut scratch = std::mem::take(&mut self.cold_evict_scratch);
            for item in scratch.drain(..) {
                if let Some(removed) = self.remove_entry_untracked(&item.id) {
                    let rb = entry_cold_bytes(&removed);
                    if removed.virtual_row != 0 {
                        *vrow_cold_count -= 1;
                        *vrow_cold_bytes = vrow_cold_bytes.saturating_sub(rb);
                    } else {
                        *view_cold_count -= 1;
                        *view_cold_bytes = view_cold_bytes.saturating_sub(rb);
                    }
                    if gauges_on {
                        *cold_closures =
                            cold_closures.saturating_sub(removed.built.closure_extra_bytes);
                    }
                    dropped.insert(item.id);
                }
            }
            self.cold_evict_scratch = scratch;
        }
        self.cold_evict_scratch.clear();
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn keep_since_fast(
        &mut self,
        epoch: u64,
        now_s: f64,
        vrow_max_entries: usize,
        vrow_max_bytes: u64,
        gauges_on: bool,
        before: usize,
        retained_unmounted: Option<Vec<EntryKey>>,
    ) -> bool {
        let mut live_bytes = if gauges_on {
            self.gauges.live.bytes() as u64
        } else {
            0
        };
        let mut live_closures = if gauges_on {
            self.gauges.live_closures
        } else {
            0
        };
        let mut cold_closures = if gauges_on {
            self.gauges.cold_closures
        } else {
            0
        };

        // Drain expired buckets before pushing newly-cold keys for `epoch`, since
        // `epoch & COLD_WHEEL_MASK` aliases `(epoch - COLD_GRACE_COMMITS) & COLD_WHEEL_MASK`.
        self.drain_cold_wheel(epoch, gauges_on, &mut cold_closures);

        let mut oversized_ids: Option<rune_core::HashSet<EntryKey>> = None;
        if let Some(unmounted) = retained_unmounted {
            for key in unmounted {
                let Some((outcome, live_before, extra, vrow)) = self.entry_mut(&key).map(|e| {
                    debug_assert_eq!(e.cold.cold_since, 0, "retained unmount key must be live");
                    let live_before = if gauges_on { entry_cold_bytes(e) } else { 0 };
                    let extra = e.built.closure_extra_bytes;
                    let vrow = e.virtual_row;
                    let outcome = classify_cold_entry(
                        e,
                        epoch,
                        now_s,
                        COLD_GRACE_COMMITS,
                        COLD_MAX_ENTRIES,
                        COLD_MAX_BYTES,
                        vrow_max_entries,
                        vrow_max_bytes,
                        None,
                    );
                    (outcome, live_before, extra, vrow)
                }) else {
                    continue;
                };
                self.retention.live_count -= 1;
                if gauges_on {
                    live_bytes = live_bytes.saturating_sub(live_before);
                    live_closures = live_closures.saturating_sub(extra);
                }
                match outcome {
                    ColdOutcome::Keep(bytes) => {
                        self.retention.add_cold(vrow, bytes);
                        push_cold_wheel(&mut self.retention.cold_wheel, epoch, key);
                        if gauges_on {
                            cold_closures = cold_closures.saturating_add(extra);
                        }
                    }
                    ColdOutcome::Drop => {
                        let _ = self.remove_entry_untracked(&key);
                    }
                    ColdOutcome::DropOversized => {
                        let _ = self.remove_entry_untracked(&key);
                        oversized_ids
                            .get_or_insert_with(Default::default)
                            .insert(key);
                    }
                }
            }
        }

        let mut view_cold_count = self.retention.view_cold_count;
        let mut view_cold_bytes = self.retention.view_cold_bytes;
        let mut vrow_cold_count = self.retention.vrow_cold_count;
        let mut vrow_cold_bytes = self.retention.vrow_cold_bytes;
        let need_vrow_evict =
            vrow_cold_count > vrow_max_entries || vrow_cold_bytes > vrow_max_bytes;
        let need_view_evict =
            view_cold_count > COLD_MAX_ENTRIES || view_cold_bytes > COLD_MAX_BYTES;
        let mut evicted_cold = false;
        if oversized_ids.is_some() || need_vrow_evict || need_view_evict {
            // Pause `counters_exact` while `evict_cold_*` calls `remove_entry` so it does not
            // discard `cold_wheel`; the eviction loops update our local counts/bytes directly.
            self.retention.counters_exact = false;
            if let Some(dropped) = oversized_ids {
                self.cascade_evict_oversized(
                    dropped,
                    &mut view_cold_count,
                    &mut view_cold_bytes,
                    &mut vrow_cold_count,
                    &mut vrow_cold_bytes,
                    gauges_on,
                    &mut cold_closures,
                );
            }
            if vrow_cold_count > vrow_max_entries || vrow_cold_bytes > vrow_max_bytes {
                evicted_cold = true;
                self.evict_cold_virtual_rows(
                    &mut vrow_cold_count,
                    &mut vrow_cold_bytes,
                    vrow_max_entries,
                    vrow_max_bytes,
                );
            }
            if view_cold_count > COLD_MAX_ENTRIES || view_cold_bytes > COLD_MAX_BYTES {
                evicted_cold = true;
                self.evict_cold_slru(
                    &mut view_cold_count,
                    &mut view_cold_bytes,
                    COLD_MAX_ENTRIES,
                    COLD_MAX_BYTES,
                );
            }
            self.retention.view_cold_count = view_cold_count;
            self.retention.view_cold_bytes = view_cold_bytes;
            self.retention.vrow_cold_count = vrow_cold_count;
            self.retention.vrow_cold_bytes = vrow_cold_bytes;
            self.retention.counters_exact = true;
        }

        self.retention.reset_touch_window();
        self.dropped_virtual_rows.clear_and_shrink();
        let dropped_any = self.entries.len() + self.digest_entries.len() < before;
        self.dead_built_ids.clear();
        if gauges_on {
            let total_cold_bytes = view_cold_bytes.saturating_add(vrow_cold_bytes);
            self.gauges.set(live_bytes, total_cold_bytes);
            if evicted_cold {
                self.sync_closure_gauges();
            } else {
                self.gauges.set_closures(live_closures, cold_closures);
            }
            self.gauges.set_tables(self.table_and_scratch_bytes());
        }
        #[cfg(debug_assertions)]
        self.debug_assert_retention_exact(epoch, gauges_on);
        dropped_any
    }

    #[cfg(debug_assertions)]
    fn debug_assert_retention_exact(&self, epoch: u64, gauges_on: bool) {
        let mut live_count = 0usize;
        let mut live_bytes = 0u64;
        let mut live_closures = 0usize;
        let mut view_cold_count = 0usize;
        let mut view_cold_bytes = 0u64;
        let mut vrow_cold_count = 0usize;
        let mut vrow_cold_bytes = 0u64;
        let mut cold_closures = 0usize;
        for e in self.entries.values().chain(self.digest_entries.values()) {
            let b = entry_cold_bytes(e);
            if e.cold.cold_since == 0 {
                debug_assert!(e.pass >= self.last_since, "live entry below last_since");
                debug_assert!(e.cold.cold_at_s.is_nan(), "live entry kept cold_at_s");
                live_count += 1;
                live_bytes = live_bytes.saturating_add(b);
                live_closures = live_closures.saturating_add(e.built.closure_extra_bytes);
            } else {
                debug_assert!(e.pass < self.last_since, "cold entry at/above last_since");
                debug_assert!(
                    e.cold.cold_since <= epoch,
                    "cold entry cold_since ahead of epoch"
                );
                debug_assert!(
                    epoch.saturating_sub(e.cold.cold_since) < COLD_GRACE_COMMITS,
                    "expired cold entry survived fast path"
                );
                if e.virtual_row != 0 {
                    vrow_cold_count += 1;
                    vrow_cold_bytes = vrow_cold_bytes.saturating_add(b);
                } else {
                    view_cold_count += 1;
                    view_cold_bytes = view_cold_bytes.saturating_add(b);
                }
                cold_closures = cold_closures.saturating_add(e.built.closure_extra_bytes);
            }
        }
        let t = &self.retention;
        debug_assert!(t.counters_exact, "fast path left counters_exact false");
        debug_assert_eq!(t.live_count, live_count, "live_count mismatch");
        debug_assert_eq!(
            t.view_cold_count, view_cold_count,
            "view_cold_count mismatch"
        );
        debug_assert_eq!(
            t.view_cold_bytes, view_cold_bytes,
            "view_cold_bytes mismatch"
        );
        debug_assert_eq!(
            t.vrow_cold_count, vrow_cold_count,
            "vrow_cold_count mismatch"
        );
        debug_assert_eq!(
            t.vrow_cold_bytes, vrow_cold_bytes,
            "vrow_cold_bytes mismatch"
        );
        debug_assert_eq!(t.wheel_last_epoch, epoch, "wheel_last_epoch mismatch");
        debug_assert_eq!(t.touched_since, 0, "touched_since not reset");
        debug_assert_eq!(t.touched_count, 0, "touched_count not reset");
        if view_cold_count + vrow_cold_count > 0 {
            debug_assert!(t.cold_wheel.is_some(), "cold entries without cold_wheel");
        }
        if gauges_on {
            debug_assert_eq!(
                self.gauges.live.bytes(),
                live_bytes.min(usize::MAX as u64) as usize
            );
            let total_cold = view_cold_bytes.saturating_add(vrow_cold_bytes);
            debug_assert_eq!(
                self.gauges.cold.bytes(),
                total_cold.min(usize::MAX as u64) as usize
            );
            debug_assert_eq!(self.gauges.live_closures, live_closures);
            debug_assert_eq!(self.gauges.cold_closures, cold_closures);
        }
    }
}
