//! Bounded cold-memo retention for [`MemoCache`]: keeps unmounted subtrees across warm tab
//! switches for a short commit grace window and caps total cold entries with 2-segment
//! scan-resistant SLRU (`80%` protected / `20%` probationary) plus a bounded recently-evicted
//! ghost promotion ring, isolating offscreen `virtual_rows` memos (`e.virtual_row != 0`) into a
//! compact budget and flushing all cold entries and ghost history on [`MemoCache::rest`]. On
//! native targets the periodic active trim also drops cold entries aged past `COLD_MAX_AGE_SECS`.

use crate::El;

use super::{Built, MemoCache};

mod cold;
mod slru;
#[doc(hidden)] pub mod vrow;
mod wheel;
mod wheel_rc;

use cold::{ColdBudget, FullScanArgs};
pub(super) use wheel::{RetentionTrack, touch_and_revive};
use wheel_rc::entry_has_shared_rc;

#[doc(hidden)] pub use vrow::{
    DroppedVirtualRows, VIRTUAL_ROW_COLD_MAX_BYTES, VIRTUAL_ROW_COLD_MAX_ENTRIES,
    VirtualRowColdBudget, clamp_virtual_row_cold_budget, note_dropped_virtual_row_active,
    note_dropped_virtual_rows_overflow_active,
};

#[doc(hidden)] pub static MEMO_LIVE_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.memo.live");
pub static MEMO_COLD_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.memo.cold");

/// Per-`MemoCache` byte leases feeding `rune.runtime.memo.live` (entry bytes + table/scratch
/// capacities + cached dynamic closure attribution) and `rune.runtime.memo.cold`.
#[doc(hidden)] pub struct MemoGauges {
    live: procwatch::Lease,
    cold: procwatch::Lease,
    /// Separate lease on `MEMO_LIVE_GAUGE` for `MemoCache` map/scratch capacities so
    /// `live_bytes()` continues tracking exact live entry bytes across live/cold transitions.
    tables: procwatch::Lease,
    /// Breakdown of dynamic handler closure excess already included in `live` / `cold`
    /// (from `Built::closure_extra_bytes`, computed during sealing without double-leasing).
    live_closures: usize,
    cold_closures: usize,
}

impl Default for MemoGauges {
    fn default() -> Self {
        Self {
            live: procwatch::Lease::empty(&MEMO_LIVE_GAUGE),
            cold: procwatch::Lease::empty(&MEMO_COLD_GAUGE),
            tables: procwatch::Lease::empty(&MEMO_LIVE_GAUGE),
            live_closures: 0,
            cold_closures: 0,
        }
    }
}

