//! O(visible + evicted + dropped) budgeted `end_frame`, `trim_unused`, `rest`, `rest_unseen`, and
//! OS memory-pressure lifecycle transitions for [`ImageAtlas`].

use super::super::{
    IMAGE_ATLAS_MAX_BYTES, IMAGE_ATLAS_MAX_PAGES, IMAGE_ATLAS_MAX_SLOTS, ImageAtlas, ImagePage,
    PAGE0_UNSHOWN_GRACE_FRAMES, RelocatedSlot,
};
use crate::residency::{self, ResidencyEvent};

impl ImageAtlas {
    /// End-of-frame lifecycle when a process-wide GPU residency budget is active.
    ///
    /// Runs in O(visible + evicted + dropped + unmanaged) time — completely independent of the
    /// total number of tracked images in the library (#6505).
    pub(in crate::atlas) fn end_frame_budgeted(&mut self) {
        let frame = self.frame;
        self.frame = self.frame.saturating_add(1);
        let mut maybe_empty: Vec<usize> = Vec::new();
        if !self.deferred_prev_frame.is_empty() {
            for (page, x, y, w) in self.deferred_prev_frame.drain(..) {
                if let Some(p) = self.pages.get_mut(page) {
                    p.free_rect(x, y, w);
                    if p.live_slots == 0 {
                        maybe_empty.push(page);
                    }
                }
            }
        }

        // Enforce global budget FIRST while `drawn_this_frame` protects everything drawn on this
        // frame, then advance `drawn_this_frame -> shown_last_frame`.
        let scope = self.budget_scope();
        let _plan = residency::finish_atlas_frame(self.atlas_id, self.gpu_device_key.is_some());

        // Drain ONLY heads evicted or sources dropped since the previous frame (O(changed)).
        match residency::drain_events_since(&mut self.residency_event_cursor, scope) {
            Ok(events) => {
                for ev in events {
                    match ev {
                        ResidencyEvent::HeadEvicted { source_id, generation, .. } => {
                            self.remove_evicted_head_slots(source_id, generation, &mut maybe_empty);
                        }
                        ResidencyEvent::SourceDropped { source_id } => {
                            self.remove_dropped_source_slots(source_id, &mut maybe_empty);
                        }
                    }
                }
            }
            Err(()) => {
                self.resync_all_budgeted_slots(scope, frame);
                return;
            }
        }

        // Unmanaged `Pixels` shelves stay governed by the legacy atlas slot/byte/page caps even
        // while a process-wide GPU residency budget is active; skip completely in O(1) when none
        // exist (e.g. a pure `ImageCache` photo grid).
        if self.unmanaged_slot_count > 0 {
            self.reap_unmanaged_slots(frame, &mut maybe_empty);
            self.enforce_unmanaged_bounds(&mut maybe_empty);
        }

        if !self.starts.is_empty() {
            self.retain_starts();
        }

        // Advance `touched -> shown` in strictly O(visible) time.
        let prev_shown_slots = std::mem::take(&mut self.shown_slots);
        for key in prev_shown_slots {
            if let Some(slot) = self.slots.get_mut(&key) {
                slot.shown = false;
            }
        }
        let touched_slots = std::mem::take(&mut self.touched_slots);
        for key in touched_slots {
            if let Some(slot) = self.slots.get_mut(&key) {
                slot.shown = std::mem::take(&mut slot.touched);
                if slot.shown {
                    self.shown_slots.push(key);
                }
            }
        }

        let prev_shown_pages = std::mem::take(&mut self.shown_pages);
        for idx in prev_shown_pages {
            if let Some(page) = self.pages.get_mut(idx) {
                page.shown = false;
            }
        }
        let touched_pages = std::mem::take(&mut self.touched_pages);
        for idx in touched_pages {
            if let Some(page) = self.pages.get_mut(idx) {
                page.shown = std::mem::take(&mut page.touched);
                if page.shown {
                    self.shown_pages.push(idx);
                }
            }
        }

        let deferred = self.deferred_pages();
        let held = |i: usize| deferred.get(i).copied().unwrap_or(false);
        for idx in maybe_empty {
            if let Some(page) = self.pages.get(idx)
                && page.is_active()
                && page.live_slots == 0
                && !held(idx)
            {
                self.empty_page_at(idx);
            }
        }

        let mut truncated = false;
        while let Some(last) = self.pages.last() {
            let idx = self.pages.len() - 1;
            if last.live_slots == 0 && !held(idx) {
                if last.is_active() {
                    self.empty_page_at(idx);
                }
                self.pages.pop();
                truncated = true;
            } else {
                break;
            }
        }
        if truncated {
            let len = self.pages.len();
            self.free_pages.retain(|&i| i < len);
            self.dirty_epoch = self.dirty_epoch.wrapping_add(1).max(1);
        }

        std::mem::swap(&mut self.deferred_prev_frame, &mut self.deferred_this_frame);
        self.sync_budget_pages();
        self.sync_gauge();
        #[cfg(test)]
        if self.slots.len() <= 512 {
            self.slots.check_live_slots(&self.pages);
        }
    }

