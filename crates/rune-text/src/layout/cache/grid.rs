//! Bounded LRU layout cache dedicated to `TextSystem::layout_grid_spec` (`GridRow` lines and
//! pinned cells), sharing `LayoutTracker` / `LAYOUTS_GAUGE` while keeping `TextSystem::layouts`,
//! `shapes`, and `layout_ids` completely untouched.

use std::rc::Rc;

use super::{Cache, Entry, LayoutTrackerHandle};
use crate::BrokenParagraph;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const GRID_MAX_ENTRIES: usize = 2_048;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const GRID_MAX_ENTRIES: usize = 512;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const GRID_MAX_BYTES: usize = 2 << 20;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
pub(crate) const GRID_MAX_BYTES: usize = 384 << 10;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const GRID_COLD_TRIM_BYTES: usize = 256 << 10;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const GRID_COLD_TRIM_BYTES: usize = 0;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) const GRID_COLD_TRIM_ENTRIES: usize = 512;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const GRID_COLD_TRIM_ENTRIES: usize = 0;

/// Bounded per-`TextSystem` LRU cache for non-redacted `TextSystem::layout_grid_spec` results.
pub(crate) struct GridLayoutCache {
    inner: Cache<Rc<BrokenParagraph>>,
    clock: u32,
}

impl GridLayoutCache {
    pub(crate) fn with_tracker(tracker: LayoutTrackerHandle) -> Self {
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

    #[inline]
    pub(crate) fn get(&mut self, key: u64) -> Option<Rc<BrokenParagraph>> {
        if self.clock == u32::MAX {
            if !self.inner.contains_key(&key) {
                return None;
            }
            self.rebase_clock();
        }
        let entry = self.inner.get_mut(&key)?;
        self.clock += 1;
        entry.used = self.clock;
        Some(Rc::clone(&entry.value))
    }

    pub(crate) fn insert(
        &mut self,
        key: u64,
        text_len: usize,
        min_cost: usize,
        layout: Rc<BrokenParagraph>,
    ) {
        let now = self.tick();
        self.inner
            .insert(key, Entry::new(layout, now, text_len, 0).with_min_cost(min_cost));
        if self.inner.len() > GRID_MAX_ENTRIES || self.inner.heap_bytes() > GRID_MAX_BYTES {
            self.evict_lru_to(GRID_MAX_BYTES * 3 / 4, GRID_MAX_ENTRIES * 3 / 4, false);
        }
    }

    fn evict_lru_to(&mut self, target_bytes: usize, target_entries: usize, keep_held: bool) {
        let mut order: Vec<(u32, u64)> = self
            .inner
            .iter()
            .filter(|(_, e)| !keep_held || Rc::strong_count(&e.value) == 1)
            .map(|(&k, e)| (e.used, k))
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut order, |a, b| a < b);
        for (_, k) in order {
            if self.inner.len() <= target_entries && self.inner.heap_bytes() <= target_bytes {
                break;
            }
            self.inner.remove(&k);
        }
        self.inner.prune_detached();
    }

    fn shrink_sparse(&mut self, floor: usize) {
        if self.inner.len() == 0 && floor == 0 {
            self.inner.shrink_to(0);
            return;
        }
        let cap = self
            .inner
            .len()
            .saturating_add(self.inner.len() >> 2)
            .max(floor);
        if self.inner.capacity() > crate::hash_usable_cap(cap) {
            self.inner.shrink_to(cap);
        }
    }

    /// Drops all unmounted entries (`strong_count == 1`), shrinking to `0` when empty.
    pub(crate) fn trim_idle(&mut self) {
        self.inner.retain(|_, e| Rc::strong_count(&e.value) > 1);
        self.shrink_sparse(0);
    }

    /// Retains mounted entries (`strong_count > 1`), evicts unheld LRU entries down to
    /// `GRID_COLD_TRIM_BYTES` / `GRID_COLD_TRIM_ENTRIES`, and shrinks sparse capacity.
    pub(crate) fn trim_cold(&mut self) {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            if self.inner.len() > GRID_COLD_TRIM_ENTRIES
                || self.inner.heap_bytes() > GRID_COLD_TRIM_BYTES
            {
                self.evict_lru_to(GRID_COLD_TRIM_BYTES, GRID_COLD_TRIM_ENTRIES, true);
            }
            self.shrink_sparse(0);
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        self.trim_idle();
    }

    /// Periodic active soft trim: enforces caps and shrinks sparse capacity (`floor = 64`) on
    /// desktop; retains only mounted entries (`strong_count > 1`) on mobile/web.
    pub(crate) fn trim_active_soft(&mut self) {
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        {
            if self.inner.len() > GRID_MAX_ENTRIES || self.inner.heap_bytes() > GRID_MAX_BYTES {
                self.evict_lru_to(GRID_MAX_BYTES, GRID_MAX_ENTRIES, true);
            }
            self.shrink_sparse(64);
            self.inner.prune_detached();
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        self.trim_idle();
    }

    pub(crate) fn clear(&mut self) {
        self.inner.clear();
        self.clock = 0;
    }

    #[inline]
    pub(crate) fn note_stage2_delta(&mut self, layout: &Rc<BrokenParagraph>, delta: isize) -> bool {
        self.inner.note_stage2_delta(layout, delta)
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.inner.heap_bytes()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.inner.len()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn map_bytes(&self) -> usize {
        self.inner.map_bytes()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.inner.gauge_bytes()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn detached_bytes(&self) -> usize {
        self.inner.detached_bytes()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn set_clock_for_test(&mut self, clock: u32) {
        self.clock = clock;
    }

}

#[cfg(test)]
#[path = "grid_tests.rs"]
mod tests;
