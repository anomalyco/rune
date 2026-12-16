//! Bounded cold-memo retention for [`MemoCache`]: keeps unmounted subtrees across warm tab
//! switches for a short commit grace window and caps total cold entries with 2-segment
//! scan-resistant SLRU (`80%` protected / `20%` probationary) plus a bounded recently-evicted
//! ghost promotion ring, isolating offscreen `virtual_rows` memos (`e.virtual_row != 0`) into a
//! compact budget and flushing all cold entries and ghost history on [`MemoCache::rest`]. On
//! native targets the periodic active trim also drops cold entries aged past `COLD_MAX_AGE_SECS`.

use crate::El;

use super::{Built, MemoCache};

mod slru;
mod vrow;

pub(crate) use vrow::{VIRTUAL_ROW_COLD_MAX_BYTES, VIRTUAL_ROW_COLD_MAX_ENTRIES, note_dropped_virtual_row_active};

pub(super) static MEMO_LIVE_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.memo.live");
pub(super) static MEMO_COLD_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.memo.cold");

/// Per-`MemoCache` byte leases feeding `rune.runtime.memo.live` (entry bytes + table/scratch
/// capacities + cached dynamic closure attribution) and `rune.runtime.memo.cold`.
pub(super) struct MemoGauges {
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
    pub(super) fn set(&mut self, live: u64, cold: u64) {
        self.live.set(live.min(usize::MAX as u64) as usize);
        self.cold.set(cold.min(usize::MAX as u64) as usize);
    }

    #[inline]
    pub(super) fn set_tables(&mut self, tables: usize) {
        self.tables.set(tables);
    }

