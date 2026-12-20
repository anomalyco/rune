//! A cache bounded by bytes, not entries. What the last two commits used always stays, so a
//! screen showing many documents never thrashes; past the budget the least recently used of the
//! rest go first.
#![cfg_attr(not(feature = "markdown"), allow(dead_code))]

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hash};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

/// Monotonic wall-clock stamp of a cache entry's last insert or hit (zero-sized on `wasm32`).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
pub(crate) struct TouchedAt(rune::time::Instant);

/// Monotonic wall-clock stamp of a cache entry's last insert or hit (zero-sized on `wasm32`).
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
pub(crate) struct TouchedAt;

#[cfg(all(test, not(target_arch = "wasm32")))]
impl TouchedAt {
    #[inline]
    pub(crate) fn from_instant(instant: rune::time::Instant) -> Self {
        Self(instant)
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn now_wall() -> TouchedAt {
    TouchedAt(rune::time::now())
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn now_wall() -> TouchedAt {
    TouchedAt
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn wall_stale(touched_at: TouchedAt, now_wall: TouchedAt) -> bool {
    now_wall.0.saturating_duration_since(touched_at.0) >= STALE_WALL_AGE
}

#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn wall_stale(_touched_at: TouchedAt, _now_wall: TouchedAt) -> bool {
    false
}

struct Slot<V> {
    value: V,
    /// Weight charged against `Budget::limit` for eviction bounds (may include shared `Rc` data so
    /// each cache bounds what it can keep alive independently).
    bytes: usize,
    /// Disjoint payload weight reported on this `Budget`'s own `procwatch::Lease` (excludes bytes
    /// already leased directly by a shared `Rc`'s own `Lease`).
    gauge_bytes: usize,
    /// When it was last used, in lookups.
    used: u64,
    /// The commit generation it was last used in (`rune::commit_generation` for shared caches, or
    /// `rune::runtime_commit_generation` for per-runtime slots).
    commit: u64,
    /// Secondary live sibling commit preserved across cross-window hits on shared caches so a
    /// faster sibling advancing past `STALE_COMMITS` cannot evict an entry another live window
    /// still displays on its last commit.
    prev_live: u64,
    /// Monotonic wall-clock instant when this slot was last inserted or hit (ZST on `wasm32`).
    touched_at: TouchedAt,
}

/// Commits an entry may stay unused before periodic active eviction drops it during sustained
/// drawing (where full idle `rest` hooks do not fire). 1,024 commits (~6 s at 165 Hz) keeps
/// memoized rows, paused streams, and recent tabs warm while reclaiming abandoned tabs twice as
/// fast; sweeps also only run past half budget.
const STALE_COMMITS: u64 = 1024;
/// Wall-clock age after which a non-live entry is considered stale during `TrimUnused` and active
/// `insert` sweeps.
///
/// Loop-only frames (spinners, blinking carets, sheen animations) draw without rebuilding views
/// and never advance `commit_generation()`; a wall-clock TTL lets periodic native `TrimUnused` and
/// active `insert` sweeps reclaim abandoned-tab caches even when commits stall.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const STALE_WALL_AGE: Duration = Duration::from_secs(60);
#[cfg(all(not(target_arch = "wasm32"), any(target_os = "ios", target_os = "android")))]
pub(crate) const STALE_WALL_AGE: Duration = Duration::from_secs(15);
/// Minimum commit advance between active stale-entry sweeps on `insert`.
const SWEEP_INTERVAL: u64 = 64;

/// Non-generic accounting, commit-generation, and gauge state shared across all `Budget<K, V>` instantiations.
struct BudgetMeta {
    gauge_payload_bytes: usize,
    limit: usize,
    clock: u64,
    last_sweep: u64,
    /// Commit generation where `evict` already exhausted every non-live entry while still above
    /// target, so later inserts in the same commit skip repeated O(N) fruitless scans.
    evict_exhausted_commit: u64,
    per_runtime: bool,
    gauge: Option<procwatch::Lease>,
}

#[derive(Clone, Copy)]
struct SlotStamp {
    bytes: usize,
    gauge_bytes: usize,
    commit: u64,
    prev_live: u64,
    touched_at: TouchedAt,
}

#[derive(Clone, Copy)]
enum ShrinkAction {
    Keep,
    Fit,
    To(usize),
}

#[inline(never)]
fn slot_is_live(commit: u64, prev_live: u64) -> bool {
    rune::is_live_commit(commit) || rune::is_live_commit(prev_live)
}

#[inline(never)]
fn resolve_prev_live(old_commit: u64, old_prev_live: u64, now: u64) -> u64 {
    if old_commit != now && rune::is_live_commit(old_commit) {
        old_commit
    } else if rune::is_live_commit(old_prev_live) {
        old_prev_live
    } else {
        0
    }
}

#[inline(never)]
fn desired_shrink_cap(len: usize, capacity: usize, at_rest: bool) -> ShrinkAction {
    if len == 0 {
        let empty_limit = if at_rest { 0 } else { 16 };
        return if capacity > empty_limit { ShrinkAction::Fit } else { ShrinkAction::Keep };
    }
    let cap = len.saturating_mul(2).max(8);
    let threshold = if at_rest { hash_usable_cap(cap) } else { cap.saturating_mul(2).max(hash_usable_cap(cap)) };
    if capacity > threshold { ShrinkAction::To(cap) } else { ShrinkAction::Keep }
}

#[cfg(feature = "code-editor")]
#[inline(never)]
fn select_lru_to_cutoff(mut bytes: usize, max_bytes: usize, mut candidates: Vec<(u64, usize)>) -> Option<u64> {
    rune_core::sort::small_sort_unstable_by(&mut candidates, |a, b| a < b);
    let mut last = None;
    for (used, b) in candidates {
        if bytes <= max_bytes {
            break;
        }
        bytes = bytes.saturating_sub(b);
        last = Some(used);
    }
    last
}

impl BudgetMeta {
    #[inline(never)]
    fn new(limit: usize, per_runtime: bool, gauge: Option<&'static procwatch::Gauge>) -> Self {
        BudgetMeta {
            gauge_payload_bytes: 0,
            limit,
            clock: 0,
            last_sweep: 0,
            evict_exhausted_commit: 0,
            per_runtime,
            gauge: gauge.map(procwatch::Lease::empty),
        }
    }

    #[inline(never)]
    fn current_commit(&self) -> u64 {
        if self.per_runtime { rune::runtime_commit_generation() } else { rune::commit_generation() }
    }

    #[inline(never)]
    fn sync_gauge(&mut self, table_bytes: usize) {
        if let Some(g) = &mut self.gauge {
            g.set(self.gauge_payload_bytes.saturating_add(table_bytes));
        }
    }

    #[inline(never)]
    fn record_hit(&mut self, now: u64, used: &mut u64, commit: &mut u64, prev_live: &mut u64) {
        self.clock += 1;
        *used = self.clock;
        if !self.per_runtime && *commit != now && rune::is_live_commit(*commit) {
            *prev_live = *commit;
        }
        *commit = now;
    }

    #[inline(never)]
    fn begin_insert(&self, total_bytes: usize) -> (u64, bool) {
        let now = self.current_commit();
        let should_sweep = now > 0 && total_bytes > self.limit / 2 && now.saturating_sub(self.last_sweep) >= SWEEP_INTERVAL;
        (now, should_sweep)
    }

    #[inline(never)]
    fn prepare_insert_slot(&mut self, now: u64, existing: Option<(u64, u64)>) -> (u64, u64) {
        self.clock += 1;
        let prev_live = match existing {
            Some((old_commit, old_prev_live)) => resolve_prev_live(old_commit, old_prev_live, now),
            None => 0,
        };
        (self.clock, prev_live)
    }

    #[inline(never)]
    fn account_insert(
        &mut self,
        total_bytes: &mut usize,
        now: u64,
        removed: Option<(usize, usize)>,
        added: (usize, usize),
    ) -> bool {
        if let Some((old_bytes, old_gauge)) = removed {
            *total_bytes -= old_bytes;
            self.gauge_payload_bytes -= old_gauge;
        }
        *total_bytes += added.0;
        self.gauge_payload_bytes += added.1;
        *total_bytes > self.limit && (now == 0 || self.evict_exhausted_commit != now)
    }

    #[inline(never)]
    fn retain_if_fresh(&mut self, bytes: &mut usize, now: u64, now_wall: TouchedAt, slot: SlotStamp) -> bool {
        let keep = slot.commit == 0
            || slot.commit == now
            || (!self.per_runtime && slot_is_live(slot.commit, slot.prev_live))
            || (now.saturating_sub(slot.commit) <= STALE_COMMITS && !wall_stale(slot.touched_at, now_wall));
        if !keep {
            *bytes -= slot.bytes;
            self.gauge_payload_bytes -= slot.gauge_bytes;
        }
        keep
    }

    #[inline(never)]
    fn select_evict_cutoff(
        &mut self,
        now: u64,
        mut bytes: usize,
        mut old: Vec<(u64, usize, usize)>,
    ) -> Option<(u64, usize, usize)> {
        rune_core::sort::small_sort_unstable_by(&mut old, |a, b| a < b);
        let target = self.limit / 4 * 3;
        let mut gauge_payload = self.gauge_payload_bytes;
        // Every lookup gets its own stamp, so evicting up to a stamp evicts exactly these.
        let mut last = None;
        for (used, b, gb) in old {
            if bytes <= target {
                break;
            }
            bytes -= b;
            gauge_payload -= gb;
            last = Some(used);
        }
        if now > 0 && bytes > target {
            // Every non-live entry was evicted (or none existed) and the cache still exceeds
            // target; later inserts in the same commit cannot make any remaining slot evictable.
            self.evict_exhausted_commit = now;
        }
        last.map(|cutoff| (cutoff, bytes, gauge_payload))
    }
}

pub(crate) struct Budget<K, V> {
    map: HashMap<K, Slot<V>, BuildHasherDefault<rune_motion::Fx>>,
    bytes: usize,
    meta: BudgetMeta,
    #[cfg(test)]
    evict_scans: usize,
}

impl<K: Hash + Eq, V> Budget<K, V> {
    #[inline]
    fn build(limit: usize, per_runtime: bool, gauge: Option<&'static procwatch::Gauge>) -> Self {
        Budget {
            map: HashMap::default(),
            bytes: 0,
            meta: BudgetMeta::new(limit, per_runtime, gauge),
            #[cfg(test)]
            evict_scans: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn new(limit: usize) -> Self {
        Self::build(limit, false, None)
    }

    pub(crate) fn with_gauge(limit: usize, gauge: &'static procwatch::Gauge) -> Self {
        Self::build(limit, false, Some(gauge))
    }

    /// Creates a gauge-tracked budget stamped with the active runtime's own commit generation
    /// (`rune::runtime_commit_generation`) for caches stored inside `rune::runtime_slot`.
    pub(crate) fn per_runtime_with_gauge(limit: usize, gauge: &'static procwatch::Gauge) -> Self {
        Self::build(limit, true, Some(gauge))
    }

    /// Estimated heap bytes occupied by the `HashMap` bucket table (`capacity * (entry + ctrl byte)`).
    #[inline]
    pub(crate) fn table_bytes(&self) -> usize {
        self.map.capacity().saturating_mul(size_of::<(K, Slot<V>)>() + 1)
    }

    #[inline]
    fn sync_gauge(&mut self) {
        self.meta.sync_gauge(self.table_bytes());
    }

    pub(crate) fn get<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.get_inner(key, now_wall)
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn get_at_wall<Q: Hash + Eq + ?Sized>(&mut self, key: &Q, wall: rune::time::Instant) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.get_inner(key, || TouchedAt::from_instant(wall))
    }

    #[inline]
    fn get_inner<Q: Hash + Eq + ?Sized>(&mut self, key: &Q, wall: impl FnOnce() -> TouchedAt) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        let now = self.meta.current_commit();
        let slot = self.map.get_mut(key)?;
        self.meta.record_hit(now, &mut slot.used, &mut slot.commit, &mut slot.prev_live);
        slot.touched_at = wall();
        Some(&slot.value)
    }

    /// Looks `key` up without counting it as used.
    pub(crate) fn peek<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.map.get(key).map(|s| &s.value)
    }

    /// Returns a reference to the stored key equal to `key` without counting it as used.
    pub(crate) fn get_key<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&K>
    where
        K: Borrow<Q>,
    {
        self.map.get_key_value(key).map(|(k, _)| k)
    }

    /// Drops `key`, returning whether it was there.
    pub(crate) fn remove<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        let Some(slot) = self.map.remove(key) else { return false };
        self.bytes -= slot.bytes;
        self.meta.gauge_payload_bytes -= slot.gauge_bytes;
        self.apply_shrink(false);
        self.sync_gauge();
        true
    }

    /// Whether `key` was used in the commit running now (never outside one).
    pub(crate) fn used_now<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        let now = self.meta.current_commit();
        now > 0 && self.map.get(key).is_some_and(|s| s.commit == now)
    }

