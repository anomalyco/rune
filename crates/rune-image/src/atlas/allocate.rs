//! [`ImageAtlas`] page allocation: first fit across pages, reclaiming idle shelf pages and stale
//! unshown slots once the atlas reaches its page or byte bound.

use std::sync::Arc;

use rune_core::FxHashMap;

use super::{
    Backing, IMAGE_ATLAS_MAX_BYTES, IMAGE_ATLAS_MAX_PAGES, IMAGE_ATLAS_MAX_SLOTS,
    IMAGE_ATLAS_MAX_STANDALONE_PAGES, IMAGE_ATLAS_SIZE, ImageAtlas, ImagePage, max_side,
};
use crate::slots::SlotKey;

fn standalone_page_source_id(page: &ImagePage) -> Option<u64> {
    page.block_meta()
        .map(|m| m.source_id)
        .or_else(|| page.standalone_meta().map(|m| m.source_id))
}

fn standalone_page_generation(page: &ImagePage) -> u64 {
    page.block_meta()
        .map(|m| m.generation)
        .or_else(|| page.standalone_meta().map(|m| m.generation))
        .unwrap_or(0)
}

fn standalone_page_gpu_bytes(page: &ImagePage) -> usize {
    if !page.is_active() {
        return 0;
    }
    if let Some(meta) = page.block_meta() {
        return meta.total_block_bytes;
    }
    let Some(meta) = page.standalone_meta() else {
        return 0;
    };
    let [bw, bh] = meta.base_size;
    let total_mips = (meta.mip_count as usize).min(crate::mips::mip_count_for(bw, bh));
    if bw == 0 || bh == 0 || total_mips == 0 {
        return 0;
    }
    let limit = max_side();
    let mut base_mip = 0usize;
    while base_mip < total_mips {
        let (mw, mh) = crate::mips::mip_dimensions(bw, bh, base_mip);
        if mw > 0 && mh > 0 && mw.max(mh) <= limit {
            break;
        }
        base_mip += 1;
    }
    let mut total = 0usize;
    for lv in base_mip..total_mips {
        let (mw, mh) = crate::mips::mip_dimensions(bw, bh, lv);
        let level_bytes = (mw as usize)
            .checked_mul(mh as usize)
            .and_then(|px| px.checked_mul(4))
            .unwrap_or(usize::MAX);
        total = total.saturating_add(level_bytes);
    }
    total
}

fn standalone_page_gpu_rank(page: &ImagePage) -> (u64, usize) {
    (standalone_page_generation(page), standalone_page_gpu_bytes(page))
}

