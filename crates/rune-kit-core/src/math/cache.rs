//! The bitmap cache behind display math, the record of which sources finished rendering, and
//! the rows that wait on them. Each is bounded, and drops its least recently used entries one at a
//! time with ordered indexes rather than scanning or emptying itself.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::hash::BuildHasherDefault;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use rune::{Color, Pixels};

use super::{
    BorrowedMathKey, CACHE, MAX_WAITING, MathKey, MathKeyRef, MathSrcKey, MathSrcRef, MathStatus,
    RESTING_ALL, RenderedMath, cache,
};

/// Rust-heap breakdown gauge for math rendering: cached RGBA bitmaps, live native `wasmi`
/// sandbox bytes (compiled module + guest linear memory), and the inflated KaTeX font pack.
pub(super) static MATH_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.kit.math");

/// Cached entries (ready + failed) kept for rows that aren't showing them; what the last two commits
/// drew and what is still rendering are never evicted, so a screen of math may go over it.
const MAX_CACHE_ENTRIES: usize = 256;
/// Logical RGBA8 bytes kept the same way beyond the active `KEEP_COMMITS` window (one bitmap is at
/// most 4 MiB; typical rendered equations are 10–150 KiB). GPU-only handles release their duplicate
/// CPU RGBA8 bytes (tracked under `rune.image.caches`) after GPU upload; keeping `byte_len` as
/// `w * h * 4` continues to bound GPU atlas residency pinned by cached handles.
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
/// Maximum automatic retry attempts after a transient GPU-only reload failure (`None`).
pub(super) const MAX_RELOAD_RETRIES: u8 = 2;
/// Maximum automatic retry attempts after a transient render deadline timeout.
pub(super) const MAX_TIMEOUT_RETRIES: u8 = 2;

pub(super) enum CacheEntry {
    Pending,
    /// Deterministic failure (invalid TeX, trap, OOM, fuel/cap breach): retained across `rest()`.
    Failed,
    /// Exhausted transient deadline retries: suppresses re-enqueue while active, cleared on `rest()`.
    TimedOut,
    Ready(RenderedMath),
}

pub(super) struct Cached {
    pub(super) entry: CacheEntry,
    /// The UI thread's [`rune::commit_generation`] when a view last drew it.
    pub(super) used: u64,
    /// Its stable slot index in [`MathCache::order`].
    slot: u32,
}

/// A render the worker queue had no room for, or a timed-out render waiting to retry, sent when it has.
pub(super) struct Waiting {
    pub(super) key: MathKey,
    pub(super) em_pt: f32,
    pub(super) ink: Color,
    pub(super) scale: f32,
    pub(super) retries: u8,
}

/// A deferred GPU-only reload parked during rest, queue saturation, or transient failure retry.
pub(super) struct WaitingReload {
    pub(super) key: MathKey,
    pub(super) target: Pixels,
    pub(super) retries: u8,
}

enum PushReload { Queued, Duplicate, Full }

/// Sentinel slot index representing no neighbor, an empty end, or the end of the free list.
const NONE: u32 = u32::MAX;

enum LruSlot<K> {
    Occupied { key: K, prev: u32, next: u32 },
    Free { next: u32 },
}

/// An `O(1)` least-recently-used list backed by a free-list arena (`head` = oldest,
/// `tail` = newest).
///
/// The cache's entries, the finished-source counts and the waiting rows each keep one. Each
/// resident entry retains a stable `u32` slot index so touching it only updates neighbor links
/// with zero allocations and zero key moves.
struct Lru<K> {
    slots: Vec<LruSlot<K>>,
    free_head: u32,
    head: u32,
    tail: u32,
    len: usize,
}

impl<K> Lru<K> {
    fn new() -> Self {
        Lru { slots: Vec::new(), free_head: NONE, head: NONE, tail: NONE, len: 0 }
    }

