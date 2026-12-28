//! `PaintKeep` slot holding (`can_hold`, `hold`, `hold_all`), idle-frame currency checks
//! (`all_shown_current`), slot content tags, and atlas clearing for [`ImageAtlas`].

use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune_core::FxHashMap;

use super::{Held, ImageAtlas, Placed, max_side};
use crate::pixels::Pixels;

impl ImageAtlas {
    /// Returns a lossless content tag `(pixels_id, upload_rev)` for a slot placed by
    /// `place_at*` on `pixels`, without locking `pixels`.
    #[doc(hidden)]
    #[inline]
    pub fn placed_version(&self, pixels: &Pixels, placed: &Placed) -> (u64, u64) {
        if !rune_core::render_used::image_used() {
            return (pixels.id, 0);
        }
        self.placed_version_impl(pixels, placed)
    }

    #[inline(never)]
    fn placed_version_impl(&self, pixels: &Pixels, placed: &Placed) -> (u64, u64) {
        for level in 0..16 {
            if let Some(slot) = self.slots.get(&(pixels.id, level))
                && slot.page == placed.page
                && [slot.x, slot.y, slot.w, slot.h] == placed.rect
            {
                return (pixels.id, slot.upload_rev);
            }
        }
        (pixels.id, 0)
    }

    /// Populates `out` with the lossless content tags of every live, in-bounds slot currently
    /// resident on active `page`, so renderers can verify a slot has actually been uploaded
    /// before binding or sampling it in custom element shaders.
    #[doc(hidden)]
    pub fn collect_page_slot_tags(&self, page: usize, out: &mut Vec<(u64, u64)>) {
        out.clear();
        let Some(p) = self.pages.get(page) else { return };
        if !p.is_active() {
            return;
        }
        if let Some(meta) = p.block_meta() {
            if meta.generation != 0 && p.source_upload_rev != 0 {
                out.push((meta.source_id, p.source_upload_rev));
            }
            return;
        }
        if let Some(meta) = p.standalone_meta() {
            if meta.generation != 0 && p.source_upload_rev != 0 {
                out.push((meta.source_id, p.source_upload_rev));
            }
            return;
        }
        let has_pending = !p.pending.is_empty();
        let is_deferred = |slot: &crate::slots::Slot| -> bool {
            has_pending && p.pending.iter().any(|w| w.same_slot(slot.x, slot.y, slot.w))
        };
        if self.gpu_budget_active() && !self.budget_indices_dirty && !p.is_tail_page() {
            for &key @ (id, _level) in &self.unmanaged_slots {
                if let Some(slot) = self.slots.get(&key)
                    && slot.page == page
                    && slot.generation != 0
                    && slot.upload_rev != 0
                    && slot.x + slot.w <= p.width
                    && slot.y + slot.h <= p.height
                    && !is_deferred(slot)
                {
                    out.push((id, slot.upload_rev));
                }
            }
            return;
        }
        for (&(id, _level), slot) in self.slots.iter() {
            if slot.page == page
                && slot.generation != 0
                && slot.upload_rev != 0
                && slot.x + slot.w <= p.width
                && slot.y + slot.h <= p.height
                && !is_deferred(slot)
            {
                out.push((id, slot.upload_rev));
            }
        }
    }

    /// Whether placing the still image `held` describes would yield the same placement without
    /// copying or relocating, without touching the slot.
    #[doc(hidden)]
    #[inline]
    pub fn can_hold(&self, held: &Held) -> bool {
        if !rune_core::render_used::image_used() { return false; }
        self.can_hold_impl(held)
    }

    #[inline(never)]
    fn can_hold_impl(&self, held: &Held) -> bool {
        if max_side() != held.limit { return false; }
        let Some(slot) = self.slots.get(&(held.id, held.level)) else { return false; };
        slot.page == held.placed.page
            && [slot.x, slot.y, slot.w, slot.h] == held.placed.rect
            && slot.generation == held.generation
            && slot.gpu_alloc_id == held.gpu_alloc_id
            && slot.frame == 0
            && !slot.relocate
            && self.is_held_budget_valid(held.id, slot.page, held.generation, held.gpu_alloc_id)
            && slot.live.upgrade().is_some_and(|i| i.generation.load(Ordering::Acquire) == held.generation)
    }