impl MemoGauges {
    #[inline]
    #[doc(hidden)] pub fn set(&mut self, live: u64, cold: u64) {
        let live = live.min(usize::MAX as u64) as usize;
        let cold = cold.min(usize::MAX as u64) as usize;
        if self.live.bytes() != live {
            self.live.set(live);
        }
        if self.cold.bytes() != cold {
            self.cold.set(cold);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn set_tables(&mut self, tables: usize) {
        if self.tables.bytes() != tables {
            self.tables.set(tables);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn set_closures(&mut self, live: usize, cold: usize) {
        self.live_closures = live;
        self.cold_closures = cold;
    }

    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.live.set(0);
        self.cold.set(0);
        self.tables.set(0);
        self.live_closures = 0;
        self.cold_closures = 0;
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn live_bytes(&self) -> usize { self.live.bytes() }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn cold_bytes(&self) -> usize { self.cold.bytes() }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn table_bytes(&self) -> usize { self.tables.bytes() }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn live_closure_bytes(&self) -> usize { self.live_closures }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn cold_closure_bytes(&self) -> usize { self.cold_closures }
}

/// Number of consecutive unmounted commits an image-free, non-secure memo entry stays cached
/// before age eviction drops it. Native desktop keeps 128 commits warm across multi-tab switching
/// and streaming; `wasm32`, `ios`, and `android` keep a tighter 16-commit ceiling for mobile/Safari
/// memory headroom.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub const COLD_GRACE_COMMITS: u64 = 128;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub const COLD_GRACE_COMMITS: u64 = 16;

/// Maximum number of unmounted (cold) entries retained across all inactive tabs/subtrees.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub const COLD_MAX_ENTRIES: usize = 8192;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub const COLD_MAX_ENTRIES: usize = 256;

/// Maximum approximate heap bytes retained by unmounted (cold) memo entries (including dynamic
/// handler closure excess) across inactive tabs/subtrees before 2-segment SLRU eviction drops
/// them alongside `COLD_MAX_ENTRIES`. Paired with `ParkedSubtrees`'s `12 MiB` `MAX_PARKED_BYTES`
/// on native desktop (`4 MiB` combined on mobile/web).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub const COLD_MAX_BYTES: u64 = 16 << 20;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub const COLD_MAX_BYTES: u64 = 2 << 20;

/// Fixed slot cap for the recently-evicted cold memo key ghost ring (power of two).
#[doc(hidden)] pub const GHOST_RING_CAP: usize = 4096;
const _: () = assert!(GHOST_RING_CAP.is_power_of_two());

/// Compact fixed-cap ring of recently capacity-evicted memo key hashes so cyclic multi-tab scans
/// re-inserting an evicted key promote directly into the 80% SLRU protected segment.
#[derive(Default)]
#[doc(hidden)] pub struct GhostRing {
    ring: Vec<u64>,
    set: rune_core::HashSet<u64>,
    cursor: usize,
}

impl GhostRing {
    #[inline]
    #[doc(hidden)] pub fn push(&mut self, hash: u64) {
        if !self.set.insert(hash) {
            return;
        }
        if self.ring.len() < GHOST_RING_CAP {
            self.ring.push(hash);
        } else {
            let evicted = std::mem::replace(&mut self.ring[self.cursor], hash);
            self.cursor = (self.cursor + 1) & (GHOST_RING_CAP - 1);
            self.set.remove(&evicted);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.set.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn contains(&self, hash: u64) -> bool {
        self.set.contains(&hash)
    }

    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.ring = Vec::new();
        self.set = rune_core::HashSet::default();
        self.cursor = 0;
    }

    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        vec_cap_bytes(&self.ring).saturating_add(set_cap_bytes(&self.set))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.ring.len()
    }
}

#[inline]
fn vec_cap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

#[inline]
fn map_cap_bytes<K, V, S>(m: &std::collections::HashMap<K, V, S>) -> usize {
    m.capacity()
        .saturating_mul(std::mem::size_of::<(K, V)>().saturating_add(1))
}

#[inline]
fn map_overhead_bytes<K, V, S>(m: &std::collections::HashMap<K, V, S>) -> usize {
    let occupied = m
        .len()
        .saturating_mul(std::mem::size_of::<K>().saturating_add(1));
    let slack = m
        .capacity()
        .saturating_sub(m.len())
        .saturating_mul(std::mem::size_of::<(K, V)>().saturating_add(1));
    occupied.saturating_add(slack)
}

#[inline]
fn set_cap_bytes<T, S>(s: &std::collections::HashSet<T, S>) -> usize {
    s.capacity()
        .saturating_mul(std::mem::size_of::<T>().saturating_add(1))
}

#[inline]
#[doc(hidden)] pub fn entry_cold_bytes(e: &super::Entry) -> u64 {
    let rc_hdr = (2 * std::mem::size_of::<usize>()) as u64;
    let (id_bytes, key_bytes) = match &e.id {
        super::EntryKey::Named(id) => {
            let kb = e.key.as_ref().map_or(0, |k| if std::rc::Rc::ptr_eq(id, k) { 0 } else { k.len() });
            (id.len(), kb)
        }
        super::EntryKey::Digest(_) => (0, e.key.as_deref().map_or(0, str::len)),
    };
    let cold_box_bytes = e.cold.get().map_or(0u64, |c| {
        rc_hdr
            .saturating_add(std::mem::size_of::<super::EntryCold>() as u64)
            .saturating_add(
                (c.nested.capacity() as u64)
                    .saturating_mul(std::mem::size_of::<super::EntryKey>() as u64),
            )
    });
    let reads_box_bytes = e.reads.get().map_or(0u64, |r| {
        rc_hdr
            .saturating_add(std::mem::size_of::<super::Reads>() as u64)
            .saturating_add(super::reads_heap_bytes(r) as u64)
    });
    (e.built.own_bytes as u64)
        .saturating_add(e.built.closure_extra_bytes as u64)
        .saturating_add(std::mem::size_of::<super::Entry>() as u64)
        .saturating_add(id_bytes as u64)
        .saturating_add(key_bytes as u64)
        .saturating_add(cold_box_bytes)
        .saturating_add(reads_box_bytes)
}

fn own_has_secure(el: &El) -> bool {
    el.cold.get().is_some_and(|c| {
        c.a11y.secure || c.input.as_deref().is_some_and(|i| i.edit.is_secure())
    }) || el.text.as_ref().is_some_and(|t| t.redacted)
}

fn el_has_secure(el: &El) -> bool {
    own_has_secure(el)
        || el.memo_children().is_some_and(|m| !m.reusable && m.children.iter().any(el_has_secure))
        || el.children.iter().any(el_has_secure)
}

