//! The bitmap cache behind display math, the record of which sources finished rendering, and
//! the rows that wait on them. Each is bounded, and drops its least recently used entries one at a
//! time with ordered indexes rather than scanning or emptying itself.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::hash::BuildHasherDefault;
use std::rc::Rc;
use rune::Color;

use super::{BorrowedMathKey, MathKey, MathKeyRef, MathSrcKey, MathSrcRef, MathStatus, RenderedMath};

/// Rust-heap breakdown gauge for math rendering: cached RGBA bitmaps, live native `wasmi`
/// sandbox bytes (compiled module + guest linear memory), and the inflated KaTeX font pack.
pub(super) static MATH_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.kit.math");

/// Cached entries (ready + failed) kept for rows that aren't showing them; what the last two commits
/// drew and what is still rendering are never evicted, so a screen of math may go over it.
const MAX_CACHE_ENTRIES: usize = 256;
/// RGBA bytes kept the same way beyond the active `KEEP_COMMITS` window (one bitmap is at most
/// 4 MiB; typical rendered equations are 10–150 KiB).
const MAX_CACHE_BYTES: usize = 8 * 1024 * 1024;
/// Commits a bitmap stays after a view drew it or it finished, whatever the caps.
const KEEP_COMMITS: u64 = 16;
/// Sources whose last finish is remembered, and the bytes of their text.
const MAX_FINISHED: usize = 4096;
const MAX_FINISHED_BYTES: usize = 1024 * 1024;
/// What one remembered source costs besides its text: its key in two maps and its count.
const FINISHED_OVERHEAD: usize = 64;
/// Rows whose waiting sources are remembered ([`super::collect`]).
const MAX_ROWS: usize = 4096;

pub(super) enum CacheEntry {
    Pending,
    Failed,
    Ready(RenderedMath),
}

pub(super) struct Cached {
    pub(super) entry: CacheEntry,
    /// The UI thread's [`rune::commit_generation`] when a view last drew it.
    pub(super) used: u64,
    /// Its place in [`MathCache::order`].
    tick: u64,
}

/// A render the worker queue had no room for, sent when it has.
pub(super) struct Waiting {
    pub(super) key: MathKey,
    pub(super) em_pt: f32,
    pub(super) ink: Color,
    pub(super) scale: f32,
}

/// A least-recently-used ring: keys by the tick they were last touched at, plus the next tick.
///
/// The cache's entries, the finished-source counts and the waiting rows each keep one, and each
/// advances it only when it touches or inserts a key.
struct Lru<K> {
    order: BTreeMap<u64, K>,
    tick: u64,
}

impl<K> Lru<K> {
    fn new() -> Self {
        Lru { order: BTreeMap::new(), tick: 0 }
    }

    fn push(&mut self, key: K) -> u64 {
        self.tick += 1;
        self.order.insert(self.tick, key);
        self.tick
    }

    /// Moves the entry at `old` to the newest tick, reusing its key; `fallback` builds one only
    /// when the entry is gone, so touching an existing row never allocates.
    fn move_to(&mut self, old: u64, fallback: impl FnOnce() -> K) -> u64 {
        let key = self.order.remove(&old).unwrap_or_else(fallback);
        self.push(key)
    }

    fn remove(&mut self, at: u64) -> Option<K> {
        self.order.remove(&at)
    }

    fn pop_first(&mut self) -> Option<(u64, K)> {
        self.order.pop_first()
    }

    fn iter(&self) -> impl Iterator<Item = &K> {
        self.order.values()
    }

    fn len(&self) -> usize {
        self.order.len()
    }
}

impl<K> Default for Lru<K> {
    fn default() -> Self {
        Lru::new()
    }
}

pub(super) struct MathCache {
    pub(super) entries: HashMap<MathKey, Cached>,
    /// Every entry by the tick it was last touched at, least recently used first.
    order: Lru<MathKey>,
    pub(super) rendered_srcs: HashMap<MathSrcKey, usize>,
    total_bytes: usize,
    /// The latest commit a view drew math in.
    pub(super) commit: u64,
    /// When each source last finished (ready or failed): a row that drew a source still rendering
    /// builds again once it moves, and only then.
    pub(super) finished: Finished,
    pub(super) waiting: VecDeque<Waiting>,
    gauge: procwatch::Lease,
}