impl ImageAtlas {
    pub(super) fn try_allocate_within(
        &mut self,
        w: u32,
        h: u32,
        max_pages: usize,
        reclaim_stale: bool,
    ) -> Option<(usize, u32, u32, bool)> {
        let retain_cpu = self.backing == Backing::Cpu;
        let limit = max_pages.min(self.pages.len());
        for i in 0..limit {
            if !self.pages[i].is_active() {
                let full_shelf = i > 0 && self.has_active_shelf_page(None);
                self.pages[i] = ImagePage::new_with_shelf_rows(w, h, retain_cpu, full_shelf);
                if retain_cpu { self.has_cpu_page_data = true; }
                self.budget_pages_dirty = true;
            }
            if let Some((x, y, disjoint)) = self.pages[i].allocate(w, h) {
                self.mark_page_dirty(i);
                return Some((i, x, y, disjoint));
            }
        }
        if !reclaim_stale { return None; }
        let is_shelf_req = w <= IMAGE_ATLAS_SIZE && h <= IMAGE_ATLAS_SIZE;
        // At or past the atlas bound: start over the least-recently-used idle shelf page before
        // reallocating or evicting individual stale slots.
        if is_shelf_req
            && let Some(i) = self.lru_idle_page(limit, |i, p| {
                !p.shown && !p.touched && p.is_shelf() && !p.shelves.is_empty() && !self.page_pinned(i)
            })
        {
            let mut reloads = Vec::new();
            self.collect_page_gpu_only_reloads(i, false, &mut reloads);
            self.slots.drop_page(&mut self.pages, i);
            let page = &mut self.pages[i];
            page.reset_shelves();
            let (x, y, disjoint) = page.allocate(w, h).unwrap();
            self.rebuild_budget_indices();
            self.dirty_whole = true;
            self.mark_page_dirty(i);
            Self::notify_gpu_only_reloads(reloads);
            return Some((i, x, y, disjoint));
        }
        // Still over the atlas bound: reclaim the least-recently-used idle page or stale unshown
        // slots on shelf pages, never overwriting standalone or tail pages.
        if let Some(i) = self.lru_idle_page(limit, |i, p| {
            !p.shown
                && !p.touched
                && !p.is_standalone_image()
                && !p.is_tail_page()
                && !self.page_pinned(i)
        }) {
            let mut reloads = Vec::new();
            self.collect_page_gpu_only_reloads(i, false, &mut reloads);
            self.slots.drop_page(&mut self.pages, i);
            let full_shelf = i > 0 && self.has_active_shelf_page(Some(i));
            self.pages[i] = ImagePage::new_with_shelf_rows(w, h, retain_cpu, full_shelf);
            let (x, y, disjoint) = self.pages[i].allocate(w, h).unwrap();
            self.rebuild_budget_indices();
            self.dirty_whole = true;
            self.mark_page_dirty(i);
            Self::notify_gpu_only_reloads(reloads);
            return Some((i, x, y, disjoint));
        }
        if !is_shelf_req { return None; }
        let (pinned, stale) = self.slots.page_stats(&self.pages, limit);
        if stale {
            let need_area = u64::from(w) * u64::from(h);
            let max_area = u64::from(IMAGE_ATLAS_SIZE) * u64::from(IMAGE_ATLAS_SIZE);
            let mut evictable: Vec<(SlotKey, bool, u64)> = self.slots.iter()
                .filter(|(_, s)| s.page < limit && !s.exposure.is_active() && self.pages[s.page].is_shelf())
                .filter(|(_, s)| pinned[s.page].saturating_add(need_area) <= max_area)
                .map(|(&k, s)| (k, s.live.strong_count() > 0, s.last_frame))
                .collect();
            rune_core::sort::small_sort_unstable_by(&mut evictable, |&(ka, aa, la), &(kb, ab, lb)| {
                (aa, la, ka) < (ab, lb, kb)
            });
            let mut reloads = Vec::new();
            for (key, _, _) in evictable {
                if let Some(s) = self.remove_indexed_slot(&key) {
                    Self::collect_gpu_only_reload(&s, &mut reloads);
                    self.pages[s.page].free_rect(s.x, s.y, s.w);
                    if let Some((x, y, disjoint)) = self.pages[s.page].allocate(w, h) {
                        self.mark_page_dirty(s.page);
                        Self::notify_gpu_only_reloads(reloads);
                        return Some((s.page, x, y, disjoint));
                    }
                }
            }
            Self::notify_gpu_only_reloads(reloads);
        }
        None
    }

    /// Picks the least-recently-used idle page in `0..limit` matching `pred`: pages with no live
    /// slots first, then the lowest newest-live-slot `last_frame` (tie-broken by page index).
    fn lru_idle_page(
        &self,
        limit: usize,
        mut pred: impl FnMut(usize, &ImagePage) -> bool,
    ) -> Option<usize> {
        let mut eligible = vec![false; limit];
        let mut first = None;
        let mut count = 0usize;
        for (i, p) in self.pages[..limit].iter().enumerate() {
            if pred(i, p) {
                eligible[i] = true;
                if first.is_none() {
                    first = Some(i);
                }
                count += 1;
            }
        }
        if count <= 1 {
            return first;
        }
        let mut page_rank: Vec<(bool, u64)> = vec![(false, 0); limit];
        for s in self.slots.values() {
            if s.page < limit && eligible[s.page] && s.live.strong_count() > 0 {
                let (has_live, max_last) = &mut page_rank[s.page];
                *max_last = if *has_live { (*max_last).max(s.last_frame) } else { s.last_frame };
                *has_live = true;
            }
        }
        (0..limit)
            .filter(|&i| eligible[i])
            .min_by_key(|&i| (page_rank[i].0, page_rank[i].1, i))
    }

    #[inline]
    fn has_active_shelf_page(&self, skip: Option<usize>) -> bool {
        self.pages
            .iter()
            .enumerate()
            .any(|(idx, page)| skip != Some(idx) && page.is_shelf())
    }

