//! Bounded LRU thumbnail strip cache shared across take grids, filmstrips, and timeline clips.

use super::sizing::{ThumbnailLayout, ThumbnailSizeSpec};
use crate::clock::RationalTime;
use crate::frame::{FrameMemory, VideoFrame};
use crate::lock::lock;
use rune_core::HashMap;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex};

/// Lightweight identifier for a video asset/take inside [`ThumbnailStripCache`] and
/// [`super::ThumbnailStripPool`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ThumbnailAssetId(pub u64);

impl ThumbnailAssetId {
    /// Creates an asset identifier from a raw `u64`.
    #[must_use]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// Returns the raw `u64` identifier.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Derives a deterministic 64-bit FNV-1a asset identifier from a path, URI, or label.
    #[must_use]
    pub const fn from_str_hash(label: &str) -> Self {
        const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
        const FNV_PRIME: u64 = 0x0100_0000_01b3;
        let bytes = label.as_bytes();
        let mut hash = FNV_OFFSET_BASIS;
        let mut i = 0usize;
        while i < bytes.len() {
            hash ^= bytes[i] as u64;
            hash = hash.wrapping_mul(FNV_PRIME);
            i += 1;
        }
        Self(hash)
    }
}

impl From<u64> for ThumbnailAssetId {
    fn from(id: u64) -> Self {
        Self(id)
    }
}

impl fmt::Display for ThumbnailAssetId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "asset:{}", self.0)
    }
}

/// Progressive quality tier of a decoded thumbnail sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ThumbnailQuality {
    /// Fast progressive keyframe or low-resolution preview delivered before exact decode lands.
    KeyframePreview = 0,
    /// Exact frame decoded for the requested timestamp and target size.
    Exact = 1,
}

impl ThumbnailQuality {
    /// Returns `true` when this quality is [`Self::Exact`].
    #[must_use]
    pub const fn is_exact(self) -> bool {
        matches!(self, Self::Exact)
    }

    /// Returns `true` when this quality is [`Self::KeyframePreview`].
    #[must_use]
    pub const fn is_preview(self) -> bool {
        matches!(self, Self::KeyframePreview)
    }
}

/// Content-addressed lookup key for one thumbnail sample in [`ThumbnailStripCache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ThumbnailCacheKey {
    /// Asset / take identifier.
    pub asset_id: ThumbnailAssetId,
    /// Exact requested presentation timestamp.
    pub pts: RationalTime,
    /// Requested target sizing specification.
    pub size_spec: ThumbnailSizeSpec,
    /// Progressive quality tier (`KeyframePreview` vs `Exact`).
    pub quality: ThumbnailQuality,
}

impl ThumbnailCacheKey {
    /// Creates an [`ThumbnailQuality::Exact`] cache key.
    #[must_use]
    pub const fn exact(
        asset_id: ThumbnailAssetId,
        pts: RationalTime,
        size_spec: ThumbnailSizeSpec,
    ) -> Self {
        Self { asset_id, pts, size_spec, quality: ThumbnailQuality::Exact }
    }

    /// Creates a [`ThumbnailQuality::KeyframePreview`] cache key.
    #[must_use]
    pub const fn preview(
        asset_id: ThumbnailAssetId,
        pts: RationalTime,
        size_spec: ThumbnailSizeSpec,
    ) -> Self {
        Self { asset_id, pts, size_spec, quality: ThumbnailQuality::KeyframePreview }
    }
}

/// One decoded thumbnail sample backed by a refcounted [`VideoFrame`].
#[derive(Clone, Debug)]
pub struct ThumbnailSample {
    /// Asset / take this thumbnail belongs to.
    pub asset_id: ThumbnailAssetId,
    /// Requested presentation timestamp.
    pub requested_pts: RationalTime,
    /// Actual presentation timestamp of the decoded picture.
    pub actual_pts: RationalTime,
    /// Refcounted CPU or GPU video frame holding the downscaled thumbnail pixels.
    pub frame: VideoFrame,
    /// Resolved upright thumbnail layout and source [`crate::DisplayGeometry`].
    pub layout: ThumbnailLayout,
    /// Whether this sample is a progressive keyframe preview or the exact target frame.
    pub quality: ThumbnailQuality,
}

impl ThumbnailSample {
    /// Resident CPU and GPU byte footprint attributed to this thumbnail's [`VideoFrame`].
    #[must_use]
    pub fn memory(&self) -> FrameMemory {
        self.frame.memory()
    }

    /// Total resident bytes (`cpu_bytes + gpu_bytes`).
    #[must_use]
    pub fn byte_size(&self) -> u64 {
        self.frame.byte_size()
    }

    /// Resolved upright thumbnail display dimensions `[width, height]`.
    #[must_use]
    pub const fn output_size(&self) -> [u32; 2] {
        self.layout.output_size
    }
}

