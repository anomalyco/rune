//! O(visible + evicted + dropped) budgeted `end_frame`, `trim_unused`, `rest`, `rest_unseen`, and
//! OS memory-pressure lifecycle transitions for [`ImageAtlas`].

use std::sync::Arc;

use super::super::{
    IMAGE_ATLAS_MAX_BYTES, IMAGE_ATLAS_MAX_PAGES, IMAGE_ATLAS_MAX_SLOTS, ImageAtlas, ImagePage,
    RelocatedSlot, UNSHOWN_GRACE_FRAMES,
};
use crate::residency::{self, ResidencyEvent};

impl ImageAtlas {
    /// End-of-frame lifecycle when a process-wide GPU residency budget is active.
    ///
    /// Runs in O(visible + evicted + dropped + unmanaged) time — completely independent of the
    /// total number of tracked images in the library (#6505).
    pub(in crate::atlas) fn end_frame_budgeted(&mut self) {
        if !self.gpu_pins.is_empty() {
            self.clear_gpu_pins();
        } else {
            self.gpu_pins.clear_all_awaiting_replacements();
        }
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
        // while a process-wide GPU residency budget is active; iterate ONLY the disjoint
        // `unmanaged_slots` / `unmanaged_pages` indices so budgeted slots/pages are never scanned.
        let mut reloads = Vec::new();
        if !self.unmanaged_slots.is_empty() || !self.unmanaged_pages.is_empty() {
            self.reap_unmanaged_slots(frame, &mut maybe_empty, &mut reloads);
            self.enforce_unmanaged_bounds(&mut maybe_empty, &mut reloads);
        }

        if !self.starts.is_empty() {
            self.retain_starts();
        }

        // Advance `touched -> shown` in strictly O(visible) time.
        let prev_shown_slots = std::mem::take(&mut self.shown_slots);
        for key in prev_shown_slots {
            if let Some(slot) = self.slots.get_mut(&key) {
                slot.exposure.clear_shown();
            }
        }
        let touched_slots = std::mem::take(&mut self.touched_slots);
        for key in touched_slots {
            if let Some(slot) = self.slots.get_mut(&key)
                && slot.exposure.is_touched()
            {
                slot.exposure.finish_frame();
                self.shown_slots.push(key);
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
            if let Some(page) = self.pages.get_mut(idx)
                && std::mem::take(&mut page.touched)
            {
                page.shown = true;
                self.shown_pages.push(idx);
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
        Self::notify_gpu_only_reloads(reloads);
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
                .is_some_and(|s| !s.exposure.is_touched() && s.generation == generation);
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
                if self.slots.get(&key).is_some_and(|s| !s.exposure.is_touched())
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
                if self.slots.get(&key).is_some_and(|s| !s.exposure.is_touched())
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

    fn reap_unmanaged_slots(
        &mut self,
        frame: u64,
        maybe_empty: &mut Vec<usize>,
        reloads: &mut Vec<Arc<crate::pixels::FrameInner>>,
    ) {
        if self.unmanaged_slots.is_empty() {
            return;
        }
        let cutoff = if self.unmanaged_pages.len() < IMAGE_ATLAS_MAX_PAGES {
            self.pages.len()
        } else {
            self.non_standalone_page_cutoff()
        };
        let mut to_remove: Vec<crate::slots::SlotKey> = Vec::new();
        let Self { pages, slots, unmanaged_slots, .. } = self;
        for &key in unmanaged_slots.iter() {
            let Some(s) = slots.get_mut(&key) else {
                to_remove.push(key);
                continue;
            };
            let page = &pages[s.page];
            if page.is_standalone_image() || page.is_tail_page() {
                to_remove.push(key);
                continue;
            }
            let keep = s.exposure.is_touched()
                || (s.live.strong_count() > 0
                    && if s.page < cutoff {
                        frame.saturating_sub(s.last_frame) < UNSHOWN_GRACE_FRAMES
                            || s.keep_unshown_gpu_only_reloadable(page, cutoff)
                    } else {
                        page.touched
                    });
            if !keep {
                to_remove.push(key);
            }
        }
        for key in to_remove {
            self.unmanaged_slots.remove(&key);
            if let Some(s) = self.slots.remove(&mut self.pages, &key) {
                Self::collect_gpu_only_reload(&s, reloads);
                let page = &mut self.pages[s.page];
                page.free_rect(s.x, s.y, s.w);
                if page.live_slots == 0 {
                    maybe_empty.push(s.page);
                }
                self.budget_pages_dirty = true;
            }
        }
    }

    /// Rare one-shot fallback when the 16,384-entry residency event ring wrapped while this window
    /// was asleep.
    fn resync_all_budgeted_slots(&mut self, scope: u64, frame: u64) {
        let cutoff = self.non_standalone_page_cutoff();
        let mut reloads = Vec::new();
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |&(source_id, _), s, pages| {
            let page = &pages[s.page];
            let keep = if page.is_standalone_image() {
                s.exposure.is_touched()
                    || (s.live.strong_count() > 0
                        && residency::is_head_tracked(scope, source_id, s.generation))
            } else if page.is_tail_page() {
                s.exposure.is_touched() || s.live.strong_count() > 0
            } else {
                s.exposure.is_touched()
                    || (s.live.strong_count() > 0
                        && if s.page < cutoff {
                            frame.saturating_sub(s.last_frame) < UNSHOWN_GRACE_FRAMES
                                || s.keep_unshown_gpu_only_reloadable(page, cutoff)
                        } else {
                            page.touched
                        })
            };
            if !keep {
                pages[s.page].free_rect(s.x, s.y, s.w);
                Self::collect_gpu_only_reload(s, &mut reloads);
            }
            keep
        });
        self.rebuild_budget_indices();
        let mut maybe_empty = Vec::new();
        self.enforce_unmanaged_bounds(&mut maybe_empty, &mut reloads);
        self.retain_starts();
        for slot in self.slots.values_mut() {
            let _ = slot.exposure.finish_frame();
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
        let relocate_cutoff = self.non_standalone_slot_cutoff();
        if self.pages.len() > relocate_cutoff
            && self.pages[..relocate_cutoff].iter().any(ImagePage::has_free_space)
        {
            for slot in self.slots.values_mut() {
                if slot.page >= relocate_cutoff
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
        Self::notify_gpu_only_reloads(reloads);
    }

    fn enforce_unmanaged_bounds(
        &mut self,
        maybe_empty: &mut Vec<usize>,
        reloads: &mut Vec<Arc<crate::pixels::FrameInner>>,
    ) {
        if self.unmanaged_pages.is_empty() && self.unmanaged_slots.is_empty() {
            return;
        }
        let mut slots = 0usize;
        let mut bytes = 0usize;
        let mut active = 0usize;
        for &idx in &self.unmanaged_pages {
            let Some(p) = self.pages.get(idx) else { continue };
            if !p.is_standalone_image() && !p.is_tail_page() {
                slots += p.live_slots;
                bytes += p.pixel_bytes();
                active += usize::from(p.is_active());
            }
        }
        let over = |slots: usize, bytes: usize, active: usize| {
            slots > IMAGE_ATLAS_MAX_SLOTS
                || bytes > IMAGE_ATLAS_MAX_BYTES
                || active > IMAGE_ATLAS_MAX_PAGES
        };
        if !over(slots, bytes, active) {
            return;
        }
        let mut evictable: Vec<(crate::slots::SlotKey, u64)> = self
            .unmanaged_slots
            .iter()
            .filter_map(|&k| {
                let s = self.slots.get(&k)?;
                (!s.exposure.is_touched()).then_some((k, s.last_frame))
            })
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut evictable, |&(ka, la), &(kb, lb)| {
            (la, ka) < (lb, kb)
        });
        let deferred = self.deferred_pages();
        for (key, _) in evictable {
            if !over(slots, bytes, active) {
                break;
            }
            if let Some(s) = self.remove_indexed_slot(&key) {
                Self::collect_gpu_only_reload(&s, reloads);
                slots = slots.saturating_sub(1);
                let page = &mut self.pages[s.page];
                page.free_rect(s.x, s.y, s.w);
                if !deferred.get(s.page).copied().unwrap_or(false) && page.live_slots == 0 {
                    bytes = bytes.saturating_sub(page.pixel_bytes());
                    active = active.saturating_sub(usize::from(page.is_active()));
                    maybe_empty.push(s.page);
                }
            }
        }
        if bytes > IMAGE_ATLAS_MAX_BYTES {
            let page_indices: Vec<usize> = self.unmanaged_pages.iter().copied().collect();
            for i in page_indices {
                let shrunk = if let Some(page) = self.pages.get_mut(i)
                    && !page.is_standalone_image()
                    && !page.is_tail_page()
                {
                    let prev_h = page.height;
                    page.shrink_to_fit_rows();
                    (page.height != prev_h, page.data().is_empty())
                } else {
                    (false, false)
                };
                if shrunk.0 {
                    self.mark_page_dirty(i);
                    self.budget_pages_dirty = true;
                    if shrunk.1 {
                        self.collect_page_gpu_only_reloads(i, true, reloads);
                    }
                }
            }
        }
        if self.unmanaged_pages.len() > IMAGE_ATLAS_MAX_PAGES {
            let cutoff = self.non_standalone_slot_cutoff();
            if self
                .unmanaged_pages
                .iter()
                .filter(|&&i| i < cutoff)
                .any(|&i| self.pages.get(i).is_some_and(ImagePage::has_free_space))
            {
                for &key in &self.unmanaged_slots {
                    if let Some(slot) = self.slots.get_mut(&key)
                        && slot.page >= cutoff
                    {
                        slot.relocate = true;
                    }
                }
            }
        }
    }

    /// Periodic soft trim (`RestEffect::TrimUnused`) while a budget is active: leaves budgeted
    /// heads and tails untouched (the budget already bounds them) while still trimming unshown
    /// unmanaged `Pixels` slots and shrinking sparse tables.
    pub(in crate::atlas) fn trim_unused_budgeted(&mut self) {
        let scope = self.budget_scope();
        let cutoff = self.non_standalone_page_cutoff();
        let mut no_shrink: Vec<bool> = Vec::new();
        let mut reloads = Vec::new();
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |&(source_id, _), s, pages| {
            let page = &pages[s.page];
            let keep = if page.is_standalone_image() {
                s.exposure.is_active()
                    || (s.live.strong_count() > 0
                        && residency::is_head_tracked(scope, source_id, s.generation))
            } else if page.is_tail_page() {
                s.exposure.is_active() || s.live.strong_count() > 0
            } else {
                s.exposure.is_active()
                    || s.keep_unshown_gpu_only_reloadable(page, cutoff)
            };
            if !keep {
                pages[s.page].free_rect(s.x, s.y, s.w);
                Self::collect_gpu_only_reload(s, &mut reloads);
            } else if page.is_shelf()
                && page.data().is_empty()
                && (s.live.strong_count() == 0 || s.refresh_gpu_only_reloadable())
            {
                if no_shrink.is_empty() {
                    no_shrink.resize(pages.len(), false);
                }
                if let Some(flag) = no_shrink.get_mut(s.page) {
                    *flag = true;
                }
            }
            keep
        });
        let deferred = self.all_deferred_pages();
        let held = |i: usize| deferred.get(i).copied().unwrap_or(false);
        let skip_shrink = |i: usize| no_shrink.get(i).copied().unwrap_or(false);
        for i in 0..self.pages.len() {
            if self.pages[i].is_active() && self.pages[i].live_slots == 0 && !held(i) {
                self.empty_page_at(i);
            } else if !held(i)
                && self.pages[i].is_shelf()
                && !(self.pages[i].data().is_empty()
                    && (skip_shrink(i) || self.pages[i].has_pending_patch()))
            {
                let prev_h = self.pages[i].height;
                self.pages[i].shrink_if_oversized();
                if self.pages[i].height != prev_h {
                    self.mark_page_dirty(i);
                    if self.pages[i].data().is_empty() {
                        self.collect_page_gpu_only_reloads(i, true, &mut reloads);
                    }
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
        Self::notify_gpu_only_reloads(reloads);
    }

    /// Visible idle rest (`GiveBackUnused`) while a budget is active: keeps last-frame heads and
    /// all tails resident, demotes unshown heads to `Volatile` (or evicts them on backends without
    /// purgeable memory / when `budget.volatile == 0`), and compacts unmanaged `Pixels` shelves.
    pub(in crate::atlas) fn rest_budgeted_pinned(
        &mut self,
        pinned: &dyn Fn(usize, [u32; 4]) -> bool,
    ) -> Vec<RelocatedSlot> {
        self.touched_cached.clear();
        self.touched_cached_index.clear();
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
        self.prune_evicted_and_unmanaged_on_rest(false, pinned)
    }

    /// Unseen rest (`GiveBackAll`, hidden/minimized/covered) while a budget is active: marks ALL
    /// heads of this atlas `Volatile` (keeping `Volatile` Metal textures alive so showing the
    /// window again draws on frame 1 with 0 decodes & 0 writes), keeps tails resident, and drops
    /// unmanaged `Pixels` pages.
    #[doc(hidden)]
    #[inline]
    pub fn rest_unseen(&mut self) {
        if !rune_core::render_used::image_used() {
            if !self.gpu_budget_active() {
                let _cleared = self.clear();
            }
            return;
        }
        self.rest_unseen_impl();
    }

    #[cold]
    #[inline(never)]
    fn rest_unseen_impl(&mut self) {
        if !self.gpu_budget_active() {
            let mut saved = std::mem::take(&mut self.shown_cached);
            saved.retain(|e| e.2.strong_count() > 0);
            let _cleared = self.clear_defer_reloads();
            self.shown_cached = saved;
            self.shrink_sparse_tables();
            return;
        }
        self.touched_cached.clear();
        self.touched_cached_index.clear();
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
        let _moved = self.prune_evicted_and_unmanaged_on_rest(true, &|_, _| false);
    }

    /// Responds to OS memory pressure (`MemoryPressure::Warning` or `MemoryPressure::Critical`).
    #[doc(hidden)]
    #[inline]
    pub fn on_memory_pressure(&mut self, critical: bool, unseen: bool) {
        let _ = self.on_memory_pressure_with_moves(critical, unseen, |_, _| false);
    }

    /// Like [`Self::on_memory_pressure`], keeping `pinned(page, rect)` slots in place and
    /// returning every relocated slot so callers remap runtime & presenter image UVs/pages.
    #[doc(hidden)]
    #[inline]
    pub fn on_memory_pressure_with_moves(
        &mut self,
        critical: bool,
        unseen: bool,
        pinned: impl Fn(usize, [u32; 4]) -> bool,
    ) -> Vec<RelocatedSlot> {
        if !rune_core::render_used::image_used() {
            return Vec::new();
        }
        self.on_memory_pressure_with_moves_impl(critical, unseen, &pinned)
    }

    #[cold]
    #[inline(never)]
    fn on_memory_pressure_with_moves_impl(
        &mut self,
        critical: bool,
        unseen: bool,
        pinned: &dyn Fn(usize, [u32; 4]) -> bool,
    ) -> Vec<RelocatedSlot> {
        if !self.gpu_budget_active() {
            return Vec::new();
        }
        if !critical {
            if unseen {
                self.rest_unseen();
                return Vec::new();
            }
            return self.rest_budgeted_pinned(pinned);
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
        self.prune_evicted_and_unmanaged_on_rest(unseen, pinned)
    }

    fn prune_evicted_and_unmanaged_on_rest(
        &mut self,
        drop_all_unmanaged: bool,
        pinned: &dyn Fn(usize, [u32; 4]) -> bool,
    ) -> Vec<RelocatedSlot> {
        let scope = self.budget_scope();
        let mut reloads = Vec::new();
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |&(source_id, _), s, pages| {
            let page = &pages[s.page];
            let keep = if page.is_standalone_image() {
                s.live.strong_count() > 0 && residency::is_head_tracked(scope, source_id, s.generation)
            } else if page.is_tail_page() {
                s.live.strong_count() > 0
            } else if drop_all_unmanaged {
                false
            } else {
                match s.exposure {
                    crate::slots::SlotExposure::Settled { on_screen: true } => s.live.strong_count() > 0,
                    crate::slots::SlotExposure::Settled { on_screen: false } => {
                        s.live.upgrade().is_some_and(|inner| {
                            !inner.has_reload_callback() || pinned(s.page, [s.x, s.y, s.w, s.h])
                        })
                    }
                    _ => false,
                }
            };
            if !keep {
                pages[s.page].free_rect(s.x, s.y, s.w);
                if !drop_all_unmanaged
                    && !crate::pixels::gpu_only_notify_suppressed()
                    && !matches!(s.exposure, crate::slots::SlotExposure::Settled { on_screen: false })
                {
                    Self::collect_gpu_only_reload(s, &mut reloads);
                }
            }
            keep
        });
        self.retain_starts();
        let moved = if drop_all_unmanaged {
            Vec::new()
        } else {
            self.compact_shelf_pages_at_rest(&mut reloads, pinned)
        };
        if !moved.is_empty() {
            self.layout_gen = self.layout_gen.wrapping_add(1);
            for m in &moved {
                self.mark_page_dirty(m.new_page);
                if m.old_page != m.new_page {
                    self.mark_page_dirty(m.old_page);
                }
            }
        }
        for i in 0..self.pages.len() {
            if self.pages[i].is_active() && self.pages[i].live_slots == 0 {
                self.empty_page_at(i);
            } else if self.pages[i].is_shelf()
                && (!self.pages[i].data().is_empty() || self.page_allows_gpu_relocation(i, pinned))
            {
                let prev_h = self.pages[i].height;
                self.pages[i].shrink_to_tight_rows();
                if self.pages[i].height != prev_h {
                    self.mark_page_dirty(i);
                    if self.pages[i].data().is_empty() {
                        self.collect_page_gpu_only_reloads(i, true, &mut reloads);
                    }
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
        Self::notify_gpu_only_reloads(reloads);
        moved
    }
}