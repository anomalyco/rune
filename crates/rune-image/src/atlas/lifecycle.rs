//! [`ImageAtlas`] frame lifecycle: end-of-frame and at-rest eviction, the periodic soft trim,
//! animation-start bookkeeping and the slot/byte/page bounds.

use std::collections::HashSet;
use std::sync::Arc;

use super::{
    IMAGE_ATLAS_MAX_BYTES, IMAGE_ATLAS_MAX_PAGES, IMAGE_ATLAS_MAX_SLOTS, IMAGE_PAGE_START_ROWS,
    ImageAtlas, ImagePage, RelocatedSlot, UNSHOWN_GRACE_FRAMES,
};

impl ImageAtlas {
    /// Forgets dropped images everywhere, unshown live slots on pages `0..IMAGE_ATLAS_MAX_PAGES`
    /// past `UNSHOWN_GRACE_FRAMES`, images on untouched overflow pages `>= IMAGE_ATLAS_MAX_PAGES`,
    /// and oldest unshown slots past `IMAGE_ATLAS_MAX_SLOTS` / `IMAGE_ATLAS_MAX_BYTES` /
    /// `IMAGE_ATLAS_MAX_PAGES`, freeing their shelf spans and emptying pages left with zero slots.
    pub fn end_frame(&mut self) {
        if self.gpu_budget_active() {
            self.ensure_budget_indices();
            self.end_frame_budgeted();
            return;
        }
        let frame = self.frame;
        self.frame = self.frame.saturating_add(1);
        if !self.deferred_prev_frame.is_empty() {
            for (page, x, y, w) in self.deferred_prev_frame.drain(..) {
                if let Some(p) = self.pages.get_mut(page) { p.free_rect_at(x, y, w, frame); }
            }
        }
        let mut reloads = Vec::new();
        let mut dropped = Vec::new();
        self.shown_slots.clear();
        self.touched_slots.clear();
        let Self { pages, slots, shown_slots, .. } = self;
        slots.retain(pages, |&key, s, pages| {
            let keep = s.touched
                || (s.live.strong_count() > 0
                    && if s.page < IMAGE_ATLAS_MAX_PAGES {
                        frame.saturating_sub(s.last_frame) < UNSHOWN_GRACE_FRAMES
                    } else {
                        pages[s.page].touched
                    });
            if keep {
                let shown = std::mem::take(&mut s.touched);
                s.shown = shown;
                if shown {
                    shown_slots.push(key);
                }
            } else {
                let freed_at = if s.shown || s.touched { frame } else { s.last_frame };
                pages[s.page].free_rect_at(s.x, s.y, s.w, freed_at);
                Self::collect_gpu_only_reload(s, &mut reloads);
                dropped.push((key, s.page));
            }
            keep
        });
        for (key, page) in dropped {
            self.unindex_slot_kind(key, page);
        }
        self.enforce_bounds(&mut reloads);
        self.retain_starts();
        let deferred = self.deferred_pages();
        let held = |i: usize| deferred.get(i).copied().unwrap_or(false);
        for i in 0..self.pages.len() {
            self.pages[i].shown = std::mem::take(&mut self.pages[i].touched);
            if self.pages[i].is_active() && self.pages[i].live_slots == 0 && !held(i) {
                self.empty_page_at(i);
            }
        }
        let keep = self.pages.iter().enumerate()
            .rposition(|(i, page)| page.live_slots > 0 || held(i))
            .map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        if self.pages.len() > IMAGE_ATLAS_MAX_PAGES
            && self.pages[..IMAGE_ATLAS_MAX_PAGES].iter().any(ImagePage::has_free_space)
        {
            for slot in self.slots.values_mut() {
                if slot.page >= IMAGE_ATLAS_MAX_PAGES && !self.pages[slot.page].is_standalone_image() {
                    slot.relocate = true;
                }
            }
        }
        std::mem::swap(&mut self.deferred_prev_frame, &mut self.deferred_this_frame);
        self.budget_indices_dirty = true;
        self.sync_gauge();
        #[cfg(test)]
        self.slots.check_live_slots(&self.pages);
        Self::notify_gpu_only_reloads(reloads);
    }