    /// Confirms `held` still sits unchanged in the atlas and marks its slot and page used this frame.
    #[doc(hidden)]
    #[inline]
    pub fn hold(&mut self, held: &Held) -> bool {
        if !rune_core::render_used::image_used() { return false; }
        self.hold_impl(held)
    }

    #[inline(never)]
    fn hold_impl(&mut self, held: &Held) -> bool {
        if !self.can_hold(held) { return false; }
        let Some(page) = self.touch_slot_key((held.id, held.level)) else { return false; };
        self.touch_held_budget_head(held.id, page, held.generation);
        self.pin_page_gpu_slot(page);
        true
    }

    /// Confirms every still image in `held` and marks all used this frame, or touches none if any fails.
    #[doc(hidden)]
    #[inline]
    pub fn hold_all(&mut self, held: &[Held]) -> bool {
        if !rune_core::render_used::image_used() { return held.is_empty(); }
        self.hold_all_impl(held)
    }

    #[inline(never)]
    fn hold_all_impl(&mut self, held: &[Held]) -> bool {
        if !held.iter().all(|h| self.can_hold(h)) { return false; }
        for h in held {
            if let Some(page) = self.touch_slot_key((h.id, h.level)) {
                self.touch_held_budget_head(h.id, page, h.generation);
                self.pin_page_gpu_slot(page);
            }
        }
        true
    }

    /// Whether the atlas currently holds a slot for `pixels` at mip `level`.
    #[doc(hidden)]
    pub fn has_slot(&self, pixels: &Pixels, level: usize) -> bool {
        self.slots.contains_key(&(pixels.id, level))
    }

    /// Monotonic generation incremented whenever at-rest shelf compaction relocates live slots.
    #[doc(hidden)]
    #[inline]
    pub fn layout_gen(&self) -> u64 {
        self.layout_gen
    }

    /// Records still `Pixels` referenced by a painted or elided `El::cache` for the current frame,
    /// refreshing `last_frame` on resident slots and keeping matching standalone GPU slots touched
    /// and pinned across elided frames and idle rest.
    #[doc(hidden)]
    #[inline]
    pub fn note_cached_pixels(&mut self, pixels: &[(Pixels, u64)]) {
        if pixels.is_empty() || !rune_core::render_used::image_used() {
            return;
        }
        self.note_cached_pixels_impl(pixels);
    }

    #[inline(never)]
    fn note_cached_pixels_impl(&mut self, pixels: &[(Pixels, u64)]) {
        let frame = self.frame;
        for (px, generation) in pixels {
            for level in 0..16 {
                let current_page = self.slots.get_mut(&(px.id, level)).and_then(|slot| {
                    slot.last_frame = frame;
                    (slot.generation == *generation).then_some(slot.page)
                });
                if let Some(page) = current_page
                    && self.pages.get(page).is_some_and(|p| p.is_standalone_image())
                    && let Some(touched_page) = self.touch_slot_key((px.id, level))
                {
                    self.pin_page_gpu_slot(touched_page);
                }
            }
            if self.touched_cached_index.is_empty() && self.touched_cached.len() < 16 {
                if let Some(entry) = self.touched_cached.iter_mut().find(|e| e.0 == px.id) {
                    entry.1 = entry.1.min(*generation);
                } else {
                    self.touched_cached.push((px.id, *generation, std::sync::Arc::downgrade(&px.inner)));
                }
            } else {
                if self.touched_cached_index.is_empty() {
                    self.touched_cached_index.reserve(self.touched_cached.len().saturating_add(16));
                    for (i, e) in self.touched_cached.iter().enumerate() {
                        self.touched_cached_index.insert(e.0, i);
                    }
                }
                if let Some(&pos) = self.touched_cached_index.get(&px.id) {
                    self.touched_cached[pos].1 = self.touched_cached[pos].1.min(*generation);
                } else {
                    self.touched_cached_index.insert(px.id, self.touched_cached.len());
                    self.touched_cached.push((px.id, *generation, std::sync::Arc::downgrade(&px.inner)));
                }
            }
        }
    }

