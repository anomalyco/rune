//! [`ImageAtlas`] frame lifecycle: end-of-frame and at-rest eviction, the periodic soft trim,
//! animation-start bookkeeping and the slot/byte/page bounds.

use std::collections::HashSet;

use super::{
    IMAGE_ATLAS_MAX_BYTES, IMAGE_ATLAS_MAX_PAGES, IMAGE_ATLAS_MAX_SLOTS, ImageAtlas, ImagePage,
    PAGE0_UNSHOWN_GRACE_FRAMES,
};

impl ImageAtlas {
    /// Forgets dropped images everywhere, unshown slots on shelf page 0 past
    /// `PAGE0_UNSHOWN_GRACE_FRAMES`, images on untouched pages above page 0, and oldest
    /// unshown slots past `IMAGE_ATLAS_MAX_SLOTS` / `IMAGE_ATLAS_MAX_BYTES` / `IMAGE_ATLAS_MAX_PAGES`,
    /// freeing their shelf spans and emptying pages left with zero slots.
    pub fn end_frame(&mut self) {
        let frame = self.frame;
        self.frame = self.frame.saturating_add(1);
        if !self.deferred_prev_frame.is_empty() {
            for (page, x, y, w) in self.deferred_prev_frame.drain(..) {
                if let Some(p) = self.pages.get_mut(page) { p.free_rect(x, y, w); }
            }
        }
        let first_kept = self.pages.first().is_some_and(ImagePage::is_shelf);
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |_, s, pages| {
            let keep = s.touched
                || (s.live.strong_count() > 0
                    && if s.page == 0 {
                        first_kept && frame.saturating_sub(s.last_frame) < PAGE0_UNSHOWN_GRACE_FRAMES
                    } else {
                        pages[s.page].touched
                    });
            if !keep { pages[s.page].free_rect(s.x, s.y, s.w); }
            keep
        });
        self.enforce_bounds();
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
        let keep = self.pages.iter().enumerate()
            .rposition(|(i, page)| page.live_slots > 0 || held(i))
            .map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        if self.pages.len() > IMAGE_ATLAS_MAX_PAGES
            && self.pages[..IMAGE_ATLAS_MAX_PAGES].iter().any(ImagePage::has_free_space)
        {
            for slot in self.slots.values_mut() {
                if slot.page >= IMAGE_ATLAS_MAX_PAGES { slot.relocate = true; }
            }
        }
        std::mem::swap(&mut self.deferred_prev_frame, &mut self.deferred_this_frame);
        self.sync_gauge();
        #[cfg(test)]
        self.slots.check_live_slots(&self.pages);
    }

    /// A window at rest (`window::rest`): forgets the images no element showed in the last
    /// frame (or whose handles were dropped), the first page's included, shrinks shelf pages to
    /// their remaining rows, and frees the CPU copy of every page left empty.
    pub fn rest(&mut self) {
        for (page, x, y, w) in self.deferred_prev_frame.drain(..).chain(self.deferred_this_frame.drain(..)) {
            if let Some(p) = self.pages.get_mut(page) { p.free_rect(x, y, w); }
        }
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |_, s, pages| {
            let keep = s.shown && s.live.strong_count() > 0;
            if !keep { pages[s.page].free_rect(s.x, s.y, s.w); }
            keep
        });
        self.retain_starts();
        for page in &mut self.pages {
            if page.live_slots == 0 {
                page.empty();
            } else {
                page.shrink_to_fit_rows();
            }
        }
        let keep = self.pages.iter().rposition(|page| page.live_slots > 0).map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        self.shrink_sparse_tables();
        self.sync_gauge();
        #[cfg(test)]
        self.slots.check_live_slots(&self.pages);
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
        let mut unrecoverable: Vec<bool> = Vec::new();
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |_, s, pages| {
            let keep = s.shown || s.touched;
            if !keep {
                pages[s.page].free_rect(s.x, s.y, s.w);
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
        for (i, page) in self.pages.iter_mut().enumerate() {
            if page.live_slots == 0 && !held(i) {
                page.empty();
            } else if !held(i) && !(page.data().is_empty() && (has_dropped_owner(i) || page.has_pending_patch())) {
                page.shrink_if_oversized();
            }
        }
        let keep = self.pages.iter().enumerate()
            .rposition(|(i, page)| page.live_slots > 0 || held(i))
            .map_or(0, |i| i + 1);
        self.pages.truncate(keep);
        self.flag_sparse_high_slots(&deferred);
        self.shrink_sparse_tables();
        self.sync_gauge();
        #[cfg(test)]
        self.slots.check_live_slots(&self.pages);
    }

    /// Per page, whether either deferred-free list still references a rect on it.
    fn all_deferred_pages(&self) -> Vec<bool> {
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
    fn retain_starts(&mut self) {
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
    fn deferred_pages(&self) -> Vec<bool> {
        if self.deferred_this_frame.is_empty() { return Vec::new(); }
        let mut deferred = vec![false; self.pages.len()];
        for &(p, ..) in &self.deferred_this_frame {
            if let Some(d) = deferred.get_mut(p) { *d = true; }
        }
        deferred
    }

    fn enforce_bounds(&mut self) {
        // Emptying a page is the only change here to the page bytes and active count, so both
        // are tracked as slots go instead of summed over every page per eviction.
        let (mut bytes, mut active) = (self.total_bytes(), self.active_pages());
        let over = |slots: usize, bytes: usize, active: usize| {
            slots > IMAGE_ATLAS_MAX_SLOTS || bytes > IMAGE_ATLAS_MAX_BYTES || active > IMAGE_ATLAS_MAX_PAGES
        };
        if !over(self.slots.len(), bytes, active) { return; }
        let mut evictable: Vec<((u64, usize), u64)> = self.slots.iter()
            .filter(|(_, s)| !s.touched)
            .map(|(&k, s)| (k, s.last_frame))
            .collect();
        evictable.sort_unstable_by_key(|&(k, last)| (last, k));
        let deferred = self.deferred_pages();
        for (key, _) in evictable {
            if !over(self.slots.len(), bytes, active) { break; }
            if let Some(s) = self.slots.remove(&mut self.pages, &key) {
                let page = &mut self.pages[s.page];
                page.free_rect(s.x, s.y, s.w);
                if !deferred.get(s.page).copied().unwrap_or(false) && page.live_slots == 0 {
                    bytes -= page.pixel_bytes();
                    active -= usize::from(page.is_active());
                    page.empty();
                }
            }
        }
        if self.total_bytes() > IMAGE_ATLAS_MAX_BYTES {
            for page in &mut self.pages { page.shrink_to_fit_rows(); }
        }
    }
}
