//! Bounded LRU retention of recently-unmounted [`VirtualList`] tables (`keys`, `places`,
//! `measured`, `known`, `row_heights`, prefix sums) so warm tab switches skip full key
//! re-collection (`0..rows.count`), deduplication and height re-measurement.
//!
//! Parked tables live outside `CommitState::virtuals` so mounted-only invariants in `apply`,
//! selection, accessibility, remount eligibility and prune tests stay unchanged. Each table
//! remembers the exact [`VirtualParkEnv`] under which its `measured` heights were laid out
//! (stored inside `VirtualList::heights_cache`) rather than the unmount commit's environment.
//! On native targets, periodic active `CommitState::trim_unused(now_s)` sweeps also expire parked
//! tables aged `>= MemoCache::COLD_MAX_AGE_SECS` and shrink slack buffer capacity while
//! leaving mounted `CommitState::virtuals` intact. All parked tables are flushed immediately on
//! `CommitState::rest()` and `CommitState::clear_memo()`.

use std::collections::VecDeque;

use crate::el::virtual_list::{RowKey, VirtualList, VirtualParkEnv};
use crate::memo::retention::vrow::MAX_DROPPED_VIRTUAL_TAGS;
use crate::runtime::commit::measure::scratch::{
    ScratchBuf, ScratchGuard, ScratchSlot, clear_shrink_map, clear_shrink_set, clear_shrink_string,
    map_cap_bytes, rest_slot, set_cap_bytes, take_slot, trim_slot, vec_cap_bytes,
};
use crate::runtime::{HashMap, HashSet};

/// Maximum number of recently-unmounted virtual tables retained across tabs.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub const RECENT_VIRTUALS_CAP: usize = 64;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub const RECENT_VIRTUALS_CAP: usize = 16;

/// Upper bound on total row keys held across all parked virtual tables.
#[doc(hidden)] pub const RECENT_VIRTUALS_MAX_KEYS: usize = 65_536;

/// Clock stamp of a parked [`VirtualList`] for native `TrimUnused` age expiry.
#[derive(Clone, Copy, Debug, PartialEq)]
enum ParkedAt {
    /// Parked during `apply` or `prune_exited` before `commit` stamps it with `now_clock()`.
    Pending,
    /// Stamped with a finite `RuntimeCore::now_clock()` reading (seconds).
    At(f64),
    /// Explicitly stamped with a non-finite reading (`NaN`/`±inf`): never age-expires
    /// (still bounded by LRU cap, key cap, and `rest()`/`clear()`).
    Unstamped,
}

impl ParkedAt {
    #[inline]
    fn from_clock(now_s: f64) -> Self {
        if now_s.is_finite() { Self::At(now_s) } else { Self::Unstamped }
    }
}

#[derive(Clone)]
#[doc(hidden)] pub struct ParkedVirtual {
    #[doc(hidden)] pub path: Box<str>,
    #[doc(hidden)] pub list: VirtualList,
    parked_at: ParkedAt,
}

#[derive(Clone, Default)]
struct StagedListDrops {
    keys: HashSet<RowKey>,
    overflowed: bool,
}

#[derive(Clone, Default)]
struct StagedVirtualDrops {
    by_list: HashMap<String, StagedListDrops>,
    total_keys: usize,
}

#[derive(Default)]
struct StagedDropsPool {
    maps: Vec<HashMap<String, StagedListDrops>>,
    sets: Vec<HashSet<RowKey>>,
    keys: Vec<String>,
}

impl ScratchBuf for StagedDropsPool {
    // Entries are cleared before entering the pool, so `take_slot` preserves pooled buffers.
    fn clear(&mut self) {}
    fn cap(&mut self) {
        self.maps.truncate(2);
        for m in &mut self.maps { clear_shrink_map(m, 16); }
        self.sets.truncate(4);
        for s in &mut self.sets { clear_shrink_set(s, 64); }
        self.keys.truncate(4);
        for k in &mut self.keys { clear_shrink_string(k, 128); }
    }
    fn trim(&mut self) {
        self.maps.clear();
        self.maps.shrink_to_fit();
        self.sets.clear();
        self.sets.shrink_to_fit();
        self.keys.clear();
        self.keys.shrink_to_fit();
    }
    fn retained_bytes(&self) -> usize {
        let m: usize = self.maps.iter().map(map_cap_bytes).sum();
        let s: usize = self.sets.iter().map(set_cap_bytes).sum();
        let k: usize = self.keys.iter().map(String::capacity).sum();
        vec_cap_bytes(&self.maps)
            .saturating_add(vec_cap_bytes(&self.sets))
            .saturating_add(vec_cap_bytes(&self.keys))
            .saturating_add(m).saturating_add(s).saturating_add(k)
    }
}

