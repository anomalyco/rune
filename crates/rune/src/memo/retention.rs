//! Bounded cold-memo retention for [`MemoCache`]: keeps unmounted subtrees across warm tab
//! switches for a short commit grace window and caps total cold entries with oldest-first LRU
//! eviction, flushing all cold entries immediately on [`MemoCache::rest`]. On native targets the
//! periodic active trim also drops cold entries aged past `COLD_MAX_AGE_SECS` (see `cold_age`).

use crate::El;

use super::{Built, MemoCache};

pub(super) static MEMO_LIVE_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.memo.live");
pub(super) static MEMO_COLD_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.memo.cold");

/// Per-`MemoCache` byte leases feeding `rune.runtime.memo.live` and `rune.runtime.memo.cold`.
pub(super) struct MemoGauges {
    live: procwatch::Lease,
    cold: procwatch::Lease,
}

impl Default for MemoGauges {
    fn default() -> Self {
        Self {
            live: procwatch::Lease::empty(&MEMO_LIVE_GAUGE),
            cold: procwatch::Lease::empty(&MEMO_COLD_GAUGE),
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
    pub(super) fn revive_cold(&mut self, bytes: u64) {
        let cold = (self.cold.bytes() as u64).saturating_sub(bytes);
        let live = (self.live.bytes() as u64).saturating_add(bytes);
        self.set(live, cold);
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        self.live.set(0);
        self.cold.set(0);
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn live_bytes(&self) -> usize { self.live.bytes() }

    #[cfg(test)]
    #[inline]
    pub(super) fn cold_bytes(&self) -> usize { self.cold.bytes() }
}

/// Number of consecutive unmounted commits an image-free, non-secure memo entry stays cached
/// before age eviction drops it. Keeps back-and-forth tab switches warm even during high-rate
/// streaming while shedding older tabs quickly during rapid switching.
pub(crate) const COLD_GRACE_COMMITS: u64 = 16;

/// Maximum number of unmounted (cold) entries retained across all inactive tabs/subtrees.
pub(crate) const COLD_MAX_ENTRIES: usize = 256;

/// Maximum approximate heap bytes retained by unmounted (cold) memo entries across inactive
/// tabs/subtrees before oldest-first LRU eviction drops them alongside `COLD_MAX_ENTRIES`.
pub(crate) const COLD_MAX_BYTES: u64 = 6 << 20;

/// Marks `e` live (`cold_since = 0`, cold clock stamp cleared), transferring its bytes from
/// `cold` to `live` when gauges are enabled and it was previously cold.
#[inline]
pub(super) fn revive_entry(gauges: &mut MemoGauges, e: &mut super::Entry) {
    if e.cold_since != 0 {
        e.cold_since = 0;
        super::cold_age::clear(e);
        if procwatch::gauges_enabled() {
            gauges.revive_cold(entry_cold_bytes(e));
        }
    }
}

#[inline]
fn reads_heap_bytes(r: &super::Reads) -> u64 {
    let mut bytes = (r.cx.capacity() as u64)
        .saturating_mul(std::mem::size_of::<super::reads::Read>() as u64)
        .saturating_add((r.states.capacity() as u64).saturating_mul(std::mem::size_of::<(u64, u64)>() as u64))
        .saturating_add((r.deps.capacity() as u64).saturating_mul(std::mem::size_of::<crate::tracked::RecordedDep>() as u64))
        .saturating_add((r.deferred.capacity() as u64).saturating_mul(std::mem::size_of::<super::deferred::Deferred>() as u64));
    for read in &r.cx {
        let cap = match read {
            super::reads::Read::Caret(k, _)
            | super::reads::Read::Layout(k, _)
            | super::reads::Read::LayoutWith(k, _, _)
            | super::reads::Read::AnchorPlacement(k, _)
            | super::reads::Read::FieldSelection(k, _) => k.capacity(),
            super::reads::Read::Selection(_)
            | super::reads::Read::WindowSize(_)
            | super::reads::Read::VisibleViewport(_)
            | super::reads::Read::UnoccludedViewportSize(_)
            | super::reads::Read::KeyboardResizesViewport(_)
            | super::reads::Read::PopupOpen(..)
            | super::reads::Read::EdrHeadroom(..) => 0,
        };
        bytes = bytes.saturating_add(cap as u64);
    }
    bytes
}

#[inline]
fn entry_cold_bytes(e: &super::Entry) -> u64 {
    (e.built.own_bytes as u64)
        .saturating_add(std::mem::size_of::<super::Entry>() as u64)
        .saturating_add(e.id.len() as u64)
        .saturating_add(e.key.as_ref().map_or(0, String::capacity) as u64)
        .saturating_add((e.nested.capacity() as u64).saturating_mul(std::mem::size_of::<std::rc::Rc<str>>() as u64))
        .saturating_add(reads_heap_bytes(&e.reads))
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
    /// Drops `flattened` spans whose `Built::id` is no longer present in `self.entries`, reusing
    /// `self.live_ids_scratch` instead of allocating a fresh `HashSet`.
    pub(super) fn prune_flattened(&mut self) {
        if self.flattened.is_empty() && self.flattened_siblings.is_empty() {
            return;
        }
        self.live_ids_scratch.clear();
        self.live_ids_scratch.extend(self.entries.values().map(|e| e.built.id));
        self.flattened.retain(|id, _| self.live_ids_scratch.contains(id));
        self.flattened_siblings.retain(|key, _| self.live_ids_scratch.contains(&key.built_id));
        self.live_ids_scratch.clear();
    }

    /// Recomputes both `rune.runtime.memo.live` and `rune.runtime.memo.cold` leases from
    /// `self.entries` using `Built::own_bytes` + entry overhead.
    pub(super) fn sync_gauges(&mut self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        let (mut live, mut cold) = (0u64, 0u64);
        for e in self.entries.values() {
            let b = entry_cold_bytes(e);
            if e.cold_since != 0 {
                cold = cold.saturating_add(b);
            } else {
                live = live.saturating_add(b);
            }
        }
        self.gauges.set(live, cold);
    }

    /// Inserts a live entry into `self.entries` and updates `rune.runtime.memo.{live,cold}`.
    pub(super) fn insert_entry(&mut self, id: std::rc::Rc<str>, entry: super::Entry) {
        if !procwatch::gauges_enabled() {
            self.entries.insert(id, entry);
            return;
        }
        let added = entry_cold_bytes(&entry);
        let prev = self.entries.insert(id, entry);
        let mut live = self.gauges.live.bytes() as u64;
        let mut cold = self.gauges.cold.bytes() as u64;
        if let Some(old) = prev {
            let pb = entry_cold_bytes(&old);
            if old.cold_since != 0 {
                cold = cold.saturating_sub(pb);
            } else {
                live = live.saturating_sub(pb);
            }
        }
        self.gauges.set(live.saturating_add(added), cold);
    }

    /// Immediately drops every entry not used by the last applied commit (`e.pass < last_since`).
    /// Live entries stay intact so hidden image-free `rest()` does not force a rebuild on show.
    pub(crate) fn flush_cold(&mut self) {
        let since = self.last_since;
        if since == 0 || self.entries.is_empty() {
            return;
        }
        let before = self.entries.len();
        self.entries.retain(|_, e| e.pass >= since);
        if self.entries.len() < before {
            self.prune_flattened();
        }
        self.sync_gauges();
    }

    /// Keeps memos used since pass `since` (live) and retains eligible unmounted memos within the
    /// bounded `(COLD_GRACE_COMMITS, COLD_MAX_ENTRIES, COLD_MAX_BYTES)` grace window for fast warm
    /// tab switches without pinning huge unmounted subtrees.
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
            return;
        }
        self.last_since = since;
        self.keep_epoch = self.keep_epoch.wrapping_add(1).max(1);
        let epoch = self.keep_epoch;
        let before = self.entries.len();
        let mut live_bytes = 0u64;
        let mut cold_count = 0usize;
        let mut cold_bytes = 0u64;
        let mut oversized_ids: Option<std::collections::HashSet<std::rc::Rc<str>>> = None;
        self.entries.retain(|_, e| {
            if e.pass >= since {
                e.cold_since = 0;
                super::cold_age::clear(e);
                if procwatch::gauges_enabled() {
                    live_bytes = live_bytes.saturating_add(entry_cold_bytes(e));
                }
                return true;
            }
            if grace == 0 || max_cold == 0 || max_cold_bytes == 0 || e.built.has_pixels || e.built.has_surface {
                return false;
            }
            let bytes = entry_cold_bytes(e);
            if bytes > max_cold_bytes || (e.built.max_subtree_bytes as u64) > max_cold_bytes {
                oversized_ids.get_or_insert_with(Default::default).insert(e.id.clone());
                return false;
            }
            if e.cold_since == 0 {
                if !e.built.reusable && built_has_secure(&e.built) {
                    return false;
                }
                e.cold_since = epoch;
                // First live -> cold transition only: a still-cold entry keeps its stamp.
                super::cold_age::stamp(e, now_s);
            }
            if epoch.saturating_sub(e.cold_since) >= grace {
                return false;
            }
            cold_count += 1;
            cold_bytes = cold_bytes.saturating_add(bytes);
            true
        });
        // Cascade-evict any cold parent whose `nested` references a dropped oversized entry
        // (covers exact-boundary cases where a child's `Entry` overhead pushed it over cap
        // while `Built::max_subtree_bytes` alone was `<= max_cold_bytes`).
        if let Some(mut dropped) = oversized_ids {
            loop {
                self.cold_evict_scratch.clear();
                self.cold_evict_scratch.extend(
                    self.entries
                        .values()
                        .filter(|e| e.cold_since != 0 && e.nested.iter().any(|nid| dropped.contains(nid)))
                        .map(|e| (e.cold_since, e.pass, e.id.clone())),
                );
                if self.cold_evict_scratch.is_empty() {
                    break;
                }
                for (_, _, id) in self.cold_evict_scratch.drain(..) {
                    if let Some(removed) = self.entries.remove(&id) {
                        cold_count -= 1;
                        cold_bytes = cold_bytes.saturating_sub(entry_cold_bytes(&removed));
                        dropped.insert(id);
                    }
                }
            }
            self.cold_evict_scratch.clear();
        }
        if cold_count > max_cold || cold_bytes > max_cold_bytes {
            self.cold_evict_scratch.clear();
            self.cold_evict_scratch.extend(
                self.entries
                    .values()
                    .filter(|e| e.cold_since != 0)
                    .map(|e| (e.cold_since, e.pass, e.id.clone())),
            );
            // Break same-(cold_since, pass) ties by shorter id first so enclosing parent memos
            // drop before their nested child memos ("parent" before "parent/child"), letting the
            // children's `Rc<Built>` refcounts reach zero once evicted too.
            if cold_bytes <= max_cold_bytes {
                let excess = cold_count - max_cold;
                if excess < self.cold_evict_scratch.len() {
                    self.cold_evict_scratch.select_nth_unstable_by_key(excess, |&(cs, p, ref id)| (cs, p, id.len()));
                }
                for (_, _, id) in self.cold_evict_scratch.drain(..excess) {
                    if let Some(removed) = self.entries.remove(&id)
                        && procwatch::gauges_enabled()
                    {
                        cold_bytes = cold_bytes.saturating_sub(entry_cold_bytes(&removed));
                    }
                }
            } else {
                self.cold_evict_scratch.sort_unstable_by_key(|&(cs, p, ref id)| (cs, p, id.len()));
                for (_, _, id) in self.cold_evict_scratch.drain(..) {
                    if cold_count <= max_cold && cold_bytes <= max_cold_bytes {
                        break;
                    }
                    if let Some(removed) = self.entries.remove(&id) {
                        cold_count -= 1;
                        cold_bytes = cold_bytes.saturating_sub(entry_cold_bytes(&removed));
                    }
                }
            }
            self.cold_evict_scratch.clear();
        }
        if self.entries.len() < before {
            self.prune_flattened();
        }
        if procwatch::gauges_enabled() {
            self.gauges.set(live_bytes, cold_bytes);
        }
    }

    /// Drops proven-cold memos aged `>= COLD_MAX_AGE_SECS` at `now_s` (with their cold parents),
    /// then shrinks table and scratch capacities to retained bounds, keeping younger in-grace cold
    /// memos warm for fast tab switches during sustained continuous drawing
    /// (`RestEffect::TrimUnused`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn trim_unused(&mut self, now_s: f64) {
        self.expire_aged_cold(now_s, super::cold_age::COLD_MAX_AGE_SECS);
        self.shrink_sparse();
    }