/// Hard entry-count and decoded CPU/GPU memory ceilings enforced by [`ThumbnailStripCache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThumbnailCacheBudget {
    /// Maximum number of cached thumbnail entries.
    pub max_entries: usize,
    /// Maximum total resident bytes (`cpu_bytes + gpu_bytes`). `0` disables the total byte cap.
    pub max_bytes: u64,
    /// Optional separate cap on resident GPU bytes. `0` disables the separate GPU cap.
    pub max_gpu_bytes: u64,
    /// Optional separate cap on resident CPU bytes. `0` disables the separate CPU cap.
    pub max_cpu_bytes: u64,
}

impl Default for ThumbnailCacheBudget {
    fn default() -> Self {
        Self {
            max_entries: 512,
            max_bytes: 64 * 1024 * 1024,
            max_gpu_bytes: 0,
            max_cpu_bytes: 0,
        }
    }
}

impl ThumbnailCacheBudget {
    /// Creates a budget with `max_entries` and `max_bytes`.
    #[must_use]
    pub const fn new(max_entries: usize, max_bytes: u64) -> Self {
        Self { max_entries, max_bytes, max_gpu_bytes: 0, max_cpu_bytes: 0 }
    }

    /// Sets [`Self::max_entries`].
    #[must_use]
    pub const fn with_max_entries(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries;
        self
    }

    /// Sets [`Self::max_bytes`].
    #[must_use]
    pub const fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    /// Sets [`Self::max_gpu_bytes`].
    #[must_use]
    pub const fn with_max_gpu_bytes(mut self, max_gpu_bytes: u64) -> Self {
        self.max_gpu_bytes = max_gpu_bytes;
        self
    }

    /// Sets [`Self::max_cpu_bytes`].
    #[must_use]
    pub const fn with_max_cpu_bytes(mut self, max_cpu_bytes: u64) -> Self {
        self.max_cpu_bytes = max_cpu_bytes;
        self
    }

    pub(crate) const fn allows_memory(&self, mem: FrameMemory) -> bool {
        if self.max_bytes > 0 && mem.total_bytes() > self.max_bytes {
            return false;
        }
        if self.max_gpu_bytes > 0 && mem.gpu_bytes > self.max_gpu_bytes {
            return false;
        }
        if self.max_cpu_bytes > 0 && mem.cpu_bytes > self.max_cpu_bytes {
            return false;
        }
        true
    }
}

/// Outcome of inserting a sample into [`ThumbnailStripCache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbnailCacheInsert {
    /// Sample was stored after evicting `evicted` older LRU entries.
    Cached {
        /// Number of older entries evicted to stay within [`ThumbnailCacheBudget`].
        evicted: usize,
    },
    /// Sample alone exceeded [`ThumbnailCacheBudget`] (or `max_entries == 0`) and was dropped.
    RejectedOverBudget,
}

/// Point-in-time residency and hit/eviction telemetry for [`ThumbnailStripCache`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThumbnailCacheStats {
    /// Number of currently resident entries.
    pub resident_entries: usize,
    /// Resident CPU and GPU byte footprint across all cached thumbnails.
    pub resident_memory: FrameMemory,
    /// Cumulative exact-quality cache hits.
    pub hits: u64,
    /// Cumulative keyframe-preview cache hits.
    pub preview_hits: u64,
    /// Cumulative cache misses.
    pub misses: u64,
    /// Cumulative LRU or asset-level evictions.
    pub evictions: u64,
    /// Cumulative inserts rejected because a single entry exceeded the cache budget.
    pub rejected_over_budget: u64,
}

struct CacheEntry {
    sample: ThumbnailSample,
    memory: FrameMemory,
    last_used: u64,
}

struct CacheInner {
    budget: ThumbnailCacheBudget,
    entries: HashMap<ThumbnailCacheKey, CacheEntry>,
    lru_order: BTreeMap<u64, ThumbnailCacheKey>,
    resident_memory: FrameMemory,
    lru_seq: u64,
    hits: u64,
    preview_hits: u64,
    misses: u64,
    evictions: u64,
    rejected_over_budget: u64,
}