    fn push(&mut self, key: K) -> u32 {
        let prev = self.tail;
        let entry = LruSlot::Occupied { key, prev, next: NONE };
        let idx = if self.free_head != NONE {
            let idx = self.free_head;
            let LruSlot::Free { next } = std::mem::replace(&mut self.slots[idx as usize], entry) else {
                unreachable!("LRU free list pointed to an occupied slot");
            };
            self.free_head = next;
            idx
        } else {
            assert!(self.slots.len() < NONE as usize, "LRU arena exceeded u32::MAX slots");
            let idx = self.slots.len() as u32;
            self.slots.push(entry);
            idx
        };
        if prev == NONE {
            self.head = idx;
        } else if let Some(LruSlot::Occupied { next, .. }) = self.slots.get_mut(prev as usize) {
            *next = idx;
        }
        self.tail = idx;
        self.len += 1;
        idx
    }

    /// Moves the resident entry at `idx` to `tail` (most recently used) without moving its key.
    #[inline]
    fn touch(&mut self, idx: u32) {
        if idx == self.tail {
            debug_assert!(
                idx != NONE && matches!(self.slots.get(idx as usize), Some(LruSlot::Occupied { .. })),
                "Lru::touch called on invalid or free tail slot {idx}",
            );
            return;
        }
        let Some(LruSlot::Occupied { prev, next, .. }) = self.slots.get(idx as usize) else {
            debug_assert!(false, "Lru::touch called on invalid or free slot {idx}");
            return;
        };
        let (prev, next) = (*prev, *next);
        self.unlink_neighbors(prev, next);
        let old_tail = self.tail;
        if old_tail == NONE {
            self.head = idx;
        } else if let Some(LruSlot::Occupied { next: tail_next, .. }) = self.slots.get_mut(old_tail as usize) {
            *tail_next = idx;
        }
        if let Some(LruSlot::Occupied { prev: cur_prev, next: cur_next, .. }) = self.slots.get_mut(idx as usize) {
            *cur_prev = old_tail;
            *cur_next = NONE;
        }
        self.tail = idx;
    }

    fn remove(&mut self, idx: u32) -> Option<K> {
        let Some(slot) = self.slots.get_mut(idx as usize) else {
            debug_assert!(false, "Lru::remove called on out-of-bounds slot {idx}");
            return None;
        };
        match std::mem::replace(slot, LruSlot::Free { next: self.free_head }) {
            LruSlot::Occupied { key, prev, next } => {
                self.free_head = idx;
                self.len -= 1;
                self.unlink_neighbors(prev, next);
                Some(key)
            }
            free @ LruSlot::Free { .. } => {
                *slot = free;
                debug_assert!(false, "Lru::remove called on free slot {idx}");
                None
            }
        }
    }

    fn pop_lru(&mut self) -> Option<K> {
        if self.head == NONE {
            return None;
        }
        self.remove(self.head)
    }

    #[inline]
    fn unlink_neighbors(&mut self, prev: u32, next: u32) {
        if prev == NONE {
            self.head = next;
        } else if let Some(LruSlot::Occupied { next: prev_next, .. }) = self.slots.get_mut(prev as usize) {
            *prev_next = next;
        }
        if next == NONE {
            self.tail = prev;
        } else if let Some(LruSlot::Occupied { prev: next_prev, .. }) = self.slots.get_mut(next as usize) {
            *next_prev = prev;
        }
    }

    fn iter(&self) -> impl Iterator<Item = &K> {
        let mut cur = self.head;
        std::iter::from_fn(move || {
            if cur == NONE {
                return None;
            }
            let LruSlot::Occupied { key, next, .. } = self.slots.get(cur as usize)? else {
                return None;
            };
            cur = *next;
            Some(key)
        })
    }

    #[inline]
    fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.free_head = NONE;
        self.head = NONE;
        self.tail = NONE;
        self.len = 0;
    }

    fn clear_and_shrink(&mut self) {
        self.clear();
        self.slots.shrink_to(0);
    }
}

impl<K> Default for Lru<K> {
    fn default() -> Self {
        Lru::new()
    }
}

