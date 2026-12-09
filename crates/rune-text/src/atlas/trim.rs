//! Rest-time and periodic soft shrinking of glyph atlas CPU shadow buffers and lookup tables.

use super::{ATLAS_CPU_START_ROWS, ATLAS_SIZE, Atlas, union_rows};
use crate::IconCacheKey;

pub(crate) static ATLAS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.text.atlas");

pub(super) fn ensure_rows(data: &mut Vec<u8>, need_rows: u32) {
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
    if m.capacity() > cap {
        m.shrink_to(cap);
    }
}

/// CPU heap residency snapshot for [`Atlas`] mask pages and its [`crate::outline::OutlineStore`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AtlasCpuResidency {
    /// Total allocated CPU heap capacity across glyph mask pages and outline texels.
    pub allocated_bytes: u64,
    /// Bytes actively holding live shelf rows and outline texels (`used_bytes <= allocated_bytes`).
    pub used_bytes: u64,
    /// Bytes retained for live glyphs and device-loss recovery.
    pub pinned_bytes: u64,
    /// Excess post-eviction capacity immediately reclaimable by [`Atlas::trim_unused`].
    pub evictable_bytes: u64,
    /// Number of non-empty CPU backing buffers (mask pages + outline texel buffer).
    pub allocations: u32,
}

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
    pub(super) fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.cpu_bytes());
        }
    }

    /// Shrinks post-eviction glyph atlas CPU shadow buffers, lookup tables, fill queues, and the
    /// GPU outline texel store using 2× hysteresis without evicting any live glyph, disturbing
    /// externally written pages, or forcing a GPU re-upload.
    pub(crate) fn trim_unused(&mut self) {
        shrink_page_data(
            &mut self.data,
            self.shelf.used_rows(),
            self.dirty,
            &mut self.shelf.evicted,
        );
        self.sparse.trim_unused();
        for page in &mut self.pages {
            shrink_page_data(
                &mut page.data,
                page.shelf.used_rows(),
                page.dirty,
                &mut page.shelf.evicted,
            );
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
        self.sync_gauge();
        self.outlines.trim_unused();
    }

    pub(crate) fn evict_dynamic_icon(&mut self, id: u64) {
        self.icons.retain(|k, _| k.icon != IconCacheKey::Dynamic(id));
    }

    #[cfg(test)]
    pub(crate) fn has_icon_key(&self, key: IconCacheKey) -> bool {
        self.icons.keys().any(|k| k.icon == key)
    }
}