impl Default for MathCache {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: Lru::default(),
            rendered_srcs: HashMap::new(),
            total_bytes: 0,
            commit: 0,
            finished: Finished::default(),
            waiting: VecDeque::new(),
            gauge: procwatch::Lease::empty(&MATH_GAUGE),
        }
    }
}

impl MathCache {
    /// Looks up `lookup` without allocating an `Arc<str>`, updates `used`, and promotes ready
    /// entries to most recently used in one table lookup.
    pub(super) fn hit_borrowed(&mut self, lookup: &BorrowedMathKey<'_>, commit: u64) -> Option<MathStatus> {
        let MathCache { entries, order, .. } = self;
        let c = entries.get_mut(lookup as &dyn MathKeyRef)?;
        c.used = commit;
        let status = match &c.entry {
            CacheEntry::Ready(r) => MathStatus::Ready(r.clone()),
            CacheEntry::Pending => MathStatus::Pending,
            CacheEntry::Failed => MathStatus::Failed,
        };
        if matches!(status, MathStatus::Ready(_)) {
            c.tick = order.move_to(c.tick, || lookup.to_owned_key());
        }
        Some(status)
    }

    /// Marks `key` most recently used.
    #[cfg(test)]
    pub(super) fn touch(&mut self, key: &MathKey) {
        let Some(c) = self.entries.get_mut(key) else { return };
        c.tick = self.order.move_to(c.tick, || (*key).clone());
    }

    #[inline]
    pub(super) fn is_rendered_styled(&self, src: &str, display: bool) -> bool {
        let lookup = (src, display);
        self.rendered_srcs.contains_key(&lookup as &dyn MathSrcRef)
    }

    fn take_entry(&mut self, key: &MathKey) -> Option<RenderedMath> {
        let c = self.entries.remove(key)?;
        let _ = self.order.remove(c.tick);
        if let CacheEntry::Ready(r) = c.entry {
            self.total_bytes = self.total_bytes.saturating_sub(r.byte_len);
            let lookup = (key.src.as_ref(), key.display);
            if let Some(count) = self.rendered_srcs.get_mut(&lookup as &dyn MathSrcRef) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.rendered_srcs.remove(&lookup as &dyn MathSrcRef);
                }
            }
            return Some(r);
        }
        None
    }

    pub(super) fn remove_entry(&mut self, key: &MathKey) {
        let dropped = self.take_entry(key);
        if dropped.is_some() {
            self.gauge.set(self.total_bytes);
        }
        drop(dropped);
    }

    /// Whether `key` may go to make room: not still rendering, and neither drawn nor finished within
    /// the last `KEEP_COMMITS` commits (on screen, or about to be: every window commits once per
    /// finish). Eviction never wakes a window or moves a row's version: a row showing the bitmap
    /// keeps its pixels, and only a row that builds again asks for it anew.
    fn evictable(&self, key: &MathKey) -> bool {
        self.entries.get(key).is_some_and(|c| !matches!(c.entry, CacheEntry::Pending) && c.used.saturating_add(KEEP_COMMITS) < self.commit)
    }

    #[cfg(test)]
    pub(super) fn insert(&mut self, key: MathKey, entry: CacheEntry) {
        drop(self.insert_returning_evicted(key, entry));
    }

    pub(super) fn insert_returning_evicted(&mut self, key: MathKey, entry: CacheEntry) -> Vec<RenderedMath> {
        let used = self.commit;
        let mut evicted = Vec::new();
        if let Some(prev) = self.take_entry(&key) {
            evicted.push(prev);
        }
        if let CacheEntry::Ready(ref r) = entry {
            self.total_bytes = self.total_bytes.saturating_add(r.byte_len);
            *self.rendered_srcs.entry(key.src_key()).or_insert(0) += 1;
        }
        let tick = self.order.push(key.clone());
        self.entries.insert(key.clone(), Cached { entry, used, tick });
        while self.entries.len() > MAX_CACHE_ENTRIES || self.total_bytes > MAX_CACHE_BYTES {
            let Some(oldest) = self.order.iter().find(|k| **k != key && self.evictable(k)).cloned() else { break };
            if let Some(old) = self.take_entry(&oldest) {
                evicted.push(old);
            }
        }
        self.gauge.set(self.total_bytes);
        evicted
    }

    pub(super) fn take_bitmaps(&mut self) -> Vec<RenderedMath> {
        let mut dropped = Vec::new();
        let MathCache { entries, order, rendered_srcs, total_bytes, gauge, .. } = self;
        entries.retain(|k, v| {
            if !matches!(v.entry, CacheEntry::Ready(_)) {
                return true;
            }
            let _ = order.remove(v.tick);
            if let CacheEntry::Ready(r) = std::mem::replace(&mut v.entry, CacheEntry::Failed) {
                *total_bytes = total_bytes.saturating_sub(r.byte_len);
                let lookup = (k.src.as_ref(), k.display);
                if let Some(count) = rendered_srcs.get_mut(&lookup as &dyn MathSrcRef) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        rendered_srcs.remove(&lookup as &dyn MathSrcRef);
                    }
                }
                dropped.push(r);
            }
            false
        });
        gauge.set(*total_bytes);
        let cap = (self.entries.len().saturating_mul(2)).max(8);
        if self.entries.capacity() > cap {
            self.entries.shrink_to(cap);
        }
        let src_cap = (self.rendered_srcs.len().saturating_mul(2)).max(8);
        if self.rendered_srcs.capacity() > src_cap {
            self.rendered_srcs.shrink_to(src_cap);
        }
        dropped
    }

    /// Drops negatively cached `Failed` entries so equations can retry after the web math asset
    /// base URL changes. Returns `true` if any entry was removed.
    #[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
    pub(super) fn clear_failed(&mut self) -> bool {
        let MathCache { entries, order, .. } = self;
        let before = entries.len();
        entries.retain(|_, v| {
            if !matches!(v.entry, CacheEntry::Failed) {
                return true;
            }
            let _ = order.remove(v.tick);
            false
        });
        entries.len() != before
    }

    #[cfg(test)]
    pub(super) fn clear_bitmaps(&mut self) {
        drop(self.take_bitmaps());
    }

    #[cfg(test)]
    pub(super) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }

    #[cfg(test)]
    pub(super) fn lru_keys(&self) -> Vec<MathKey> {
        self.order.iter().cloned().collect()
    }
}