pub(super) struct MathCache {
    pub(super) entries: HashMap<MathKey, Cached>,
    /// Every entry in recency order, least recently used first.
    order: Lru<MathKey>,
    pub(super) rendered_srcs: HashMap<MathSrcKey, usize>,
    total_bytes: usize,
    /// The latest commit a view drew math in.
    pub(super) commit: u64,
    /// When each source last finished (ready or failed): a row that drew a source still rendering
    /// builds again once it moves, and only then.
    pub(super) finished: Finished,
    pub(super) waiting: VecDeque<Waiting>,
    pub(super) waiting_reloads: VecDeque<WaitingReload>,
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
            waiting_reloads: VecDeque::new(),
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
            CacheEntry::Failed | CacheEntry::TimedOut => MathStatus::Failed,
        };
        if matches!(status, MathStatus::Ready(_)) {
            order.touch(c.slot);
        }
        Some(status)
    }

    /// Marks `key` most recently used.
    #[cfg(test)]
    pub(super) fn touch(&mut self, key: &MathKey) {
        let Some(c) = self.entries.get(key) else { return };
        self.order.touch(c.slot);
    }

    #[inline]
    pub(super) fn is_rendered_styled(&self, src: &str, display: bool) -> bool {
        let lookup = (src, display);
        self.rendered_srcs.contains_key(&lookup as &dyn MathSrcRef)
    }

    fn take_entry(&mut self, key: &MathKey) -> Option<RenderedMath> {
        let c = self.entries.remove(key)?;
        self.order.remove(c.slot);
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
        let slot = self.order.push(key.clone());
        self.entries.insert(key.clone(), Cached { entry, used, slot });
        while self.entries.len() > MAX_CACHE_ENTRIES || self.total_bytes > MAX_CACHE_BYTES {
            let Some(oldest) = self.order.iter().find(|k| **k != key && self.evictable(k)).cloned() else { break };
            if let Some(old) = self.take_entry(&oldest) {
                evicted.push(old);
            }
        }
        self.gauge.set(self.total_bytes);
        evicted
    }

    pub(super) fn take_bitmaps(&mut self) -> (Vec<RenderedMath>, bool) {
        let (mut dropped, mut cleared_timed_out) = (Vec::new(), false);
        let MathCache { entries, order, rendered_srcs, total_bytes, gauge, .. } = self;
        entries.retain(|k, v| {
            match &v.entry {
                CacheEntry::Pending | CacheEntry::Failed => return true,
                CacheEntry::TimedOut => { order.remove(v.slot); cleared_timed_out = true; return false; }
                CacheEntry::Ready(_) => {}
            }
            order.remove(v.slot);
            if let CacheEntry::Ready(r) = std::mem::replace(&mut v.entry, CacheEntry::Failed) {
                *total_bytes = total_bytes.saturating_sub(r.byte_len);
                let lookup = (k.src.as_ref(), k.display);
                if let Some(count) = rendered_srcs.get_mut(&lookup as &dyn MathSrcRef) {
                    *count = count.saturating_sub(1);
                    if *count == 0 { rendered_srcs.remove(&lookup as &dyn MathSrcRef); }
                }
                dropped.push(r);
            }
            false
        });
        gauge.set(*total_bytes);
        let cap = (self.entries.len().saturating_mul(2)).max(8);
        if self.entries.capacity() > cap { self.entries.shrink_to(cap); }
        let src_cap = (self.rendered_srcs.len().saturating_mul(2)).max(8);
        if self.rendered_srcs.capacity() > src_cap { self.rendered_srcs.shrink_to(src_cap); }
        if self.order.is_empty() { self.order.clear_and_shrink(); }
        (dropped, cleared_timed_out)
    }

    /// Drops negatively cached `Failed` and `TimedOut` entries so equations can retry after the
    /// web math asset base URL changes. Returns `true` if any entry was removed.
    #[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
    pub(super) fn clear_failed(&mut self) -> bool {
        let MathCache { entries, order, .. } = self;
        let before = entries.len();
        entries.retain(|_, v| {
            if !matches!(v.entry, CacheEntry::Failed | CacheEntry::TimedOut) { return true; }
            order.remove(v.slot);
            false
        });
        if order.is_empty() { order.clear_and_shrink(); }
        entries.len() != before
    }

    #[cfg(test)]
    pub(super) fn clear_bitmaps(&mut self) {
        drop(self.take_bitmaps().0);
    }

    #[cfg(test)]
    pub(super) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }

    fn prune_waiting_reloads_locked(&mut self) { self.waiting_reloads.retain(|job| reload_needed(&job.target)); }

    fn push_waiting_reload(&mut self, job: WaitingReload) -> PushReload {
        if self.waiting_reloads.len() >= MAX_WAITING { self.prune_waiting_reloads_locked(); }
        if self.waiting_reloads.iter().any(|cur| Arc::ptr_eq(&cur.target.source, &job.target.source)) {
            return PushReload::Duplicate;
        }
        if self.waiting_reloads.len() >= MAX_WAITING { return PushReload::Full; }
        self.waiting_reloads.push_back(job);
        PushReload::Queued
    }

    fn pop_waiting_reload(&mut self) -> Option<WaitingReload> {
        while let Some(job) = self.waiting_reloads.pop_front() {
            if reload_needed(&job.target) { return Some(job); }
        }
        if self.waiting_reloads.capacity() > 0 { self.waiting_reloads.shrink_to(0); }
        None
    }

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub(super) fn take_waiting_reloads(&mut self) -> Vec<WaitingReload> {
        let drained = self.waiting_reloads.drain(..).collect();
        self.waiting_reloads.shrink_to(0);
        HAS_WAITING_RELOADS.store(false, Ordering::Release);
        drained
    }

    #[cfg(test)]
    pub(super) fn lru_keys(&self) -> Vec<MathKey> { self.order.iter().cloned().collect() }
}