    #[inline]
    pub(super) fn set_closures(&mut self, live: usize, cold: usize) {
        self.live_closures = live;
        self.cold_closures = cold;
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        self.live.set(0);
        self.cold.set(0);
        self.tables.set(0);
        self.live_closures = 0;
        self.cold_closures = 0;
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn live_bytes(&self) -> usize { self.live.bytes() }

    #[cfg(test)]
    #[inline]
    pub(super) fn cold_bytes(&self) -> usize { self.cold.bytes() }

    #[cfg(test)]
    #[inline]
    pub(super) fn table_bytes(&self) -> usize { self.tables.bytes() }

    #[cfg(test)]
    #[inline]
    pub(super) fn live_closure_bytes(&self) -> usize { self.live_closures }

    #[cfg(test)]
    #[inline]
    pub(super) fn cold_closure_bytes(&self) -> usize { self.cold_closures }
}

/// Number of consecutive unmounted commits an image-free, non-secure memo entry stays cached
/// before age eviction drops it. Native desktop keeps 128 commits warm across multi-tab switching
/// and streaming; `wasm32`, `ios`, and `android` keep a tighter 16-commit ceiling for mobile/Safari
/// memory headroom.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const COLD_GRACE_COMMITS: u64 = 128;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const COLD_GRACE_COMMITS: u64 = 16;

/// Maximum number of unmounted (cold) entries retained across all inactive tabs/subtrees.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const COLD_MAX_ENTRIES: usize = 8192;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const COLD_MAX_ENTRIES: usize = 256;

/// Maximum approximate heap bytes retained by unmounted (cold) memo entries (including dynamic
/// handler closure excess) across inactive tabs/subtrees before 2-segment SLRU eviction drops
/// them alongside `COLD_MAX_ENTRIES`. Paired with `ParkedSubtrees`'s `12 MiB` `MAX_PARKED_BYTES`
/// on native desktop (`4 MiB` combined on mobile/web).
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const COLD_MAX_BYTES: u64 = 16 << 20;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const COLD_MAX_BYTES: u64 = 2 << 20;

/// Fixed slot cap for the recently-evicted cold memo key ghost ring (power of two).
pub(super) const GHOST_RING_CAP: usize = 4096;
const _: () = assert!(GHOST_RING_CAP.is_power_of_two());

/// Compact fixed-cap ring of recently capacity-evicted memo key hashes so cyclic multi-tab scans
/// re-inserting an evicted key promote directly into the 80% SLRU protected segment.
#[derive(Default)]
pub(super) struct GhostRing {
    ring: Vec<u64>,
    set: crate::runtime::HashSet<u64>,
    cursor: usize,
}

impl GhostRing {
    #[inline]
    pub(super) fn push(&mut self, hash: u64) {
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
    pub(super) fn is_empty(&self) -> bool {
        self.set.is_empty()
    }

    #[inline]
    pub(super) fn contains(&self, hash: u64) -> bool {
        self.set.contains(&hash)
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        self.ring = Vec::new();
        self.set = crate::runtime::HashSet::default();
        self.cursor = 0;
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        vec_cap_bytes(&self.ring).saturating_add(set_cap_bytes(&self.set))
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn len(&self) -> usize {
        self.ring.len()
    }
}

/// Marks `e` live (`cold_since = 0`, cold clock stamp cleared), transferring its bytes from
/// `cold` to `live` when gauges are enabled and it was previously cold.
#[inline]
pub(super) fn revive_entry(gauges: &mut MemoGauges, e: &mut super::Entry) {
    if e.cold.cold_since != 0 {
        let cold_before = if procwatch::gauges_enabled() {
            entry_cold_bytes(e)
        } else {
            0
        };
        e.clear_cold_state();
        if procwatch::gauges_enabled() {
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
pub(super) fn entry_cold_bytes(e: &super::Entry) -> u64 {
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

impl MemoCache {
    /// O(1) capacity total for `MemoCache` map tables (`flattened`, `flattened_lists`,
    /// `flattened_siblings`, `pure_counts`, and entry-map slack/key overhead) plus scratch
    /// containers, leased on `MEMO_LIVE_GAUGE` when `procwatch::gauges_enabled()`.
    fn table_and_scratch_bytes(&self) -> usize {
        map_overhead_bytes(&self.entries)
            .saturating_add(map_overhead_bytes(&self.digest_entries))
            .saturating_add(map_cap_bytes(&self.flattened))
            .saturating_add(map_cap_bytes(&self.flattened_lists))
            .saturating_add(map_cap_bytes(&self.flattened_siblings))
            .saturating_add(map_cap_bytes(&self.pure_counts))
            .saturating_add(vec_cap_bytes(&self.pending_scratch))
            .saturating_add(vec_cap_bytes(&self.reused_scratch))
            .saturating_add(vec_cap_bytes(&self.skip_scratch))
            .saturating_add(vec_cap_bytes(&self.split_scratch))
            .saturating_add(vec_cap_bytes(&self.remount_spine))
            .saturating_add(vec_cap_bytes(&self.remount_old_to_new))
            .saturating_add(self.path_scratch.capacity())
            .saturating_add(self.id_scratch.capacity())
            .saturating_add(vec_cap_bytes(&self.nested_scratch))
            .saturating_add(set_cap_bytes(&self.live_ids_scratch))
            .saturating_add(set_cap_bytes(&self.dropped_virtual_rows))
            .saturating_add(vec_cap_bytes(&self.cold_evict_scratch))
            .saturating_add(vec_cap_bytes(&self.park_staging))
            .saturating_add(self.ghost.heap_bytes())
    }

    #[inline]
    pub(super) fn sync_tables_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauges.set_tables(self.table_and_scratch_bytes());
        }
    }

    /// Drops `flattened` spans whose `Built::id` is no longer present in `self.entries` or
    /// `self.digest_entries`, reusing `self.live_ids_scratch` instead of allocating a fresh `HashSet`.
    pub(super) fn prune_flattened(&mut self) {
        if self.flattened.is_empty() && self.flattened_siblings.is_empty() && self.parked.is_empty() {
            return;
        }
        self.live_ids_scratch.clear();
        self.live_ids_scratch.extend(
            self.entries
                .values()
                .chain(self.digest_entries.values())
                .map(|e| e.built.id),
        );
        self.flattened.retain(|id, _| self.live_ids_scratch.contains(id));
        self.flattened_siblings.retain(|key, _| self.live_ids_scratch.contains(&key.built_id));
        let live = &self.live_ids_scratch;
        self.parked.retain_built_ids(|id| live.contains(&id));
        self.live_ids_scratch.clear();
        self.sync_tables_gauge();
    }

    fn sync_closure_gauges(&mut self) {
        let (mut live_c, mut cold_c) = (0usize, 0usize);
        for e in self.entries.values().chain(self.digest_entries.values()) {
            let extra = e.built.closure_extra_bytes;
            if extra > 0 {
                if e.cold.cold_since != 0 {
                    cold_c = cold_c.saturating_add(extra);
                } else {
                    live_c = live_c.saturating_add(extra);
                }
            }
        }
        self.gauges.set_closures(live_c, cold_c);
    }

    /// Recomputes both `rune.runtime.memo.live` and `rune.runtime.memo.cold` leases from
    /// `self.entries` and `self.digest_entries` using `Built::own_bytes` + closure excess +
    /// entry overhead, plus `MemoCache` map/scratch capacities on `rune.runtime.memo.live`.
    pub(super) fn sync_gauges(&mut self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        let (mut live, mut cold) = (0u64, 0u64);
        for e in self.entries.values().chain(self.digest_entries.values()) {
            let b = entry_cold_bytes(e);
            if e.cold.cold_since != 0 {
                cold = cold.saturating_add(b);
            } else {
                live = live.saturating_add(b);
            }
        }
        self.gauges.set(live, cold);
        self.sync_closure_gauges();
        self.gauges.set_tables(self.table_and_scratch_bytes());
    }

    /// Inserts a live entry into `self.entries` or `self.digest_entries` and updates
    /// `rune.runtime.memo.{live,cold}` when gauges are enabled.
    pub(super) fn insert_entry(&mut self, key: super::EntryKey, mut entry: super::Entry) {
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
        let prev = match key {
            super::EntryKey::Named(id) => self.entries.insert(id, entry),
            super::EntryKey::Digest(dk) => self.digest_entries.insert(dk, entry),
        };
        if let Some(old) = prev.as_ref()
            && old.built.id != new_built_id
        {
            let dead_id = old.built.id;
            self.flattened.remove(&dead_id);
            if !self.flattened_siblings.is_empty() {
                self.flattened_siblings.retain(|k, _| k.built_id != dead_id);
            }
            self.parked.retain_built_ids(|id| id != dead_id);
        }
        if !gauges_on {
            return;
        }
        let mut live = self.gauges.live.bytes() as u64;
        let mut cold = self.gauges.cold.bytes() as u64;
        let mut live_c = self.gauges.live_closures;
        let mut cold_c = self.gauges.cold_closures;
        if let Some(old) = prev {
            let pb = entry_cold_bytes(&old);
            let old_extra = old.built.closure_extra_bytes;
            if old.cold.cold_since != 0 {
                cold = cold.saturating_sub(pb);
                cold_c = cold_c.saturating_sub(old_extra);
            } else {
                live = live.saturating_sub(pb);
                live_c = live_c.saturating_sub(old_extra);
            }
        }
        self.gauges.set(live.saturating_add(added), cold);
        self.gauges
            .set_closures(live_c.saturating_add(added_extra), cold_c);
        self.gauges.set_tables(self.table_and_scratch_bytes());
    }

    pub(super) fn remove_entry(&mut self, id: &super::EntryKey) -> Option<super::Entry> {
        match id {
            super::EntryKey::Named(name) => self.entries.remove(name),
            super::EntryKey::Digest(dk) => self.digest_entries.remove(dk),
        }
    }

    /// Immediately drops every entry not used by the last applied commit (`e.pass < last_since`).
    /// Live entries stay intact so hidden image-free `rest()` does not force a rebuild on show.
    pub(crate) fn flush_cold(&mut self) {
        let since = self.last_since;
        if since == 0 || (self.entries.is_empty() && self.digest_entries.is_empty()) {
            return;
        }
        let before = self.entries.len() + self.digest_entries.len();
        self.entries.retain(|_, e| e.pass >= since);
        self.digest_entries.retain(|_, e| e.pass >= since);
        if self.entries.len() + self.digest_entries.len() < before {
            self.prune_flattened();
        }
        self.sync_gauges();
    }

    /// Keeps memos used since pass `since` (live) and retains eligible unmounted memos within the
    /// bounded `(COLD_GRACE_COMMITS, COLD_MAX_ENTRIES, COLD_MAX_BYTES)` grace window for fast warm
    /// tab switches while isolating offscreen `virtual_rows` memos (`e.virtual_row != 0`) into
    /// `(VIRTUAL_ROW_COLD_MAX_ENTRIES, VIRTUAL_ROW_COLD_MAX_BYTES)`.
    ///
    /// `now_s` is one `RuntimeCore::now_clock()` sample stamped on entries that go cold in this
    /// pass, for native age expiry on `TrimUnused` (`NaN` leaves them unstamped).
    pub(crate) fn keep_since(&mut self, since: u64, now_s: f64) {
        self.keep_since_inner(
            since,
            now_s,
            COLD_GRACE_COMMITS,
            COLD_MAX_ENTRIES,
            COLD_MAX_BYTES,
        );
    }

    #[cfg(test)]
    pub(super) fn keep_since_with_budget(&mut self, since: u64, grace: u64, max_cold: usize) {
        self.keep_since_inner(since, f64::NAN, grace, max_cold, COLD_MAX_BYTES);
    }

    #[cfg(test)]
    pub(super) fn keep_since_with_byte_budget(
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
    ) {
        // A commit that didn't build the view used no memos, and drops none.
        if self.pass < since {
            self.dropped_virtual_rows.clear();
            return;
        }
        self.last_since = since;
        self.keep_epoch = self.keep_epoch.wrapping_add(1).max(1);
        let epoch = self.keep_epoch;
        let before = self.entries.len() + self.digest_entries.len();
        let vrow_max_entries = VIRTUAL_ROW_COLD_MAX_ENTRIES.min(max_cold);
        let vrow_max_bytes = VIRTUAL_ROW_COLD_MAX_BYTES.min(max_cold_bytes);
        let mut dropped_tags = std::mem::take(&mut self.dropped_virtual_rows);
        let mut live_bytes = 0u64;
        let mut view_cold_count = 0usize;
        let mut view_cold_bytes = 0u64;
        let mut vrow_cold_count = 0usize;
        let mut vrow_cold_bytes = 0u64;
        let mut oversized_ids: Option<crate::runtime::HashSet<super::EntryKey>> = None;
        let mut retain_entry = |e: &mut super::Entry| -> bool {
            if e.pass >= since {
                if e.cold.cold_since != 0 {
                    e.clear_cold_state();
                } else {
                    super::cold_age::clear(e);
                }
                if procwatch::gauges_enabled() {
                    live_bytes = live_bytes.saturating_add(entry_cold_bytes(e));
                }
                return true;
            }
            if grace == 0 || max_cold == 0 || max_cold_bytes == 0 || e.built.has_pixels || e.built.has_surface {
                return false;
            }
            let is_vrow = e.virtual_row != 0;
            if is_vrow && !dropped_tags.is_empty() && dropped_tags.contains(&e.virtual_row) {
                return false;
            }
            let cap_bytes = if is_vrow { vrow_max_bytes } else { max_cold_bytes };
            if e.cold.cold_since == 0 {
                if !e.built.reusable && built_has_secure(&e.built) {
                    return false;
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
                super::cold_age::stamp(e, now_s);
            }
            let bytes = entry_cold_bytes(e);
            if bytes > cap_bytes || (e.built.max_subtree_bytes as u64) > cap_bytes {
                oversized_ids.get_or_insert_with(Default::default).insert(e.id.clone());
                return false;
            }
            if epoch.saturating_sub(e.cold.cold_since) >= grace {
                return false;
            }
            if is_vrow {
                vrow_cold_count += 1;
                vrow_cold_bytes = vrow_cold_bytes.saturating_add(bytes);
            } else {
                view_cold_count += 1;
                view_cold_bytes = view_cold_bytes.saturating_add(bytes);
            }
            true
        };
        self.entries.retain(|_, e| retain_entry(e));
        self.digest_entries.retain(|_, e| retain_entry(e));
        dropped_tags.clear();
        if dropped_tags.capacity() > 64 {
            dropped_tags.shrink_to(64);
        }
        self.dropped_virtual_rows = dropped_tags;

        // Cascade-evict any cold parent whose `nested` references a dropped oversized entry
        // (covers exact-boundary cases where a child's `Entry` overhead pushed it over cap
        // while `Built::max_subtree_bytes` alone was `<= cap_bytes`).
        if let Some(mut dropped) = oversized_ids {
            loop {
                self.cold_evict_scratch.clear();
                self.cold_evict_scratch.extend(
                    self.entries
                        .values()
                        .chain(self.digest_entries.values())
                        .filter(|e| e.cold.cold_since != 0 && e.cold.nested.iter().any(|nid| dropped.contains(nid)))
                        .map(|e| super::ColdEvictItem {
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
                    if let Some(removed) = self.remove_entry(&item.id) {
                        let rb = entry_cold_bytes(&removed);
                        if removed.virtual_row != 0 {
                            vrow_cold_count -= 1;
                            vrow_cold_bytes = vrow_cold_bytes.saturating_sub(rb);
                        } else {
                            view_cold_count -= 1;
                            view_cold_bytes = view_cold_bytes.saturating_sub(rb);
                        }
                        dropped.insert(item.id);
                    }
                }
                self.cold_evict_scratch = scratch;
            }
            self.cold_evict_scratch.clear();
        }
        if vrow_cold_count > vrow_max_entries || vrow_cold_bytes > vrow_max_bytes {
            self.evict_cold_virtual_rows(
                &mut vrow_cold_count,
                &mut vrow_cold_bytes,
                vrow_max_entries,
                vrow_max_bytes,
            );
        }
        if view_cold_count > max_cold || view_cold_bytes > max_cold_bytes {
            self.evict_cold_slru(
                &mut view_cold_count,
                &mut view_cold_bytes,
                max_cold,
                max_cold_bytes,
            );
        }
        if self.entries.len() + self.digest_entries.len() < before {
            self.prune_flattened();
        }
        if procwatch::gauges_enabled() {
            let total_cold_bytes = view_cold_bytes.saturating_add(vrow_cold_bytes);
            self.gauges.set(live_bytes, total_cold_bytes);
            self.sync_closure_gauges();
            self.gauges.set_tables(self.table_and_scratch_bytes());
        }
    }

    #[inline]
    pub(super) fn entry_ref(&self, id: &super::EntryKey) -> Option<&super::Entry> {
        match id {
            super::EntryKey::Named(name) => self.entries.get(name),
            super::EntryKey::Digest(dk) => self.digest_entries.get(dk),
        }
    }

    #[inline]
    pub(super) fn entry_mut(&mut self, id: &super::EntryKey) -> Option<&mut super::Entry> {
        match id {
            super::EntryKey::Named(name) => self.entries.get_mut(name),
            super::EntryKey::Digest(dk) => self.digest_entries.get_mut(dk),
        }
    }

    /// Drops proven-cold memos aged `>= COLD_MAX_AGE_SECS` at `now_s` (with their cold parents),
    /// then shrinks table and scratch capacities to retained bounds, keeping younger in-grace cold
    /// memos warm for fast tab switches during sustained continuous drawing
    /// (`RestEffect::TrimUnused`).
    pub(crate) fn trim_unused(&mut self, now_s: f64) {
        self.expire_aged_cold(now_s, super::cold_age::COLD_MAX_AGE_SECS);
        self.shrink_sparse();
        super::reads::trim_reads_pool();
    }

    /// Immediately flushes cold (unmounted) memo entries and parked subtrees and shrinks
    /// table/scratch capacities to live bounds (`Tx::request_cold_trim`), keeping mounted live
    /// entries intact.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn flush_cold_after_view_close(&mut self) {
        self.dropped_virtual_rows.clear();
        self.flush_cold();
        self.clear_parked();
        self.ghost.clear();
        self.shrink_sparse();
    }

    /// Flushes all cold (unmounted) entries and shrinks table/scratch capacities to live bounds.
    pub(crate) fn rest(&mut self) {
        self.dropped_virtual_rows.clear();
        self.flush_cold();
        self.clear_parked();
        self.ghost.clear();
        self.shrink_sparse();
        super::reads::trim_dep_scratch_pool();
        super::reads::trim_reads_pool();
    }

    fn shrink_sparse(&mut self) {
        fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
            let cap = (v.len().saturating_mul(2)).max(floor);
            if v.capacity() > cap { v.shrink_to(cap); }
        }
        fn clear_vec<T>(v: &mut Vec<T>, floor: usize) {
            v.clear();
            shrink_vec(v, floor);
        }
        fn shrink_map<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(m: &mut std::collections::HashMap<K, V, S>, floor: usize) {
            let cap = m.len().saturating_add(m.len() / 4).max(floor);
            if m.capacity() > crate::runtime::hash_usable_cap(cap) { m.shrink_to(cap); }
        }
        shrink_map(&mut self.entries, 64);
        shrink_map(&mut self.digest_entries, 64);
        shrink_map(&mut self.flattened, 64);
        shrink_map(&mut self.flattened_lists, 32);
        shrink_map(&mut self.flattened_siblings, 32);
        clear_vec(&mut self.pending_scratch, 32);
        clear_vec(&mut self.reused_scratch, 32);
        clear_vec(&mut self.skip_scratch, 32);
        clear_vec(&mut self.split_scratch, 64);
        clear_vec(&mut self.remount_spine, 64);
        clear_vec(&mut self.remount_old_to_new, 64);
        clear_vec(&mut self.nested_scratch, 32);
        clear_vec(&mut self.cold_evict_scratch, 32);
        shrink_vec(&mut self.park_staging, 16);
        self.path_scratch.clear();
        if self.path_scratch.capacity() > 256 { self.path_scratch.shrink_to(256); }
        self.id_scratch.clear();
        if self.id_scratch.capacity() > 256 { self.id_scratch.shrink_to(256); }
        self.pure_counts.clear();
        shrink_map(&mut self.pure_counts, 32);
        self.live_ids_scratch.clear();
        if self.live_ids_scratch.capacity() > 64 { self.live_ids_scratch.shrink_to(64); }
        self.dropped_virtual_rows.clear();
        if self.dropped_virtual_rows.capacity() > 64 { self.dropped_virtual_rows.shrink_to(64); }
        for e in self.entries.values_mut().chain(self.digest_entries.values_mut()) {
            if let Some(r) = e.reads.get_mut_if_some() {
                r.shrink_to_fit();
            }
            if let Some(c) = e.cold.get_mut_if_some()
                && c.nested.capacity() > c.nested.len()
            {
                c.nested.shrink_to_fit();
            }
        }
        self.sync_gauges();
    }

    #[cfg(test)]
    pub(crate) fn live_len(&self) -> usize {
        let since = self.last_since;
        self.entries.values().chain(self.digest_entries.values()).filter(|e| e.pass >= since).count()
    }

    #[cfg(test)]
    pub(crate) fn cold_bytes(&self) -> u64 {
        self.entries.values().chain(self.digest_entries.values()).filter(|e| e.cold.cold_since != 0).map(entry_cold_bytes).sum()
    }
}

#[cfg(test)]
#[path = "retention_cascade_tests.rs"]
mod cascade_tests;