rune_core::tls::thread_local! {
    static STAGED_DROPS_POOL: std::cell::RefCell<ScratchSlot<StagedDropsPool>> =
        const { std::cell::RefCell::new(ScratchSlot::new()) };
}

fn rest_staged_drops_pool() { rest_slot(&STAGED_DROPS_POOL); }
fn trim_staged_drops_pool() { trim_slot(&STAGED_DROPS_POOL); }

#[inline]
fn take_staged_drops_pool() -> ScratchGuard<StagedDropsPool> {
    take_slot(&STAGED_DROPS_POOL, rest_staged_drops_pool, trim_staged_drops_pool)
}

#[inline]
fn take_staged_map() -> HashMap<String, StagedListDrops> {
    take_staged_drops_pool().maps.pop().unwrap_or_default()
}

#[inline]
fn take_staged_key(list_path: &str) -> String {
    let mut s = take_staged_drops_pool().keys.pop().unwrap_or_default();
    s.clear();
    s.push_str(list_path);
    s
}

#[inline]
fn take_staged_set() -> HashSet<RowKey> {
    take_staged_drops_pool().sets.pop().unwrap_or_default()
}

fn recycle_staged_drops(mut drops: StagedVirtualDrops) {
    if drops.by_list.capacity() == 0 { return; }
    let mut pool = take_staged_drops_pool();
    for (mut path, mut entry) in drops.by_list.drain() {
        path.clear();
        if path.capacity() > 0 && pool.keys.len() < 4 { pool.keys.push(path); }
        entry.keys.clear();
        if entry.keys.capacity() > 0 && pool.sets.len() < 4 { pool.sets.push(entry.keys); }
    }
    if pool.maps.len() < 2 { pool.maps.push(drops.by_list); }
}

impl StagedVirtualDrops {
    #[inline]
    fn contains_or_overflowed(&self, list_path: &str, key: &str) -> bool {
        self.by_list
            .get(list_path)
            .is_some_and(|e| e.overflowed || e.keys.contains(key))
    }

    #[inline]
    fn is_overflowed(&self, list_path: &str) -> bool {
        self.by_list.get(list_path).is_some_and(|e| e.overflowed)
    }

    #[inline]
    fn clear_if_allocated(&mut self) {
        if !self.by_list.is_empty() || self.by_list.capacity() > 0 {
            recycle_staged_drops(std::mem::take(self));
        }
    }

    fn shrink_slack(&mut self) {
        if self.by_list.is_empty() {
            if self.by_list.capacity() > 0 {
                self.by_list.shrink_to_fit();
            }
            return;
        }
        for entry in self.by_list.values_mut() {
            if entry.keys.is_empty() {
                if entry.keys.capacity() > 0 {
                    entry.keys.shrink_to_fit();
                }
            } else {
                let cap = entry.keys.len().saturating_mul(2);
                if entry.keys.capacity() > cap {
                    entry.keys.shrink_to(cap);
                }
            }
        }
        let cap = self.by_list.len().saturating_mul(2);
        if self.by_list.capacity() > cap {
            self.by_list.shrink_to(cap);
        }
    }

    fn estimated_bytes(&self) -> usize {
        self.by_list.iter().fold(
            self.by_list
                .capacity()
                .saturating_mul(size_of::<(String, StagedListDrops)>() + 1),
            |acc, (path, entry)| {
                let keys_bytes = entry.keys.iter().fold(
                    entry.keys.capacity().saturating_mul(size_of::<RowKey>() + 1),
                    |kacc, k| kacc.saturating_add(k.heap_bytes()),
                );
                acc.saturating_add(path.capacity()).saturating_add(keys_bytes)
            },
        )
    }
}