    pub(super) fn allocate(&mut self, w: u32, h: u32) -> (usize, u32, u32, bool) {
        let full_shelf = self.has_active_shelf_page(None);
        let need_bytes = ImagePage::initial_bytes_for(w, h, full_shelf);
        let reclaim = self.active_non_standalone_pages() >= IMAGE_ATLAS_MAX_PAGES
            || self.total_bytes().saturating_add(need_bytes) > IMAGE_ATLAS_MAX_BYTES;
        if let Some(placed) = self.try_allocate_within(w, h, self.pages.len(), reclaim) {
            return placed;
        }
        let retain_cpu = self.backing == Backing::Cpu;
        let full_shelf = self.has_active_shelf_page(None);
        let mut page = ImagePage::new_with_shelf_rows(w, h, retain_cpu, full_shelf);
        let (x, y, disjoint) = page.allocate(w, h).unwrap();
        if retain_cpu {
            self.has_cpu_page_data = true;
        }
        self.budget_pages_dirty = true;
        self.pages.push(page);
        let idx = self.pages.len() - 1;
        self.mark_page_dirty(idx);
        (idx, x, y, disjoint)
    }

    fn page_pinned(&self, page: usize) -> bool {
        self.deferred_this_frame.iter().chain(&self.deferred_prev_frame).any(|&(p, ..)| p == page)
    }

    pub(super) fn active_non_standalone_pages(&self) -> usize {
        self.pages
            .iter()
            .filter(|p| p.is_active() && !p.is_standalone_image() && !p.is_tail_page())
            .count()
    }

    pub(super) fn active_standalone_pages(&self) -> usize {
        self.pages
            .iter()
            .filter(|p| p.is_active() && p.is_standalone_image())
            .count()
    }

    fn non_standalone_cutoff(&self, active_only: bool) -> usize {
        let mut count = 0usize;
        for (i, p) in self.pages.iter().enumerate() {
            if (!active_only || p.is_active()) && !p.is_standalone_image() && !p.is_tail_page() {
                count += 1;
                if count == IMAGE_ATLAS_MAX_PAGES {
                    return i + 1;
                }
            }
        }
        self.pages.len()
    }

    /// Index immediately after the `IMAGE_ATLAS_MAX_PAGES`-th active non-standalone, non-tail
    /// page, or `self.pages.len()` when fewer exist.
    pub(super) fn non_standalone_page_cutoff(&self) -> usize {
        self.non_standalone_cutoff(true)
    }

    /// Index immediately after the `IMAGE_ATLAS_MAX_PAGES`-th non-standalone, non-tail page slot
    /// (including inactive reusable holes), or `self.pages.len()` when fewer exist.
    pub(super) fn non_standalone_slot_cutoff(&self) -> usize {
        self.non_standalone_cutoff(false)
    }

    /// Total GPU texture bytes for standalone `source_id` across its clamped shared mip chain
    /// (counted once per source using the newest active generation, breaking ties by chain size,
    /// matching renderer storage keyed by `source_id`).
    pub(super) fn standalone_source_gpu_bytes(&self, source_id: u64) -> usize {
        let Some(levels) = self.head_slots_by_source.get(&source_id) else {
            return 0;
        };
        levels
            .iter()
            .filter_map(|&lv| self.slots.get(&(source_id, lv)))
            .filter_map(|s| self.pages.get(s.page))
            .filter(|p| p.is_active())
            .map(standalone_page_gpu_rank)
            .max()
            .map_or(0, |(_, bytes)| bytes)
    }

    fn unindexed_standalone_source_gpu_bytes(&self, source_id: u64) -> usize {
        self.pages
            .iter()
            .filter(|p| {
                p.is_active()
                    && p.live_slots > 0
                    && standalone_page_source_id(p) == Some(source_id)
            })
            .map(standalone_page_gpu_rank)
            .max()
            .map_or(0, |(_, bytes)| bytes)
    }

    pub(super) fn total_bytes(&self) -> usize {
        let mut total = 0usize;
        for page in &self.pages {
            if !page.is_standalone_image() {
                total = total.saturating_add(page.pixel_bytes());
            }
        }
        for &source_id in self.head_slots_by_source.keys() {
            total = total.saturating_add(self.standalone_source_gpu_bytes(source_id));
        }
        let mut unindexed: Option<FxHashMap<u64, (u64, usize)>> = None;
        for page in &self.pages {
            if page.is_active()
                && page.live_slots > 0
                && let Some(source_id) = standalone_page_source_id(page)
                && !self.head_slots_by_source.contains_key(&source_id)
            {
                let rank = standalone_page_gpu_rank(page);
                let map = unindexed.get_or_insert_with(FxHashMap::default);
                map.entry(source_id)
                    .and_modify(|cur| *cur = (*cur).max(rank))
                    .or_insert(rank);
            }
        }
        if let Some(map) = unindexed {
            for (_, bytes) in map.into_values() {
                total = total.saturating_add(bytes);
            }
        }
        total
    }