/// Set/cleared under `CACHE`'s mutex so steady-state completions skip locking when no reload waits.
static HAS_WAITING_RELOADS: AtomicBool = AtomicBool::new(false);

/// Whether `target` still has an owner outside the caller's handle and lacks CPU RGBA8 bytes.
#[inline]
pub(super) fn reload_needed(target: &Pixels) -> bool {
    Arc::strong_count(&target.source) > 1 && target.with_rgba(|_, _, _| ()).is_none()
}

fn send_reload(key: MathKey, target: Pixels, retries: u8) -> bool {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    return super::sandbox::enqueue_reload(key, target, retries);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    return super::web_worker::enqueue_reload(key, target, retries);
}

fn record_waiting_reload(guard: &mut MathCache, key: MathKey, target: Pixels, retries: u8) -> Option<Pixels> {
    let overflow = match guard.push_waiting_reload(WaitingReload { key, target: target.clone(), retries }) {
        PushReload::Queued | PushReload::Duplicate => None,
        PushReload::Full => Some(target),
    };
    HAS_WAITING_RELOADS.store(!guard.waiting_reloads.is_empty(), Ordering::Release);
    overflow
}

fn park_reload(key: MathKey, target: Pixels, retries: u8, check_needed: bool) {
    let overflow = if let Ok(mut guard) = cache().lock() {
        if check_needed && !reload_needed(&target) { None } else { record_waiting_reload(&mut guard, key, target, retries) }
    } else {
        Some(target)
    };
    if let Some(target) = overflow { target.rearm_gpu_only_reload(); }
}

/// Parks `(key, target, retries)` in `waiting_reloads` while resting (re-arming `target` if full),
/// returning `Some((key, target))` when active so the caller may proceed immediately.
pub(super) fn defer_reload_if_resting(key: MathKey, target: Pixels, retries: u8) -> Option<(MathKey, Pixels)> {
    if !RESTING_ALL.load(Ordering::Acquire) { return Some((key, target)); }
    let overflow = match cache().lock() {
        Ok(mut guard) => {
            if !RESTING_ALL.load(Ordering::Acquire) { return Some((key, target)); }
            record_waiting_reload(&mut guard, key, target, retries)
        }
        Err(err) => { drop(err); Some(target) }
    };
    if let Some(target) = overflow { target.rearm_gpu_only_reload(); }
    None
}

/// Drops a pending non-reload `wasm32` render while resting without rasterizing or inflating fonts.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) fn discard_if_resting(key: MathKey) -> Option<MathKey> {
    if !RESTING_ALL.load(Ordering::Acquire) { return Some(key); }
    if let Ok(mut guard) = cache().lock() && RESTING_ALL.load(Ordering::Acquire) {
        let src_key = key.src_key();
        guard.remove_entry(&key);
        guard.finished.record(src_key);
        drop(guard);
        super::notify_clients();
        return None;
    }
    Some(key)
}