    #[inline]
    pub(super) fn cached_pixels_current(&self) -> bool {
        self.shown_cached.iter().all(|&(_, generation, ref live)| {
            live.upgrade().is_none_or(|i| {
                !i.animated.load(Ordering::Acquire) && i.generation.load(Ordering::Acquire) == generation
            })
        })
    }

    /// Whether every image slot drawn in the last frame still matches its live backing storage's
    /// generation AND budgeted GPU allocation identity, remains on frame 0 (static), and needs no
    /// overflow relocation.
    #[doc(hidden)]
    #[inline]
    pub fn all_shown_current(&self) -> bool {
        if !rune_core::render_used::image_used() { return true; }
        self.all_shown_current_impl()
    }

    #[inline(never)]
    fn all_shown_current_impl(&self) -> bool {
        self.shown_slots.iter().all(|&key @ (id, _)| {
            let Some(s) = self.slots.get(&key) else {
                return true;
            };
            !s.exposure.is_shown()
                || (s.frame == 0
                    && !s.relocate
                    && !self.starts.contains_key(&id)
                    && self.is_held_budget_valid(id, s.page, s.generation, s.gpu_alloc_id)
                    && s.live.upgrade().is_some_and(|i| {
                        i.generation.load(Ordering::Acquire) == s.generation
                            && !self.replacement_ready_for_inner(id, &i, s.generation)
                    }))
        }) && self.cached_pixels_current()
    }

    /// Drops every page, slot and animation start, freeing all CPU image buffers. Returns whether
    /// the atlas held any pages or slots.
    #[inline]
    pub fn clear(&mut self) -> bool {
        if !rune_core::render_used::image_used() {
            self.dirty_epoch = self.dirty_epoch.wrapping_add(1).max(1);
            self.full_sync_epoch = self.full_sync_epoch.wrapping_add(1).max(1);
            return false;
        }
        self.clear_impl(true)
    }

    /// Like [`Self::clear`], deferring GPU-only reload requests until each dropped image is next
    /// placed so unseen or covered windows do not trigger a reload loop at rest.
    #[doc(hidden)]
    #[inline]
    pub fn clear_defer_reloads(&mut self) -> bool {
        if !rune_core::render_used::image_used() {
            self.dirty_epoch = self.dirty_epoch.wrapping_add(1).max(1);
            self.full_sync_epoch = self.full_sync_epoch.wrapping_add(1).max(1);
            return false;
        }
        self.clear_impl(false)
    }

    #[cold]
    #[inline(never)]
    fn clear_impl(&mut self, notify_reloads: bool) -> bool {
        let had = !self.pages.is_empty() || !self.slots.is_empty() || !self.starts.is_empty();
        let mut reloads = Vec::new();
        if notify_reloads {
            for slot in self.slots.values() {
                Self::collect_gpu_only_reload(slot, &mut reloads);
            }
        }
        for (_, track) in self.starts.drain() {
            track.trim();
        }
        self.pages = Vec::new();
        self.slots.clear_and_shrink();
        self.starts = FxHashMap::default();
        self.deferred_this_frame = Vec::new();
        self.deferred_prev_frame = Vec::new();
        self.dirty_pages = Vec::new();
        if had {
            self.dirty_whole = true;
        }
        self.dirty_epoch = self.dirty_epoch.wrapping_add(1).max(1);
        self.full_sync_epoch = self.full_sync_epoch.wrapping_add(1).max(1);
        self.free_pages = Vec::new();
        self.has_cpu_page_data = false;
        self.touched_slots = Vec::new();
        self.shown_slots = Vec::new();
        self.touched_pages = Vec::new();
        self.shown_pages = Vec::new();
        self.touched_cached = Vec::new();
        self.touched_cached_index = rune_core::FxHashMap::default();
        self.shown_cached = Vec::new();
        self.head_slots_by_source.clear();
        self.tail_slots_by_source.clear();
        self.shared_tail_pages.clear();
        self.residency_event_cursor = crate::residency::current_event_seq();
        self.unmanaged_slots.clear();
        self.unmanaged_pages.clear();
        self.budget_pages_dirty = false;
        self.budget_indices_dirty = false;
        self.budget_scratch = Default::default();
        self.clear_gpu_pins();
        crate::residency::unregister_atlas(self.atlas_id, self.budget_scope(), true);
        self.sync_gauge();
        Self::notify_gpu_only_reloads(reloads);
        had
    }