impl CacheInner {
    fn new(budget: ThumbnailCacheBudget) -> Self {
        Self {
            budget,
            // Content-addressed `ThumbnailCacheKey`s are internal, trusted keys: Fx hashing.
            entries: HashMap::default(),
            lru_order: BTreeMap::new(),
            resident_memory: FrameMemory::ZERO,
            lru_seq: 0,
            hits: 0,
            preview_hits: 0,
            misses: 0,
            evictions: 0,
            rejected_over_budget: 0,
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.lru_seq = self.lru_seq.wrapping_add(1);
        self.lru_seq
    }

    fn touch_existing(&mut self, key: ThumbnailCacheKey) -> Option<ThumbnailSample> {
        let seq = self.next_seq();
        let entry = self.entries.get_mut(&key)?;
        let old_seq = entry.last_used;
        entry.last_used = seq;
        let sample = entry.sample.clone();
        let _ = self.lru_order.remove(&old_seq);
        let _ = self.lru_order.insert(seq, key);
        Some(sample)
    }

    fn remove_key(&mut self, key: ThumbnailCacheKey, dropped: &mut Vec<ThumbnailSample>) -> bool {
        let Some(old) = self.entries.remove(&key) else {
            return false;
        };
        let _ = self.lru_order.remove(&old.last_used);
        self.resident_memory = self.resident_memory.saturating_sub(old.memory);
        dropped.push(old.sample);
        true
    }

    fn evict_oldest(&mut self, dropped: &mut Vec<ThumbnailSample>) -> bool {
        while let Some((_, victim_key)) = self.lru_order.pop_first() {
            if let Some(old) = self.entries.remove(&victim_key) {
                self.resident_memory = self.resident_memory.saturating_sub(old.memory);
                dropped.push(old.sample);
                self.evictions = self.evictions.saturating_add(1);
                return true;
            }
        }
        false
    }

    fn evict_for_incoming(
        &mut self,
        incoming: FrameMemory,
        dropped: &mut Vec<ThumbnailSample>,
    ) -> usize {
        let mut evicted = 0usize;
        while !self.entries.is_empty()
            && (self.entries.len() >= self.budget.max_entries
                || !self.budget.allows_memory(self.resident_memory.saturating_add(incoming)))
        {
            if self.evict_oldest(dropped) {
                evicted += 1;
            } else {
                break;
            }
        }
        evicted
    }
}

/// Thread-safe, bounded LRU cache of decoded [`ThumbnailSample`]s.
///
/// Cloning is O(1) (`Arc` handle) so take grids, filmstrips, timeline views, and background worker
/// pools share one memory-bounded cache. Evicted [`VideoFrame`]s are always dropped **outside**
/// the internal mutex so `on_release` pool-return hooks can never deadlock.
#[derive(Clone)]
pub struct ThumbnailStripCache {
    inner: Arc<Mutex<CacheInner>>,
}

impl fmt::Debug for ThumbnailStripCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThumbnailStripCache")
            .field("budget", &self.budget())
            .field("stats", &self.stats())
            .finish()
    }
}

impl Default for ThumbnailStripCache {
    fn default() -> Self {
        Self::new(ThumbnailCacheBudget::default())
    }
}

impl ThumbnailStripCache {
    /// Creates an empty [`ThumbnailStripCache`] enforcing `budget`.
    #[must_use]
    pub fn new(budget: ThumbnailCacheBudget) -> Self {
        Self { inner: Arc::new(Mutex::new(CacheInner::new(budget))) }
    }

    /// Returns the active [`ThumbnailCacheBudget`].
    #[must_use]
    pub fn budget(&self) -> ThumbnailCacheBudget {
        lock(&self.inner).budget
    }

    /// Replaces the cache's [`ThumbnailCacheBudget`] and immediately evicts least-recently-used
    /// entries exceeding the new caps. Returns the number of evicted entries.
    pub fn set_budget(&self, budget: ThumbnailCacheBudget) -> usize {
        let mut dropped = Vec::new();
        let evicted = {
            let mut inner = lock(&self.inner);
            inner.budget = budget;
            let mut count = 0usize;
            while !inner.entries.is_empty()
                && (inner.entries.len() > inner.budget.max_entries
                    || !inner.budget.allows_memory(inner.resident_memory))
            {
                if inner.evict_oldest(&mut dropped) {
                    count += 1;
                } else {
                    break;
                }
            }
            count
        };
        drop(dropped);
        evicted
    }

    /// Looks up `key`, promoting it to most-recently-used on hit and updating hit/miss telemetry.
    #[must_use]
    pub fn get(&self, key: ThumbnailCacheKey) -> Option<ThumbnailSample> {
        let mut inner = lock(&self.inner);
        if let Some(sample) = inner.touch_existing(key) {
            match key.quality {
                ThumbnailQuality::Exact => inner.hits = inner.hits.saturating_add(1),
                ThumbnailQuality::KeyframePreview => {
                    inner.preview_hits = inner.preview_hits.saturating_add(1);
                }
            }
            Some(sample)
        } else {
            inner.misses = inner.misses.saturating_add(1);
            None
        }
    }

