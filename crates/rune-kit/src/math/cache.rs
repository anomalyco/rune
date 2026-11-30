//! The bitmap cache behind display math, the record of which sources finished rendering, and
//! the rows that wait on them. Each is bounded, and drops its least recently used entries one at a
//! time with ordered indexes rather than scanning or emptying itself.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;

use rune::Color;

use super::{MathKey, RenderedMath};

/// Cached entries (ready + failed) kept for rows that aren't showing them; what the last two commits
/// drew and what is still rendering are never evicted, so a screen of math may go over it.
const MAX_CACHE_ENTRIES: usize = 256;
/// RGBA bytes kept the same way: about two screens of a 2560×1440 window full of math (one bitmap is
/// at most 4 MiB).
const MAX_CACHE_BYTES: usize = 32 * 1024 * 1024;
/// Commits a bitmap stays after a view drew it or it finished, whatever the caps.
const KEEP_COMMITS: u64 = 16;
/// Sources whose last finish is remembered, and the bytes of their text.
const MAX_FINISHED: usize = 4096;
const MAX_FINISHED_BYTES: usize = 4 * 1024 * 1024;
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

#[derive(Default)]
pub(super) struct MathCache {
    pub(super) entries: HashMap<MathKey, Cached>,
    /// Every entry by the tick it was last touched at, least recently used first.
    order: BTreeMap<u64, MathKey>,
    tick: u64,
    pub(super) rendered_srcs: HashMap<Arc<str>, usize>,
    total_bytes: usize,
    /// The latest commit a view drew math in.
    pub(super) commit: u64,
    /// When each source last finished (ready or failed): a row that drew a source still rendering
    /// builds again once it moves, and only then.
    pub(super) finished: Finished,
    pub(super) waiting: VecDeque<Waiting>,
}

impl MathCache {
    /// Marks `key` most recently used.
    pub(super) fn touch(&mut self, key: &MathKey) {
        let Some(c) = self.entries.get_mut(key) else { return };
        self.tick += 1;
        let k = self.order.remove(&c.tick).unwrap_or_else(|| key.clone());
        c.tick = self.tick;
        self.order.insert(self.tick, k);
    }

    pub(super) fn remove_entry(&mut self, key: &MathKey) {
        let Some(c) = self.entries.remove(key) else { return };
        self.order.remove(&c.tick);
        if let CacheEntry::Ready(r) = c.entry {
            self.total_bytes = self.total_bytes.saturating_sub(r.byte_len);
            if let Some(count) = self.rendered_srcs.get_mut(&key.src) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.rendered_srcs.remove(&key.src);
                }
            }
        }
    }

    /// Whether `key` may go to make room: not still rendering, and neither drawn nor finished within
    /// the last `KEEP_COMMITS` commits (on screen, or about to be: every window commits once per
    /// finish). Eviction never wakes a window or moves a row's version: a row showing the bitmap
    /// keeps its pixels, and only a row that builds again asks for it anew.
    fn evictable(&self, key: &MathKey) -> bool {
        self.entries.get(key).is_some_and(|c| !matches!(c.entry, CacheEntry::Pending) && c.used.saturating_add(KEEP_COMMITS) < self.commit)
    }

    pub(super) fn insert(&mut self, key: MathKey, entry: CacheEntry) {
        let used = self.commit;
        self.remove_entry(&key);
        if let CacheEntry::Ready(ref r) = entry {
            self.total_bytes = self.total_bytes.saturating_add(r.byte_len);
            *self.rendered_srcs.entry(key.src.clone()).or_insert(0) += 1;
        }
        self.tick += 1;
        self.order.insert(self.tick, key.clone());
        self.entries.insert(key.clone(), Cached { entry, used, tick: self.tick });
        while self.entries.len() > MAX_CACHE_ENTRIES || self.total_bytes > MAX_CACHE_BYTES {
            let Some(oldest) = self.order.values().find(|k| **k != key && self.evictable(k)).cloned() else { break };
            self.remove_entry(&oldest);
        }
    }

    pub(super) fn clear_bitmaps(&mut self) {
        let ready_keys: Vec<MathKey> = self
            .entries
            .iter()
            .filter(|(_, v)| matches!(v.entry, CacheEntry::Ready(_)))
            .map(|(k, _)| k.clone())
            .collect();
        for k in &ready_keys {
            self.remove_entry(k);
        }
    }

    #[cfg(test)]
    pub(super) fn lru_keys(&self) -> Vec<MathKey> {
        self.order.values().cloned().collect()
    }
}