/// The finish count each `(source, display)` pair last finished at, bounded in entries and bytes,
/// the oldest finish dropped first.
pub(super) struct Finished {
    by_src: HashMap<MathSrcKey, u64>,
    /// Sources by the count they last finished at, oldest first.
    order: Lru<MathSrcKey>,
    /// Renders finished so far.
    count: u64,
    /// The newest count dropped: a source no longer listed reads as it, so a row that waited on
    /// a finish since dropped still sees its count move.
    floor: u64,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for Finished {
    fn default() -> Self {
        Finished::with_limits(MAX_FINISHED, MAX_FINISHED_BYTES)
    }
}

impl Finished {
    pub(super) fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Finished { by_src: HashMap::new(), order: Lru::new(), count: 0, floor: 0, bytes: 0, max_entries, max_bytes }
    }

    /// The count `(src, display)` last finished at, or the floor when it isn't listed.
    pub(super) fn get(&self, src: &str, display: bool) -> u64 {
        let lookup = (src, display);
        self.by_src.get(&lookup as &dyn MathSrcRef).copied().unwrap_or(self.floor)
    }

    /// `key` finished: it gets the next count, and the oldest go past the bounds.
    pub(super) fn record(&mut self, key: MathSrcKey) {
        self.count += 1;
        let n = self.count;
        match self.by_src.insert(key.clone(), n) {
            Some(old) => {
                self.order.move_to(old, || key);
            }
            None => {
                self.bytes += key.src.len() + FINISHED_OVERHEAD;
                self.order.push(key);
            }
        }
        while self.order.len() > 1 && (self.by_src.len() > self.max_entries || self.bytes > self.max_bytes) {
            let Some((at, oldest)) = self.order.pop_first() else { break };
            self.drop_src(at, &oldest);
        }
    }

    /// Advances the finish floor past every prior count and clears per-source entries so rows that
    /// saw a deferred `Pending` miss while resting re-poll on resume without moving settled rows.
    pub(super) fn bump_all(&mut self) {
        self.count += 1;
        self.floor = self.count;
        self.by_src.clear();
        self.order.order.clear();
        self.order.tick = self.count;
        self.bytes = 0;
    }