    /// Flushes all cold (unmounted) entries and shrinks table/scratch capacities to live bounds.
    pub(crate) fn rest(&mut self) {
        self.flush_cold();
        self.shrink_sparse();
        super::reads::trim_dep_scratch_pool();
    }

    fn shrink_sparse(&mut self) {
        fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
            let cap = (v.len().saturating_mul(2)).max(floor);
            if v.capacity() > cap { v.shrink_to(cap); }
        }
        fn shrink_map<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(m: &mut std::collections::HashMap<K, V, S>, floor: usize) {
            let cap = (m.len().saturating_mul(2)).max(floor);
            if m.capacity() > cap { m.shrink_to(cap); }
        }
        shrink_map(&mut self.entries, 64);
        shrink_map(&mut self.flattened, 64);
        shrink_map(&mut self.flattened_lists, 32);
        shrink_map(&mut self.flattened_siblings, 32);
        self.pending_scratch.clear();
        self.reused_scratch.clear();
        self.skip_scratch.clear();
        self.split_scratch.clear();
        self.remount_spine.clear();
        self.remount_old_to_new.clear();
        self.path_scratch.clear();
        self.id_scratch.clear();
        self.pure_counts.clear();
        self.nested_scratch.clear();
        shrink_vec(&mut self.pending_scratch, 32);
        shrink_vec(&mut self.reused_scratch, 32);
        shrink_vec(&mut self.skip_scratch, 32);
        shrink_vec(&mut self.split_scratch, 64);
        shrink_vec(&mut self.remount_spine, 64);
        shrink_vec(&mut self.remount_old_to_new, 64);
        if self.path_scratch.capacity() > 256 { self.path_scratch.shrink_to(256); }
        if self.id_scratch.capacity() > 256 { self.id_scratch.shrink_to(256); }
        shrink_map(&mut self.pure_counts, 32);
        shrink_vec(&mut self.nested_scratch, 32);
        self.live_ids_scratch.clear();
        if self.live_ids_scratch.capacity() > 64 { self.live_ids_scratch.shrink_to(64); }
        self.cold_evict_scratch.clear();
        shrink_vec(&mut self.cold_evict_scratch, 32);
    }

    #[cfg(test)]
    pub(crate) fn live_len(&self) -> usize {
        let since = self.last_since;
        self.entries.values().filter(|e| e.pass >= since).count()
    }

    #[cfg(test)]
    pub(crate) fn cold_bytes(&self) -> u64 {
        self.entries.values().filter(|e| e.cold_since != 0).map(entry_cold_bytes).sum()
    }
}
