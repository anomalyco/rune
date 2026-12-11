//! Budgeted `end_frame`, `trim_unused`, `rest`, `rest_unseen`, and OS memory-pressure
//! lifecycle transitions for [`ImageAtlas`].

use super::super::{
    IMAGE_ATLAS_MAX_BYTES, IMAGE_ATLAS_MAX_PAGES, IMAGE_ATLAS_MAX_SLOTS, ImageAtlas, ImagePage,
    PAGE0_UNSHOWN_GRACE_FRAMES, RelocatedSlot,
};
use crate::residency;

impl ImageAtlas {
    /// End-of-frame lifecycle when a process-wide GPU residency budget is active.
    pub(in crate::atlas) fn end_frame_budgeted(&mut self) {
        let frame = self.frame;
        self.frame = self.frame.saturating_add(1);
        if !self.deferred_prev_frame.is_empty() {
            for (page, x, y, w) in self.deferred_prev_frame.drain(..) {
                if let Some(p) = self.pages.get_mut(page) {
                    p.free_rect(x, y, w);
                }
            }
        }

        // Enforce global budget FIRST while `drawn_this_frame` protects everything drawn on this
        // frame, then advance `drawn_this_frame -> shown_last_frame`.
        let scope = self.budget_scope();
        let plan = residency::finish_atlas_frame(self.atlas_id, self.gpu_device_key.is_some());

        let first_kept = self.pages.first().is_some_and(ImagePage::is_shelf);
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |&(source_id, _), s, pages| {
            let page = &pages[s.page];
            let keep = if page.is_standalone_image() {
                s.touched
                    || (s.live.strong_count() > 0
                        && residency::is_head_tracked(scope, source_id, s.generation))
            } else if page.is_tail_page() {
                s.touched || s.live.strong_count() > 0
            } else {
                s.touched
                    || (s.live.strong_count() > 0
                        && if s.page == 0 {
                            first_kept
                                && frame.saturating_sub(s.last_frame) < PAGE0_UNSHOWN_GRACE_FRAMES
                        } else {
                            page.touched
                        })
            };
            if !keep {
                pages[s.page].free_rect(s.x, s.y, s.w);
            }
            keep
        });

        // Evict oldest non-drawn tails ONLY when EVERY non-drawn head across the process has
        // already been evicted and resident bytes still exceed `budget.resident`.
        if plan.excess_tail_bytes > 0 {
            self.evict_excess_tail_slots(plan.excess_tail_bytes);
        }
        // Unmanaged `Pixels` shelves stay governed by the legacy atlas slot/byte/page caps even
        // while a process-wide GPU residency budget is active for `ImageCache` heads and tails.
        self.enforce_unmanaged_bounds();

