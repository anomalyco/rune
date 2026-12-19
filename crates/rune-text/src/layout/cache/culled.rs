//! Bounded per-`TextSystem` LRU cache for Stage-1 [`Arc<ShapedParagraph>`] values parked when
//! offscreen scroll rows release their Stage-2 [`BrokenParagraph`] layouts.
//!
//! Shares [`LayoutTrackerHandle`] with `TextSystem::layouts` so `LAYOUTS_GAUGE` deduplicates each
//! `Arc<ShapedParagraph>` pointer across both caches with zero double-counting, while staying
//! completely outside `Cache::heap_bytes()` so `STALE_BYTES` SLRU eviction is unaffected.

#![forbid(unsafe_code)]

use std::rc::Rc;
use std::sync::Arc;

use rune_core::HashSet;

use super::tracker::shaped_heap_bytes;
use super::{Cache, Entry, LayoutTrackerHandle};
use crate::{BrokenParagraph, ShapedParagraph, TextLayout, TextSystem};

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const CULLED_SHAPE_MAX_BYTES: usize = 2 << 20;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const CULLED_SHAPE_MAX_ENTRIES: usize = 2_048;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const CULLED_SHAPE_ACTIVE_SOFT_BYTES: usize = 1 << 20;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const CULLED_SHAPE_MAX_BYTES: usize = 8 << 20;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const CULLED_SHAPE_MAX_ENTRIES: usize = 8_192;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const CULLED_SHAPE_ACTIVE_SOFT_BYTES: usize = 4 << 20;

/// Bounded LRU park for evicted Stage-1 [`ShapedParagraph`] handles, keyed by `shape_key`.
pub(super) struct CulledShapeCache {
    inner: Cache<Arc<ShapedParagraph>>,
    clock: u32,
}

impl Drop for CulledShapeCache {
    fn drop(&mut self) {
        self.inner.clear();
    }
}

impl CulledShapeCache {
    fn with_tracker(tracker: LayoutTrackerHandle) -> Self {
        let mut inner = Cache::with_tracker(tracker);
        inner.disable_prob_ring();
        Self { inner, clock: 0 }
    }

    #[inline]
    fn tick(&mut self) -> u32 {
        if self.clock == u32::MAX {
            self.rebase_clock();
        }
        self.clock += 1;
        self.clock
    }

    #[cold]
    #[inline(never)]
    fn rebase_clock(&mut self) {
        let mut order: Vec<(u32, u64)> = self.inner.iter().map(|(&k, e)| (e.used, k)).collect();
        rune_core::sort::small_sort_unstable_by(&mut order, |a, b| a < b);
        for (rank, (_, k)) in order.into_iter().enumerate() {
            if let Some(e) = self.inner.get_mut(&k) {
                e.used = (rank as u32) + 1;
            }
        }
        self.clock = self.inner.len() as u32;
    }

    fn park(&mut self, shape_key: u64, shaped: Arc<ShapedParagraph>) {
        let now = self.tick();
        if let Some(existing) = self.inner.get_mut(&shape_key)
            && Arc::ptr_eq(&existing.value, &shaped)
        {
            existing.used = now;
            return;
        }
        self.inner
            .insert(shape_key, Entry::new(shaped, now, 0, shape_key));
        if self.inner.heap_bytes() > CULLED_SHAPE_MAX_BYTES
            || self.inner.len() > CULLED_SHAPE_MAX_ENTRIES
        {
            self.evict_lru_to(
                (CULLED_SHAPE_MAX_BYTES * 3) / 4,
                (CULLED_SHAPE_MAX_ENTRIES * 3) / 4,
            );
        }
    }

    #[inline]
    fn take(&mut self, shape_key: u64) -> Option<Arc<ShapedParagraph>> {
        self.inner.remove(&shape_key).map(|e| e.value)
    }

    #[inline]
    fn remove(&mut self, shape_key: u64) {
        self.inner.remove(&shape_key);
    }

    fn remove_superseded(&mut self, gone: &HashSet<u64>) {
        if self.inner.len() == 0 || gone.is_empty() {
            return;
        }
        if gone.len().saturating_mul(2) <= self.inner.len() {
            for &shape_key in gone {
                self.inner.remove(&shape_key);
            }
        } else {
            self.inner.retain(|k, _| !gone.contains(k));
        }
    }

    fn evict_lru_to(&mut self, target_bytes: usize, target_entries: usize) {
        let mut order: Vec<(u32, u64)> = self.inner.iter().map(|(&k, e)| (e.used, k)).collect();
        rune_core::sort::small_sort_unstable_by(&mut order, |a, b| a < b);
        for (_, k) in order {
            if self.inner.len() <= target_entries && self.inner.heap_bytes() <= target_bytes {
                break;
            }
            self.inner.remove(&k);
        }
        self.inner.prune_detached();
    }