/// Non-blocking `Pixels::on_reload` handler: defers while resting, otherwise enqueues off-thread
/// re-rasterization (spilling to `waiting_reloads` when full, or re-arming if `MAX_WAITING` live).
pub(super) fn request_reload(key: &MathKey, target: &Pixels) {
    if !reload_needed(target) { return; }
    let Some((key, target)) = defer_reload_if_resting(key.clone(), target.clone(), 0) else { return };
    if !send_reload(key.clone(), target.clone(), 0) {
        park_reload(key, target, 0, true);
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if !RESTING_ALL.load(Ordering::Acquire) { pump_waiting_reloads(); }
    }
}

/// Restores GPU-only RGBA8 bytes onto `target` without bumping `generation`, defers on rest with
/// zero retained bytes, queues up to `MAX_RELOAD_RETRIES` retries on `None`, then evicts if stale.
pub(super) fn finish_reload(key: MathKey, target: Pixels, rendered: Option<(u32, u32, Vec<u8>)>, retries: u8) {
    let mut queued_retry = false;
    if reload_needed(&target) && let Some((key, target)) = defer_reload_if_resting(key, target, retries) {
        match rendered {
            Some((w, h, rgba)) => target.restore_gpu_only(w, h, rgba),
            None if retries < MAX_RELOAD_RETRIES => {
                park_reload(key, target, retries.saturating_add(1), false);
                queued_retry = true;
                super::notify_clients();
            }
            None => {
                let dropped = cache().lock().ok().and_then(|mut guard| {
                    let same = matches!(
                        guard.entries.get(&key).map(|c| &c.entry),
                        Some(CacheEntry::Ready(r)) if Arc::ptr_eq(&r.pixels.source, &target.source)
                    );
                    if !same { return None; }
                    let old = guard.take_entry(&key);
                    if old.is_some() {
                        let total = guard.total_bytes;
                        guard.gauge.set(total);
                    }
                    old
                });
                let evicted = dropped.is_some();
                drop(dropped);
                if evicted { super::notify_clients(); }
            }
        }
    }
    if !queued_retry && HAS_WAITING_RELOADS.load(Ordering::Acquire) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        pump_waiting_reloads();
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        super::notify_clients();
    }
}

/// Dispatches deferred GPU-only reloads while active and the worker queue has room.
pub(super) fn pump_waiting_reloads() {
    while !RESTING_ALL.load(Ordering::Acquire) && HAS_WAITING_RELOADS.load(Ordering::Acquire) {
        let Some(job) = CACHE.get().and_then(|c| {
            let mut guard = c.lock().ok()?;
            let item = guard.pop_waiting_reload();
            if item.is_none() { HAS_WAITING_RELOADS.store(false, Ordering::Release); }
            item
        }) else { return };
        if !send_reload(job.key.clone(), job.target.clone(), job.retries) {
            if let Ok(mut guard) = cache().lock() {
                guard.waiting_reloads.push_front(job);
                HAS_WAITING_RELOADS.store(true, Ordering::Release);
            } else {
                job.target.rearm_gpu_only_reload();
            }
            return;
        }
    }
}

/// Drains deferred reloads from the native worker thread after a regular render completes.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[inline]
pub(super) fn drain_waiting_reloads_native() {
    if HAS_WAITING_RELOADS.load(Ordering::Acquire) { pump_waiting_reloads(); }
}

/// Prunes unreferenced deferred reloads after `Client::rest` drops cached bitmaps outside the lock.
pub(super) fn prune_waiting_reloads() {
    if !HAS_WAITING_RELOADS.load(Ordering::Acquire) { return; }
    if let Some(c) = CACHE.get() && let Ok(mut guard) = c.lock() {
        guard.prune_waiting_reloads_locked();
        if guard.waiting_reloads.is_empty() {
            HAS_WAITING_RELOADS.store(false, Ordering::Release);
            guard.waiting_reloads.shrink_to(0);
        }
    }
}

struct FinishedEntry {
    at: u64,
    slot: u32,
}