/// Only called when `!built.reusable`: `el_flatten_reusable` already proves a reusable subtree
/// holds no `a11y.secure`, secure `TextEdit`, or redacted `TextSpec`.
fn built_has_secure(built: &Built) -> bool {
    own_has_secure(&built.root) || built.children.children.iter().any(el_has_secure)
}

#[inline]
pub(super) fn remove_retained_key(
    index: &mut rune_core::HashMap<u64, rune_core::HashSet<super::EntryKey>>,
    region: u64,
    id: &super::EntryKey,
) {
    if let Some(keys) = index.get_mut(&region) {
        keys.remove(id);
        if keys.is_empty() {
            index.remove(&region);
        }
    }
}

impl MemoCache {
    #[inline]
    #[doc(hidden)] pub fn sync_tables_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauges.set_tables(self.table_and_scratch_bytes());
        }
    }

    /// Recomputes both `rune.runtime.memo.live` and `rune.runtime.memo.cold` leases from
    /// `self.entries` and `self.digest_entries` using `Built::own_bytes` + closure excess +
    /// entry overhead, plus `MemoCache` map/scratch capacities on `rune.runtime.memo.live`.
    #[inline]
    #[doc(hidden)] pub fn sync_gauges(&mut self) {
        if procwatch::gauges_enabled() {
            self.sync_gauges_cold();
        }
    }

    /// Inserts a live entry into `self.entries` or `self.digest_entries` and updates
    /// `rune.runtime.memo.{live,cold}` when gauges are enabled.
    #[doc(hidden)] pub fn insert_entry(&mut self, key: super::EntryKey, mut entry: super::Entry) {
        if !self.ghost.is_empty() && self.ghost.contains(super::hash_of(&key)) {
            entry.promoted = true;
        }
        let gauges_on = procwatch::gauges_enabled();
        let (added, added_extra) = if gauges_on {
            (entry_cold_bytes(&entry), entry.built.closure_extra_bytes)
        } else {
            (0, 0)
        };
        let new_built_id = entry.built.id;
        let new_pass = entry.pass;
        let new_vrow = entry.virtual_row;
        let new_is_invalid = entry.cold.cold_since != 0
            || !entry.cold.cold_at_s.is_nan()
            || new_pass < self.last_since;
        let track_on = self.retention.counters_exact;
        let key_for_rc = (track_on && gauges_on && !new_is_invalid && entry_has_shared_rc(&entry))
            .then(|| key.clone());
        let region = entry.cold.retained_region;
        let key_for_index = (region != 0).then(|| key.clone());
        let prev = match key {
            super::EntryKey::Named(id) => self.entries.insert(id, entry),
            super::EntryKey::Digest(dk) => self.digest_entries.insert(dk, entry),
        };
        if let Some(old) = prev.as_ref()
            && old.cold.retained_region != region
            && old.cold.retained_region != 0
        {
            remove_retained_key(&mut self.retained_index, old.cold.retained_region, &old.id);
        }
        if let Some(idx_key) = key_for_index
            && prev.as_ref().is_none_or(|old| old.cold.retained_region != region)
        {
            self.retained_index.entry(region).or_default().insert(idx_key);
        }
        if let Some(old) = prev.as_ref()
            && old.built.id != new_built_id
        {
            self.dead_built_ids.insert(old.built.id);
        }
        let old_bytes = if let Some(old) = prev.as_ref()
            && (gauges_on || (track_on && old.cold.cold_since != 0))
        {
            if track_on {
                self.retention.take_shared_rc_bytes(&old.id, old)
            } else {
                entry_cold_bytes(old)
            }
        } else {
            0
        };
        self.retention.note_insert(
            prev.as_ref(),
            old_bytes,
            new_pass,
            new_is_invalid,
            key_for_rc,
            added,
            new_vrow,
        );
        if gauges_on {
            self.note_insert_gauges(prev, old_bytes, added, added_extra);
        }
    }

    fn remove_entry_untracked(&mut self, id: &super::EntryKey) -> Option<super::Entry> {
        let removed = match id {
            super::EntryKey::Named(name) => self.entries.remove(name),
            super::EntryKey::Digest(dk) => self.digest_entries.remove(dk),
        };
        if let Some(ref e) = removed
            && e.cold.retained_region != 0
        {
            remove_retained_key(&mut self.retained_index, e.cold.retained_region, &e.id);
        }
        removed
    }

    #[doc(hidden)] pub fn remove_entry(&mut self, id: &super::EntryKey) -> Option<super::Entry> {
        let removed = self.remove_entry_untracked(id);
        if removed.is_some() && self.retention.counters_exact {
            self.retention.invalidate();
        }
        removed
    }

    /// Immediately drops every entry not used by the last applied commit (`e.pass < last_since`).
    /// Live entries stay intact so hidden image-free `rest()` does not force a rebuild on show.
    /// Returns `true` if at least one entry was dropped.
    #[doc(hidden)] pub fn flush_cold(&mut self) -> bool {
        let since = self.last_since;
        if since == 0 || (self.entries.is_empty() && self.digest_entries.is_empty()) {
            if self.entries.is_empty() && self.digest_entries.is_empty() {
                let had_wheel = self.retention.has_heap();
                self.retention.clear();
                if had_wheel {
                    self.sync_tables_gauge();
                }
            }
            return false;
        }
        let before = self.entries.len() + self.digest_entries.len();
        let retained_index = &mut self.retained_index;
        let mut keep_entry = |e: &mut super::Entry| -> bool {
            let keep = e.pass >= since;
            if !keep && e.cold.retained_region != 0 {
                remove_retained_key(retained_index, e.cold.retained_region, &e.id);
            }
            keep
        };
        self.entries.retain(|_, e| keep_entry(e));
        self.digest_entries.retain(|_, e| keep_entry(e));
        let dropped_any = self.entries.len() + self.digest_entries.len() < before;
        self.retention.invalidate();
        self.sync_gauges();
        dropped_any
    }

    /// Keeps memos used since pass `since` (live) and retains eligible unmounted memos within the
    /// bounded `(COLD_GRACE_COMMITS, COLD_MAX_ENTRIES, COLD_MAX_BYTES)` grace window for fast warm
    /// tab switches while isolating offscreen `virtual_rows` memos (`e.virtual_row != 0`) into
    /// this cache's virtual-row cold budget (defaulting to
    /// `(VIRTUAL_ROW_COLD_MAX_BYTES, VIRTUAL_ROW_COLD_MAX_ENTRIES)`).
    ///
    /// `now_s` is one `RuntimeCore::now_clock()` sample stamped on entries that go cold in this
    /// pass, for native age expiry on `TrimUnused` (`NaN` leaves them unstamped). Returns `true`
    /// if at least one entry was dropped.
    #[doc(hidden)] pub fn keep_since(&mut self, since: u64, now_s: f64) -> bool {
        self.keep_since_inner(
            since,
            now_s,
            COLD_GRACE_COMMITS,
            COLD_MAX_ENTRIES,
            COLD_MAX_BYTES,
        )
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn keep_since_with_budget(&mut self, since: u64, grace: u64, max_cold: usize) {
        self.keep_since_inner(since, f64::NAN, grace, max_cold, COLD_MAX_BYTES);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn keep_since_with_byte_budget(
        &mut self,
        since: u64,
        grace: u64,
        max_cold: usize,
        max_cold_bytes: u64,
    ) {
        self.keep_since_inner(since, f64::NAN, grace, max_cold, max_cold_bytes);
    }

    fn keep_since_inner(
        &mut self,
        since: u64,
        now_s: f64,
        grace: u64,
        max_cold: usize,
        max_cold_bytes: u64,
    ) -> bool {
        // A commit that didn't build the view used no memos, and drops none.
        if self.pass < since {
            self.dropped_virtual_rows.clear();
            return false;
        }
        let default_budget = grace == COLD_GRACE_COMMITS
            && max_cold == COLD_MAX_ENTRIES
            && max_cold_bytes == COLD_MAX_BYTES;
        let dropped_empty = self.dropped_virtual_rows.is_empty();
        let prev_last_since = self.last_since;
        let mut retained_unmounted: Option<Vec<super::EntryKey>> = None;
        let mut is_retained_unmount = false;
        let mut effective_since = since;
        if prev_last_since > 0 && self.retained_keep_pass == since {
            let collect_unmounted = self.retention.counters_exact && default_budget && dropped_empty;
            let mut any_unmounted = false;
            let mut unmounted = Vec::new();
            for &region_id in &self.retained_dirty {
                if let Some(keys) = self.retained_index.get(&region_id) {
                    for key in keys {
                        let entry = match key {
                            super::EntryKey::Named(name) => self.entries.get_mut(name),
                            super::EntryKey::Digest(dk) => self.digest_entries.get_mut(dk),
                        };
                        if let Some(e) = entry
                            && e.pass >= prev_last_since
                            && e.pass < since
                        {
                            e.pass = 0;
                            any_unmounted = true;
                            if collect_unmounted {
                                unmounted.push(key.clone());
                            }
                        }
                    }
                }
            }
            self.retained_dirty.clear();
            self.retained_keep_pass = 0;
            if !any_unmounted && dropped_empty && default_budget {
                self.retention.reset_touch_window();
                self.dead_built_ids.clear();
                self.sync_tables_gauge();
                return false;
            }
            effective_since = prev_last_since;
            if collect_unmounted && any_unmounted {
                retained_unmounted = Some(unmounted);
                is_retained_unmount = true;
            }
        } else if self.retained_keep_pass != 0 {
            self.retained_dirty.clear();
            self.retained_keep_pass = 0;
        }
        self.last_since = effective_since;
        self.keep_epoch = self.keep_epoch.wrapping_add(1).max(1);
        let epoch = self.keep_epoch;
        let gauges_on = procwatch::gauges_enabled();
        let before = self.entries.len() + self.digest_entries.len();
        let vrow_max_entries = self.virtual_row_cold_budget.max_entries.min(max_cold);
        let vrow_max_bytes = self.virtual_row_cold_budget.max_bytes.min(max_cold_bytes);
        let rebuild_all_live = !is_retained_unmount
            && self.retention.counters_exact
            && prev_last_since > 0
            && since > 0
            && self.retention.touched_since == since
            && self.retention.touched_count == self.retention.live_count;
        if default_budget
            && dropped_empty
            && epoch > self.retention.wheel_last_epoch
            && (is_retained_unmount || rebuild_all_live)
        {
            return self.keep_since_fast(
                epoch,
                now_s,
                vrow_max_entries,
                vrow_max_bytes,
                gauges_on,
                before,
                retained_unmounted,
            );
        }
        drop(retained_unmounted);
        #[cfg(test)]
        {
            self.retention.full_retain_scans += 1;
        }
        self.keep_since_full_scan(
            FullScanArgs { effective_since, epoch, now_s, gauges_on, before },
            ColdBudget {
                grace,
                max_cold,
                max_cold_bytes,
                vrow_max_entries,
                vrow_max_bytes,
                default_budget,
            },
        )
    }

    #[inline]
    #[doc(hidden)] pub fn entry_ref(&self, id: &super::EntryKey) -> Option<&super::Entry> {
        match id {
            super::EntryKey::Named(name) => self.entries.get(name),
            super::EntryKey::Digest(dk) => self.digest_entries.get(dk),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn entry_mut(&mut self, id: &super::EntryKey) -> Option<&mut super::Entry> {
        match id {
            super::EntryKey::Named(name) => self.entries.get_mut(name),
            super::EntryKey::Digest(dk) => self.digest_entries.get_mut(dk),
        }
    }

    /// Drops proven-cold memos aged `>= COLD_MAX_AGE_SECS` at `now_s` (with their cold parents),
    /// then shrinks table and scratch capacities to retained bounds, keeping younger in-grace cold
    /// memos warm for fast tab switches during sustained continuous drawing
    /// (`RestEffect::TrimUnused`). Returns `true` if at least one entry expired.
    #[doc(hidden)] pub fn trim_unused(&mut self, now_s: f64) -> bool {
        let expired = self.expire_aged_cold(now_s, super::cold_age::COLD_MAX_AGE_SECS) > 0;
        self.shrink_sparse();
        super::reads::trim_reads_pool();
        expired
    }

    /// Immediately flushes cold (unmounted) memo entries and shrinks table/scratch capacities to
    /// live bounds (`Tx::request_cold_trim`), keeping mounted live entries intact. Returns `true`
    /// if at least one entry was dropped.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn flush_cold_after_view_close(&mut self) -> bool {
        self.dropped_virtual_rows.clear();
        let flushed = self.flush_cold();
        self.ghost.clear();
        self.retention.invalidate();
        self.shrink_sparse();
        flushed
    }

    /// Flushes all cold (unmounted) entries and shrinks table/scratch capacities to live bounds.
    /// Returns `true` if at least one entry was dropped.
    #[doc(hidden)] pub fn rest(&mut self) -> bool {
        self.dropped_virtual_rows.clear();
        let flushed = self.flush_cold();
        self.ghost.clear();
        self.retention.invalidate();
        self.shrink_sparse();
        super::reads::trim_dep_scratch_pool();
        super::reads::trim_reads_pool();
        flushed
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn live_len(&self) -> usize {
        let since = self.last_since;
        self.entries.values().chain(self.digest_entries.values()).filter(|e| e.pass >= since).count()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn cold_bytes(&self) -> u64 {
        self.entries.values().chain(self.digest_entries.values()).filter(|e| e.cold.cold_since != 0).map(entry_cold_bytes).sum()
    }
}