    /// Keeps only the `(src, display)` keys `keep` says to.
    pub(super) fn retain(&mut self, keep: impl Fn(&MathSrcKey) -> bool) {
        let Finished { by_src, order, floor, bytes, .. } = self;
        order.order.retain(|&at, sk| {
            if keep(sk) {
                return true;
            }
            by_src.remove(sk);
            *bytes = bytes.saturating_sub(sk.src.len() + FINISHED_OVERHEAD);
            *floor = (*floor).max(at);
            false
        });
    }

    fn drop_src(&mut self, at: u64, key: &MathSrcKey) {
        self.by_src.remove(key);
        self.bytes = self.bytes.saturating_sub(key.src.len() + FINISHED_OVERHEAD);
        self.floor = self.floor.max(at);
    }

    /// Brings each waiting `(src, display)` key's count up to date; true when any moved.
    pub(super) fn advance(&self, waiting: &mut [(MathSrcKey, u64)]) -> bool {
        let mut moved = false;
        for (sk, at) in waiting {
            let now = self.get(&sk.src, sk.display);
            if now != *at {
                *at = now;
                moved = true;
            }
        }
        moved
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.by_src.len()
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }
}

/// A row's `(src, display)` keys that were still rendering when it last built, each with the
/// finish count it had then, and how many times one of them has finished since rows began.
struct Row {
    waiting: Vec<(MathSrcKey, u64)>,
    version: u64,
    tick: u64,
}

type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<rune_motion::Fx>>;

/// The rows [`super::collect`] built, keyed per runtime id and row key, with the least recently
/// built or waiting row dropped first across all runtimes on this thread.
pub(super) struct Rows {
    rows: FxHashMap<u64, FxHashMap<Rc<str>, Row>>,
    order: Lru<(u64, Rc<str>)>,
    count: usize,
    max: usize,
}

impl Default for Rows {
    fn default() -> Self {
        Rows::with_limit(MAX_ROWS)
    }
}

impl Rows {
    pub(super) fn with_limit(max: usize) -> Self {
        Rows { rows: FxHashMap::default(), order: Lru::new(), count: 0, max: max.max(1) }
    }

    /// Row `(runtime_id, key)` built again, drawing `waiting` while it rendered.
    pub(super) fn set_waiting(&mut self, runtime_id: u64, key: &str, waiting: Vec<(MathSrcKey, u64)>) {
        if let Some(row) = self.rows.get_mut(&runtime_id).and_then(|by_key| by_key.get_mut(key)) {
            row.waiting = waiting;
            row.tick = self.order.move_to(row.tick, || (runtime_id, Rc::from(key)));
            return;
        }
        while self.count >= self.max {
            let Some((_, (old_rt, oldest))) = self.order.pop_first() else { break };
            if let Some(by_key) = self.rows.get_mut(&old_rt) {
                if by_key.remove(&oldest).is_some() {
                    self.count -= 1;
                }
                if by_key.is_empty() {
                    self.rows.remove(&old_rt);
                }
            }
        }
        let key: Rc<str> = Rc::from(key);
        let tick = self.order.push((runtime_id, key.clone()));
        self.rows.entry(runtime_id).or_default().insert(key, Row { waiting, version: 0, tick });
        self.count += 1;
    }

    /// Row `(runtime_id, key)`'s version, moved when `advance` says a source it waits on finished.
    /// A row still waiting counts as used, so it isn't dropped before the finish it waits for.
    pub(super) fn version(
        &mut self,
        runtime_id: u64,
        key: &str,
        advance: impl FnOnce(&mut [(MathSrcKey, u64)]) -> bool,
    ) -> u64 {
        let Some(row) = self.rows.get_mut(&runtime_id).and_then(|by_key| by_key.get_mut(key)) else {
            return 0;
        };
        if row.waiting.is_empty() {
            return row.version;
        }
        row.tick = self.order.move_to(row.tick, || (runtime_id, Rc::from(key)));
        if advance(&mut row.waiting) {
            row.version = row.version.wrapping_add(1);
        }
        row.version
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        debug_assert_eq!(self.count, self.rows.values().map(HashMap::len).sum::<usize>());
        self.count
    }

    #[cfg(test)]
    pub(super) fn runtime_buckets(&self) -> usize {
        self.rows.len()
    }

    #[cfg(test)]
    pub(super) fn contains(&self, runtime_id: u64, key: &str) -> bool {
        self.rows.get(&runtime_id).is_some_and(|by_key| by_key.contains_key(key))
    }
}