    /// Probes for an [`ThumbnailQuality::Exact`] entry first, falling back to a cached
    /// [`ThumbnailQuality::KeyframePreview`] entry when `allow_preview` is `true`.
    #[must_use]
    pub fn get_best(
        &self,
        asset_id: ThumbnailAssetId,
        pts: RationalTime,
        size_spec: ThumbnailSizeSpec,
        allow_preview: bool,
    ) -> Option<ThumbnailSample> {
        let mut inner = lock(&self.inner);
        let exact_key = ThumbnailCacheKey::exact(asset_id, pts, size_spec);
        if let Some(sample) = inner.touch_existing(exact_key) {
            inner.hits = inner.hits.saturating_add(1);
            return Some(sample);
        }
        if allow_preview {
            let preview_key = ThumbnailCacheKey::preview(asset_id, pts, size_spec);
            if let Some(sample) = inner.touch_existing(preview_key) {
                inner.preview_hits = inner.preview_hits.saturating_add(1);
                return Some(sample);
            }
        }
        inner.misses = inner.misses.saturating_add(1);
        None
    }

    /// Looks up `key` without modifying LRU recency or hit/miss statistics.
    #[must_use]
    pub fn peek(&self, key: ThumbnailCacheKey) -> Option<ThumbnailSample> {
        lock(&self.inner).entries.get(&key).map(|entry| entry.sample.clone())
    }

    /// Returns `true` if `key` is currently resident in the cache.
    #[must_use]
    pub fn contains(&self, key: ThumbnailCacheKey) -> bool {
        lock(&self.inner).entries.contains_key(&key)
    }

    /// Inserts or replaces `sample` at `key`, evicting least-recently-used entries as needed to
    /// stay strictly within [`Self::budget`].
    ///
    /// Inserting an [`ThumbnailQuality::Exact`] sample automatically removes any superseded
    /// [`ThumbnailQuality::KeyframePreview`] entry for the same `(asset_id, pts, size_spec)`.
    #[must_use]
    pub fn insert(&self, key: ThumbnailCacheKey, sample: ThumbnailSample) -> ThumbnailCacheInsert {
        let mut dropped = Vec::new();
        let outcome = {
            let mut inner = lock(&self.inner);
            let mem = sample.memory();
            if inner.budget.max_entries == 0 || !inner.budget.allows_memory(mem) {
                inner.rejected_over_budget = inner.rejected_over_budget.saturating_add(1);
                dropped.push(sample);
                ThumbnailCacheInsert::RejectedOverBudget
            } else {
                let _ = inner.remove_key(key, &mut dropped);
                if key.quality == ThumbnailQuality::Exact {
                    let preview_key =
                        ThumbnailCacheKey::preview(key.asset_id, key.pts, key.size_spec);
                    let _ = inner.remove_key(preview_key, &mut dropped);
                }
                let evicted = inner.evict_for_incoming(mem, &mut dropped);
                let seq = inner.next_seq();
                drop(inner.entries.insert(key, CacheEntry { sample, memory: mem, last_used: seq }));
                let _ = inner.lru_order.insert(seq, key);
                inner.resident_memory = inner.resident_memory.saturating_add(mem);
                ThumbnailCacheInsert::Cached { evicted }
            }
        };
        drop(dropped);
        outcome
    }

    /// Evicts all cached thumbnails belonging to `asset_id`. Returns the count removed.
    pub fn evict_asset(&self, asset_id: ThumbnailAssetId) -> usize {
        let mut dropped = Vec::new();
        let removed = {
            let mut inner = lock(&self.inner);
            let keys: Vec<ThumbnailCacheKey> = inner
                .entries
                .keys()
                .copied()
                .filter(|key| key.asset_id == asset_id)
                .collect();
            let mut count = 0usize;
            for key in keys {
                if inner.remove_key(key, &mut dropped) {
                    count += 1;
                    inner.evictions = inner.evictions.saturating_add(1);
                }
            }
            count
        };
        drop(dropped);
        removed
    }

    /// Removes all resident thumbnails from the cache. Returns the count removed.
    pub fn clear(&self) -> usize {
        let mut dropped = Vec::new();
        let removed = {
            let mut inner = lock(&self.inner);
            let count = inner.entries.len();
            dropped.extend(inner.entries.drain().map(|(_, entry)| entry.sample));
            inner.lru_order.clear();
            inner.resident_memory = FrameMemory::ZERO;
            count
        };
        drop(dropped);
        removed
    }

    /// Returns a consistent snapshot of residency and hit/eviction counters.
    #[must_use]
    pub fn stats(&self) -> ThumbnailCacheStats {
        let inner = lock(&self.inner);
        ThumbnailCacheStats {
            resident_entries: inner.entries.len(),
            resident_memory: inner.resident_memory,
            hits: inner.hits,
            preview_hits: inner.preview_hits,
            misses: inner.misses,
            evictions: inner.evictions,
            rejected_over_budget: inner.rejected_over_budget,
        }
    }
}