/// Small oldest-first LRU cache of recently-unmounted [`VirtualList`] tables (newest at back),
/// plus temporary non-committing probe paths rolled back in `CommitState::discard_measured` and
/// per-commit pending/confirmed staged virtual-row drops flushed before `MemoCache::keep_since`.
#[derive(Clone, Default)]
#[doc(hidden)] pub struct RecentVirtuals {
    entries: VecDeque<ParkedVirtual>,
    #[doc(hidden)] pub total_keys: usize,
    probe_paths: Vec<Box<str>>,
    pending_drops: StagedVirtualDrops,
    confirmed_drops: StagedVirtualDrops,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub last_rollback_snapshot: Option<(Vec<(String, u64, usize, String)>, usize)>,
}

impl RecentVirtuals {
    /// Scrubs all mounted/closure/resource state from `list` and parks its reusable key/height
    /// tables under `path`. If `list` has no uniform `measured_env` (never laid out, or mixed
    /// across environments while live), stale `measured` heights are invalidated immediately so
    /// only `keys`/`places`/`known` are retained.
    #[doc(hidden)] pub fn park(&mut self, path: String, mut list: VirtualList) {
        self.remove_path(&path);
        let keys_len = list.keys.len();
        if keys_len == 0 || keys_len > RECENT_VIRTUALS_MAX_KEYS {
            return;
        }
        if list.measured_env().is_none() {
            list.invalidate_measured(false);
        }
        list.prepare_for_park();
        while !self.entries.is_empty()
            && (self.entries.len() >= RECENT_VIRTUALS_CAP
                || self.total_keys.saturating_add(keys_len) > RECENT_VIRTUALS_MAX_KEYS)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.total_keys = self.total_keys.saturating_sub(evicted.list.keys.len());
            }
        }
        self.total_keys += keys_len;
        self.entries.push_back(ParkedVirtual {
            path: path.into_boxed_str(),
            list,
            parked_at: ParkedAt::Pending,
        });
    }

    /// Stamps any newly-parked entries (`ParkedAt::Pending`) with one `RuntimeCore::now_clock()`
    /// sample at the end of a commit, matching `MemoCache::keep_since`'s first-cold stamp.
    /// Already-stamped entries keep their original timestamp so subsequent commits never extend
    /// their expiry. No-op on `wasm32`, which has no periodic `TrimUnused` sweep.
    #[inline]
    #[doc(hidden)] pub fn stamp_pending(&mut self, now_s: f64) {
        if !self.entries.is_empty() {
            let stamp = ParkedAt::from_clock(now_s);
            for entry in &mut self.entries {
                if entry.parked_at == ParkedAt::Pending {
                    entry.parked_at = stamp;
                }
            }
        }
    }

    /// Evicts parked virtual tables aged `>= MemoCache::COLD_MAX_AGE_SECS` at `now_s`
    /// during sustained active drawing (`RestEffect::TrimUnused`) and shrinks `VecDeque` and
    /// `probe_paths` slack capacity (releasing backing storage completely when empty).
    ///
    /// Non-finite `now_s` readings evict nothing. Any `Pending` entry parked outside `commit()`
    /// (for example `prune_exited` finishing an exit transition during loop-only frames) is
    /// stamped with `now_s` on its first sweep so it stays warm for that grace window and expires
    /// on the next.
    #[doc(hidden)] pub fn trim_unused(&mut self, now_s: f64) {
        if now_s.is_finite() && !self.entries.is_empty() {
            let mut kept_keys = 0usize;
            self.entries.retain_mut(|entry| match entry.parked_at {
                ParkedAt::Pending => {
                    entry.parked_at = ParkedAt::At(now_s);
                    kept_keys += entry.list.keys.len();
                    true
                }
                ParkedAt::Unstamped => {
                    kept_keys += entry.list.keys.len();
                    true
                }
                ParkedAt::At(parked_at_s) => {
                    if crate::memo::MemoCache::cold_aged(
                        parked_at_s,
                        now_s,
                        crate::memo::MemoCache::COLD_MAX_AGE_SECS,
                    ) {
                        false
                    } else {
                        kept_keys += entry.list.keys.len();
                        true
                    }
                }
            });
            self.total_keys = kept_keys;
        }
        self.shrink_slack();
    }

    fn shrink_slack(&mut self) {
        if self.entries.is_empty() {
            if self.entries.capacity() > 0 {
                self.entries.shrink_to_fit();
            }
        } else {
            let cap = self.entries.len().saturating_mul(2);
            if self.entries.capacity() > cap {
                self.entries.shrink_to(cap);
            }
        }
        if self.probe_paths.is_empty() {
            if self.probe_paths.capacity() > 0 {
                self.probe_paths.shrink_to_fit();
            }
        } else {
            let cap = self.probe_paths.len().saturating_mul(2);
            if self.probe_paths.capacity() > cap {
                self.probe_paths.shrink_to(cap);
            }
        }
        self.pending_drops.shrink_slack();
        self.confirmed_drops.shrink_slack();
    }

    /// Pops a parked table for `path` and marks it `restored_pending` for the active commit,
    /// invalidating stale `measured` heights if orientation or display/cross-axis metrics changed
    /// since the table's recorded `measured_env` (keeping `keys`/`places` intact).
    #[doc(hidden)] pub fn take(
        &mut self,
        path: &str,
        horizontal: bool,
        env: VirtualParkEnv,
    ) -> Option<VirtualList> {
        let idx = self.entries.iter().position(|e| &*e.path == path)?;
        let mut entry = self.entries.remove(idx)?;
        self.total_keys = self.total_keys.saturating_sub(entry.list.keys.len());
        entry.list.mark_restored(horizontal, env);
        Some(entry.list)
    }

    #[inline]
    #[doc(hidden)] pub fn peek(&self, path: &str) -> Option<&VirtualList> {
        self.entries.iter().find(|e| &*e.path == path).map(|e| &e.list)
    }

    /// Removes a parked entry with its prior LRU index without calling `mark_restored`, so a
    /// speculative warm-splice probe can return it untouched via [`Self::restore_raw`] on mismatch.
    #[doc(hidden)] pub fn take_raw(&mut self, path: &str) -> Option<(usize, ParkedVirtual)> {
        let idx = self.entries.iter().position(|e| &*e.path == path)?;
        let entry = self.entries.remove(idx)?;
        self.total_keys = self.total_keys.saturating_sub(entry.list.keys.len());
        Some((idx, entry))
    }

    /// Re-inserts a parked entry taken by [`Self::take_raw`] at its prior LRU slot.
    #[doc(hidden)] pub fn restore_raw(&mut self, idx: usize, entry: ParkedVirtual) {
        self.total_keys += entry.list.keys.len();
        self.entries.insert(idx.min(self.entries.len()), entry);
    }

    /// Snapshots all parked entries if at least one matches `matches`, so an isolated
    /// `RetainedRegion` splice that restores a parked list can roll back atomically on fallback.
    #[doc(hidden)] pub fn snapshot_if_any_under(
        &self,
        mut matches: impl FnMut(&str) -> bool,
    ) -> Option<Self> {
        if self.entries.iter().any(|e| matches(&e.path))
            || self.pending_drops.by_list.keys().any(|path| matches(path))
        {
            Some(self.clone())
        } else {
            None
        }
    }

    /// Records a temporary `VirtualList` inserted into `CommitState::virtuals` by a
    /// non-committing `measure_pass(..., false)` probe (`content_height` / `measure_content`) so
    /// `rollback_probes` removes it in `discard_measured` without shadowing any parked entry.
    #[doc(hidden)] pub fn note_probe(&mut self, path: &str) {
        self.probe_paths.push(path.into());
    }

    /// Removes any temporary non-committing probe entries added to `virtuals`.
    #[doc(hidden)] pub fn rollback_probes(&mut self, virtuals: &mut HashMap<String, VirtualList>) {
        for path in self.probe_paths.drain(..) {
            virtuals.remove(&*path);
        }
    }

    /// Drops any parked table whose path satisfies `drop_if` (e.g. reused by a non-virtual node).
    #[doc(hidden)] pub fn drop_matching(&mut self, mut drop_if: impl FnMut(&str) -> bool) {
        if self.entries.is_empty() {
            return;
        }
        let mut kept_keys = 0usize;
        self.entries.retain(|e| {
            let keep = !drop_if(&e.path);
            if keep {
                kept_keys += e.list.keys.len();
            }
            keep
        });
        self.total_keys = kept_keys;
    }

    /// Stages a dropped virtual-row `key` for `list_path` in the unconfirmed pending bucket until
    /// `confirm_applied_drops` promotes it after a successful apply.
    #[doc(hidden)] pub fn note_dropped_row(&mut self, list_path: &str, key: &str) {
        if self.confirmed_drops.contains_or_overflowed(list_path, key) {
            return;
        }
        let shared_total = self
            .pending_drops
            .total_keys
            .saturating_add(self.confirmed_drops.total_keys);
        if self.pending_drops.by_list.capacity() == 0 {
            self.pending_drops.by_list = take_staged_map();
        }
        let entry = match self.pending_drops.by_list.get_mut(list_path) {
            Some(entry) => entry,
            None => self.pending_drops.by_list.entry(take_staged_key(list_path)).or_insert_with(|| StagedListDrops {
                keys: take_staged_set(),
                overflowed: false,
            }),
        };
        if entry.overflowed || entry.keys.contains(key) {
            return;
        }
        if shared_total < MAX_DROPPED_VIRTUAL_TAGS {
            entry.keys.insert(RowKey::from(key));
            self.pending_drops.total_keys += 1;
        } else {
            self.pending_drops.total_keys =
                self.pending_drops.total_keys.saturating_sub(entry.keys.len());
            entry.keys.clear();
            entry.overflowed = true;
        }
    }

    /// Marks unconfirmed pending dropped rows for `list_path` overflowed until applied or cleared.
    #[doc(hidden)] pub fn note_dropped_rows_overflow(&mut self, list_path: &str) {
        if self.confirmed_drops.is_overflowed(list_path) {
            return;
        }
        if self.pending_drops.by_list.capacity() == 0 {
            self.pending_drops.by_list = take_staged_map();
        }
        let entry = match self.pending_drops.by_list.get_mut(list_path) {
            Some(entry) => entry,
            None => self.pending_drops.by_list.entry(take_staged_key(list_path)).or_default(),
        };
        self.pending_drops.total_keys =
            self.pending_drops.total_keys.saturating_sub(entry.keys.len());
        entry.keys.clear();
        entry.overflowed = true;
    }

    /// Discards unconfirmed pending drops matching `matches` when a retained splice rolls back
    /// without a full [`RecentVirtuals`] snapshot, leaving already-confirmed drops intact.
    #[doc(hidden)] pub fn rollback_dropped_under(&mut self, mut matches: impl FnMut(&str) -> bool) {
        if self.pending_drops.by_list.is_empty() {
            return;
        }
        let total = &mut self.pending_drops.total_keys;
        self.pending_drops.by_list.retain(|path, entry| {
            if matches(path) {
                *total = total.saturating_sub(entry.keys.len());
                false
            } else {
                true
            }
        });
        if self.pending_drops.by_list.is_empty() {
            self.pending_drops.clear_if_allocated();
        }
    }

    /// Discards all pending and confirmed staged drops and releases their backing capacity.
    #[inline]
    #[doc(hidden)] pub fn clear_staged_drops(&mut self) {
        self.pending_drops.clear_if_allocated();
        self.confirmed_drops.clear_if_allocated();
    }

    /// Promotes pending drops for currently mounted virtual lists into the confirmed bucket,
    /// discards unconfirmed drops for lists absent from the applied tree, and prunes any keys
    /// restored into a live list before apply.
    #[inline]
    #[doc(hidden)] pub fn confirm_applied_drops(&mut self, live_virtuals: &HashMap<String, VirtualList>) {
        if self.pending_drops.by_list.is_empty() && self.confirmed_drops.by_list.is_empty() {
            return;
        }
        self.confirm_applied_drops_cold(live_virtuals);
    }

    #[cold]
    #[inline(never)]
    fn confirm_applied_drops_cold(&mut self, live_virtuals: &HashMap<String, VirtualList>) {
        if !self.confirmed_drops.by_list.is_empty() {
            let total = &mut self.confirmed_drops.total_keys;
            self.confirmed_drops.by_list.retain(|path, entry| {
                if entry.overflowed {
                    return true;
                }
                let Some(v) = live_virtuals.get(path.as_str()) else {
                    return true;
                };
                let before = entry.keys.len();
                entry.keys.retain(|k| v.index_of(k.as_str()).is_none());
                *total = total.saturating_sub(before - entry.keys.len());
                !entry.keys.is_empty()
            });
        }
        let mut pending = std::mem::take(&mut self.pending_drops);
        if self.confirmed_drops.by_list.capacity() == 0 && !pending.by_list.is_empty() {
            self.confirmed_drops.by_list = take_staged_map();
        }
        for (path, mut entry) in pending.by_list.drain() {
            let Some(v) = live_virtuals.get(path.as_str()) else {
                continue;
            };
            if entry.overflowed {
                let dst = self.confirmed_drops.by_list.entry(path).or_default();
                self.confirmed_drops.total_keys =
                    self.confirmed_drops.total_keys.saturating_sub(dst.keys.len());
                dst.keys.clear();
                dst.overflowed = true;
                continue;
            }
            if let Some(dst) = self.confirmed_drops.by_list.get_mut(path.as_str()) {
                if !dst.overflowed {
                    for key in entry.keys {
                        if v.index_of(key.as_str()).is_none() && dst.keys.insert(key) {
                            self.confirmed_drops.total_keys += 1;
                        }
                    }
                }
            } else {
                entry.keys.retain(|k| v.index_of(k.as_str()).is_none());
                if !entry.keys.is_empty() {
                    self.confirmed_drops.total_keys += entry.keys.len();
                    self.confirmed_drops.by_list.insert(path, entry);
                }
            }
        }
        recycle_staged_drops(pending);
        if self.confirmed_drops.by_list.is_empty() {
            self.confirmed_drops.clear_if_allocated();
        }
    }

    /// Discards unconfirmed pending drops and forwards confirmed virtual-row removals to `memo`
    /// for keys still absent from the committed or parked `VirtualList` (forwarding all confirmed
    /// drops when neither lookup contains the list, such as after `park()` rejects an empty or
    /// oversized table or a non-virtual node reuses its path), releasing staging capacity before
    /// arena gauges sync.
    #[inline]
    #[doc(hidden)] pub fn flush_dropped_rows(
        &mut self,
        live_virtuals: &HashMap<String, VirtualList>,
        memo: &mut crate::memo::MemoCache,
    ) {
        self.pending_drops.clear_if_allocated();
        if self.confirmed_drops.by_list.is_empty() {
            return;
        }
        self.flush_dropped_rows_cold(live_virtuals, memo);
    }

    #[cold]
    #[inline(never)]
    fn flush_dropped_rows_cold(
        &mut self,
        live_virtuals: &HashMap<String, VirtualList>,
        memo: &mut crate::memo::MemoCache,
    ) {
        let confirmed = std::mem::take(&mut self.confirmed_drops);
        let any_overflowed = confirmed.by_list.values().any(|entry| entry.overflowed);
        if !any_overflowed {
            for (path, entry) in &confirmed.by_list {
                let current = live_virtuals
                    .get(path.as_str())
                    .or_else(|| self.peek(path.as_str()));
                for key in &entry.keys {
                    if current.is_none_or(|v| v.index_of(key.as_str()).is_none()) {
                        memo.note_dropped_virtual_row(crate::memo::virtual_row_tag(
                            path.as_str(),
                            key.as_str(),
                        ));
                    }
                }
            }
            recycle_staged_drops(confirmed);
            return;
        }
        recycle_staged_drops(confirmed);
        let mut surviving = 0usize;
        for v in live_virtuals.values() {
            surviving = surviving.saturating_add(v.keys.len());
        }
        for parked in &self.entries {
            if !live_virtuals.contains_key(&*parked.path) {
                surviving = surviving.saturating_add(parked.list.keys.len());
            }
        }
        if (1..=MAX_DROPPED_VIRTUAL_TAGS).contains(&surviving) {
            let mut keep = HashSet::with_capacity_and_hasher(surviving, Default::default());
            for (list_path, v) in live_virtuals {
                for k in &v.keys {
                    keep.insert(crate::memo::virtual_row_tag(list_path, k.as_str()));
                }
            }
            for parked in &self.entries {
                if !live_virtuals.contains_key(&*parked.path) {
                    for k in &parked.list.keys {
                        keep.insert(crate::memo::virtual_row_tag(&parked.path, k.as_str()));
                    }
                }
            }
            memo.note_dropped_virtual_rows_except(keep);
        } else {
            memo.note_dropped_virtual_rows_overflow();
        }
    }

    /// Drops all parked tables, staged drops, and releases backing capacity.
    #[doc(hidden)] pub fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.total_keys = 0;
        self.probe_paths.clear();
        self.probe_paths.shrink_to_fit();
        self.clear_staged_drops();
    }

    /// Estimates heap bytes retained by parked virtual tables, probe tracking, and staged drops.
    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        let entries_bytes = self.entries.iter().fold(
            self.entries.capacity().saturating_mul(size_of::<ParkedVirtual>()),
            |acc, e| acc.saturating_add(e.path.len()).saturating_add(e.list.estimated_bytes()),
        );
        let probes_bytes = self.probe_paths.iter().fold(
            self.probe_paths.capacity().saturating_mul(size_of::<Box<str>>()),
            |acc, p| acc.saturating_add(p.len()),
        );
        entries_bytes
            .saturating_add(probes_bytes)
            .saturating_add(self.pending_drops.estimated_bytes())
            .saturating_add(self.confirmed_drops.estimated_bytes())
    }

    fn remove_path(&mut self, path: &str) {
        if let Some(idx) = self.entries.iter().position(|e| &*e.path == path)
            && let Some(old) = self.entries.remove(idx)
        {
            self.total_keys = self.total_keys.saturating_sub(old.list.keys.len());
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn contains_key(&self, path: &str) -> bool {
        self.entries.iter().any(|e| &*e.path == path)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn debug_entries(&self) -> Vec<(String, u64, usize, String)> {
        self.entries
            .iter()
            .map(|e| (e.path.to_string(), e.list.layout_gen, e.list.keys.len(), format!("{:?}", e.parked_at)))
            .collect()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn record_rollback_snapshot(&mut self) {
        self.last_rollback_snapshot = Some((self.debug_entries(), self.total_keys));
    }

    #[cfg(all(any(test, feature = "test-helpers"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn capacity(&self) -> usize {
        self.entries.capacity()
    }

    #[cfg(all(any(test, feature = "test-helpers"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn total_keys(&self) -> usize {
        self.total_keys
    }

    #[cfg(all(any(test, feature = "test-helpers"), not(target_arch = "wasm32")))]
    #[doc(hidden)] pub fn parked_at_s(&self, path: &str) -> Option<f64> {
        self.entries.iter().find(|e| &*e.path == path).map(|e| match e.parked_at {
            ParkedAt::At(t) => t,
            ParkedAt::Pending | ParkedAt::Unstamped => f64::NAN,
        })
    }
}

