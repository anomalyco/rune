//! [`ImageAtlas`] frame lifecycle: end-of-frame and at-rest eviction, the periodic soft trim,
//! animation-start bookkeeping and the slot/byte/page bounds.

use std::collections::HashSet;
use std::sync::Arc;

use super::{
    IMAGE_ATLAS_MAX_BYTES, IMAGE_ATLAS_MAX_PAGES, IMAGE_ATLAS_MAX_SLOTS, IMAGE_PAGE_START_ROWS,
    ImageAtlas, ImagePage, RelocatedSlot, UNSHOWN_GRACE_FRAMES,
};
use crate::pixels::{FrameData, Pixels};
use crate::slots::SlotExposure;

impl ImageAtlas {
    /// Forgets dropped images everywhere, unshown live slots on pages `0..IMAGE_ATLAS_MAX_PAGES`
    /// past `UNSHOWN_GRACE_FRAMES` (exempting live reloadable GPU-only shelf slots), images on
    /// untouched overflow pages `>= IMAGE_ATLAS_MAX_PAGES`, and oldest unshown slots past
    /// `IMAGE_ATLAS_MAX_SLOTS` / `IMAGE_ATLAS_MAX_BYTES` / `IMAGE_ATLAS_MAX_PAGES`.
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
                if let Some(p) = self.pages.get_mut(page) { p.free_rect(x, y, w); }
            }
        }
        let mut reloads = Vec::new();
        let mut dropped = Vec::new();
        self.shown_slots.clear();
        self.touched_slots.clear();
        let Self { pages, slots, shown_slots, .. } = self;
        slots.retain(pages, |&key, s, pages| {
            let keep = s.exposure.is_touched()
                || (s.live.strong_count() > 0
                    && if s.page < IMAGE_ATLAS_MAX_PAGES {
                        frame.saturating_sub(s.last_frame) < UNSHOWN_GRACE_FRAMES
                            || s.keep_unshown_gpu_only_reloadable(&pages[s.page], IMAGE_ATLAS_MAX_PAGES)
                    } else {
                        pages[s.page].touched
                    });
            if keep {
                if s.exposure.finish_frame() {
                    shown_slots.push(key);
                }
            } else {
                pages[s.page].free_rect(s.x, s.y, s.w);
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

    /// Places `pixels` for off-screen overscan (`SlotExposure::OffscreenTouched` unless already
    /// drawn on-screen in this frame), staying warm across active frames while allowing idle rest
    /// to evict reloadable `RgbaGpuOnly` off-screen slots.
    #[doc(hidden)]
    pub fn place_offscreen(&mut self, pixels: &Pixels, drawn: [f32; 2]) -> Option<super::Placed> {
        let key_guess = (pixels.id, 0);
        let was_visible = self
            .slots
            .get(&key_guess)
            .is_some_and(|s| s.exposure == SlotExposure::VisibleTouched);
        let placed = self.place(pixels, drawn)?;
        if !was_visible {
            for (&(id, _), slot) in self.slots.iter_mut() {
                if id == pixels.id
                    && slot.page == placed.page
                    && [slot.x, slot.y, slot.w, slot.h] == placed.rect
                    && slot.exposure == SlotExposure::VisibleTouched
                {
                    slot.exposure = SlotExposure::OffscreenTouched;
                }
            }
        }
        Some(placed)
    }

    /// Returns `true` if `(page, [u0, v0, uw, vh])` overlaps a dirty, resized, pending-adopt, or
    /// full-upload region on `page`, failing closed when `page` is missing or `uv` is non-finite.
    #[doc(hidden)]
    pub fn rect_is_dirty(&self, page: usize, [u0, v0, uw, vh]: [f32; 4]) -> bool {
        let Some(p) = self.pages.get(page) else { return true };
        if p.full_upload || p.resized || p.dirty_overflow || p.pending_adopt { return true; }
        let Some((dy0, dy1)) = p.dirty else { return false };
        if !u0.is_finite() || !v0.is_finite() || uw <= 0.0 || vh <= 0.0 { return true; }
        if !p.dirty_rects.is_empty() {
            let (u1, v1) = (u0 + uw, v0 + vh);
            p.dirty_rects.iter().any(|&(r, _)| {
                u0 < (r[0] + r[2]) as f32 && u1 > r[0] as f32 && v0 < (r[1] + r[3]) as f32 && v1 > r[1] as f32
            })
        } else {
            v0 < dy1 as f32 && (v0 + vh) > dy0 as f32
        }
    }

    /// Refines `Settled { on_screen }` on every settled slot using `on_screen(page, rect)` before
    /// idle rest eviction runs, so clipped off-screen overscan slots become `Settled { on_screen: false }`.
    #[doc(hidden)]
    pub fn mark_settled_visibility(&mut self, mut on_screen: impl FnMut(usize, [u32; 4]) -> bool) {
        for slot in self.slots.values_mut() {
            if slot.exposure.is_shown() {
                let visible = on_screen(slot.page, [slot.x, slot.y, slot.w, slot.h]);
                slot.exposure.set_settled_on_screen(visible);
            }
        }
    }

    /// A window at rest (`window::rest`): forgets the images no element showed in the last
    /// frame (or whose handles were dropped), evicts off-screen overscan reloadable `RgbaGpuOnly`
    /// slots, compacts sparse shelf pages within and across pages, shrinks shelf pages to their
    /// remaining rows, and frees the CPU copy of every page left empty.
    pub fn rest(&mut self) {
        self.rest_with_moves();
    }

    /// Like [`Self::rest`], also returning every live slot relocated by at-rest shelf compaction so
    /// callers can remap already-built image instances in place before the next `build()`.
    #[doc(hidden)]
    pub fn rest_with_moves(&mut self) -> Vec<RelocatedSlot> {
        self.rest_with_moves_pinned(|_, _| false)
    }

    /// Like [`Self::rest_with_moves_pinned`], suppressing synchronous `gpu_only` reload wake
    /// notifications on the current thread so idle-rest shelf compaction prepares pixel bytes for
    /// the next real frame without waking the resting window (or disturbing concurrent live wakes).
    #[doc(hidden)]
    pub fn rest_with_moves_pinned_quiet(&mut self, pinned: impl Fn(usize, [u32; 4]) -> bool) -> Vec<RelocatedSlot> {
        crate::pixels::with_suppressed_gpu_only_notify(|| self.rest_with_moves_pinned(pinned))
    }

    /// Like [`Self::rest_with_moves`], keeping any slot where `pinned(page, rect)` returns `true`
    /// (such as slots bound to active element shaders) untouched in place.
    #[doc(hidden)]
    pub fn rest_with_moves_pinned(&mut self, pinned: impl Fn(usize, [u32; 4]) -> bool) -> Vec<RelocatedSlot> {
        crate::svg::clear_compiled_svg_cache();
        if self.gpu_budget_active() {
            return self.rest_budgeted_pinned(&pinned);
        }
        for (page, x, y, w) in self.deferred_prev_frame.drain(..).chain(self.deferred_this_frame.drain(..)) {
            if let Some(p) = self.pages.get_mut(page) { p.free_rect(x, y, w); }
        }
        let mut reloads = Vec::new();
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |_, s, pages| {
            let (keep, notify_reload) = match s.exposure {
                SlotExposure::Settled { on_screen: true } => (s.live.strong_count() > 0, true),
                SlotExposure::Settled { on_screen: false } => match s.live.upgrade() {
                    None => (false, false),
                    Some(inner) if inner.has_reload_callback() && !pinned(s.page, [s.x, s.y, s.w, s.h]) => {
                        (false, false)
                    }
                    Some(_) => (true, false),
                },
                SlotExposure::Cold | SlotExposure::OffscreenTouched | SlotExposure::VisibleTouched => {
                    (false, true)
                }
            };
            if !keep {
                pages[s.page].free_rect(s.x, s.y, s.w);
                if notify_reload {
                    Self::collect_gpu_only_reload(s, &mut reloads);
                }
            }
            keep
        });
        self.retain_starts();
        let moved = self.compact_shelf_pages_at_rest(&mut reloads, &pinned);
        if !moved.is_empty() {
            self.layout_gen = self.layout_gen.wrapping_add(1);
            for m in &moved {
                self.mark_page_dirty(m.new_page);
                if m.old_page != m.new_page { self.mark_page_dirty(m.old_page); }
            }
        }
        for i in 0..self.pages.len() {
            if self.pages[i].is_active() && self.pages[i].live_slots == 0 { self.empty_page_at(i); }
            else if self.pages[i].is_active()
                && (!self.pages[i].data().is_empty() || self.page_allows_gpu_relocation(i, &pinned))
            {
                let prev_h = self.pages[i].height;
                self.pages[i].shrink_to_tight_rows();
                if self.pages[i].height != prev_h {
                    self.mark_page_dirty(i);
                    if self.pages[i].data().is_empty() { self.collect_page_gpu_only_reloads(i, true, &mut reloads); }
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

    /// Whether every live slot on `page_idx` may safely relocate/recreate without losing pixels or
    /// invalidating caller-pinned bindings (such as element shaders).
    pub(super) fn page_allows_gpu_relocation(
        &self,
        page_idx: usize,
        pinned: &dyn Fn(usize, [u32; 4]) -> bool,
    ) -> bool {
        let gpu_backed = self.pages[page_idx].data().is_empty();
        self.slots.values().filter(|s| s.page == page_idx).all(|s| {
            !pinned(s.page, [s.x, s.y, s.w, s.h])
                && (!gpu_backed || s.live.upgrade().is_some_and(|inner| inner.can_relocate_gpu()))
        })
    }

    /// Enqueues a non-disjoint (`disjoint = false`) GPU upload for a relocated slot on a GPU-backed
    /// shelf page so destination texels are never stale and Metal write-hazard tracking holds.
    fn queue_relocated_gpu_slot(
        &mut self,
        page_idx: usize,
        key: crate::slots::SlotKey,
        [nx, ny, w, h]: [u32; 4],
        reloads: &mut Vec<Arc<crate::pixels::FrameInner>>,
    ) {
        if !self.pages[page_idx].data().is_empty() { return; }
        let mut has_full = false;
        for p in &mut self.pages[page_idx].pending {
            if p.same_slot(nx, ny, w) {
                p.disjoint = false;
                if !p.data.is_patch() { has_full = true; }
            }
        }
        if has_full {
            self.pages[page_idx].mark_dirty_rows(ny, ny + h);
            self.pages[page_idx].bump_content_gen();
            return;
        }
        let mut queued = false;
        if let Some(slot) = self.slots.get_mut(&key) && let Some(inner) = slot.live.upgrade() {
            if inner.is_gpu_only_released() {
                slot.generation = 0;
                slot.gpu_only_reloadable = false;
                reloads.push(inner);
                self.pages[page_idx].mark_dirty_rows(ny, ny + h);
                self.pages[page_idx].bump_content_gen();
                queued = true;
            } else if slot.frame == 0 {
                let data = inner.frame.lock().unwrap_or_else(|e| e.into_inner()).data.clone();
                if matches!(data, FrameData::Rgba(..) | FrameData::SharedRgba(..) | FrameData::Mips(_) | FrameData::RgbaGpuOnly { bytes: Some(_), .. }) {
                    self.pages[page_idx].queue_pending(crate::shelf::PendingWrite {
                        x: nx, y: ny, w, h, slot_x: nx, slot_y: ny, slot_w: w, slot_h: h,
                        level: key.1, frame: 0, disjoint: false, data: crate::shelf::PendingData::Frame(data),
                    });
                    self.pages[page_idx].mark_dirty_rows(ny, ny + h);
                    queued = true;
                }
            }
        }
        if !queued {
            self.pages[page_idx].full_upload = true;
            self.pages[page_idx].dirty = Some((0, self.pages[page_idx].height));
            self.pages[page_idx].bump_content_gen();
        }
    }

    /// Compacts shelf pages at rest within and across pages to shrink height and empty trailing
    /// `4 MiB` pages while keeping caller-pinned and un-reloadable released GPU-only slots in place.
    pub(super) fn compact_shelf_pages_at_rest(
        &mut self,
        reloads: &mut Vec<Arc<crate::pixels::FrameInner>>,
        pinned: &dyn Fn(usize, [u32; 4]) -> bool,
    ) -> Vec<RelocatedSlot> {
        let mut candidates = Vec::new();
        for (i, page) in self.pages.iter().enumerate() {
            let tight = ImagePage::tight_rows(page.shelves.used_rows());
            if page.is_shelf() && page.live_slots > 0 && page.height > IMAGE_PAGE_START_ROWS
                && tight > IMAGE_PAGE_START_ROWS
                && self.page_allows_gpu_relocation(i, pinned)
            {
                candidates.push((i, tight));
            }
        }
        let mut moved = Vec::new();
        if !candidates.is_empty() {
            let mut stats: Vec<(u64, u32)> = vec![(0, 0); self.pages.len()];
            let mut is_cand = vec![false; self.pages.len()];
            for &(i, _) in &candidates { is_cand[i] = true; }
            for slot in self.slots.values() {
                if is_cand.get(slot.page).copied().unwrap_or(false) {
                    let (area, max_h) = &mut stats[slot.page];
                    *area = area.saturating_add(slot.area());
                    *max_h = (*max_h).max(slot.h);
                }
            }
            for (page_idx, cur_target) in candidates {
                let page_w = self.pages[page_idx].width;
                let (live_area, max_h) = stats[page_idx];
                if page_w == 0 || max_h == 0 || live_area == 0 { continue; }
                let band_target = ImagePage::tight_rows(self.pages[page_idx].shelves.live_rows());
                let min_target = ImagePage::tight_rows(max_h.max(live_area.div_ceil(u64::from(page_w)) as u32));
                if min_target < band_target && min_target < cur_target
                    && self.try_repack_shelf_page(page_idx, band_target.min(cur_target), &mut moved, reloads)
                {
                    continue;
                }
                if band_target < cur_target {
                    self.compact_shelf_page_bands(page_idx, &mut moved, reloads);
                }
            }
        }
        self.compact_shelf_pages_cross_page(&mut moved, reloads, pinned);
        moved
    }

    /// Downward cross-page bin-pack: moves every surviving slot off higher shelf pages `hi`
    /// (`len-1..=1`) into free shelf space on lower compatible pages `0..hi` whenever all live
    /// slots on `hi` fit and can safely relocate, emptying trailing `4 MiB` pages for truncation.
    fn compact_shelf_pages_cross_page(
        &mut self,
        moved: &mut Vec<RelocatedSlot>,
        reloads: &mut Vec<Arc<crate::pixels::FrameInner>>,
        pinned: &dyn Fn(usize, [u32; 4]) -> bool,
    ) {
        for hi in (1..self.pages.len()).rev() {
            if !self.pages[hi].is_active() || !self.pages[hi].is_shelf() || self.pages[hi].live_slots == 0
                || !self.page_allows_gpu_relocation(hi, pinned)
            {
                continue;
            }
            let (hi_w, hi_cpu) = (self.pages[hi].width, !self.pages[hi].data().is_empty());
            if hi_w == 0 { continue; }
            let mut hi_slots: Vec<(crate::slots::SlotKey, [u32; 4])> = self
                .slots.iter().filter(|(_, s)| s.page == hi)
                .map(|(&k, s)| (k, [s.x, s.y, s.w, s.h])).collect();
            if hi_slots.is_empty() { continue; }
            hi_slots.sort_unstable_by_key(|&(k, [x, y, w, h])| (std::cmp::Reverse(h), std::cmp::Reverse(w), y, x, k));
            let mut plan = Vec::with_capacity(hi_slots.len());
            let mut all_fit = true;
            for &(key, old @ [_, _, w, h]) in &hi_slots {
                let placed = (0..hi).find_map(|dst| {
                    let p = &mut self.pages[dst];
                    (p.is_active() && p.is_shelf() && p.width == hi_w && (!p.data().is_empty()) == hi_cpu)
                        .then(|| p.shelves.alloc_shelf(w, h).map(|(nx, ny)| (dst, [nx, ny, w, h])))
                        .flatten()
                });
                if let Some((dst, new_rect)) = placed { plan.push((key, old, dst, new_rect)); }
                else { all_fit = false; break; }
            }
            if all_fit && !hi_cpu && plan.iter().any(|&(_, _, dst, _)| {
                self.pages[dst].shelves.used_rows() > self.pages[dst].height && !self.page_allows_gpu_relocation(dst, pinned)
            }) { all_fit = false; }
            if !all_fit {
                for &(_, _, dst, [nx, ny, w, _]) in plan.iter().rev() { self.pages[dst].free_rect(nx, ny, w); }
                continue;
            }
            let mut grew_dst = Vec::new();
            let hi_shown = self.pages[hi].shown;
            for &(_, _, dst, _) in &plan {
                let p = &mut self.pages[dst];
                if p.shelves.used_rows() > p.height {
                    p.height = ImagePage::tight_rows(p.shelves.used_rows());
                    if !p.data().is_empty() {
                        let new_len = p.width as usize * p.height as usize * 4;
                        p.data_mut().resize(new_len, 0);
                    }
                    (p.full_upload, p.resized, p.gpu_uploaded, p.dirty_overflow) = (true, false, false, false);
                    p.reset_deferred_gpu_only_uploaded();
                    p.dirty = Some((0, p.height));
                    p.dirty_rects.clear();
                    p.bump_content_gen();
                    if !grew_dst.contains(&dst) { grew_dst.push(dst); }
                }
                p.shown |= hi_shown;
            }
            for (key, old @ [ox, oy, w, h], dst, new @ [nx, ny, _, _]) in plan {
                if hi_cpu {
                    let (lo_slice, hi_slice) = self.pages.split_at_mut(hi);
                    let (dst_page, src_page) = (&mut lo_slice[dst], &hi_slice[0]);
                    let (stride, copy_bytes) = (hi_w as usize * 4, w as usize * 4);
                    let (src_data, dst_data) = (src_page.data(), dst_page.data_mut());
                    for line in 0..h as usize {
                        let s_off = (oy as usize + line) * stride + ox as usize * 4;
                        let d_off = (ny as usize + line) * stride + nx as usize * 4;
                        if s_off + copy_bytes <= src_data.len() && d_off + copy_bytes <= dst_data.len() {
                            dst_data[d_off..d_off + copy_bytes].copy_from_slice(&src_data[s_off..s_off + copy_bytes]);
                        }
                    }
                    dst_page.record_dirty_rect(new, new);
                    dst_page.mark_dirty_rows(ny, ny + h);
                } else {
                    let (mut moved_p, mut keep_p) = (Vec::new(), Vec::new());
                    for mut p in self.pages[hi].pending.drain(..) {
                        if p.same_slot(ox, oy, w) {
                            p.x = p.x.saturating_sub(ox).saturating_add(nx);
                            p.y = p.y.saturating_sub(oy).saturating_add(ny);
                            (p.slot_x, p.slot_y, p.disjoint) = (nx, ny, false);
                            moved_p.push(p);
                        } else { keep_p.push(p); }
                    }
                    self.pages[hi].pending = keep_p;
                    for p in moved_p {
                        let (py0, py1) = (p.y, p.y.saturating_add(p.h));
                        self.pages[dst].queue_pending(p);
                        self.pages[dst].mark_dirty_rows(py0, py1);
                    }
                    self.queue_relocated_gpu_slot(dst, key, new, reloads);
                }
                let (mut moved_d, mut keep_d) = (Vec::new(), Vec::new());
                for mut e in self.pages[hi].deferred_gpu_only_releases.drain(..) {
                    if (e.x, e.y, e.w, e.h) == (ox, oy, w, h) { (e.x, e.y, e.uploaded) = (nx, ny, false); moved_d.push(e); }
                    else { keep_d.push(e); }
                }
                self.pages[hi].deferred_gpu_only_releases = keep_d;
                self.pages[dst].deferred_gpu_only_releases.extend(moved_d);
                self.slots.move_slot(&mut self.pages, &key, dst, nx, ny);
                if let Some(slot) = self.slots.get_mut(&key) && dst < IMAGE_ATLAS_MAX_PAGES { slot.relocate = false; }
                self.pages[hi].free_rect(ox, oy, w);
                if let Some(pos) = moved.iter().position(|m| m.new_page == hi && m.new == old) {
                    (moved[pos].new_page, moved[pos].new) = (dst, new);
                    if moved[pos].old_page == dst && moved[pos].old == new { moved.swap_remove(pos); }
                } else {
                    moved.push(RelocatedSlot { old_page: hi, new_page: dst, old, new });
                }
            }
            if !hi_cpu { for dst in grew_dst { self.collect_page_gpu_only_reloads(dst, true, reloads); } }
            self.budget_indices_dirty = true;
        }
    }

    fn compact_shelf_page_bands(
        &mut self,
        page_idx: usize,
        moved: &mut Vec<RelocatedSlot>,
        reloads: &mut Vec<Arc<crate::pixels::FrameInner>>,
    ) {
        let shifts = self.pages[page_idx].shelves.compact_bands();
        if shifts.is_empty() { return; }
        self.pages[page_idx].shift_cpu_bands(&shifts);
        self.pages[page_idx].shift_pending_bands(&shifts);
        for p in &mut self.pages[page_idx].pending { p.disjoint = false; }
        let mut moved_keys = Vec::new();
        for (&key, slot) in self.slots.iter_mut() {
            if slot.page == page_idx
                && let Ok(idx) = shifts.binary_search_by_key(&slot.y, |&(old_y, _, _)| old_y)
            {
                let old = [slot.x, slot.y, slot.w, slot.h];
                let new_y = shifts[idx].1;
                slot.y = new_y;
                if page_idx < IMAGE_ATLAS_MAX_PAGES { slot.relocate = false; }
                let new = [slot.x, new_y, slot.w, slot.h];
                moved.push(RelocatedSlot { old_page: page_idx, new_page: page_idx, old, new });
                moved_keys.push((key, new));
            }
        }
        if self.pages[page_idx].data().is_empty() {
            for (key, new) in moved_keys {
                self.queue_relocated_gpu_slot(page_idx, key, new, reloads);
            }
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
            .slots.iter().filter(|(_, s)| s.page == page_idx)
            .map(|(&k, s)| (k, [s.x, s.y, s.w, s.h])).collect();
        if page_slots.is_empty() { return false; }
        page_slots.sort_unstable_by_key(|&(k, [x, y, w, h])| (std::cmp::Reverse(h), std::cmp::Reverse(w), y, x, k));
        let mut fresh = crate::shelf::Shelves::default();
        let mut placed = Vec::with_capacity(page_slots.len());
        for &(key, old @ [_, _, w, h]) in &page_slots {
            let Some((nx, ny)) = fresh.alloc_shelf(w, h) else { return false };
            placed.push((key, old, [nx, ny, w, h]));
        }
        let new_target = ImagePage::tight_rows(fresh.used_rows());
        if new_target >= beat_target { return false; }
        let placements: Vec<([u32; 4], [u32; 4])> = placed.iter().map(|&(_, o, n)| (o, n)).collect();
        let page = &mut self.pages[page_idx];
        page.repack_cpu_slots(new_target, &placements);
        page.remap_pending(&placements);
        for p in &mut page.pending { p.disjoint = false; }
        page.shelves = fresh;
        let gpu_backed = page.data().is_empty();
        let mut moved_keys = Vec::new();
        for (key, old, new) in placed {
            if let Some(slot) = self.slots.get_mut(&key) {
                (slot.x, slot.y) = (new[0], new[1]);
                if page_idx < IMAGE_ATLAS_MAX_PAGES { slot.relocate = false; }
            }
            if old != new {
                moved.push(RelocatedSlot { old_page: page_idx, new_page: page_idx, old, new });
                if gpu_backed { moved_keys.push((key, new)); }
            }
        }
        for (key, new) in moved_keys {
            self.queue_relocated_gpu_slot(page_idx, key, new, reloads);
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
        crate::svg::clear_compiled_svg_cache();
        if self.gpu_budget_active() {
            self.trim_unused_budgeted();
            return;
        }
        let mut unrecoverable: Vec<bool> = Vec::new();
        let mut reloads = Vec::new();
        let Self { pages, slots, .. } = self;
        slots.retain(pages, |_, s, pages| {
            let keep = s.exposure.is_active()
                || s.keep_unshown_gpu_only_reloadable(&pages[s.page], IMAGE_ATLAS_MAX_PAGES);
            if !keep {
                pages[s.page].free_rect(s.x, s.y, s.w);
                Self::collect_gpu_only_reload(s, &mut reloads);
            } else if s.live.strong_count() == 0
                || (pages[s.page].data().is_empty() && s.refresh_gpu_only_reloadable())
            {
                if unrecoverable.is_empty() { unrecoverable.resize(pages.len(), false); }
                if let Some(flag) = unrecoverable.get_mut(s.page) { *flag = true; }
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
            .filter(|(_, s)| !s.exposure.is_shown())
            .map(|(&k, s)| (k, s.last_frame))
            .collect();
        evictable.sort_unstable_by_key(|&(k, last)| (last, k));
        let deferred = self.deferred_pages();
        for (key, _) in evictable {
            if !over(self.slots.len(), bytes, active) { break; }
            if let Some(s) = self.remove_indexed_slot(&key) {
                Self::collect_gpu_only_reload(&s, reloads);
                let page = &mut self.pages[s.page];
                page.free_rect(s.x, s.y, s.w);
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
                cutoffs[i] = ImagePage::rounded_rows(est_rows).min(half_h);
                any_flagged = true;
            } else if used_rows > half_h && live_rows > 0 && live_rows <= half_h {
                cutoffs[i] = ImagePage::rounded_rows(live_rows).min(half_h);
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
                && !(pages[slot.page].data().is_empty() && slot.refresh_gpu_only_reloadable())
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
        if self.pages.capacity() > pages_cap { self.pages.shrink_to(pages_cap); }
        self.slots.shrink_sparse();
        let starts_cap = (self.starts.len().saturating_mul(2)).max(16);
        if self.starts.capacity() > starts_cap { self.starts.shrink_to(starts_cap); }
        let prev_cap = (self.deferred_prev_frame.len().saturating_mul(2)).max(32);
        if self.deferred_prev_frame.capacity() > prev_cap { self.deferred_prev_frame.shrink_to(prev_cap); }
        let this_cap = (self.deferred_this_frame.len().saturating_mul(2)).max(32);
        if self.deferred_this_frame.capacity() > this_cap { self.deferred_this_frame.shrink_to(this_cap); }
    }
}