    fn remove_evicted_head_slots(
        &mut self,
        source_id: u64,
        generation: u64,
        maybe_empty: &mut Vec<usize>,
    ) {
        let Some(levels) = self.head_slots_by_source.get(&source_id).cloned() else {
            return;
        };
        for lv in levels {
            let key = (source_id, lv);
            let should_remove = self
                .slots
                .get(&key)
                .is_some_and(|s| !s.touched && s.generation == generation);
            if should_remove && let Some(s) = self.remove_indexed_slot(&key) {
                let page = &mut self.pages[s.page];
                page.free_rect(s.x, s.y, s.w);
                if page.live_slots == 0 {
                    maybe_empty.push(s.page);
                }
            }
        }
    }

    fn remove_dropped_source_slots(&mut self, source_id: u64, maybe_empty: &mut Vec<usize>) {
        if let Some(levels) = self.head_slots_by_source.get(&source_id).cloned() {
            for lv in levels {
                let key = (source_id, lv);
                if self.slots.get(&key).is_some_and(|s| !s.touched)
                    && let Some(s) = self.remove_indexed_slot(&key)
                {
                    let page = &mut self.pages[s.page];
                    page.free_rect(s.x, s.y, s.w);
                    if page.live_slots == 0 {
                        maybe_empty.push(s.page);
                    }
                }
            }
        }
        if let Some(levels) = self.tail_slots_by_source.get(&source_id).cloned() {
            for lv in levels {
                let key = (source_id, lv);
                if self.slots.get(&key).is_some_and(|s| !s.touched)
                    && let Some(s) = self.remove_indexed_slot(&key)
                {
                    let page = &mut self.pages[s.page];
                    page.free_rect(s.x, s.y, s.w);
                    if page.live_slots == 0 {
                        maybe_empty.push(s.page);
                    }
                }
            }
        }
    }

    fn reap_unmanaged_slots(&mut self, frame: u64, maybe_empty: &mut Vec<usize>) {
        let first_kept = self.pages.first().is_some_and(ImagePage::is_shelf);
        let Self { pages, slots, .. } = self;
        let mut removed_unmanaged = 0usize;
        slots.retain(pages, |_, s, pages| {
            let page = &pages[s.page];
            if page.is_standalone_image() || page.is_tail_page() {
                return true;
            }
            let keep = s.touched
                || (s.live.strong_count() > 0
                    && if s.page == 0 {
                        first_kept
                            && frame.saturating_sub(s.last_frame) < PAGE0_UNSHOWN_GRACE_FRAMES
                    } else {
                        page.touched
                    });
            if !keep {
                pages[s.page].free_rect(s.x, s.y, s.w);
                removed_unmanaged += 1;
                if pages[s.page].live_slots == 0 {
                    maybe_empty.push(s.page);
                }
            }
            keep
        });
        if removed_unmanaged > 0 {
            self.unmanaged_slot_count = self.unmanaged_slot_count.saturating_sub(removed_unmanaged);
            self.budget_pages_dirty = true;
        }
    }