    /// Estimated bytes held against `limit`.
    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }

    /// Disjoint payload bytes reported to the gauge (excluding `table_bytes`).
    #[cfg(test)]
    pub(crate) fn gauge_payload_bytes(&self) -> usize {
        self.meta.gauge_payload_bytes
    }

    #[cfg(test)]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.meta.gauge.as_ref().map_or(0, procwatch::Lease::bytes)
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.map.capacity()
    }

    /// Iterates over currently cached keys without counting them as used.
    pub(crate) fn keys(&self) -> impl Iterator<Item = &K> {
        self.map.keys()
    }

    /// Drops entries not used in any live runtime's last commit and shrinks sparse capacity at rest.
    pub(crate) fn rest(&mut self) {
        if self.meta.per_runtime {
            self.rest_at(rune::runtime_commit_generation());
            return;
        }
        self.meta.last_sweep = rune::commit_generation();
        self.map.retain(|_, s| slot_is_live(s.commit, s.prev_live));
        self.finish_rest();
    }

    /// Drops entries not used in `now` (this runtime's last commit) and shrinks sparse capacity.
    pub(crate) fn rest_at(&mut self, now: u64) {
        self.meta.last_sweep = now;
        self.map.retain(|_, s| now > 0 && s.commit == now);
        self.finish_rest();
    }

    /// Like [`Self::rest`], also dropping live entries whose individual byte weight exceeds `limit`
    /// so a single oversized entry does not stay pinned past idle rest.
    pub(crate) fn rest_evict_oversized(&mut self) {
        let limit = self.meta.limit;
        if self.meta.per_runtime {
            let now = rune::runtime_commit_generation();
            self.meta.last_sweep = now;
            self.map.retain(|_, s| now > 0 && s.commit == now && s.bytes <= limit);
        } else {
            self.meta.last_sweep = rune::commit_generation();
            self.map.retain(|_, s| slot_is_live(s.commit, s.prev_live) && s.bytes <= limit);
        }
        self.finish_rest();
    }

    /// Drops every entry (including entries touched in a live commit), releases bucket-table
    /// capacity to zero, and zeroes the gauge lease.
    pub(crate) fn rest_clear(&mut self) {
        self.meta.last_sweep = self.meta.current_commit();
        if self.map.is_empty() && self.map.capacity() == 0 {
            self.meta.evict_exhausted_commit = 0;
            return;
        }
        self.map.clear();
        self.finish_rest();
    }

    /// Sweeps stale entries older than [`STALE_COMMITS`] (or [`STALE_WALL_AGE`] on native) and
    /// shrinks sparse capacity with hysteresis while keeping warm entries cached.
    pub(crate) fn trim_unused(&mut self) {
        let now = self.meta.current_commit();
        self.trim_unused_at(now);
    }

    /// Sweeps stale entries older than [`STALE_COMMITS`] (or [`STALE_WALL_AGE`] on native)
    /// relative to `now` (this runtime's commit generation for per-runtime slots) and shrinks
    /// sparse capacity with hysteresis.
    pub(crate) fn trim_unused_at(&mut self, now: u64) {
        self.trim_unused_inner(now, now_wall());
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn trim_unused_at_wall(&mut self, now_wall: rune::time::Instant) {
        let now = self.meta.current_commit();
        self.trim_unused_inner(now, TouchedAt::from_instant(now_wall));
    }

    fn trim_unused_inner(&mut self, now: u64, now_wall: TouchedAt) {
        if now > 0 {
            self.sweep_stale(now, now_wall);
        }
        self.apply_shrink(false);
        self.sync_gauge();
    }

    fn finish_rest(&mut self) {
        self.meta.evict_exhausted_commit = 0;
        let (bytes, gauge_payload) =
            self.map.values().fold((0usize, 0usize), |(b, g), s| (b + s.bytes, g + s.gauge_bytes));
        self.bytes = bytes;
        self.meta.gauge_payload_bytes = gauge_payload;
        self.apply_shrink(true);
        self.sync_gauge();
    }

    /// Inserts `key`, returning `true` if active TTL sweeping or budget eviction removed at least
    /// one entry.
    pub(crate) fn insert(&mut self, key: K, value: V, bytes: usize) -> bool {
        self.insert_with_weights(key, value, bytes, bytes)
    }

    /// Inserts `key` charging `bytes` against `limit` and reporting `gauge_bytes` on this
    /// budget's `procwatch::Lease` (for entries holding shared `Rc` values with their own lease).
    pub(crate) fn insert_with_weights(&mut self, key: K, value: V, bytes: usize, gauge_bytes: usize) -> bool {
        self.insert_inner(key, value, bytes, gauge_bytes, now_wall())
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn insert_at_wall(&mut self, key: K, value: V, bytes: usize, wall: rune::time::Instant) -> bool {
        self.insert_inner(key, value, bytes, bytes, TouchedAt::from_instant(wall))
    }

    fn insert_inner(&mut self, key: K, value: V, bytes: usize, gauge_bytes: usize, wall: TouchedAt) -> bool {
        let (now, should_sweep) = self.meta.begin_insert(self.bytes);
        let mut evicted = should_sweep && self.sweep_stale(now, wall);
        let existing = if self.meta.per_runtime { None } else { self.map.get(&key).map(|o| (o.commit, o.prev_live)) };
        let (used, prev_live) = self.meta.prepare_insert_slot(now, existing);
        let slot = Slot { value, bytes, gauge_bytes, used, commit: now, prev_live, touched_at: wall };
        let removed = self.map.insert(key, slot).map(|old| (old.bytes, old.gauge_bytes));
        if self.meta.account_insert(&mut self.bytes, now, removed, (bytes, gauge_bytes)) {
            evicted |= self.evict(now);
        }
        self.sync_gauge();
        evicted
    }

    fn sweep_stale(&mut self, now: u64, now_wall: TouchedAt) -> bool {
        self.meta.last_sweep = now;
        let before = self.map.len();
        if before == 0 {
            return false;
        }
        let (bytes, meta) = (&mut self.bytes, &mut self.meta);
        self.map.retain(|_, s| {
            let stamp = SlotStamp {
                bytes: s.bytes,
                gauge_bytes: s.gauge_bytes,
                commit: s.commit,
                prev_live: s.prev_live,
                touched_at: s.touched_at,
            };
            meta.retain_if_fresh(bytes, now, now_wall, stamp)
        });
        let removed = self.map.len() < before;
        if removed {
            self.meta.evict_exhausted_commit = 0;
            self.apply_shrink(false);
        }
        removed
    }

    fn apply_shrink(&mut self, at_rest: bool) {
        match desired_shrink_cap(self.map.len(), self.map.capacity(), at_rest) {
            ShrinkAction::Keep => {}
            ShrinkAction::Fit => self.map.shrink_to_fit(),
            ShrinkAction::To(cap) => self.map.shrink_to(cap),
        }
    }

    /// Drops the least recently used entries the last two commits didn't use, down to three
    /// quarters of the budget so the next few inserts don't evict again.
    fn evict(&mut self, now: u64) -> bool {
        #[cfg(test)]
        {
            self.evict_scans += 1;
        }
        // Outside any commit (a test, a tool) nothing counts as on screen.
        let old: Vec<(u64, usize, usize)> = self
            .map
            .values()
            .filter(|s| now == 0 || s.commit + 1 < now)
            .map(|s| (s.used, s.bytes, s.gauge_bytes))
            .collect();
        let Some((last, bytes, gauge_payload)) = self.meta.select_evict_cutoff(now, self.bytes, old) else {
            return false;
        };
        let before = self.map.len();
        self.map.retain(|_, s| (now > 0 && s.commit + 1 >= now) || s.used > last);
        self.bytes = bytes;
        self.meta.gauge_payload_bytes = gauge_payload;
        let removed = self.map.len() < before;
        if removed {
            self.apply_shrink(false);
        }
        removed
    }

    /// Evicts the least-recently-used entries other than `keep` (regardless of commit age) until
    /// total tracked bytes are at or below `max_bytes`.
    #[cfg(feature = "code-editor")]
    pub(crate) fn evict_lru_to(&mut self, max_bytes: usize, keep: &K) {
        if self.bytes <= max_bytes {
            return;
        }
        let candidates: Vec<(u64, usize)> =
            self.map.iter().filter(|&(k, _)| k != keep).map(|(_, s)| (s.used, s.bytes)).collect();
        let Some(last) = select_lru_to_cutoff(self.bytes, max_bytes, candidates) else { return };
        let before = self.map.len();
        self.map.retain(|k, s| k == keep || s.used > last);
        self.bytes = self.map.values().map(|s| s.bytes).sum();
        if self.map.len() < before {
            self.meta.evict_exhausted_commit = 0;
            self.apply_shrink(false);
        }
        self.sync_gauge();
    }
}

/// Usable element capacity `hashbrown` allocates for `shrink_to(cap)` (`HashMap` / `HashSet`).
///
/// For `1..=14`, `hashbrown` uses up to 16 buckets (`14` usable entries) on 16-byte SIMD groups
/// (x86_64 SSE2 / aarch64 NEON) for small entries (`size_of::<T>() <= 8`); for `>= 15`,
/// `buckets = (cap * 8 / 7).next_power_of_two()` with `7/8` load factor. Gating
/// `m.shrink_to(cap)` on `m.capacity() > hash_usable_cap(cap)` keeps repeated idle trims
/// idempotent with zero reallocations across all entry sizes and architectures.
#[inline]
pub(crate) const fn hash_usable_cap(cap: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    if cap <= 14 {
        return 14;
    }
    let Some(scaled) = cap.checked_mul(8) else {
        return usize::MAX;
    };
    let Some(buckets) = (scaled / 7).checked_next_power_of_two() else {
        return usize::MAX;
    };
    (buckets / 8) * 7
}

#[cfg(test)]
#[path = "budget_tests.rs"]
mod tests;