/// The finish count each `(source, display)` pair last finished at, bounded in entries and bytes,
/// the oldest finish dropped first.
pub(super) struct Finished {
    by_src: HashMap<MathSrcKey, FinishedEntry>,
    /// Sources in ascending order of when they last finished, oldest first.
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
        self.by_src.get(&lookup as &dyn MathSrcRef).map_or(self.floor, |entry| entry.at)
    }

    /// `key` finished: it gets the next count, and the oldest go past the bounds.
    pub(super) fn record(&mut self, key: MathSrcKey) {
        self.count += 1;
        let n = self.count;
        match self.by_src.entry(key) {
            Entry::Occupied(mut entry) => {
                let state = entry.get_mut();
                state.at = n;
                self.order.touch(state.slot);
            }
            Entry::Vacant(entry) => {
                let key = entry.key().clone();
                self.bytes += key.src.len() + FINISHED_OVERHEAD;
                let slot = self.order.push(key);
                entry.insert(FinishedEntry { at: n, slot });
            }
        }
        while self.order.len() > 1 && (self.by_src.len() > self.max_entries || self.bytes > self.max_bytes) {
            let Some(oldest) = self.order.pop_lru() else { break };
            if let Some(entry) = self.by_src.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(oldest.src.len() + FINISHED_OVERHEAD);
                self.floor = self.floor.max(entry.at);
            }
        }
    }

    /// Advances the finish floor past every prior count and clears per-source entries so rows that
    /// saw a deferred `Pending` miss while resting re-poll on resume without moving settled rows.
    pub(super) fn bump_all(&mut self) {
        self.count += 1;
        self.floor = self.count;
        self.by_src.clear();
        self.order.clear_and_shrink();
        self.bytes = 0;
    }

    /// Keeps only the `(src, display)` keys `keep` says to.
    pub(super) fn retain(&mut self, keep: impl Fn(&MathSrcKey) -> bool) {
        let Finished { by_src, order, floor, bytes, .. } = self;
        by_src.retain(|sk, entry| {
            if keep(sk) {
                return true;
            }
            order.remove(entry.slot);
            *bytes = bytes.saturating_sub(sk.src.len() + FINISHED_OVERHEAD);
            *floor = (*floor).max(entry.at);
            false
        });
        if order.is_empty() {
            order.clear_and_shrink();
        }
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
    waiting_bytes: usize,
    waiting_gen: Option<u64>,
    overflow_gen: Option<u64>,
    version: u64,
    slot: u32,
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

    #[cfg(test)]
    pub(super) fn set_waiting(&mut self, runtime_id: u64, key: &str, waiting: Vec<(MathSrcKey, u64)>) {
        self.set_waiting_at(runtime_id, key, waiting, 0);
    }

    /// Row `(runtime_id, key)` built again, drawing `waiting` while it rendered (sampled at `start_gen`).
    pub(super) fn set_waiting_at(&mut self, runtime_id: u64, key: &str, waiting: Vec<(MathSrcKey, u64)>, start_gen: u64) {
        let (waiting_bytes, waiting_gen) = (super::collect::waiting_bytes(&waiting), (!waiting.is_empty()).then_some(start_gen));
        if let Some(row) = self.rows.get_mut(&runtime_id).and_then(|by_key| by_key.get_mut(key)) {
            (row.waiting, row.waiting_bytes, row.waiting_gen, row.overflow_gen) = (waiting, waiting_bytes, waiting_gen, None);
            self.order.touch(row.slot);
            return;
        }
        while self.count >= self.max {
            let Some((old_rt, oldest)) = self.order.pop_lru() else { break };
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
        let slot = self.order.push((runtime_id, key.clone()));
        self.rows.entry(runtime_id).or_default().insert(key, Row { waiting, waiting_bytes, waiting_gen, overflow_gen: None, version: 0, slot });
        self.count += 1;
    }

    /// Merges sorted, deduplicated `waiting` sources into row `(runtime_id, key)` under the per-row cap.
    pub(super) fn extend_waiting(&mut self, runtime_id: u64, key: &str, waiting: Vec<(MathSrcKey, u64)>, start_gen: u64) {
        if !self.rows.get(&runtime_id).is_some_and(|by_key| by_key.contains_key(key)) { self.set_waiting_at(runtime_id, key, Vec::new(), start_gen); }
        if let Some(row) = self.rows.get_mut(&runtime_id).and_then(|by_key| by_key.get_mut(key)) {
            super::collect::merge_waiting(&mut row.waiting, &mut row.waiting_bytes, &mut row.waiting_gen, &mut row.overflow_gen, waiting, start_gen);
            self.order.touch(row.slot);
        }
    }

    /// Row `(runtime_id, key)`'s version, moved when `advance` says a source it waits on finished.
    /// A row still waiting counts as used, so it isn't dropped before the finish it waits for.
    #[cfg(test)]
    pub(super) fn version(&mut self, runtime_id: u64, key: &str, advance: impl FnOnce(&mut [(MathSrcKey, u64)]) -> bool) -> u64 {
        self.version_with_gen(runtime_id, key, 0, advance)
    }

    pub(super) fn version_with_gen(&mut self, runtime_id: u64, key: &str, cur_gen: u64, advance: impl FnOnce(&mut [(MathSrcKey, u64)]) -> bool) -> u64 {
        let Some(row) = self.rows.get_mut(&runtime_id).and_then(|by_key| by_key.get_mut(key)) else { return 0 };
        if let Some(since) = &mut row.overflow_gen {
            self.order.touch(row.slot);
            if *since != cur_gen { *since = cur_gen; row.version = row.version.wrapping_add(1); }
            return row.version;
        }
        if row.waiting.is_empty() { return row.version; }
        self.order.touch(row.slot);
        if advance(&mut row.waiting) { row.version = row.version.wrapping_add(1); }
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

    #[cfg(test)]
    pub(super) fn waiting_len(&self, runtime_id: u64, key: &str) -> usize {
        self.rows.get(&runtime_id).and_then(|by_key| by_key.get(key)).map_or(0, |r| r.waiting.len())
    }

    #[cfg(test)]
    pub(super) fn is_overflowed(&self, runtime_id: u64, key: &str) -> bool {
        self.rows.get(&runtime_id).and_then(|by_key| by_key.get(key)).is_some_and(|r| r.overflow_gen.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::Lru;

    #[test]
    fn lru_arena_touch_remove_pop_reuse_and_clear() {
        let mut lru = Lru::new();
        assert!(lru.is_empty());
        assert_eq!(lru.pop_lru(), None);

        // Singleton touch and removal.
        let a = lru.push("a");
        lru.touch(a);
        assert_eq!(lru.iter().copied().collect::<Vec<_>>(), ["a"]);
        assert_eq!(lru.remove(a), Some("a"));
        assert!(lru.is_empty());
        assert_eq!(lru.slots.len(), 1);

        // Free-list reuse of slot `a`, plus head, middle, and tail touches.
        let x = lru.push("x");
        assert_eq!(x, a);
        let _y = lru.push("y");
        let z = lru.push("z");
        lru.touch(z);
        assert_eq!(lru.iter().copied().collect::<Vec<_>>(), ["x", "y", "z"]);
        lru.touch(x);
        assert_eq!(lru.iter().copied().collect::<Vec<_>>(), ["y", "z", "x"]);
        lru.touch(z);
        assert_eq!(lru.iter().copied().collect::<Vec<_>>(), ["y", "x", "z"]);

        // Remove middle, then tail, then reuse both freed slots without growing `slots`.
        assert_eq!(lru.remove(x), Some("x"));
        assert_eq!(lru.iter().copied().collect::<Vec<_>>(), ["y", "z"]);
        assert_eq!(lru.remove(z), Some("z"));
        assert_eq!(lru.iter().copied().collect::<Vec<_>>(), ["y"]);
        let r1 = lru.push("r1");
        let r2 = lru.push("r2");
        assert_eq!((r1, r2), (z, x));
        assert_eq!(lru.slots.len(), 3);
        assert_eq!(lru.len(), 3);

        // Pop LRU removes head (`y`), and `clear` / `clear_and_shrink` reset the arena.
        assert_eq!(lru.pop_lru(), Some("y"));
        assert_eq!(lru.iter().copied().collect::<Vec<_>>(), ["r1", "r2"]);
        lru.clear();
        assert!(lru.is_empty());
        assert_eq!(lru.pop_lru(), None);
        assert!(lru.iter().next().is_none());
        assert_eq!(lru.push("fresh"), 0);
        lru.clear_and_shrink();
        assert!(lru.is_empty());
        assert_eq!(lru.slots.capacity(), 0);
    }
}