    pub(super) fn enforce_bounds(
        &mut self,
        reloads: &mut Vec<Arc<crate::pixels::FrameInner>>,
        deferred: &[bool],
    ) {
        // Emptying a page (or removing a head slot of a standalone source) is the only change here
        // to tracked bytes and active counts, so update them incrementally per eviction instead of
        // re-summing every page.
        let mut bytes = self.total_bytes();
        let mut active_non_standalone = self.active_non_standalone_pages();
        let mut active_standalone = self.active_standalone_pages();
        let over = |slots: usize, bytes: usize, non_standalone: usize, standalone: usize| {
            slots > IMAGE_ATLAS_MAX_SLOTS
                || bytes > IMAGE_ATLAS_MAX_BYTES
                || non_standalone > IMAGE_ATLAS_MAX_PAGES
                || standalone > IMAGE_ATLAS_MAX_STANDALONE_PAGES
        };
        if !over(self.slots.len(), bytes, active_non_standalone, active_standalone) {
            return;
        }
        let mut evictable: Vec<(SlotKey, u64, usize)> = self
            .slots
            .iter()
            .filter(|(_, s)| !s.exposure.is_shown())
            .map(|(&k, s)| (k, s.last_frame, s.page))
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut evictable, |&(ka, la, _), &(kb, lb, _)| {
            (la, ka) < (lb, kb)
        });
        for (key, _, page_idx) in evictable {
            let slot_count = self.slots.len();
            if !over(slot_count, bytes, active_non_standalone, active_standalone) {
                break;
            }
            let is_standalone = self.pages[page_idx].is_standalone_image();
            let is_tail = self.pages[page_idx].is_tail_page();
            let helps = slot_count > IMAGE_ATLAS_MAX_SLOTS
                || bytes > IMAGE_ATLAS_MAX_BYTES
                || (is_standalone && active_standalone > IMAGE_ATLAS_MAX_STANDALONE_PAGES)
                || (!is_standalone && !is_tail && active_non_standalone > IMAGE_ATLAS_MAX_PAGES);
            if !helps {
                continue;
            }
            let (was_indexed, standalone_src_bytes) = if is_standalone {
                if self.head_slots_by_source.contains_key(&key.0) {
                    (true, self.standalone_source_gpu_bytes(key.0))
                } else {
                    (false, self.unindexed_standalone_source_gpu_bytes(key.0))
                }
            } else {
                (false, 0)
            };
            if let Some(s) = self.remove_indexed_slot(&key) {
                Self::collect_gpu_only_reload(&s, reloads);
                self.pages[s.page].free_rect(s.x, s.y, s.w);
                if is_standalone {
                    let after = if was_indexed {
                        self.standalone_source_gpu_bytes(key.0)
                    } else {
                        self.unindexed_standalone_source_gpu_bytes(key.0)
                    };
                    bytes = bytes.saturating_sub(standalone_src_bytes).saturating_add(after);
                }
                if !deferred.get(s.page).copied().unwrap_or(false) && self.pages[s.page].live_slots == 0 {
                    let was_active = usize::from(self.pages[s.page].is_active());
                    if is_standalone {
                        active_standalone = active_standalone.saturating_sub(was_active);
                    } else {
                        bytes = bytes.saturating_sub(self.pages[s.page].pixel_bytes());
                        if !is_tail {
                            active_non_standalone = active_non_standalone.saturating_sub(was_active);
                        }
                    }
                    self.empty_page_at(s.page);
                }
            }
        }
        if self.total_bytes() > IMAGE_ATLAS_MAX_BYTES {
            for i in 0..self.pages.len() {
                let prev_h = self.pages[i].height;
                self.pages[i].shrink_to_fit_rows();
                if self.pages[i].height != prev_h {
                    self.mark_page_dirty(i);
                    if self.pages[i].data().is_empty() {
                        self.collect_page_gpu_only_reloads(i, true, reloads);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn active_pages(&self) -> usize { self.pages.iter().filter(|p| p.is_active()).count() }
}

#[cfg(test)]
#[path = "standalone_bounds_tests.rs"]
mod standalone_bounds_tests;