    /// Returns the pointer addresses of every [`crate::GpuResidentSlot`] currently bound to an
    /// active standalone or block page in this atlas, so `ImageUploadWorker` can retain shown
    /// textures while evicting unshown off-thread textures at rest.
    #[doc(hidden)]
    pub fn active_gpu_slot_ptrs(&self) -> HashSet<usize> {
        let mut live = HashSet::new();
        for page in &self.pages {
            if !page.is_active() {
                continue;
            }
            if let Some(inner) = page.source_live.as_ref().and_then(std::sync::Weak::upgrade)
                && let Some(slot) = inner.gpu_slot()
            {
                live.insert(Arc::as_ptr(slot) as usize);
            }
        }
        live
    }

    /// A window at rest (`window::rest`): forgets the images no element showed in the last
    /// frame (or whose handles were dropped), the first page's included, compacts sparse shelf
    /// pages when doing so reduces their power-of-two row height, shrinks shelf pages to their
    /// remaining rows, and frees the CPU copy of every page left empty.
    pub fn rest(&mut self) {
        self.rest_with_moves();
    }

    /// Like [`Self::rest`], also returning every live slot relocated by at-rest shelf compaction so
    /// callers can remap already-built image instances in place before the next `build()`.
    #[doc(hidden)]
    pub fn rest_with_moves(&mut self) -> Vec<RelocatedSlot> {
        if self.gpu_budget_active() {
            return self.rest_budgeted();
        }
        let frame = self.frame;
        for (page, x, y, w) in self.deferred_prev_frame.drain(..).chain(self.deferred_this_frame.drain(..)) {
            if let Some(p) = self.pages.get_mut(page) { p.free_rect_at(x, y, w, frame); }
        }
        let mut reloads = Vec::new();
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |_, s, pages| {
            let keep = s.shown && s.live.strong_count() > 0;
            if !keep {
                let freed_at = if s.shown || s.touched { frame } else { s.last_frame };
                pages[s.page].free_rect_at(s.x, s.y, s.w, freed_at);
                Self::collect_gpu_only_reload(s, &mut reloads);
            }
            keep
        });
        self.retain_starts();
        let moved = self.compact_shelf_pages_at_rest(&mut reloads);
        if !moved.is_empty() {
            self.layout_gen = self.layout_gen.wrapping_add(1);
        }
        if !moved.is_empty() {
            for m in &moved {
                self.mark_page_dirty(m.page);
            }
        }
        for i in 0..self.pages.len() {
            if self.pages[i].is_active() && self.pages[i].live_slots == 0 {
                self.empty_page_at(i);
            } else if self.pages[i].is_active() {
                let prev_h = self.pages[i].height;
                self.pages[i].shrink_to_fit_rows();
                if self.pages[i].height != prev_h {
                    self.mark_page_dirty(i);
                    if self.pages[i].data().is_empty() {
                        self.collect_page_gpu_only_reloads(i, true, &mut reloads);
                    }
                }
            }
        }
        let keep = self.pages.iter().rposition(|page| page.live_slots > 0).map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        self.shrink_sparse_tables();
        self.rebuild_budget_indices();
        self.sync_gauge();
        #[cfg(test)]
        self.slots.check_live_slots(&self.pages);
        Self::notify_gpu_only_reloads(reloads);
        moved
    }

    /// Compacts shelf pages at rest when moving live slots above empty or fragmented shelves allows
    /// shrinking to a strictly smaller power-of-two height. Prefers vertical band compaction when
    /// it already achieves the minimum power-of-two height (leaving untouched upper bands in
    /// place), and falls back to deterministic height-sorted shelf repacking when coalescing
    /// fragmented bands achieves a smaller height.
    pub(super) fn compact_shelf_pages_at_rest(
        &mut self,
        reloads: &mut Vec<Arc<crate::pixels::FrameInner>>,
    ) -> Vec<RelocatedSlot> {
        let mut candidates = Vec::new();
        for (i, page) in self.pages.iter().enumerate() {
            if page.is_shelf() && page.live_slots > 0 && page.height > IMAGE_PAGE_START_ROWS {
                let cur_target = page.target_rows();
                if cur_target > IMAGE_PAGE_START_ROWS {
                    candidates.push((i, cur_target));
                }
            }
        }
        if candidates.is_empty() {
            return Vec::new();
        }
        let mut stats: Vec<(u64, u32)> = vec![(0, 0); self.pages.len()];
        let mut is_cand = vec![false; self.pages.len()];
        for &(i, _) in &candidates {
            is_cand[i] = true;
        }
        for slot in self.slots.values() {
            if is_cand.get(slot.page).copied().unwrap_or(false) {
                let (area, max_h) = &mut stats[slot.page];
                *area = area.saturating_add(slot.area());
                *max_h = (*max_h).max(slot.h);
            }
        }

        let mut moved = Vec::new();
        for (page_idx, cur_target) in candidates {
            let page_w = self.pages[page_idx].width;
            if page_w == 0 {
                continue;
            }
            let (live_area, max_h) = stats[page_idx];
            if max_h == 0 || live_area == 0 {
                continue;
            }
            let band_target = ImagePage::rounded_rows(self.pages[page_idx].shelves.live_rows());
            let min_rows = max_h.max(live_area.div_ceil(u64::from(page_w)) as u32);
            let min_target = ImagePage::rounded_rows(min_rows);

            if min_target < band_target
                && min_target < cur_target
                && self.try_repack_shelf_page(page_idx, band_target.min(cur_target), &mut moved, reloads)
            {
                continue;
            }
            if band_target < cur_target {
                self.compact_shelf_page_bands(page_idx, &mut moved, reloads);
            }
        }
        moved
    }

    fn compact_shelf_page_bands(
        &mut self,
        page_idx: usize,
        moved: &mut Vec<RelocatedSlot>,
        reloads: &mut Vec<Arc<crate::pixels::FrameInner>>,
    ) {
        let shifts = self.pages[page_idx].shelves.compact_bands();
        if shifts.is_empty() {
            return;
        }
        self.pages[page_idx].shift_cpu_bands(&shifts);
        self.pages[page_idx].shift_pending_bands(&shifts);
        for slot in self.slots.values_mut() {
            if slot.page == page_idx
                && let Ok(idx) = shifts.binary_search_by_key(&slot.y, |&(old_y, _, _)| old_y)
            {
                let old = [slot.x, slot.y, slot.w, slot.h];
                let new_y = shifts[idx].1;
                slot.y = new_y;
                if page_idx < IMAGE_ATLAS_MAX_PAGES {
                    slot.relocate = false;
                }
                moved.push(RelocatedSlot {
                    page: page_idx,
                    old,
                    new: [slot.x, new_y, slot.w, slot.h],
                });
            }
        }
        if self.pages[page_idx].data().is_empty() {
            self.collect_page_gpu_only_reloads(page_idx, true, reloads);
        }
    }

    fn try_repack_shelf_page(
        &mut self,
        page_idx: usize,
        beat_target: u32,
        moved: &mut Vec<RelocatedSlot>,
        reloads: &mut Vec<Arc<crate::pixels::FrameInner>>,
    ) -> bool {
        let mut page_slots: Vec<(crate::slots::SlotKey, [u32; 4])> = self
            .slots
            .iter()
            .filter(|(_, s)| s.page == page_idx)
            .map(|(&k, s)| (k, [s.x, s.y, s.w, s.h]))
            .collect();
        if page_slots.is_empty() {
            return false;
        }
        page_slots.sort_unstable_by_key(|&(key, [x, y, w, h])| {
            (std::cmp::Reverse(h), std::cmp::Reverse(w), y, x, key)
        });
        let mut fresh = crate::shelf::Shelves::default();
        let mut placed: Vec<(crate::slots::SlotKey, [u32; 4], [u32; 4])> =
            Vec::with_capacity(page_slots.len());
        for &(key, old @ [_, _, w, h]) in &page_slots {
            let Some((nx, ny)) = fresh.alloc_shelf(w, h) else {
                return false;
            };
            placed.push((key, old, [nx, ny, w, h]));
        }
        let new_target = ImagePage::rounded_rows(fresh.used_rows());
        if new_target >= beat_target {
            return false;
        }
        let placements: Vec<([u32; 4], [u32; 4])> =
            placed.iter().map(|&(_, old, new)| (old, new)).collect();
        let page = &mut self.pages[page_idx];
        page.repack_cpu_slots(new_target, &placements);
        page.remap_pending(&placements);
        page.shelves = fresh;
        for (key, old, new) in placed {
            if let Some(slot) = self.slots.get_mut(&key) {
                slot.x = new[0];
                slot.y = new[1];
                if page_idx < IMAGE_ATLAS_MAX_PAGES {
                    slot.relocate = false;
                }
            }
            if old != new {
                moved.push(RelocatedSlot { page: page_idx, old, new });
            }
        }
        if self.pages[page_idx].data().is_empty() {
            self.collect_page_gpu_only_reloads(page_idx, true, reloads);
        }
        true
    }

    /// Periodic soft trim during sustained continuous drawing (`RestEffect::TrimUnused`): evicts
    /// unshown slots, empties pages left with zero live slots and no deferred rects, shrinks
    /// shelf pages immediately when `>= 4×` oversized or after 2 consecutive sparse trims when
    /// `>= 2×` oversized, flags sparse high-`y` slots on shelf pages (`>= 128` rows) for
    /// next-frame downward relocation, forgets orphaned animation starts without calling
    /// `StreamMotion::trim` on shared decoders, and shrinks sparse table capacities.
    ///
    /// Unlike [`Self::rest`], keeps currently `shown` slots intact (even if a transient `Pixels`
    /// owner dropped before the next ordinary paint), preserves `deferred_prev_frame` and
    /// `deferred_this_frame` rects, and applies hysteresis before shrinking live shelf pages.
    pub fn trim_unused(&mut self) {
        if self.gpu_budget_active() {
            self.trim_unused_budgeted();
            return;
        }
        let mut unrecoverable: Vec<bool> = Vec::new();
        let mut reloads = Vec::new();
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |_, s, pages| {
            let keep = s.shown || s.touched;
            if !keep {
                pages[s.page].free_rect_at(s.x, s.y, s.w, s.last_frame);
                Self::collect_gpu_only_reload(s, &mut reloads);
            } else if s.live.strong_count() == 0 {
                if unrecoverable.is_empty() {
                    unrecoverable.resize(pages.len(), false);
                }
                if let Some(flag) = unrecoverable.get_mut(s.page) {
                    *flag = true;
                }
            }
            keep
        });
        if !self.starts.is_empty() {
            let starts = &self.starts;
            let held: HashSet<u64> = self.slots.iter()
                .map(|(&(id, _), _)| id)
                .filter(|id| starts.contains_key(id))
                .collect();
            self.starts.retain(|id, _| held.contains(id));
        }
        let deferred = self.all_deferred_pages();
        let held = |i: usize| deferred.get(i).copied().unwrap_or(false);
        let has_dropped_owner = |i: usize| unrecoverable.get(i).copied().unwrap_or(false);
        for i in 0..self.pages.len() {
            if self.pages[i].is_active() && self.pages[i].live_slots == 0 && !held(i) {
                self.empty_page_at(i);
            } else if self.pages[i].is_active()
                && !held(i)
                && !(self.pages[i].data().is_empty() && (has_dropped_owner(i) || self.pages[i].has_pending_patch()))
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
        let keep = self.pages.iter().enumerate()
            .rposition(|(i, page)| page.live_slots > 0 || held(i))
            .map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        self.flag_sparse_high_slots(&deferred);
        self.shrink_sparse_tables();
        self.rebuild_budget_indices();
        self.sync_gauge();
        #[cfg(test)]
        self.slots.check_live_slots(&self.pages);
        Self::notify_gpu_only_reloads(reloads);
    }

    /// Per page, whether either deferred-free list still references a rect on it.
    pub(super) fn all_deferred_pages(&self) -> Vec<bool> {
        if self.deferred_this_frame.is_empty() && self.deferred_prev_frame.is_empty() {
            return Vec::new();
        }
        let mut deferred = vec![false; self.pages.len()];
        for &(p, ..) in self.deferred_this_frame.iter().chain(&self.deferred_prev_frame) {
            if let Some(d) = deferred.get_mut(p) { *d = true; }
        }
        deferred
    }

    /// Forgets the animation start (trimming its stream) of every image left without a slot.
    pub(super) fn retain_starts(&mut self) {
        if self.starts.is_empty() { return; }
        let starts = &self.starts;
        let held: HashSet<u64> = self.slots.iter().map(|(&(id, _), _)| id).filter(|id| starts.contains_key(id)).collect();
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        let live_streams: HashSet<u64> = self.starts.iter()
            .filter(|(id, _)| held.contains(id))
            .filter_map(|(_, t)| t.stream.as_ref().map(|(sid, _)| *sid))
            .collect();
        self.starts.retain(|id, track| {
            let keep = held.contains(id);
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            let shared = track.stream.as_ref().is_some_and(|(sid, _)| live_streams.contains(sid));
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            let shared = false;
            if !keep && !shared { track.trim(); }
            keep
        });
    }

    /// Per page, whether a rect replaced mid-frame still holds it until the frame finishes drawing.
    /// Empty, without allocating, when no rect was replaced (every frame that resizes nothing).
    pub(super) fn deferred_pages(&self) -> Vec<bool> {
        if self.deferred_this_frame.is_empty() { return Vec::new(); }
        let mut deferred = vec![false; self.pages.len()];
        for &(p, ..) in &self.deferred_this_frame {
            if let Some(d) = deferred.get_mut(p) { *d = true; }
        }
        deferred
    }

    fn enforce_bounds(&mut self, reloads: &mut Vec<Arc<crate::pixels::FrameInner>>) {
        // Emptying a page is the only change here to the page bytes and active count, so both
        // are tracked as slots go instead of summed over every page per eviction.
        let (mut bytes, mut active) = (self.total_bytes(), self.active_pages());
        let over = |slots: usize, bytes: usize, active: usize| {
            slots > IMAGE_ATLAS_MAX_SLOTS || bytes > IMAGE_ATLAS_MAX_BYTES || active > IMAGE_ATLAS_MAX_PAGES
        };
        if !over(self.slots.len(), bytes, active) { return; }
        let mut evictable: Vec<((u64, usize), u64)> = self.slots.iter()
            .filter(|(_, s)| !s.shown)
            .map(|(&k, s)| (k, s.last_frame))
            .collect();
        evictable.sort_unstable_by_key(|&(k, last)| (last, k));
        let deferred = self.deferred_pages();
        for (key, _) in evictable {
            if !over(self.slots.len(), bytes, active) { break; }
            if let Some(s) = self.remove_indexed_slot(&key) {
                Self::collect_gpu_only_reload(&s, reloads);
                let freed_at = if s.touched { self.frame } else { s.last_frame };
                let page = &mut self.pages[s.page];
                page.free_rect_at(s.x, s.y, s.w, freed_at);
                if !deferred.get(s.page).copied().unwrap_or(false) && page.live_slots == 0 {
                    bytes -= page.pixel_bytes();
                    active -= usize::from(page.is_active());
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

    /// Flags high-`y` live slots on sparse shelf pages (`height >= IMAGE_PAGE_START_ROWS * 2`,
    /// live slot area `< 25%` of `used_rows * width`) whose bottom exceeds `target_packed_rows`
    /// with `relocate = true` only when the slot actually fits in a lower band below
    /// `(height / 2).min(slot.y)`, so the next frame packs them down without stranding slots when
    /// band 0 is full or re-flagging unmovable slots every trim cycle.
    fn flag_sparse_high_slots(&mut self, deferred: &[bool]) {
        const MIN_SPARSE_HEIGHT: u32 = super::IMAGE_PAGE_START_ROWS * 2;
        let held = |i: usize| deferred.get(i).copied().unwrap_or(false);
        let any_candidate = self.pages.iter().enumerate().any(|(i, page)| {
            i < IMAGE_ATLAS_MAX_PAGES
                && page.is_shelf()
                && page.height >= MIN_SPARSE_HEIGHT
                && page.live_slots > 0
                && !held(i)
        });
        if !any_candidate {
            return;
        }
        let mut live_area = vec![0u64; self.pages.len()];
        for slot in self.slots.values() {
            if let Some(area) = live_area.get_mut(slot.page) {
                *area = area.saturating_add(slot.area());
            }
        }
        let mut cutoffs = vec![0u32; self.pages.len()];
        let mut any_flagged = false;
        for (i, page) in self.pages.iter().enumerate() {
            if i >= IMAGE_ATLAS_MAX_PAGES
                || !page.is_shelf()
                || page.height < MIN_SPARSE_HEIGHT
                || page.live_slots == 0
                || page.width == 0
                || held(i)
            {
                continue;
            }
            let width = u64::from(page.width);
            let half_h = page.height / 2;
            let used_rows = page.shelves.used_rows();
            let used_area = u64::from(used_rows).saturating_mul(width);
            let live_rows = page.shelves.live_rows();
            if used_area > 0 && live_area[i].saturating_mul(4) < used_area {
                let est_rows = (live_area[i].saturating_mul(2) / width)
                    .min(u64::from(half_h)) as u32;
                let target_packed_rows = est_rows
                    .next_power_of_two()
                    .clamp(super::IMAGE_PAGE_START_ROWS, half_h);
                cutoffs[i] = target_packed_rows;
                any_flagged = true;
            } else if used_rows > half_h && live_rows > 0 && live_rows <= half_h {
                cutoffs[i] = live_rows
                    .next_power_of_two()
                    .clamp(super::IMAGE_PAGE_START_ROWS, half_h);
                any_flagged = true;
            }
        }
        if !any_flagged {
            return;
        }
        let Self { pages, slots, .. } = self;
        for slot in slots.values_mut() {
            let cut = cutoffs.get(slot.page).copied().unwrap_or(0);
            if cut > 0
                && slot.y > 0
                && slot.y.saturating_add(slot.h) > cut
                && slot.live.strong_count() > 0
                && pages[slot.page]
                    .shelves
                    .can_fit_below(slot.w, slot.h, (pages[slot.page].height / 2).min(slot.y))
            {
                slot.relocate = true;
            }
        }
    }

    pub(super) fn shrink_sparse_tables(&mut self) {
        let pages_cap = (self.pages.len().saturating_mul(2)).max(4);
        if self.pages.capacity() > pages_cap {
            self.pages.shrink_to(pages_cap);
        }
        self.slots.shrink_sparse();
        let starts_cap = (self.starts.len().saturating_mul(2)).max(16);
        if self.starts.capacity() > starts_cap {
            self.starts.shrink_to(starts_cap);
        }
        let prev_cap = (self.deferred_prev_frame.len().saturating_mul(2)).max(32);
        if self.deferred_prev_frame.capacity() > prev_cap {
            self.deferred_prev_frame.shrink_to(prev_cap);
        }
        let this_cap = (self.deferred_this_frame.len().saturating_mul(2)).max(32);
        if self.deferred_this_frame.capacity() > this_cap {
            self.deferred_this_frame.shrink_to(this_cap);
        }
    }
}
