//! Bounded cold-memo retention for [`MemoCache`]: keeps unmounted subtrees across warm tab
//! switches for a short commit grace window and caps total cold entries with oldest-first LRU
//! eviction, flushing all cold entries immediately on [`MemoCache::rest`]. On native targets the
//! periodic active trim also drops cold entries aged past `COLD_MAX_AGE_SECS` (see `cold_age`).

use crate::El;

use super::{Built, MemoCache};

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
    /// Dynamic handler closure bytes beyond `seal_memo_el`'s `64 B` estimate, cached once per
    /// `Built::id` on insertion so `entry_cold_bytes` budgets them inside `COLD_MAX_BYTES`
    /// regardless of `procwatch::gauges_enabled()` without per-frame subtree walks or
    /// double-leasing onto `MEMO_{LIVE,COLD}_GAUGE`.
    live_closures: usize,
    cold_closures: usize,
    closure_extra: crate::runtime::HashMap<u64, usize>,
}

impl Default for MemoGauges {
    fn default() -> Self {
        Self {
            live: procwatch::Lease::empty(&MEMO_LIVE_GAUGE),
            cold: procwatch::Lease::empty(&MEMO_COLD_GAUGE),
            tables: procwatch::Lease::empty(&MEMO_LIVE_GAUGE),
            live_closures: 0,
            cold_closures: 0,
            closure_extra: crate::runtime::HashMap::default(),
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
    pub(super) fn closure_extra_for(&self, built_id: u64) -> usize {
        self.closure_extra.get(&built_id).copied().unwrap_or(0)
    }

    #[inline]
    pub(super) fn record_closure_extra(&mut self, built_id: u64, extra: usize) {
        if extra > 0 {
            self.closure_extra.insert(built_id, extra);
        }
    }

    #[inline]
    pub(super) fn revive_cold(&mut self, bytes: u64, built_id: u64) {
        let cold = (self.cold.bytes() as u64).saturating_sub(bytes);
        let live = (self.live.bytes() as u64).saturating_add(bytes);
        self.set(live, cold);
        let extra = self.closure_extra_for(built_id);
        if extra > 0 {
            self.cold_closures = self.cold_closures.saturating_sub(extra);
            self.live_closures = self.live_closures.saturating_add(extra);
        }
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        self.live.set(0);
        self.cold.set(0);
        self.tables.set(0);
        self.live_closures = 0;
        self.cold_closures = 0;
        self.closure_extra.clear();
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
pub(crate) const COLD_MAX_ENTRIES: usize = 2048;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const COLD_MAX_ENTRIES: usize = 256;

/// Maximum approximate heap bytes retained by unmounted (cold) memo entries (including dynamic
/// handler closure excess) across inactive tabs/subtrees before oldest-first LRU eviction drops
/// them alongside `COLD_MAX_ENTRIES`. Paired with `ParkedSubtrees`'s `2 MiB` `MAX_PARKED_BYTES`
/// so `rune.runtime.memo.cold` shares a strict `4 MiB` combined ceiling.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const COLD_MAX_BYTES: u64 = 2 << 20;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const COLD_MAX_BYTES: u64 = 2 << 20;

/// Marks `e` live (`cold_since = 0`, cold clock stamp cleared), transferring its bytes from
/// `cold` to `live` when gauges are enabled and it was previously cold.
#[inline]
pub(super) fn revive_entry(gauges: &mut MemoGauges, e: &mut super::Entry) {
    if e.cold_since != 0 {
        e.cold_since = 0;
        super::cold_age::clear(e);
        if procwatch::gauges_enabled() {
            let bytes = entry_cold_bytes(e, gauges);
            gauges.revive_cold(bytes, e.built.id);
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
            | super::reads::Read::EdrHeadroom(..)
            | super::reads::Read::ShaderStatus(..)
            | super::reads::Read::NetworkStatus(..)
            | super::reads::Read::ClockGeneration(..)
            | super::reads::Read::WallWake(..)
            | super::reads::Read::SystemChrome(..) => 0,
        };
        bytes = bytes.saturating_add(cap as u64);
    }
    bytes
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

fn el_handler_closure_extra(el: &El, seen: &mut crate::runtime::HashSet<usize>) -> usize {
    let mut extra = if let Some(h) = el.handlers.get()
        && (el.memo_children().is_none() || el.handlers.strong_count() == 1)
    {
        let shared_rare = el.memo_children().is_some() && h.rare.strong_count() > 1;
        h.memo_closure_extra_bytes(shared_rare, seen)
    } else {
        0
    };
    // Never descend into `el.memo_children()` (owned by the child memo's own `Entry` / `Built`).
    for c in &el.children {
        extra = extra.saturating_add(el_handler_closure_extra(c, seen));
    }
    extra
}

/// Computes dynamic handler closure attribution beyond `seal_memo_el`'s fixed `64 B` estimate
/// once at entry insertion, respecting wrapped child-memo `Rc<Shared>` ownership boundaries
/// (`memo/built.rs:407-413`) and deduplicating cloned `Rc` closure pointers across the subtree.
fn built_handler_closure_extra(built: &Built) -> usize {
    let mut seen = crate::runtime::HashSet::default();
    let mut extra = el_handler_closure_extra(&built.root, &mut seen);
    if std::rc::Rc::strong_count(&built.children) == 1 {
        for c in &built.children.children {
            extra = extra.saturating_add(el_handler_closure_extra(c, &mut seen));
        }
    }
    extra
}

#[inline]
fn entry_structural_bytes(e: &super::Entry) -> u64 {
    let (id_bytes, key_bytes) = match &e.id {
        super::EntryKey::Named(id) => {
            let kb = e.key.as_ref().map_or(0, |k| if std::rc::Rc::ptr_eq(id, k) { 0 } else { k.len() });
            (id.len(), kb)
        }
        super::EntryKey::Digest(_) => (0, e.key.as_deref().map_or(0, str::len)),
    };
    (e.built.own_bytes as u64)
        .saturating_add(std::mem::size_of::<super::Entry>() as u64)
        .saturating_add(id_bytes as u64)
        .saturating_add(key_bytes as u64)
        .saturating_add((e.nested.capacity() as u64).saturating_mul(std::mem::size_of::<super::EntryKey>() as u64))
        .saturating_add(reads_heap_bytes(&e.reads))
}

#[inline]
fn entry_cold_bytes(e: &super::Entry, gauges: &MemoGauges) -> u64 {
    entry_structural_bytes(e).saturating_add(gauges.closure_extra_for(e.built.id) as u64)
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
            .saturating_add(vec_cap_bytes(&self.cold_evict_scratch))
            .saturating_add(map_cap_bytes(&self.gauges.closure_extra))
    }

    #[inline]
    pub(super) fn sync_tables_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauges.set_tables(self.table_and_scratch_bytes());
        }
    }

    /// Drops `flattened` spans and cached `closure_extra` entries whose `Built::id` is no longer
    /// present in `self.entries` or `self.digest_entries`, reusing `self.live_ids_scratch`
    /// instead of allocating a fresh `HashSet`.
    pub(super) fn prune_flattened(&mut self) {
        if self.flattened.is_empty()
            && self.flattened_siblings.is_empty()
            && self.parked.is_empty()
            && self.gauges.closure_extra.is_empty()
        {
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
        self.gauges.closure_extra.retain(|id, _| live.contains(id));
        self.live_ids_scratch.clear();
        self.sync_tables_gauge();
    }

    /// Recomputes both `rune.runtime.memo.live` and `rune.runtime.memo.cold` leases from
    /// `self.entries` and `self.digest_entries` using `Built::own_bytes` + entry overhead,
    /// plus `MemoCache` map/scratch capacities on `rune.runtime.memo.live`.
    fn sync_closure_gauges(&mut self) {
        if self.gauges.closure_extra.is_empty() {
            self.gauges.set_closures(0, 0);
            return;
        }
        self.live_ids_scratch.clear();
        let (mut live_c, mut cold_c) = (0usize, 0usize);
        for e in self.entries.values().chain(self.digest_entries.values()) {
            let extra = self.gauges.closure_extra_for(e.built.id);
            if extra > 0 {
                self.live_ids_scratch.insert(e.built.id);
                if e.cold_since != 0 {
                    cold_c = cold_c.saturating_add(extra);
                } else {
                    live_c = live_c.saturating_add(extra);
                }
            }
        }
        self.gauges
            .closure_extra
            .retain(|id, _| self.live_ids_scratch.contains(id));
        self.live_ids_scratch.clear();
        self.gauges.set_closures(live_c, cold_c);
    }

    pub(super) fn sync_gauges(&mut self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        let (mut live, mut cold) = (0u64, 0u64);
        for e in self.entries.values().chain(self.digest_entries.values()) {
            let b = entry_cold_bytes(e, &self.gauges);
            if e.cold_since != 0 {
                cold = cold.saturating_add(b);
            } else {
                live = live.saturating_add(b);
            }
        }
        self.gauges.set(live, cold);
        self.sync_closure_gauges();
        self.gauges.set_tables(self.table_and_scratch_bytes());
    }

    /// Inserts a live entry into `self.entries` or `self.digest_entries`, caching dynamic
    /// handler closure excess once per `Built::id` for `COLD_MAX_BYTES` budgeting and updating
    /// `rune.runtime.memo.{live,cold}` when gauges are enabled.
    pub(super) fn insert_entry(&mut self, key: super::EntryKey, entry: super::Entry) {
        let added_id = entry.built.id;
        let added_extra = built_handler_closure_extra(&entry.built);
        if !procwatch::gauges_enabled() {
            let prev = match key {
                super::EntryKey::Named(id) => self.entries.insert(id, entry),
                super::EntryKey::Digest(dk) => self.digest_entries.insert(dk, entry),
            };
            if let Some(old) = prev {
                self.gauges.closure_extra.remove(&old.built.id);
            }
            self.gauges.record_closure_extra(added_id, added_extra);
            return;
        }
        let added = entry_structural_bytes(&entry).saturating_add(added_extra as u64);
        let prev = match key {
            super::EntryKey::Named(id) => self.entries.insert(id, entry),
            super::EntryKey::Digest(dk) => self.digest_entries.insert(dk, entry),
        };
        let mut live = self.gauges.live.bytes() as u64;
        let mut cold = self.gauges.cold.bytes() as u64;
        let mut live_c = self.gauges.live_closures;
        let mut cold_c = self.gauges.cold_closures;
        if let Some(old) = prev {
            let old_extra = self.gauges.closure_extra.remove(&old.built.id).unwrap_or(0);
            let pb = entry_structural_bytes(&old).saturating_add(old_extra as u64);
            if old.cold_since != 0 {
                cold = cold.saturating_sub(pb);
                cold_c = cold_c.saturating_sub(old_extra);
            } else {
                live = live.saturating_sub(pb);
                live_c = live_c.saturating_sub(old_extra);
            }
        }
        self.gauges.record_closure_extra(added_id, added_extra);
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
        let before = self.entries.len() + self.digest_entries.len();
        let mut live_bytes = 0u64;
        let mut cold_count = 0usize;
        let mut cold_bytes = 0u64;
        let mut oversized_ids: Option<crate::runtime::HashSet<super::EntryKey>> = None;
        let gauges = &self.gauges;
        let mut retain_entry = |e: &mut super::Entry| -> bool {
            if e.pass >= since {
                e.cold_since = 0;
                super::cold_age::clear(e);
                if procwatch::gauges_enabled() {
                    live_bytes = live_bytes.saturating_add(entry_cold_bytes(e, gauges));
                }
                return true;
            }
            if grace == 0 || max_cold == 0 || max_cold_bytes == 0 || e.built.has_pixels || e.built.has_surface {
                return false;
            }
            let bytes = entry_cold_bytes(e, gauges);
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
        };
        self.entries.retain(|_, e| retain_entry(e));
        self.digest_entries.retain(|_, e| retain_entry(e));
        // Cascade-evict any cold parent whose `nested` references a dropped oversized entry
        // (covers exact-boundary cases where a child's `Entry` overhead pushed it over cap
        // while `Built::max_subtree_bytes` alone was `<= max_cold_bytes`).
        if let Some(mut dropped) = oversized_ids {
            loop {
                self.cold_evict_scratch.clear();
                self.cold_evict_scratch.extend(
                    self.entries
                        .values()
                        .chain(self.digest_entries.values())
                        .filter(|e| e.cold_since != 0 && e.nested.iter().any(|nid| dropped.contains(nid)))
                        .map(|e| super::ColdEvictItem {
                            cold_since: e.cold_since,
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
                        cold_count -= 1;
                        cold_bytes = cold_bytes.saturating_sub(entry_cold_bytes(&removed, &self.gauges));
                        dropped.insert(item.id);
                    }
                }
                self.cold_evict_scratch = scratch;
            }
            self.cold_evict_scratch.clear();
        }
        if cold_count > max_cold || cold_bytes > max_cold_bytes {
            let mut scratch = std::mem::take(&mut self.cold_evict_scratch);
            scratch.clear();
            scratch.extend(
                self.entries
                    .values()
                    .chain(self.digest_entries.values())
                    .filter(|e| e.cold_since != 0)
                    .map(|e| super::ColdEvictItem {
                        cold_since: e.cold_since,
                        pass: e.pass,
                        depth: e.depth,
                        sort_len: e.id.sort_len(),
                        id: e.id.clone(),
                    }),
            );
            // Evict oldest cohorts first and enclosing parents before their own nested children
            // under both entry-count and byte caps. Dropping each removed parent before cascading
            // lets us reclaim only unpinned cold children (`Rc::strong_count(&built.0) == 1`), so
            // sibling depth-0 row memos stay intact, shared `Digest` leaves still referenced by a
            // surviving younger parent remain cached and accounted, and every evicted child drops
            // to `strong_count == 0` with exact `cold_bytes` / `MEMO_COLD_GAUGE` accounting.
            scratch.sort_unstable_by_key(|item| {
                (item.cold_since, item.pass, item.depth, item.sort_len)
            });
            let mut cascade: Vec<super::EntryKey> = Vec::new();
            for item in scratch.drain(..) {
                if cold_count <= max_cold && cold_bytes <= max_cold_bytes {
                    break;
                }
                // Skip nested entries still pinned by a surviving parent (`strong_count > 1`):
                // once that parent evicts, its cascade reclaims them to `strong_count == 0`.
                let still_pinned = item.depth > 0
                    && match &item.id {
                        super::EntryKey::Named(name) => self
                            .entries
                            .get(name)
                            .is_some_and(|e| std::rc::Rc::strong_count(&e.built.0) > 1),
                        super::EntryKey::Digest(dk) => self
                            .digest_entries
                            .get(dk)
                            .is_some_and(|e| std::rc::Rc::strong_count(&e.built.0) > 1),
                    };
                if still_pinned {
                    continue;
                }
                let Some(removed) = self.remove_entry(&item.id) else {
                    continue;
                };
                cold_count -= 1;
                cold_bytes = cold_bytes.saturating_sub(entry_cold_bytes(&removed, &self.gauges));
                cascade.extend(removed.nested.iter().cloned());
                drop(removed);
                while let Some(nid) = cascade.pop() {
                    if cold_count <= max_cold && cold_bytes <= max_cold_bytes {
                        cascade.clear();
                        break;
                    }
                    let unpinned_cold = match &nid {
                        super::EntryKey::Named(name) => self.entries.get(name).is_some_and(|e| {
                            e.cold_since != 0 && std::rc::Rc::strong_count(&e.built.0) == 1
                        }),
                        super::EntryKey::Digest(dk) => {
                            self.digest_entries.get(dk).is_some_and(|e| {
                                e.cold_since != 0 && std::rc::Rc::strong_count(&e.built.0) == 1
                            })
                        }
                    };
                    if !unpinned_cold {
                        continue;
                    }
                    if let Some(child) = self.remove_entry(&nid) {
                        cold_count -= 1;
                        cold_bytes = cold_bytes.saturating_sub(entry_cold_bytes(&child, &self.gauges));
                        cascade.extend(child.nested.iter().cloned());
                        drop(child);
                    }
                }
            }
            scratch.clear();
            self.cold_evict_scratch = scratch;
        }
        if self.entries.len() + self.digest_entries.len() < before {
            self.prune_flattened();
        }
        if procwatch::gauges_enabled() {
            self.gauges.set(live_bytes, cold_bytes);
            self.sync_closure_gauges();
            self.gauges.set_tables(self.table_and_scratch_bytes());
        }
    }

    /// Drops proven-cold memos aged `>= COLD_MAX_AGE_SECS` at `now_s` (with their cold parents),
    /// then shrinks table and scratch capacities to retained bounds, keeping younger in-grace cold
    /// memos warm for fast tab switches during sustained continuous drawing
    /// (`RestEffect::TrimUnused`).
    pub(crate) fn trim_unused(&mut self, now_s: f64) {
        self.expire_aged_cold(now_s, super::cold_age::COLD_MAX_AGE_SECS);
        self.shrink_sparse();
    }

    /// Immediately flushes cold (unmounted) memo entries and parked subtrees and shrinks
    /// table/scratch capacities to live bounds (`Tx::request_cold_trim`), keeping mounted live
    /// entries intact.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn flush_cold_after_view_close(&mut self) {
        self.flush_cold();
        self.clear_parked();
        self.shrink_sparse();
    }

    /// Flushes all cold (unmounted) entries and shrinks table/scratch capacities to live bounds.
    pub(crate) fn rest(&mut self) {
        self.flush_cold();
        self.clear_parked();
        self.shrink_sparse();
        super::reads::trim_dep_scratch_pool();
    }

    fn shrink_sparse(&mut self) {
        fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
            let cap = (v.len().saturating_mul(2)).max(floor);
            if v.capacity() > cap { v.shrink_to(cap); }
        }
        fn shrink_map<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(m: &mut std::collections::HashMap<K, V, S>, floor: usize) {
            let cap = m.len().saturating_add(m.len() / 4).max(floor);
            if m.capacity() > cap { m.shrink_to(cap); }
        }
        shrink_map(&mut self.entries, 64);
        shrink_map(&mut self.digest_entries, 64);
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
        shrink_map(&mut self.gauges.closure_extra, 32);
        self.sync_tables_gauge();
    }

    #[cfg(test)]
    pub(crate) fn live_len(&self) -> usize {
        let since = self.last_since;
        self.entries
            .values()
            .chain(self.digest_entries.values())
            .filter(|e| e.pass >= since)
            .count()
    }

    #[cfg(test)]
    pub(crate) fn cold_bytes(&self) -> u64 {
        self.entries
            .values()
            .chain(self.digest_entries.values())
            .filter(|e| e.cold_since != 0)
            .map(|e| entry_cold_bytes(e, &self.gauges))
            .sum()
    }
}

#[cfg(test)]
#[path = "retention_cascade_tests.rs"]
mod cascade_tests;