    fn shrink_sparse(&mut self) {
        if self.inner.len() == 0 {
            self.inner.shrink_to(0);
            return;
        }
        let cap = self.inner.len().saturating_add(self.inner.len() >> 2);
        if self.inner.capacity() > crate::hash_usable_cap(cap) {
            self.inner.shrink_to(cap);
        }
    }

    fn trim_to(&mut self, target_bytes: usize) -> bool {
        if target_bytes == 0 || self.inner.len() == 0 {
            self.clear();
            return true;
        }
        if self.inner.heap_bytes() > target_bytes {
            self.evict_lru_to(target_bytes, CULLED_SHAPE_MAX_ENTRIES);
        }
        if self.inner.len() == 0 {
            self.clock = 0;
            return true;
        }
        self.shrink_sparse();
        self.inner.prune_detached();
        false
    }

    fn clear(&mut self) {
        self.inner.clear();
        self.clock = 0;
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.inner.len() == 0
    }

    #[cfg(test)]
    #[inline]
    fn len(&self) -> usize {
        self.inner.len()
    }

    #[cfg(test)]
    #[inline]
    fn heap_bytes(&self) -> usize {
        self.inner.heap_bytes()
    }

    #[cfg(test)]
    #[inline]
    fn map_bytes(&self) -> usize {
        self.inner.map_bytes()
    }
}

impl<T> Cache<T> {
    #[inline]
    pub(crate) fn clear_culled_shapes(&mut self) {
        if let Some(mut culled) = self.culled_shapes.take() {
            culled.clear();
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn culled_shapes_len(&self) -> usize {
        self.culled_shapes.as_deref().map_or(0, CulledShapeCache::len)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn culled_shapes_bytes(&self) -> usize {
        self.culled_shapes
            .as_deref()
            .map_or(0, CulledShapeCache::heap_bytes)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn culled_shapes_map_bytes(&self) -> usize {
        self.culled_shapes
            .as_deref()
            .map_or(0, CulledShapeCache::map_bytes)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn culled_shapes_allocated(&self) -> bool {
        self.culled_shapes.is_some()
    }
}

impl Cache<Rc<BrokenParagraph>> {
    #[inline]
    pub(crate) fn park_culled_shape(&mut self, shape_key: u64, shaped: Arc<ShapedParagraph>) {
        if shape_key == 0 || shaped_heap_bytes(&shaped) > CULLED_SHAPE_MAX_BYTES {
            return;
        }
        let tracker = &self.tracker;
        self.culled_shapes
            .get_or_insert_with(|| Box::new(CulledShapeCache::with_tracker(tracker.clone())))
            .park(shape_key, shaped);
    }

    #[inline]
    pub(crate) fn take_culled_shape(&mut self, shape_key: u64) -> Option<Arc<ShapedParagraph>> {
        self.culled_shapes.as_deref_mut()?.take(shape_key)
    }

    #[inline]
    pub(crate) fn remove_culled_shape(&mut self, shape_key: u64) {
        if let Some(culled) = self.culled_shapes.as_deref_mut() {
            culled.remove(shape_key);
        }
    }

    #[inline]
    pub(crate) fn remove_superseded_culled_shapes(&mut self, gone: &HashSet<u64>) {
        if let Some(culled) = self.culled_shapes.as_deref_mut() {
            culled.remove_superseded(gone);
            if culled.is_empty() {
                self.clear_culled_shapes();
            }
        }
    }

    #[inline]
    pub(crate) fn trim_culled_shapes(&mut self, target_bytes: usize) {
        if let Some(culled) = self.culled_shapes.as_deref_mut()
            && culled.trim_to(target_bytes)
        {
            self.clear_culled_shapes();
        }
    }
}

impl TextSystem {
    /// Parks a culled offscreen row's Stage-1 [`ShapedParagraph`] in the bounded LRU cache
    /// (skipping unstamped, empty, uncached/secret, and live layouts) and recycles its Stage-2
    /// [`BrokenParagraph`] backing buffers when uniquely owned.
    #[doc(hidden)]
    pub fn park_culled_layout(&mut self, layout: TextLayout) {
        let rc = match layout {
            TextLayout::Single(rc) => rc,
            TextLayout::Columns(cols) => match Rc::try_unwrap(cols) {
                Ok(col) => col.layout,
                Err(cols) => Rc::clone(&cols.layout),
            },
            TextLayout::Paragraphs(_) | TextLayout::Custom(_) => return,
        };
        let shape_key = rc.cache_shape_key.get();
        if shape_key == 0 || rc.redacted.get() || !rc.has_styles_or_lines() {
            return;
        }
        self.layouts
            .park_culled_shape(shape_key, Arc::clone(&rc.shaped));
        if Rc::strong_count(&rc) == 1 {
            self.layouts.recycle_owned_layout(rc);
        }
    }
}

#[cfg(test)]
#[path = "culled_tests.rs"]
mod tests;