    /// Whether active page `index` currently has any pending or dirty texels requiring GPU upload.
    #[doc(hidden)]
    pub fn page_needs_upload(&self, index: usize) -> bool {
        self.pages.get(index).is_some_and(|p| {
            p.is_active()
                && (p.dirty.is_some() || p.full_upload || p.resized || !p.pending.is_empty())
        })
    }

    /// Whether active GPU-backed page `index` has only freshly allocated virgin pending writes
    /// (allowing direct `write_shared_texture_disjoint` with zero waits and zero ring rotation).
    #[doc(hidden)]
    #[inline]
    pub fn page_writes_all_disjoint(&self, index: usize) -> bool {
        if !rune_core::render_used::image_used() { return false; }
        self.pages.get(index).is_some_and(|p| {
            p.is_active()
                && p.data().is_empty()
                && !p.full_upload
                && !p.resized
                && !p.pending.is_empty()
                && p.pending.iter().all(|w| w.disjoint)
        })
    }

    /// Collects the atlas-texel rectangles of pending writes on active GPU-backed page `index`
    /// without draining them, returning `false` when a full-page upload is required.
    #[doc(hidden)]
    pub fn peek_pending_write_rects(&self, index: usize, out: &mut Vec<[u32; 4]>) -> bool {
        out.clear();
        let Some(p) = self.pages.get(index) else { return false };
        if !p.is_active() || !p.data().is_empty() || p.full_upload || p.resized {
            return false;
        }
        for w in &p.pending {
            out.push([w.x, w.y, w.w, w.h]);
        }
        !out.is_empty()
    }

    /// Whether every live in-bounds slot on active page `index` is completely covered by `rects`.
    #[doc(hidden)]
    pub fn page_slots_covered_by(&self, index: usize, rects: &[[u32; 4]]) -> bool {
        let Some(p) = self.pages.get(index) else { return false };
        if !p.is_active() || rects.is_empty() {
            return false;
        }
        let check = |slot: &crate::slots::Slot| {
            if slot.page != index || slot.x + slot.w > p.width || slot.y + slot.h > p.height {
                return true;
            }
            let sr = [slot.x, slot.y, slot.w, slot.h];
            rects.iter().any(|&r| crate::pixels::rect_contains(r, sr))
        };
        if self.gpu_budget_active() && !self.budget_indices_dirty && !p.is_tail_page() && !p.is_standalone_image() {
            self.unmanaged_slots
                .iter()
                .all(|k| self.slots.get(k).is_none_or(check))
        } else {
            self.slots.values().all(check)
        }
    }

    /// Used shelf rows on active page `index` (clamped to `page.height`).
    #[doc(hidden)]
    pub fn page_used_rows(&self, index: usize) -> u32 {
        self.pages
            .get(index)
            .map_or(0, |p| p.shelves.used_rows().min(p.height))
    }

    /// Process-unique identifier for this `ImageAtlas` (used to pin drawn heads through GPU submit).
    #[doc(hidden)]
    #[inline]
    pub fn atlas_id(&self) -> u64 {
        self.atlas_id
    }