        self.retain_starts();
        for slot in self.slots.values_mut() {
            slot.shown = std::mem::take(&mut slot.touched);
        }
        let deferred = self.deferred_pages();
        let held = |i: usize| deferred.get(i).copied().unwrap_or(false);
        for (i, page) in self.pages.iter_mut().enumerate() {
            page.shown = std::mem::take(&mut page.touched);
            if page.live_slots == 0 && !held(i) {
                page.empty();
            }
        }
        let keep = self
            .pages
            .iter()
            .enumerate()
            .rposition(|(i, page)| page.live_slots > 0 || held(i))
            .map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        if self.pages.len() > IMAGE_ATLAS_MAX_PAGES
            && self.pages[..IMAGE_ATLAS_MAX_PAGES].iter().any(ImagePage::has_free_space)
        {
            for slot in self.slots.values_mut() {
                if slot.page >= IMAGE_ATLAS_MAX_PAGES
                    && !self.pages[slot.page].is_standalone_image()
                    && !self.pages[slot.page].is_tail_page()
                {
                    slot.relocate = true;
                }
            }
        }
        std::mem::swap(&mut self.deferred_prev_frame, &mut self.deferred_this_frame);
        self.sync_budget_pages();
        self.sync_gauge();
        #[cfg(test)]
        self.slots.check_live_slots(&self.pages);
    }

    fn enforce_unmanaged_bounds(&mut self) {
        let is_unmanaged = |p: &ImagePage| !p.is_standalone_image() && !p.is_tail_page();
        let mut slots: usize = self.pages.iter().filter(|p| is_unmanaged(p)).map(|p| p.live_slots).sum();
        let mut bytes: usize = self.pages.iter().filter(|p| is_unmanaged(p)).map(ImagePage::pixel_bytes).sum();
        let mut active: usize = self.pages.iter().filter(|p| is_unmanaged(p) && p.is_active()).count();
        let over = |slots: usize, bytes: usize, active: usize| {
            slots > IMAGE_ATLAS_MAX_SLOTS
                || bytes > IMAGE_ATLAS_MAX_BYTES
                || active > IMAGE_ATLAS_MAX_PAGES
        };
        if !over(slots, bytes, active) {
            return;
        }
        let mut evictable: Vec<((u64, usize), u64)> = self
            .slots
            .iter()
            .filter(|(_, s)| !s.touched && is_unmanaged(&self.pages[s.page]))
            .map(|(&k, s)| (k, s.last_frame))
            .collect();
        evictable.sort_unstable_by_key(|&(k, last)| (last, k));
        let deferred = self.deferred_pages();
        for (key, _) in evictable {
            if !over(slots, bytes, active) {
                break;
            }
            if let Some(s) = self.slots.remove(&mut self.pages, &key) {
                slots -= 1;
                let page = &mut self.pages[s.page];
                page.free_rect(s.x, s.y, s.w);
                if !deferred.get(s.page).copied().unwrap_or(false) && page.live_slots == 0 {
                    bytes -= page.pixel_bytes();
                    active -= usize::from(page.is_active());
                    page.empty();
                }
            }
        }
        if bytes > IMAGE_ATLAS_MAX_BYTES {
            for page in &mut self.pages {
                if is_unmanaged(page) {
                    page.shrink_to_fit_rows();
                }
            }
        }
    }

    fn evict_excess_tail_slots(&mut self, mut need_bytes: u64) {
        let mut candidates: Vec<((u64, usize), u64)> = self
            .slots
            .iter()
            .filter(|(_, s)| !s.touched && self.pages[s.page].is_tail_page())
            .map(|(&k, s)| (k, s.last_frame))
            .collect();
        candidates.sort_unstable_by_key(|&(k, last)| (last, k));
        let deferred = self.deferred_pages();
        for (key, _) in candidates {
            if need_bytes == 0 {
                break;
            }
            if let Some(s) = self.slots.remove(&mut self.pages, &key) {
                let page = &mut self.pages[s.page];
                page.free_rect(s.x, s.y, s.w);
                if page.live_slots == 0 && !deferred.get(s.page).copied().unwrap_or(false) {
                    need_bytes = need_bytes.saturating_sub(page.tail_page_bytes());
                    page.empty();
                }
            }
        }
    }

    /// Periodic soft trim (`RestEffect::TrimUnused`) while a budget is active: leaves budgeted
    /// heads and tails untouched (the budget already bounds them) while still trimming unshown
    /// unmanaged `Pixels` slots and shrinking sparse tables.
    pub(in crate::atlas) fn trim_unused_budgeted(&mut self) {
        let scope = self.budget_scope();
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |&(source_id, _), s, pages| {
            let page = &pages[s.page];
            let keep = if page.is_standalone_image() {
                s.shown
                    || s.touched
                    || (s.live.strong_count() > 0
                        && residency::is_head_tracked(scope, source_id, s.generation))
            } else if page.is_tail_page() {
                s.shown || s.touched || s.live.strong_count() > 0
            } else {
                s.shown || s.touched
            };
            if !keep {
                pages[s.page].free_rect(s.x, s.y, s.w);
            }
            keep
        });
        let deferred = self.all_deferred_pages();
        let held = |i: usize| deferred.get(i).copied().unwrap_or(false);
        for (i, page) in self.pages.iter_mut().enumerate() {
            if page.live_slots == 0 && !held(i) {
                page.empty();
            } else if !held(i) && page.is_shelf() {
                page.shrink_if_oversized();
            }
        }
        let keep = self
            .pages
            .iter()
            .enumerate()
            .rposition(|(i, page)| page.live_slots > 0 || held(i))
            .map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        self.shrink_sparse_tables();
        self.sync_budget_pages();
        self.sync_gauge();
        #[cfg(test)]
        self.slots.check_live_slots(&self.pages);
    }

    /// Visible idle rest (`GiveBackUnused`) while a budget is active: keeps last-frame heads and
    /// all tails resident, demotes unshown heads to `Volatile` (or evicts them on backends without
    /// purgeable memory / when `budget.volatile == 0`), and compacts unmanaged `Pixels` shelves.
    pub(in crate::atlas) fn rest_budgeted(&mut self) -> Vec<RelocatedSlot> {
        for (page, x, y, w) in self
            .deferred_prev_frame
            .drain(..)
            .chain(self.deferred_this_frame.drain(..))
        {
            if let Some(p) = self.pages.get_mut(page) {
                p.free_rect(x, y, w);
            }
        }
        let scope = self.budget_scope();
        residency::demote_unshown_heads_for_atlas(self.atlas_id, scope);
        self.prune_evicted_and_unmanaged_on_rest(false)
    }

    /// Unseen rest (`GiveBackAll`, hidden/minimized/covered) while a budget is active: marks ALL
    /// heads of this atlas `Volatile` (keeping `Volatile` Metal textures alive so showing the
    /// window again draws on frame 1 with 0 decodes & 0 writes), keeps tails resident, and drops
    /// unmanaged `Pixels` pages.
    #[doc(hidden)]
    pub fn rest_unseen(&mut self) {
        if !residency::gpu_budget_active() {
            let _cleared = self.clear();
            return;
        }
        for (page, x, y, w) in self
            .deferred_prev_frame
            .drain(..)
            .chain(self.deferred_this_frame.drain(..))
        {
            if let Some(p) = self.pages.get_mut(page) {
                p.free_rect(x, y, w);
            }
        }
        let scope = self.budget_scope();
        residency::demote_all_heads_for_atlas(self.atlas_id, scope);
        let _moved = self.prune_evicted_and_unmanaged_on_rest(true);
    }

    /// Responds to OS memory pressure (`MemoryPressure::Warning` or `MemoryPressure::Critical`):
    /// warning demotes non-drawn heads to `Volatile` (all heads when `unseen`), while critical
    /// pressure evicts all volatile and non-drawn offscreen heads immediately.
    #[doc(hidden)]
    pub fn on_memory_pressure(&mut self, critical: bool, unseen: bool) {
        if !residency::gpu_budget_active() {
            return;
        }
        if !critical {
            if unseen {
                self.rest_unseen();
            } else {
                let _moved = self.rest_budgeted();
            }
            return;
        }
        for (page, x, y, w) in self
            .deferred_prev_frame
            .drain(..)
            .chain(self.deferred_this_frame.drain(..))
        {
            if let Some(p) = self.pages.get_mut(page) {
                p.free_rect(x, y, w);
            }
        }
        let scope = self.budget_scope();
        residency::evict_heads_on_critical_pressure(self.atlas_id, scope, unseen);
        let _moved = self.prune_evicted_and_unmanaged_on_rest(unseen);
    }

    fn prune_evicted_and_unmanaged_on_rest(&mut self, drop_all_unmanaged: bool) -> Vec<RelocatedSlot> {
        let scope = self.budget_scope();
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |&(source_id, _), s, pages| {
            let page = &pages[s.page];
            let keep = if page.is_standalone_image() {
                s.live.strong_count() > 0 && residency::is_head_tracked(scope, source_id, s.generation)
            } else if page.is_tail_page() {
                s.live.strong_count() > 0
            } else {
                !drop_all_unmanaged && s.shown && s.live.strong_count() > 0
            };
            if !keep {
                pages[s.page].free_rect(s.x, s.y, s.w);
            }
            keep
        });
        self.retain_starts();
        let moved = if drop_all_unmanaged {
            Vec::new()
        } else {
            self.compact_shelf_pages_at_rest()
        };
        if !moved.is_empty() {
            self.layout_gen = self.layout_gen.wrapping_add(1);
        }
        for page in &mut self.pages {
            if page.live_slots == 0 {
                page.empty();
            } else if page.is_shelf() {
                page.shrink_to_fit_rows();
            }
        }
        let keep = self
            .pages
            .iter()
            .rposition(|page| page.live_slots > 0)
            .map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        self.shrink_sparse_tables();
        self.sync_budget_pages();
        self.sync_gauge();
        #[cfg(test)]
        self.slots.check_live_slots(&self.pages);
        moved
    }
}