/// Per-`CommitState` `procwatch::Gauge::heap` leases for layout, virtual lists, and motion scene.
#[doc(hidden)] pub struct CommitGauges {
    layout: procwatch::Lease,
    #[doc(hidden)] pub virtuals: procwatch::Lease,
    #[doc(hidden)] pub scene: procwatch::Lease,
}

impl CommitGauges {
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        static LAYOUT_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.layout");
        static VIRTUALS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.virtuals");
        static SCENE_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.scene");
        Self {
            layout: procwatch::Lease::empty(&LAYOUT_GAUGE),
            virtuals: procwatch::Lease::empty(&VIRTUALS_GAUGE),
            scene: procwatch::Lease::empty(&SCENE_GAUGE),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn set_layout(&mut self, bytes: usize) {
        self.layout.set(bytes);
    }

    #[inline]
    #[doc(hidden)] pub fn set_virtuals(&mut self, bytes: usize) {
        self.virtuals.set(bytes);
    }

    #[inline]
    #[doc(hidden)] pub fn set_scene(&mut self, bytes: usize) {
        self.scene.set(bytes);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn virtuals_bytes(&self) -> usize {
        self.virtuals.bytes()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn scene_bytes(&self) -> usize {
        self.scene.bytes()
    }
}

/// Estimates total heap bytes held by `CommitState`'s live and parked virtual-list tables.
#[doc(hidden)] pub fn virtuals_estimated_bytes(
    virtuals: &HashMap<String, VirtualList>,
    recent_virtuals: &RecentVirtuals,
    virtual_culled: &crate::runtime::HashSet<String>,
    virtual_inputs: &HashMap<String, Box<crate::el::InputSpec>>,
) -> usize {
    let live = virtuals.iter().fold(
        virtuals.capacity().saturating_mul(size_of::<(String, VirtualList)>() + 1),
        |acc, (k, v)| acc.saturating_add(k.capacity()).saturating_add(v.estimated_bytes()),
    );
    let culled = virtual_culled.iter().fold(
        virtual_culled.capacity().saturating_mul(size_of::<String>() + 1),
        |acc, k| acc.saturating_add(k.capacity()),
    );
    let inputs = virtual_inputs.keys().fold(
        virtual_inputs
            .capacity()
            .saturating_mul(size_of::<(String, Box<crate::el::InputSpec>)>() + 1),
        |acc, k| acc.saturating_add(k.capacity()).saturating_add(size_of::<crate::el::InputSpec>()),
    );
    live.saturating_add(recent_virtuals.estimated_bytes())
        .saturating_add(culled)
        .saturating_add(inputs)
}
