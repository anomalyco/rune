//! Rest-time and periodic soft shrinking of glyph atlas CPU shadow buffers and lookup tables.

use super::{ATLAS_CPU_START_ROWS, ATLAS_SIZE, Atlas, AtlasBacking, GlyphMap, union_rows};
use crate::IconCacheKey;

#[doc(hidden)] pub static ATLAS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.text.atlas");

#[doc(hidden)] pub fn ensure_rows(data: &mut Vec<u8>, need_rows: u32) {
    let rows = need_rows.clamp(ATLAS_CPU_START_ROWS, ATLAS_SIZE).next_power_of_two().min(ATLAS_SIZE);
    let bytes = rows as usize * ATLAS_SIZE as usize;
    if data.len() < bytes {
        data.resize(bytes, 0);
    }
}

fn shrink_page_data(
    data: &mut Vec<u8>,
    used: Option<(u32, u32)>,
    dirty: Option<(u32, u32)>,
    evicted: &mut bool,
) {
    if !*evicted {
        return;
    }
    *evicted = false;
    let used_rows = union_rows(dirty, used).map_or(0, |(_, y1)| y1);
    if used_rows == 0 {
        if data.capacity() > 0 {
            *data = Vec::new();
        }
        return;
    }
    let target_rows = used_rows
        .clamp(ATLAS_CPU_START_ROWS, ATLAS_SIZE)
        .next_power_of_two()
        .min(ATLAS_SIZE);
    let target_bytes = target_rows as usize * ATLAS_SIZE as usize;
    let keep_cap = target_bytes
        .saturating_mul(2)
        .min(ATLAS_SIZE as usize * ATLAS_SIZE as usize);
    if data.capacity() > keep_cap {
        data.truncate(target_bytes);
        data.shrink_to(keep_cap);
    }
}

fn shrink_map<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(
    m: &mut std::collections::HashMap<K, V, S>,
    floor: usize,
) {
    let cap = m.len().saturating_mul(2).max(floor);
    if m.capacity() > crate::hash_usable_cap(cap) {
        m.shrink_to(cap);
    }
}

pub use rune_paint::atlas::AtlasCpuResidency;

fn page_cpu_residency(
    data: &[u8],
    cap: usize,
    used: Option<(u32, u32)>,
    dirty: Option<(u32, u32)>,
    evicted: bool,
) -> (u64, u64, u64, u64) {
    let allocated = cap as u64;
    if allocated == 0 {
        return (0, 0, 0, 0);
    }
    let used_rows = union_rows(dirty, used).map_or(0, |(_, y1)| y1);
    let used_bytes = (used_rows as u64)
        .saturating_mul(ATLAS_SIZE as u64)
        .min(data.len() as u64)
        .min(allocated);
    let evictable = if !evicted {
        0
    } else if used_rows == 0 {
        allocated
    } else {
        let target_rows = used_rows
            .clamp(ATLAS_CPU_START_ROWS, ATLAS_SIZE)
            .next_power_of_two()
            .min(ATLAS_SIZE);
        let keep_cap = (target_rows as u64)
            .saturating_mul(ATLAS_SIZE as u64)
            .saturating_mul(2)
            .min((ATLAS_SIZE as u64).saturating_mul(ATLAS_SIZE as u64));
        allocated.saturating_sub(keep_cap)
    };
    let pinned = allocated.saturating_sub(evictable);
    (allocated, used_bytes, pinned, evictable)
}

impl Atlas {
    /// Highest live or dirty row index on `page` (`0` when absent or empty).
    pub fn page_used_rows(&self, page: usize) -> u32 {
        if page == 0 {
            union_rows(self.dirty, self.shelf.used_rows()).map_or(0, |(_, y1)| y1)
        } else {
            self.pages
                .get(page - 1)
                .and_then(|p| union_rows(p.dirty, p.shelf.used_rows()))
                .map_or(0, |(_, y1)| y1)
        }
    }

    /// Zero-allocation CPU heap residency snapshot across mask pages and outline texels.
    pub fn cpu_residency(&self) -> AtlasCpuResidency {
        let mut out = AtlasCpuResidency::default();
        let mut add = |(alloc, used, pinned, evictable): (u64, u64, u64, u64)| {
            if alloc > 0 {
                out.allocated_bytes = out.allocated_bytes.saturating_add(alloc);
                out.used_bytes = out.used_bytes.saturating_add(used.min(alloc));
                out.pinned_bytes = out.pinned_bytes.saturating_add(pinned);
                out.evictable_bytes = out.evictable_bytes.saturating_add(evictable);
                out.allocations = out.allocations.saturating_add(1);
            }
        };
        add(page_cpu_residency(&self.data, self.data.capacity(), self.shelf.used_rows(), self.dirty, self.shelf.evicted));
        add(self.sparse.residency_bytes());
        for p in &self.pages {
            add(page_cpu_residency(&p.data, p.data.capacity(), p.shelf.used_rows(), p.dirty, p.shelf.evicted));
            add(p.sparse.residency_bytes());
        }
        add(self.outlines.cpu_residency_bytes());
        out
    }

