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

pub(crate) struct Budget<K, V> {
    map: HashMap<K, Slot<V>, BuildHasherDefault<rune_motion::Fx>>,
    bytes: usize,
    gauge_payload_bytes: usize,
    limit: usize,
    clock: u64,
    last_sweep: u64,
    /// Commit generation where `evict` already exhausted every non-live entry while still above
    /// target, so later inserts in the same commit skip repeated O(N) fruitless scans.
    evict_exhausted_commit: u64,
    per_runtime: bool,
    gauge: Option<procwatch::Lease>,
    #[cfg(test)]
    evict_scans: usize,
}

impl<K: Hash + Eq, V> Budget<K, V> {
    fn build(limit: usize, per_runtime: bool, gauge: Option<procwatch::Lease>) -> Self {
        Budget {
            map: HashMap::default(),
            bytes: 0,
            gauge_payload_bytes: 0,
            limit,
            clock: 0,
            last_sweep: 0,
            evict_exhausted_commit: 0,
            per_runtime,
            gauge,
            #[cfg(test)]
            evict_scans: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn new(limit: usize) -> Self {
        Self::build(limit, false, None)
    }

    pub(crate) fn with_gauge(limit: usize, gauge: &'static procwatch::Gauge) -> Self {
        Self::build(limit, false, Some(procwatch::Lease::empty(gauge)))
    }

    /// Creates a gauge-tracked budget stamped with the active runtime's own commit generation
    /// (`rune::runtime_commit_generation`) for caches stored inside `rune::runtime_slot`.
    pub(crate) fn per_runtime_with_gauge(limit: usize, gauge: &'static procwatch::Gauge) -> Self {
        Self::build(limit, true, Some(procwatch::Lease::empty(gauge)))
    }

    #[inline]
    fn current_commit(&self) -> u64 {
        if self.per_runtime { rune::runtime_commit_generation() } else { rune::commit_generation() }
    }

    /// Estimated heap bytes occupied by the `HashMap` bucket table (`capacity * (entry + ctrl byte)`).
    #[inline]
    pub(crate) fn table_bytes(&self) -> usize {
        self.map.capacity().saturating_mul(size_of::<(K, Slot<V>)>() + 1)
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if self.gauge.is_some() {
            let total = self.gauge_payload_bytes.saturating_add(self.table_bytes());
            if let Some(g) = &mut self.gauge {
                g.set(total);
            }
        }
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

    fn get_inner<Q: Hash + Eq + ?Sized>(&mut self, key: &Q, wall: impl FnOnce() -> TouchedAt) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        let now = self.current_commit();
        let slot = self.map.get_mut(key)?;
        self.clock += 1;
        slot.used = self.clock;
        if !self.per_runtime && slot.commit != now && rune::is_live_commit(slot.commit) {
            slot.prev_live = slot.commit;
        }
        slot.commit = now;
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

    /// Drops `key`, returning whether it was there.
    pub(crate) fn remove<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        let Some(slot) = self.map.remove(key) else { return false };
        self.bytes -= slot.bytes;
        self.gauge_payload_bytes -= slot.gauge_bytes;
        self.shrink_sparse();
        self.sync_gauge();
        true
    }

    /// Whether `key` was used in the commit running now (never outside one).
    pub(crate) fn used_now<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        let now = self.current_commit();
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
        self.gauge_payload_bytes
    }

    #[cfg(test)]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.gauge.as_ref().map_or(0, procwatch::Lease::bytes)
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
        if self.per_runtime {
            self.rest_at(rune::runtime_commit_generation());
            return;
        }
        let now = rune::commit_generation();
        self.last_sweep = now;
        self.map.retain(|_, s| rune::is_live_commit(s.commit) || rune::is_live_commit(s.prev_live));
        self.finish_rest();
    }

    /// Drops entries not used in `now` (this runtime's last commit) and shrinks sparse capacity.
    pub(crate) fn rest_at(&mut self, now: u64) {
        self.last_sweep = now;
        self.map.retain(|_, s| now > 0 && s.commit == now);
        self.finish_rest();
    }

    /// Sweeps stale entries older than [`STALE_COMMITS`] (or [`STALE_WALL_AGE`] on native) and
    /// shrinks sparse capacity with hysteresis while keeping warm entries cached.
    pub(crate) fn trim_unused(&mut self) {
        let now = self.current_commit();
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
        let now = self.current_commit();
        self.trim_unused_inner(now, TouchedAt::from_instant(now_wall));
    }

    fn trim_unused_inner(&mut self, now: u64, now_wall: TouchedAt) {
        if now > 0 {
            self.sweep_stale(now, now_wall);
        }
        self.shrink_sparse();
        self.sync_gauge();
    }

