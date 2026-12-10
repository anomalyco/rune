//! A cache bounded by bytes, not entries. What the last two commits used always stays, so a
//! screen showing many documents never thrashes; past the budget the least recently used of the
//! rest go first.
#![cfg_attr(not(feature = "markdown"), allow(dead_code))]

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;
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
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const STALE_WALL_AGE: Duration = Duration::from_secs(15);
/// Minimum commit advance between active stale-entry sweeps on `insert`.
const SWEEP_INTERVAL: u64 = 64;

pub(crate) struct Budget<K, V> {
    map: HashMap<K, Slot<V>>,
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
            map: HashMap::new(),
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

    /// Creates an ungauged budget stamped with the active runtime's own commit generation
    /// (`rune::runtime_commit_generation`) for caches stored inside `rune::runtime_slot`.
    #[cfg(feature = "studio")]
    pub(crate) fn per_runtime(limit: usize) -> Self {
        Self::build(limit, true, None)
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
        self.get_inner(key, now_wall())
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(crate) fn get_at_wall<Q: Hash + Eq + ?Sized>(&mut self, key: &Q, wall: rune::time::Instant) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.get_inner(key, TouchedAt::from_instant(wall))
    }

    fn get_inner<Q: Hash + Eq + ?Sized>(&mut self, key: &Q, wall: TouchedAt) -> Option<&V>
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
        slot.touched_at = wall;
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
            if self.map.capacity() > cap {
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
        if self.map.capacity() > cap.saturating_mul(2) {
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
        old.sort_unstable();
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
    #[cfg(feature = "studio")]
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
        candidates.sort_unstable();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_last_two_commits_used_outlives_the_budget() {
        let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
        let mut commit = || {
            rt.invalidate();
            rt.frame(0.01);
        };
        commit();
        let mut b = Budget::new(100);
        for k in ["a", "b", "c"] {
            b.insert(k, (), 60);
        }
        assert_eq!(b.map.len(), 3, "all three are on screen");
        commit();
        assert!(b.get("c").is_some());
        commit();
        b.insert("d", (), 60);
        // a and b are two commits old; c was used last commit.
        let mut left: Vec<_> = b.map.keys().copied().collect();
        left.sort();
        assert_eq!(left, ["c", "d"]);
        assert_eq!(b.bytes, 120);
        commit();
        commit();
        b.insert("e", (), 10);
        let mut left: Vec<_> = b.map.keys().copied().collect();
        left.sort();
        assert_eq!(left, ["d", "e"], "the least recently used go until under three quarters");
        assert_eq!(b.bytes, 70);
    }

    #[test]
    fn stale_entries_evict_by_commit_age_while_active_entries_stay_warm() {
        let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
        let mut commit = || {
            rt.invalidate();
            rt.frame(0.01);
        };
        commit();
        let mut b = Budget::new(1024);
        // Below half budget (512 B): stale entries stay warm without sweeping.
        assert!(!b.insert("stale", (), 300));
        assert!(!b.insert("active", (), 200));
        for step in 0..(STALE_COMMITS + SWEEP_INTERVAL) {
            commit();
            if step == STALE_COMMITS / 2 {
                assert!(b.get("active").is_some(), "active entry touched mid-window stays warm");
            }
        }
        assert!(!b.insert("bump", (), 100));
        assert!(b.peek("stale").is_some(), "below half budget, stale entry is not swept");
        assert_eq!(b.bytes(), 600);

        // Once above half budget (600 > 512), the next insert sweeps entries older than STALE_COMMITS.
        assert!(b.insert("fresh", (), 40));
        assert!(b.peek("stale").is_none(), "entry older than STALE_COMMITS is reclaimed above half budget");
        assert!(b.peek("active").is_some(), "recently touched entry stays cached");
        assert!(b.peek("bump").is_some());
        assert!(b.peek("fresh").is_some());
        assert_eq!(b.bytes(), 340);
    }

    #[test]
    fn budget_with_gauge_tracks_insert_remove_rest_and_drop() {
        static TEST_G: procwatch::Gauge = procwatch::Gauge::heap("test.kit.budget");
        let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
        rt.invalidate();
        rt.frame(0.01);
        let check_global = |expected: i64| {
            if procwatch::gauges_enabled() {
                assert_eq!(TEST_G.get(), expected);
            }
        };
        {
            let mut b = Budget::with_gauge(512, &TEST_G);
            assert_eq!(b.gauge_bytes(), 0);
            b.insert("a", (), 120);
            b.insert("b", (), 80);
            assert!(b.table_bytes() > 0, "populated map must report bucket table capacity");
            let expected = 200 + b.table_bytes();
            assert_eq!(b.gauge_bytes(), expected);
            check_global(expected as i64);
            assert!(b.remove("a"));
            let expected = 80 + b.table_bytes();
            assert_eq!(b.gauge_bytes(), expected);
            check_global(expected as i64);
            rt.invalidate();
            rt.frame(0.01);
            b.rest();
            assert_eq!(b.table_bytes(), 0, "empty rest() must release bucket table capacity");
            assert_eq!(b.gauge_bytes(), 0);
            check_global(0);
            b.insert("c", (), 50);
            let expected = 50 + b.table_bytes();
            assert_eq!(b.gauge_bytes(), expected);
            check_global(expected as i64);
        }
        check_global(0);
    }

    #[test]
    fn same_commit_overflow_skips_repeated_fruitless_evict_scans() {
        let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
        let mut commit = || {
            rt.invalidate();
            rt.frame(0.01);
        };
        commit();

        let mut b = Budget::new(1024);
        // Insert 500 entries (50 KiB >> 1 KiB limit) in the same commit.
        for i in 0..500u32 {
            b.insert(i, (), 100);
        }
        assert_eq!(b.map.len(), 500, "entries used in the current commit stay live");
        assert_eq!(b.evict_scans, 1, "fruitless same-commit evict scan must run at most once");

        // Advance two commits so those 500 entries become evictable; next insert evicts cleanly.
        commit();
        commit();
        assert!(b.insert(999, (), 100));
        assert_eq!(b.evict_scans, 2, "eviction resumes on a later commit");
        assert!(b.bytes() <= 1024, "stale entries evicted under budget: {}", b.bytes());
    }

    #[test]
    fn budget_shrinks_sparse_capacity_with_hysteresis_on_evict_remove_trim_and_rest() {
        let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
        let mut commit = || {
            rt.invalidate();
            rt.frame(0.01);
        };
        commit();

        // 1. Budget eviction shrinks map capacity after dropping cold entries.
        let mut b = Budget::new(32 * 1024);
        for i in 0..256u32 {
            b.insert(i, (), 100);
        }
        let peak_cap = b.capacity();
        assert!(peak_cap >= 256);
        commit();
        commit();
        assert!(b.insert(999, (), 28 * 1024));
        assert_eq!(b.map.len(), 1);
        assert!(b.capacity() < peak_cap, "evict must shrink sparse map (peak={peak_cap}, now={})", b.capacity());

        // 2. remove() respects 4x hysteresis and releases empty map capacity to 0.
        let mut b2 = Budget::new(64 * 1024);
        for i in 0..128u32 {
            b2.insert(i, (), 16);
        }
        let cap_before = b2.capacity();
        for i in 0..10u32 {
            assert!(b2.remove(&i));
        }
        assert_eq!(b2.capacity(), cap_before, "small removals stay inside hysteresis band");
        for i in 10..128u32 {
            assert!(b2.remove(&i));
        }
        assert!(
            b2.capacity() <= 16,
            "emptying a large map shrinks to <= 16 floor (got {})",
            b2.capacity()
        );
        b2.rest();
        assert_eq!(b2.capacity(), 0, "rest() releases empty map capacity to 0");

        // 3. trim_unused() sweeps entries older than STALE_COMMITS even below half budget and shrinks slack.
        let mut b3 = Budget::new(64 * 1024);
        for i in 0..128u32 {
            b3.insert(i, (), 64);
        }
        let cap_b3 = b3.capacity();
        for _ in 0..=STALE_COMMITS {
            commit();
        }
        b3.insert(999, (), 64);
        b3.trim_unused();
        assert_eq!(b3.map.len(), 1, "stale entries evicted on trim_unused");
        assert!(b3.peek(&999).is_some(), "fresh entry kept warm on trim_unused");
        assert!(b3.capacity() < cap_b3, "trim_unused shrinks sparse map (before={cap_b3}, after={})", b3.capacity());

        // 4. rest() releases empty map capacity to 0.
        commit();
        b3.rest();
        assert!(b3.map.is_empty());
        assert_eq!(b3.capacity(), 0, "rest() must shrink empty budget map to 0");
    }

    #[test]
    fn shared_budget_trim_unused_preserves_sibling_live_commit_after_hit_overwrite() {
        std::thread::spawn(|| {
            let mut rt_a = rune::Runtime::new(
                (),
                |_: &(), _: &mut rune::Cx<()>| rune::el(),
                (10.0, 10.0),
                rune::Env::default(),
            );
            let mut rt_b = rune::Runtime::new(
                (),
                |_: &(), _: &mut rune::Cx<()>| rune::el(),
                (10.0, 10.0),
                rune::Env::default(),
            );
            let mut b = Budget::new(64 * 1024);

            // Seed a stale entry on an earlier commit that neither window keeps live.
            rt_a.invalidate();
            rt_a.frame(0.01);
            b.insert(2u32, (), 64);

            // Window A displays shared entry 1 on its live commit.
            rt_a.invalidate();
            rt_a.frame(0.01);
            b.insert(1u32, (), 64);

            // Window B hits entry 1 (overwriting `slot.commit` with B's commit), then hits it
            // again on a second commit before advancing past STALE_COMMITS without touching it.
            rt_b.invalidate();
            rt_b.frame(0.01);
            assert!(b.get(&1u32).is_some());
            rt_b.invalidate();
            rt_b.frame(0.01);
            assert!(b.get(&1u32).is_some());

            for _ in 0..=STALE_COMMITS {
                rt_b.invalidate();
                rt_b.frame(0.01);
            }

            b.trim_unused();
            assert!(
                b.peek(&1u32).is_some(),
                "shared entry still displayed by Window A must survive Window B's stale sweep"
            );
            assert!(b.peek(&2u32).is_none(), "abandoned entry must be evicted by trim_unused");

            // Once Window A moves to a new commit without touching entry 1, trim_unused reclaims it.
            rt_a.invalidate();
            rt_a.frame(0.01);
            b.trim_unused();
            assert!(
                b.peek(&1u32).is_none(),
                "entry must evict once Window A's old commit is no longer live"
            );
        })
        .join()
        .unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn wall_clock_trim_unused_evicts_abandoned_at_zero_commit_delta_and_protects_live_siblings() {
        std::thread::spawn(|| {
            let mut rt_a = rune::Runtime::new(
                (),
                |_: &(), _: &mut rune::Cx<()>| rune::el(),
                (10.0, 10.0),
                rune::Env::default(),
            );
            let mut rt_b = rune::Runtime::new(
                (),
                |_: &(), _: &mut rune::Cx<()>| rune::el(),
                (10.0, 10.0),
                rune::Env::default(),
            );
            let mut shared = Budget::new(64 * 1024);

            let before_insert = rune::time::now();
            // Commit 1 on A: insert an entry that A will abandon.
            rt_a.invalidate();
            rt_a.frame(0.01);
            shared.insert("abandoned", (), 128);

            // Commit on B: B displays a static shared entry.
            rt_b.invalidate();
            rt_b.frame(0.01);
            shared.insert("sibling_live", (), 128);

            // Commit 2 on A: A touches its active entry and hits B's entry (populating prev_live).
            rt_a.invalidate();
            rt_a.frame(0.01);
            shared.insert("current", (), 128);
            assert!(shared.get("sibling_live").is_some());

            // Commit 3 on A: A stops touching "sibling_live" and enters a long loop-only animation
            // (zero further commits).
            rt_a.invalidate();
            rt_a.frame(0.01);
            shared.insert("active_now", (), 128);
            let after_insert = rune::time::now();

            // Before 15 s: abandoned entries stay warm.
            shared.trim_unused_at_wall(before_insert + Duration::from_secs(14));
            assert!(shared.peek("abandoned").is_some());
            assert!(shared.peek("current").is_some());
            assert!(shared.peek("sibling_live").is_some());
            assert!(shared.peek("active_now").is_some());

            // At >= 15 s with zero additional commits: abandoned entries evict, while current
            // commit ("active_now") and sibling's live commit ("sibling_live" via prev_live) stay.
            shared.trim_unused_at_wall(after_insert + STALE_WALL_AGE);
            assert!(shared.peek("abandoned").is_none(), "abandoned entry must evict at 15 s wall age");
            assert!(shared.peek("current").is_none(), "superseded non-live entry must evict at 15 s");
            assert!(shared.peek("active_now").is_some(), "current commit entry must never evict");
            assert!(
                shared.peek("sibling_live").is_some(),
                "sibling window live commit must survive wall-clock trim_unused"
            );

            // Once B moves to a new commit without touching "sibling_live", wall-clock trim reclaims it.
            rt_b.invalidate();
            rt_b.frame(0.01);
            shared.trim_unused_at_wall(after_insert + STALE_WALL_AGE + Duration::from_secs(5));
            assert!(shared.peek("sibling_live").is_none(), "entry must evict once sibling's commit is no longer live");

            // Per-runtime budget: previous-commit entry evicts at >= 15 s with zero further commits
            // while current-commit entry survives.
            static PER_RT_G: procwatch::Gauge = procwatch::Gauge::heap("test.kit.budget.per_rt");
            let mut per_rt = Budget::per_runtime_with_gauge(64 * 1024, &PER_RT_G);
            rt_a.invalidate();
            rt_a.frame(0.01);
            per_rt.insert("old_tab", (), 256);
            rt_a.invalidate();
            rt_a.frame(0.01);
            per_rt.insert("live_tab", (), 256);
            let t1 = rune::time::now();
            per_rt.trim_unused_at_wall(t1 + STALE_WALL_AGE);
            assert!(per_rt.peek("old_tab").is_none(), "per-runtime abandoned entry must evict at 15 s");
            assert!(per_rt.peek("live_tab").is_some(), "per-runtime current entry must stay warm");
            assert_eq!(per_rt.gauge_bytes(), 256 + per_rt.table_bytes());

            // Hit-refresh test: touching at t = 10 s keeps an entry alive at t = 20 s (> 15 s
            // after insert) and evicts it at t = 26 s (>= 15 s after refresh) with zero commits.
            let mut hit_b = Budget::new(64 * 1024);
            let t0 = rune::time::now();
            rt_a.invalidate();
            rt_a.frame(0.01);
            hit_b.insert_at_wall("refreshed", (), 128, t0);
            hit_b.insert_at_wall("untouched", (), 128, t0);
            rt_a.invalidate();
            rt_a.frame(0.01);
            assert!(hit_b.get_at_wall("refreshed", t0 + Duration::from_secs(10)).is_some());
            rt_a.invalidate();
            rt_a.frame(0.01);
            hit_b.insert_at_wall("active", (), 128, t0 + Duration::from_secs(11));

            hit_b.trim_unused_at_wall(t0 + Duration::from_secs(20));
            assert!(hit_b.peek("untouched").is_none(), "untouched entry evicts at t = 20 s");
            assert!(hit_b.peek("refreshed").is_some(), "entry refreshed at t = 10 s stays warm at t = 20 s");
            assert!(hit_b.peek("active").is_some());

            hit_b.trim_unused_at_wall(t0 + Duration::from_secs(26));
            assert!(hit_b.peek("refreshed").is_none(), "refreshed entry evicts at t = 26 s (>= 15 s from hit)");
            assert!(hit_b.peek("active").is_some());
        })
        .join()
        .unwrap();
    }
}