    #[inline]
    #[doc(hidden)] pub fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.cpu_bytes());
        }
    }

    /// Minimum used rows on `page 0` (`512 × 2048 = 1 MiB` CPU shadow) before an idle,
    /// low-density page 0 is compacted/reset on `ColdTrim` or `GiveBackUnused`.
    #[doc(hidden)] pub const PAGE0_RECLAIM_MIN_ROWS: u32 = 512;

    fn page_busy_for_reclaim(&self, page: usize) -> bool {
        if self.fills.get(page).is_some_and(|q| !q.is_empty()) {
            return true;
        }
        if page == 0 {
            self.dirty.is_some()
                || self.sparse.has_pending_work()
                || self.sparse.external_data
        } else {
            self.pages.get(page - 1).is_some_and(|p| {
                p.dirty.is_some()
                    || p.sparse.has_pending_work()
                    || p.sparse.external_data
            })
        }
    }

    /// Reclaims idle overflow pages (`page >= 1`) and sparsely populated idle `page 0` buffers on
    /// `ColdTrim` (`trim_after_view_close`) and `GiveBackUnused` (`rest`).
    ///
    /// - Evicts any `Use::Idle` overflow page (`page >= 1`) with zero dirty rows, pending fills,
    ///   or external writes, and pops all trailing empty `Use::Idle` overflow pages so their GPU
    ///   textures and 4 MiB CPU shadows release immediately.
    /// - Resets `Use::Idle` `page 0` when `used_rows >= 512`, live density is `< 12.5%`, and
    ///   zero dirty rows, pending fills, or external writes exist.
    #[doc(hidden)] pub fn reclaim_idle_pages(&mut self) -> bool {
        let mut reclaimed = false;
        for p in 1..self.page_count() {
            let s = self.shelf(p);
            if s.used == super::shelf::Use::Idle
                && s.non_empty()
                && !self.page_busy_for_reclaim(p)
            {
                self.evict_page(p);
                reclaimed = true;
            }
        }
        let mut popped = false;
        while self.page_count() > 1 {
            let last = self.page_count() - 1;
            let s = self.shelf(last);
            if s.used != super::shelf::Use::Idle
                || s.non_empty()
                || self.page_busy_for_reclaim(last)
            {
                break;
            }
            self.pages.pop();
            let page_count = self.page_count();
            if self.fills.len() > page_count {
                self.fills.truncate(page_count);
            }
            if self.gpu_keys.len() > page_count {
                self.gpu_keys.truncate(page_count);
            }
            popped = true;
            reclaimed = true;
        }
        let used_rows = self.page_used_rows(0);
        let live = u64::from(self.shelf.live_texels.max(self.shelf.last_active_live_texels()));
        let area = u64::from(used_rows).saturating_mul(u64::from(ATLAS_SIZE));
        if self.shelf.used == super::shelf::Use::Idle
            && self.shelf.non_empty()
            && used_rows >= Self::PAGE0_RECLAIM_MIN_ROWS
            && live.saturating_mul(8) < area
            && !self.page_busy_for_reclaim(0)
        {
            self.evict_page(0);
            reclaimed = true;
        } else if popped {
            self.sync_gauge();
        }
        reclaimed
    }

    /// Shrinks post-eviction glyph atlas CPU shadow buffers, lookup tables, fill queues, and the
    /// GPU outline texel store using 2× hysteresis without evicting any live glyph, disturbing
    /// externally written pages, or forcing a GPU re-upload.
    #[doc(hidden)] pub fn trim_unused(&mut self) {
        shrink_page_data(
            &mut self.data,
            self.shelf.used_rows(),
            self.dirty,
            &mut self.shelf.evicted,
        );
        self.shelf.trim_unused();
        self.sparse.trim_unused();
        for page in &mut self.pages {
            shrink_page_data(
                &mut page.data,
                page.shelf.used_rows(),
                page.dirty,
                &mut page.shelf.evicted,
            );
            page.shelf.trim_unused();
            page.sparse.trim_unused();
        }
        shrink_map(&mut self.map, 64);
        shrink_map(&mut self.icons, 32);
        shrink_map(&mut self.resident_caches, 16);
        shrink_map(&mut self.resident_cache_tiles, 8);
        let page_count = self.page_count();
        while self.fills.len() > page_count && self.fills.last().is_some_and(Vec::is_empty) {
            self.fills.pop();
        }
        for q in &mut self.fills {
            let cap = q.len().saturating_mul(2).max(16);
            if q.capacity() > cap {
                q.shrink_to(cap);
            }
        }
        let fills_cap = self.fills.len().saturating_mul(2).max(4);
        if self.fills.capacity() > fills_cap {
            self.fills.shrink_to(fills_cap);
        }
        while self.gpu_keys.last().is_some_and(Vec::is_empty) {
            self.gpu_keys.pop();
        }
        for keys in &mut self.gpu_keys {
            if keys.is_empty() {
                if keys.capacity() > 0 {
                    *keys = Vec::new();
                }
            } else {
                let cap = keys.len().saturating_mul(2).max(16);
                if keys.capacity() > cap {
                    keys.shrink_to(cap);
                }
            }
        }
        let keys_cap = self.gpu_keys.len().saturating_mul(2).max(4);
        if self.gpu_keys.is_empty() && self.gpu_keys.capacity() > 0 {
            self.gpu_keys = Vec::new();
        } else if self.gpu_keys.capacity() > keys_cap {
            self.gpu_keys.shrink_to(keys_cap);
        }
        if self.gpu_key_index.is_empty() {
            if self.gpu_key_index.capacity() > 0 {
                self.gpu_key_index = GlyphMap::default();
            }
        } else {
            shrink_map(&mut self.gpu_key_index, 16);
        }
        self.trim_settled_outlines();
        self.sync_gauge();
        self.outlines.trim_unused();
    }

    #[doc(hidden)] pub fn evict_dynamic_icon(&mut self, id: u64) {
        self.icons.retain(|k, _| k.icon != IconCacheKey::Dynamic(id));
    }

    /// Cached monochrome icon entries, for tests that bound the atlas.
    #[doc(hidden)]
    pub fn icon_entries(&self) -> usize {
        self.icons.len()
    }

    /// Whether any glyph/icon mask, overflow page, pending fill, dirty row, or outline record is
    /// currently held in this atlas.
    #[doc(hidden)] pub fn has_masks(&self) -> bool {
        self.shelf.non_empty()
            || !self.pages.is_empty()
            || !self.map.is_empty()
            || !self.icons.is_empty()
            || !self.data.is_empty()
            || self.dirty.is_some()
            || self.sparse.has_masks()
            || self.sparse.has_pending_work()
            || self.has_pending_fills()
            || self.outlines.has_records()
    }

    /// Frees every glyph and icon mask page, placement map, fill queue and outline record,
    /// leaving one empty page with a fresh generation and resetting backing to [`AtlasBacking::Cpu`].
    /// Keeps outline config and smoothing flags.
    #[doc(hidden)] pub fn release_masks(&mut self) {
        self.release_masks_inner(true);
    }

    /// Like [`Self::release_masks`], preserving [`AtlasBacking`] and outline backing so live GPU
    /// windows purge stale-scale masks without reverting to flat CPU page shadows.
    #[doc(hidden)] pub fn release_masks_keeping_backing(&mut self) {
        self.release_masks_inner(false);
    }

    fn release_masks_inner(&mut self, reset_backing: bool) {
        self.data = Vec::new();
        self.dirty = None;
        self.dirty_rect = None;
        self.resident_caches = Default::default();
        self.resident_cache_tiles = Default::default();
        self.pages = Vec::new();
        self.clock += 1;
        self.resets += 1;
        self.missed_this_frame = false;
        self.shelf.reset(self.clock);
        if reset_backing {
            self.backing = AtlasBacking::Cpu;
        }
        self.sparse.clear_and_free();
        self.page0_gen = self.alloc_page_gen();
        self.page0_rev = 0;
        self.page0_drained_rev = 0;
        self.map = GlyphMap::default();
        self.gpu_only_counts = [0; super::MAX_OVERFLOW_PAGES];
        self.gpu_mask_counts = [0; super::MAX_OVERFLOW_PAGES];
        self.pending_fill_total = 0;
        self.set_outline_fills(false);
        self.step_outline_epoch(super::fill::OutlineEpochEvent::Cleared);
        self.fills = Vec::new();
        self.gpu_keys = Vec::new();
        self.gpu_key_index = GlyphMap::default();
        self.icons = crate::FxHashMap::default();
        self.sync_gauge();
        if reset_backing {
            self.outlines.release();
        } else {
            self.outlines.release_keeping_backing();
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn has_icon_key(&self, key: IconCacheKey) -> bool {
        self.icons.keys().any(|k| k.icon == key)
    }
}