/// The finish count each source last finished at, bounded in sources and bytes, the oldest
/// finish dropped first.
pub(super) struct Finished {
    by_src: HashMap<Arc<str>, u64>,
    /// Sources by the count they last finished at, oldest first.
    order: BTreeMap<u64, Arc<str>>,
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
        Finished { by_src: HashMap::new(), order: BTreeMap::new(), count: 0, floor: 0, bytes: 0, max_entries, max_bytes }
    }

    /// The count `src` last finished at, or the floor when it isn't listed.
    pub(super) fn get(&self, src: &str) -> u64 {
        self.by_src.get(src).copied().unwrap_or(self.floor)
    }

    /// `src` finished: it gets the next count, and the oldest go past the bounds.
    pub(super) fn record(&mut self, src: Arc<str>) {
        self.count += 1;
        let n = self.count;
        match self.by_src.insert(src.clone(), n) {
            Some(old) => {
                self.order.remove(&old);
            }
            None => self.bytes += src.len() + FINISHED_OVERHEAD,
        }
        self.order.insert(n, src);
        while self.order.len() > 1 && (self.by_src.len() > self.max_entries || self.bytes > self.max_bytes) {
            let Some((at, oldest)) = self.order.pop_first() else { break };
            self.drop_src(at, &oldest);
        }
    }

    /// Keeps only the sources `keep` says to.
    pub(super) fn retain(&mut self, keep: impl Fn(&Arc<str>) -> bool) {
        let gone: Vec<(u64, Arc<str>)> = self.order.iter().filter(|(_, s)| !keep(s)).map(|(&n, s)| (n, s.clone())).collect();
        for (at, src) in gone {
            self.order.remove(&at);
            self.drop_src(at, &src);
        }
    }

    fn drop_src(&mut self, at: u64, src: &Arc<str>) {
        self.by_src.remove(src);
        self.bytes = self.bytes.saturating_sub(src.len() + FINISHED_OVERHEAD);
        self.floor = self.floor.max(at);
    }

    /// Brings each waiting source's count up to date; true when any moved.
    pub(super) fn advance(&self, waiting: &mut [(Arc<str>, u64)]) -> bool {
        let mut moved = false;
        for (src, at) in waiting {
            let now = self.get(src);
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

/// A row's sources that were still rendering when it last built, each with the finish count it had
/// then, and how many times one of them has finished since rows began.
struct Row {
    waiting: Vec<(Arc<str>, u64)>,
    version: u64,
    tick: u64,
}

/// The rows [`super::collect`] built, the least recently built or waiting dropped first.
pub(super) struct Rows {
    rows: HashMap<Rc<str>, Row>,
    order: BTreeMap<u64, Rc<str>>,
    tick: u64,
    max: usize,
}

impl Default for Rows {
    fn default() -> Self {
        Rows::with_limit(MAX_ROWS)
    }
}

impl Rows {
    pub(super) fn with_limit(max: usize) -> Self {
        Rows { rows: HashMap::new(), order: BTreeMap::new(), tick: 0, max: max.max(1) }
    }

    /// Row `key` built again, drawing `waiting` while it rendered.
    pub(super) fn set_waiting(&mut self, key: &str, waiting: Vec<(Arc<str>, u64)>) {
        self.tick += 1;
        if let Some(row) = self.rows.get_mut(key) {
            row.waiting = waiting;
            Self::move_to(&mut self.order, row, self.tick);
            return;
        }
        while self.rows.len() >= self.max {
            let Some((_, oldest)) = self.order.pop_first() else { break };
            self.rows.remove(&oldest);
        }
        let key: Rc<str> = Rc::from(key);
        self.order.insert(self.tick, key.clone());
        self.rows.insert(key, Row { waiting, version: 0, tick: self.tick });
    }

    /// Row `key`'s version, moved when `advance` says a source it waits on finished. A row still
    /// waiting counts as used, so it isn't dropped before the finish it waits for.
    pub(super) fn version(&mut self, key: &str, advance: impl FnOnce(&mut [(Arc<str>, u64)]) -> bool) -> u64 {
        let Some(row) = self.rows.get_mut(key) else { return 0 };
        if row.waiting.is_empty() {
            return row.version;
        }
        self.tick += 1;
        Self::move_to(&mut self.order, row, self.tick);
        if advance(&mut row.waiting) {
            row.version = row.version.wrapping_add(1);
        }
        row.version
    }

    fn move_to(order: &mut BTreeMap<u64, Rc<str>>, row: &mut Row, tick: u64) {
        if let Some(k) = order.remove(&row.tick) {
            order.insert(tick, k);
        }
        row.tick = tick;
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    #[cfg(test)]
    pub(super) fn contains(&self, key: &str) -> bool {
        self.rows.contains_key(key)
    }
}