    fn finish_rest(&mut self) {
        self.evict_exhausted_commit = 0;
        let (mut bytes, mut gauge_payload) = (0usize, 0usize);
        for s in self.map.values() {
            bytes += s.bytes;
            gauge_payload += s.gauge_bytes;
        }
        self.bytes = bytes;
        self.gauge_payload_bytes = gauge_payload;
        if self.map.is_empty() {
            if self.map.capacity() > 0 {
                self.map.shrink_to_fit();
            }
        } else {
            let cap = (self.map.len().saturating_mul(2)).max(8);
            if self.map.capacity() > hash_usable_cap(cap) {
                self.map.shrink_to(cap);
            }
        }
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
        let now = self.current_commit();
        let mut evicted = false;
        if now > 0 && self.bytes > self.limit / 2 && now.saturating_sub(self.last_sweep) >= SWEEP_INTERVAL {
            evicted |= self.sweep_stale(now, wall);
        }
        self.clock += 1;
        let prev_live = if !self.per_runtime {
            self.map
                .get(&key)
                .map(|old| {
                    if old.commit != now && rune::is_live_commit(old.commit) {
                        old.commit
                    } else if rune::is_live_commit(old.prev_live) {
                        old.prev_live
                    } else {
                        0
                    }
                })
                .unwrap_or(0)
        } else {
            0
        };
        let slot = Slot { value, bytes, gauge_bytes, used: self.clock, commit: now, prev_live, touched_at: wall };
        if let Some(old) = self.map.insert(key, slot) {
            self.bytes -= old.bytes;
            self.gauge_payload_bytes -= old.gauge_bytes;
        }
        self.bytes += bytes;
        self.gauge_payload_bytes += gauge_bytes;
        if self.bytes > self.limit && (now == 0 || self.evict_exhausted_commit != now) {
            evicted |= self.evict(now);
        }
        self.sync_gauge();
        evicted
    }

    fn sweep_stale(&mut self, now: u64, now_wall: TouchedAt) -> bool {
        self.last_sweep = now;
        if self.map.is_empty() {
            return false;
        }
        let before = self.map.len();
        let per_runtime = self.per_runtime;
        let bytes = &mut self.bytes;
        let gauge_payload = &mut self.gauge_payload_bytes;
        self.map.retain(|_, s| {
            let keep = s.commit == 0
                || s.commit == now
                || (!per_runtime && (rune::is_live_commit(s.commit) || rune::is_live_commit(s.prev_live)))
                || (now.saturating_sub(s.commit) <= STALE_COMMITS && !wall_stale(s.touched_at, now_wall));
            if !keep {
                *bytes -= s.bytes;
                *gauge_payload -= s.gauge_bytes;
            }
            keep
        });
        let removed = self.map.len() < before;
        if removed {
            self.evict_exhausted_commit = 0;
            self.shrink_sparse();
        }
        removed
    }

    fn shrink_sparse(&mut self) {
        if self.map.is_empty() {
            if self.map.capacity() > 16 {
                self.map.shrink_to_fit();
            }
            return;
        }
        let cap = (self.map.len().saturating_mul(2)).max(8);
        if self.map.capacity() > cap.saturating_mul(2).max(hash_usable_cap(cap)) {
            self.map.shrink_to(cap);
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
        let kept = |s: &Slot<V>| now > 0 && s.commit + 1 >= now;
        let mut old: Vec<(u64, usize, usize)> =
            self.map.values().filter(|s| !kept(s)).map(|s| (s.used, s.bytes, s.gauge_bytes)).collect();
        rune_core::sort::small_sort_unstable_by(&mut old, |a, b| a < b);
        let target = self.limit / 4 * 3;
        let mut bytes = self.bytes;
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
        let Some(last) = last else { return false };
        let before = self.map.len();
        self.map.retain(|_, s| kept(s) || s.used > last);
        self.bytes = bytes;
        self.gauge_payload_bytes = gauge_payload;
        let removed = self.map.len() < before;
        if removed {
            self.shrink_sparse();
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
        let mut candidates: Vec<(u64, usize)> = self
            .map
            .iter()
            .filter(|&(k, _)| k != keep)
            .map(|(_, s)| (s.used, s.bytes))
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut candidates, |a, b| a < b);
        let mut bytes = self.bytes;
        let mut last = None;
        for (used, b) in candidates {
            if bytes <= max_bytes {
                break;
            }
            bytes = bytes.saturating_sub(b);
            last = Some(used);
        }
        let Some(last) = last else { return };
        let before = self.map.len();
        self.map.retain(|k, s| k == keep || s.used > last);
        self.bytes = self.map.values().map(|s| s.bytes).sum();
        if self.map.len() < before {
            self.evict_exhausted_commit = 0;
            self.shrink_sparse();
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