    #[inline]
    fn gpu_pin_epoch(&self) -> u64 {
        #[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
        {
            self.test_gpu_epoch
        }
        #[cfg(not(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown")))))]
        {
            0
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn on_gpu_device_key_changed(&mut self, new_key: Option<u64>) {
        if self.gpu_device_key.is_some() {
            self.clear_gpu_pins();
        }
        self.gpu_pins.bind_device(new_key);
    }

    /// Pins `pixels`'s shared `GpuResidentSlot` on this atlas's `device_key` for the current
    /// unbudgeted frame. When bound and `*pre_uploaded` is `true`, checks residency under the slot
    /// mutex so eviction cannot slip between pinning and sampling `*pre_uploaded`.
    pub(super) fn pin_and_refresh_pre_uploaded(
        &mut self,
        pixels: &Pixels,
        generation: u64,
        pre_uploaded: &mut bool,
    ) {
        if self.gpu_budget_active() {
            return;
        }
        let Some(slot) = pixels.gpu_slot() else {
            return;
        };
        let check = *pre_uploaded && self.gpu_device_key.is_some();
        let resident = self.gpu_pins.pin_and_check(slot, generation, check);
        if check {
            *pre_uploaded = resident;
        }
    }

    /// Marks `pixels`'s current-frame pin as a deferred upload/reload without an allocated atlas
    /// page so idle `rest()` does not drop its pin before publication.
    pub(super) fn mark_gpu_pin_deferred(&mut self, pixels: &Pixels) {
        if self.gpu_budget_active() {
            return;
        }
        if let Some(slot) = pixels.gpu_slot() {
            self.gpu_pins.mark_deferred(slot);
        }
    }

    /// Re-pins the `GpuResidentSlot` bound to standalone/block `page_idx` when `PaintKeep` holds
    /// the slot without re-running `place_at_inner`, and schedules adoption if a replacement handle
    /// published while this sibling was retained.
    pub(super) fn pin_page_gpu_slot(&mut self, page_idx: usize) {
        if self.gpu_budget_active() {
            return;
        }
        let (standalone_meta, live) = {
            let Some(page) = self.pages.get(page_idx) else {
                return;
            };
            if !page.is_standalone_image() {
                return;
            }
            (page.standalone_meta(), page.source_live.as_ref().and_then(std::sync::Weak::upgrade))
        };
        let Some(inner) = live else {
            return;
        };
        let Some(slot) = inner.gpu_slot() else {
            return;
        };
        let adopt = standalone_meta.is_some_and(|m| self.gpu_pins.has_awaiting_replacement(m.source_id));
        let generation = standalone_meta.map_or(0, |m| m.generation);
        let resident = self.gpu_pins.pin_and_check(slot, generation, adopt);
        if adopt && resident && let Some(meta) = standalone_meta {
            self.gpu_pins.clear_awaiting_replacement(meta.source_id);
            self.mark_page_pending_adopt(page_idx);
        }
    }

    #[inline]
    fn replacement_ready_for_inner(
        &self,
        source_id: u64,
        inner: &crate::pixels::FrameInner,
        generation: u64,
    ) -> bool {
        self.gpu_pins.has_awaiting_replacement(source_id)
            && self.gpu_device_key.is_some_and(|dk| {
                inner
                    .gpu_slot()
                    .is_some_and(|g| g.get_handle(dk, generation).is_some())
            })
    }

    pub(super) fn take_ready_standalone_replacement(
        &mut self,
        pixels: &Pixels,
        generation: u64,
        pre_uploaded: bool,
    ) -> bool {
        if !pre_uploaded || !self.gpu_pins.has_awaiting_replacement(pixels.id) {
            return false;
        }
        let ready = self.gpu_device_key.is_some_and(|dk| {
            pixels
                .gpu_slot()
                .is_some_and(|g| g.get_handle(dk, generation).is_some())
        });
        if ready {
            self.gpu_pins.clear_awaiting_replacement(pixels.id);
        }
        ready
    }

    pub(super) fn mark_page_pending_adopt(&mut self, page_idx: usize) {
        if let Some(page) = self.pages.get_mut(page_idx) {
            page.full_upload = false;
            page.dirty = None;
            page.gpu_uploaded = true;
            page.pending_adopt = true;
            page.pending.clear();
        }
        self.mark_page_dirty(page_idx);
    }

    #[inline(never)]
    pub(super) fn end_overlay_frame_impl(&mut self) {
        let budgeted = self.gpu_budget_active();
        if budgeted {
            self.ensure_budget_indices();
        }
        let had_local = !self.touched_slots.is_empty()
            || !self.touched_pages.is_empty()
            || !self.touched_cached.is_empty()
            || self.gpu_pins.has_drawn()
            || !self.deferred_this_frame.is_empty();
        if had_local {
            let Self { slots, touched_slots, shown_slots, .. } = self;
            let mut shown_set = (touched_slots.len() > 16)
                .then(|| shown_slots.iter().copied().collect::<rune_core::FxHashSet<_>>());
            for key in touched_slots.drain(..) {
                if let Some(slot) = slots.get_mut(&key)
                    && slot.exposure.is_touched()
                    && slot.exposure.finish_frame()
                {
                    let add = match shown_set.as_mut() {
                        Some(set) => set.insert(key),
                        None => !shown_slots.contains(&key),
                    };
                    if add {
                        shown_slots.push(key);
                    }
                }
            }
            if budgeted {
                let mut shown_page_set = (self.touched_pages.len() > 16)
                    .then(|| self.shown_pages.iter().copied().collect::<rune_core::FxHashSet<_>>());
                for idx in self.touched_pages.drain(..) {
                    if let Some(page) = self.pages.get_mut(idx)
                        && std::mem::take(&mut page.touched)
                        && !std::mem::replace(&mut page.shown, true)
                    {
                        let add = match shown_page_set.as_mut() {
                            Some(set) => set.insert(idx),
                            None => !self.shown_pages.contains(&idx),
                        };
                        if add {
                            self.shown_pages.push(idx);
                        }
                    }
                }
            } else {
                self.touched_pages.clear();
                for page in &mut self.pages {
                    if std::mem::take(&mut page.touched) {
                        page.shown = true;
                        self.budget_indices_dirty = true;
                    }
                }
            }
            for rect in self.deferred_this_frame.drain(..) {
                if !self.deferred_prev_frame.contains(&rect) {
                    self.deferred_prev_frame.push(rect);
                }
            }
            if !self.touched_cached.is_empty() {
                self.touched_cached_index.clear();
                let Self { touched_cached, shown_cached, .. } = self;
                let mut index = (touched_cached.len() > 16).then(|| {
                    shown_cached.iter().enumerate().map(|(i, e)| (e.0, i)).collect::<rune_core::FxHashMap<_, _>>()
                });
                for (id, generation, live) in touched_cached.drain(..) {
                    if let Some(map) = index.as_mut() {
                        if let Some(&pos) = map.get(&id) {
                            shown_cached[pos] = (id, generation, live);
                        } else {
                            map.insert(id, shown_cached.len());
                            shown_cached.push((id, generation, live));
                        }
                    } else if let Some(entry) = shown_cached.iter_mut().find(|e| e.0 == id) {
                        *entry = (id, generation, live);
                    } else {
                        shown_cached.push((id, generation, live));
                    }
                }
            }
            self.gpu_pins.merge_drawn_into_shown();
            self.sync_gauge();
            #[cfg(test)]
            if self.slots.len() <= 512 {
                self.slots.check_live_slots(&self.pages);
            }
        }
        if budgeted {
            if self.budget_pages_dirty {
                self.sync_budget_pages();
            }
            crate::residency::merge_atlas_frame(self.atlas_id, self.gpu_device_key.is_some());
        }
    }

    pub(super) fn finish_gpu_pins(&mut self) {
        self.gpu_pins.reset_sync_reupload();
        if self.gpu_pins.is_empty() {
            return;
        }
        let unpinned = self.gpu_pins.finish_frame();
        self.notify_unpinned_gpu_slots(unpinned);
    }

    #[cold]
    #[inline(never)]
    pub(super) fn clear_gpu_pins(&mut self) {
        let unpinned = self.gpu_pins.clear();
        self.notify_unpinned_gpu_slots(unpinned);
    }

    #[cold]
    #[inline(never)]
    pub(super) fn retain_active_gpu_pins(&mut self) {
        let head_slots = &self.head_slots_by_source;
        self.gpu_pins.retain_awaiting_replacements(|id| head_slots.contains_key(&id));
        if self.gpu_pins.is_empty() {
            return;
        }
        let active = self.active_gpu_slot_ptrs_impl();
        let unpinned = self.gpu_pins.retain_active(&active);
        self.notify_unpinned_gpu_slots(unpinned);
    }

    fn notify_unpinned_gpu_slots(&self, unpinned: Vec<Arc<crate::gpu_upload::GpuResidentSlot>>) {
        if unpinned.is_empty() {
            return;
        }
        let Some(device_key) = self.gpu_device_key else {
            return;
        };
        crate::gpu_upload::notify_slots_unpinned(device_key, self.gpu_pin_epoch(), &unpinned);
    }
}