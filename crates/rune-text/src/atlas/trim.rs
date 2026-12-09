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

impl Atlas {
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
