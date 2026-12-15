//! [`ImageAtlas`] page allocation: first fit across pages, reclaiming idle shelf pages and stale
//! unshown slots once the atlas reaches its page or byte bound.

use super::{Backing, IMAGE_ATLAS_MAX_BYTES, IMAGE_ATLAS_MAX_PAGES, IMAGE_ATLAS_SIZE, ImageAtlas, ImagePage};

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
        // slots on shelf pages.
        let budget_active = self.gpu_budget_active();
        if let Some(i) = self.lru_idle_page(limit, |i, p| {
            !p.shown
                && !p.touched
                && !(budget_active && (p.is_standalone_image() || p.is_tail_page()))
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
            let mut evictable: Vec<((u64, usize), bool, u64)> = self.slots.iter()
                .filter(|(_, s)| s.page < limit && !s.exposure.is_active() && self.pages[s.page].is_shelf())
                .filter(|(_, s)| pinned[s.page].saturating_add(need_area) <= max_area)
                .map(|(&k, s)| (k, s.live.strong_count() > 0, s.last_frame))
                .collect();
            evictable.sort_unstable_by_key(|&(k, alive, last)| (alive, last, k));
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
        let reclaim = self.pages.len() >= IMAGE_ATLAS_MAX_PAGES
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

    pub(super) fn total_bytes(&self) -> usize { self.pages.iter().map(ImagePage::pixel_bytes).sum() }
    pub(super) fn active_pages(&self) -> usize { self.pages.iter().filter(|p| p.is_active()).count() }
}