    /// Rare one-shot fallback when the 16,384-entry residency event ring wrapped while this window
    /// was asleep.
    fn resync_all_budgeted_slots(&mut self, scope: u64, frame: u64) {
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
        let mut maybe_empty = Vec::new();
        self.enforce_unmanaged_bounds(&mut maybe_empty);
        self.retain_starts();
        for slot in self.slots.values_mut() {
            slot.shown = std::mem::take(&mut slot.touched);
        }
        let deferred = self.deferred_pages();
        let held = |i: usize| deferred.get(i).copied().unwrap_or(false);
        for i in 0..self.pages.len() {
            self.pages[i].shown = std::mem::take(&mut self.pages[i].touched);
            if self.pages[i].is_active() && self.pages[i].live_slots == 0 && !held(i) {
                self.empty_page_at(i);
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
        self.rebuild_budget_indices();
        self.sync_budget_pages();
        self.sync_gauge();
        #[cfg(test)]
        if self.slots.len() <= 512 {
            self.slots.check_live_slots(&self.pages);
        }
    }

    fn enforce_unmanaged_bounds(&mut self, maybe_empty: &mut Vec<usize>) {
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
            if let Some(s) = self.remove_indexed_slot(&key) {
                slots -= 1;
                let page = &mut self.pages[s.page];
                page.free_rect(s.x, s.y, s.w);
                if !deferred.get(s.page).copied().unwrap_or(false) && page.live_slots == 0 {
                    bytes -= page.pixel_bytes();
                    active -= usize::from(page.is_active());
                    maybe_empty.push(s.page);
                }
            }
        }
        if bytes > IMAGE_ATLAS_MAX_BYTES {
            for i in 0..self.pages.len() {
                if is_unmanaged(&self.pages[i]) {
                    let prev_h = self.pages[i].height;
                    self.pages[i].shrink_to_fit_rows();
                    if self.pages[i].height != prev_h {
                        self.mark_page_dirty(i);
                        self.budget_pages_dirty = true;
                    }
                }
            }
        }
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
        for i in 0..self.pages.len() {
            if self.pages[i].is_active() && self.pages[i].live_slots == 0 && !held(i) {
                self.empty_page_at(i);
            } else if !held(i) && self.pages[i].is_shelf() {
                let prev_h = self.pages[i].height;
                self.pages[i].shrink_if_oversized();
                if self.pages[i].height != prev_h {
                    self.mark_page_dirty(i);
                }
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
        self.rebuild_budget_indices();
        self.residency_event_cursor = residency::current_event_seq();
        self.sync_budget_pages();
        self.sync_gauge();
        #[cfg(test)]
        if self.slots.len() <= 512 {
            self.slots.check_live_slots(&self.pages);
        }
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
            for m in &moved {
                self.mark_page_dirty(m.page);
            }
        }
        for i in 0..self.pages.len() {
            if self.pages[i].is_active() && self.pages[i].live_slots == 0 {
                self.empty_page_at(i);
            } else if self.pages[i].is_shelf() {
                let prev_h = self.pages[i].height;
                self.pages[i].shrink_to_fit_rows();
                if self.pages[i].height != prev_h {
                    self.mark_page_dirty(i);
                }
            }
        }
        let keep = self
            .pages
            .iter()
            .rposition(|page| page.live_slots > 0)
            .map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        self.shrink_sparse_tables();
        self.rebuild_budget_indices();
        self.residency_event_cursor = residency::current_event_seq();
        self.sync_budget_pages();
        self.sync_gauge();
        #[cfg(test)]
        if self.slots.len() <= 512 {
            self.slots.check_live_slots(&self.pages);
        }
        moved
    }
}