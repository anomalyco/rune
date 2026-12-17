//! Dirty atlas-rectangle summarization and in-place static-RGBA slot refresh for [`ImageAtlas`].

use std::sync::atomic::Ordering;

use super::{ImageAtlas, ImagePage};
use crate::pixels::FrameData;

/// Modified atlas-texel rectangle `[x, y, w, h]` on an [`ImagePage`] alongside its owning slot
/// `[x, y, w, h]`, used to localize partial damage to the affected `KIND_IMAGE` instances.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirtyAtlasRect {
    pub page: usize,
    pub rect: [u32; 4],
    pub slot: [u32; 4],
}

/// Summary of dirty image atlas writes pending GPU upload, used by partial-damage planning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirtyImages {
    /// No image page has pending dirty texels.
    None,
    /// Only these bounded atlas-texel rectangles were updated since the last upload.
    Rects(Vec<DirtyAtlasRect>),
    /// An atlas page was evicted, dropped, reset, or invalidated; callers must fall back to a
    /// whole-frame redraw.
    Whole,
}

impl DirtyImages {
    #[inline]
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    #[inline]
    pub fn is_whole(&self) -> bool {
        matches!(self, Self::Whole)
    }

    #[inline]
    pub fn as_rects(&self) -> &[DirtyAtlasRect] {
        match self {
            Self::Rects(rects) => rects.as_slice(),
            Self::None | Self::Whole => &[],
        }
    }
}

impl ImageAtlas {
    /// Summarizes dirty image atlas writes pending upload for partial-damage planning.
    ///
    /// Active pages that require a full upload, pre-uploaded adoption, shelf height growth
    /// (`resized` — conservative because GPU row-copy preservation can fall back to full page
    /// reconstruction when `COPY_SRC` is unavailable or a shared texture is busy), or overflowed
    /// the per-page dirty-rect bound emit a page-scoped [`DirtyAtlasRect`] covering
    /// `[0, 0, width, height]` on `page_idx` so only `KIND_IMAGE` instances sampling that page are
    /// invalidated while already-resident pages remain untouched. Retired empty pages
    /// (`live_slots == 0`, inactive or truncated) are skipped because no live quad samples them
    /// and `Damage::plan` already diffs unmounted quads; full resets, clears, and in-place page
    /// reclaims (`dirty_whole`) still return [`DirtyImages::Whole`].
    #[doc(hidden)]
    #[inline]
    pub fn dirty_images(&self) -> DirtyImages {
        if !rune_core::render_used::image_used() {
            return DirtyImages::None;
        }
        self.dirty_images_impl()
    }

    #[inline(never)]
    fn dirty_images_impl(&self) -> DirtyImages {
        if self.dirty_whole {
            return DirtyImages::Whole;
        }
        let mut rects: Option<Vec<DirtyAtlasRect>> = None;
        for &page_idx in &self.dirty_pages {
            let Some(page) = self.pages.get(page_idx) else {
                continue;
            };
            if !page.is_active() {
                continue;
            }
            if page.dirty.is_none() && !page.pending_adopt {
                continue;
            }
            if page.pending_adopt
                || page.full_upload
                || page.resized
                || page.dirty_overflow
                || page.dirty_rects.is_empty()
            {
                if page.width == 0 || page.height == 0 {
                    return DirtyImages::Whole;
                }
                let full = [0, 0, page.width, page.height];
                rects
                    .get_or_insert_with(Vec::new)
                    .push(DirtyAtlasRect { page: page_idx, rect: full, slot: full });
                continue;
            }
            let out = rects.get_or_insert_with(Vec::new);
            for &(rect, slot) in &page.dirty_rects {
                out.push(DirtyAtlasRect { page: page_idx, rect, slot });
            }
        }
        match rects {
            Some(v) if !v.is_empty() => DirtyImages::Rects(v),
            _ => DirtyImages::None,
        }
    }

    /// Refreshes every changed shown static-RGBA slot in place when all shown slots keep their
    /// existing atlas placement, dimensions, straight-RGBA storage, and colour gamut.
    ///
    /// Returns `Some(updated)` containing `(pixels_id, new_generation)` for each refreshed slot,
    /// or `None` without mutating any slot or page when a full `build()` pass is required.
    #[doc(hidden)]
    #[inline]
    pub fn try_refresh_shown_in_place(&mut self) -> Option<Vec<(u64, u64)>> {
        if !rune_core::render_used::image_used() {
            return Some(Vec::new());
        }
        self.try_refresh_shown_in_place_impl()
    }

    #[inline(never)]
    fn try_refresh_shown_in_place_impl(&mut self) -> Option<Vec<(u64, u64)>> {
        if !self.deferred_this_frame.is_empty() || !self.deferred_prev_frame.is_empty() {
            return None;
        }
        let limit = super::max_side();
        let mut pending: Vec<(crate::slots::SlotKey, u64, FrameData, Option<Vec<[u32; 4]>>)> = Vec::new();
        for &key @ (id, level) in &self.shown_slots {
            let Some(slot) = self.slots.get(&key) else { continue };
            if !slot.exposure.is_shown() {
                continue;
            }
            if slot.frame != 0
                || slot.relocate
                || slot.w == 0
                || slot.h == 0
                || slot.w > limit
                || slot.h > limit
                || self.starts.contains_key(&id)
                || !self.pages.get(slot.page).is_some_and(|p: &ImagePage| {
                    p.is_active() && p.shared_tail_ref().is_none_or(|r| r.is_live())
                })
                || !self.is_held_budget_valid(id, slot.page, slot.generation, slot.gpu_alloc_id)
            {
                return None;
            }
            let inner = slot.live.upgrade()?;
            let gen_now = inner.generation.load(Ordering::Acquire);
            if gen_now == slot.generation {
                continue;
            }
            if !slot.static_rgba || level != 0 || slot.generation == 0 {
                return None;
            }
            let (generation, data, dirty_rects) = {
                let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                if frame.width != slot.w || frame.height != slot.h {
                    return None;
                }
                let same_format = matches!(
                    &frame.data,
                    FrameData::Rgba(_, g)
                        | FrameData::SharedRgba(_, g)
                        | FrameData::RgbaGpuOnly { bytes: Some(_), gamut: g, .. }
                        if *g == slot.gamut
                );
                if !same_format || frame.data.slice(0, 0, slot.w, slot.h).is_none() {
                    return None;
                }
                let dirty_rects = match &frame.data {
                    FrameData::Rgba(..) if slot.generation != frame.generation => {
                        frame.dirty.rects_since(slot.generation, frame.width, frame.height)
                    }
                    _ => None,
                };
                (frame.generation, frame.data.clone(), dirty_rects)
            };
            pending.push((key, generation, data, dirty_rects));
        }
        let mut updated = Vec::with_capacity(pending.len());
        for (key @ (id, _), generation, data, dirty_rects) in pending {
            let Some(slot) = self.slots.get_mut(&key) else { continue };
            let Some(page) = self.pages.get_mut(slot.page) else { continue };
            let (sx, sy, sw, sh) = (slot.x, slot.y, slot.w, slot.h);
            let slot_rect = [sx, sy, sw, sh];
            if !page.data().is_empty() {
                let Some(bytes) = data.slice(0, 0, sw, sh) else { continue };
                if let Some(rects) = dirty_rects {
                    for r in rects {
                        page.copy_subrect_cpu(slot_rect, r, bytes, |_| {});
                    }
                } else {
                    page.copy_subrect_cpu(slot_rect, [0, 0, sw, sh], bytes, |_| {});
                }
                if let FrameData::RgbaGpuOnly { bytes: Some(rgba), .. } = &data {
                    page.record_cpu_gpu_only_pixels_write(slot_rect, rgba);
                    self.has_cpu_page_data = true;
                }
            } else if let Some(rects) = dirty_rects {
                let Some(bytes) = data.slice(0, 0, sw, sh) else { continue };
                for r in rects {
                    let [rx, ry, rw, rh] = r;
                    let patch = crate::pixels::extract_subrect(bytes, sw, r);
                    page.queue_pending(crate::shelf::PendingWrite {
                        x: sx + rx, y: sy + ry, w: rw, h: rh,
                        slot_x: sx, slot_y: sy, slot_w: sw, slot_h: sh,
                        level: 0, frame: 0, disjoint: false, data: crate::shelf::PendingData::Patch(patch),
                    });
                    page.mark_dirty_rows(sy + ry, sy + ry + rh);
                }
            } else {
                page.queue_pending(crate::shelf::PendingWrite {
                    x: sx, y: sy, w: sw, h: sh,
                    slot_x: sx, slot_y: sy, slot_w: sw, slot_h: sh,
                    level: 0, frame: 0, disjoint: false, data: crate::shelf::PendingData::Frame(data),
                });
                page.mark_dirty_rows(sy, sy + sh);
            }
            let page_idx = slot.page;
            self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
            slot.upload_rev = self.next_upload_rev;
            slot.generation = generation;
            slot.gpu_only_reloadable = false;
            slot.last_frame = self.frame;
            self.copies += 1;
            self.mark_page_dirty(page_idx);
            updated.push((id, generation));
        }
        if !updated.is_empty() {
            self.sync_gauge();
        }
        Some(updated)
    }

    /// Whether any active shelf/raw page has freed spans not yet sealed into a GPU completion
    /// fence.
    #[doc(hidden)]
    pub fn has_any_unsealed_frees(&self) -> bool {
        self.pages
            .iter()
            .any(|p| p.is_active() && p.shelves.has_unsealed_frees())
    }

    /// Whether active page `index` has freed spans not yet sealed into a GPU completion fence.
    #[doc(hidden)]
    pub fn page_has_unsealed_frees(&self, index: usize) -> bool {
        self.pages
            .get(index)
            .is_some_and(|p| p.is_active() && p.shelves.has_unsealed_frees())
    }

    /// Seals all unsealed frees on page `index` under a single monotonic serial so the caller can
    /// attach a GPU completion fence covering every prior submission that could sample those spans.
    #[doc(hidden)]
    pub fn seal_page_free_serial(&mut self, index: usize) -> Option<u64> {
        let page = self.pages.get_mut(index)?;
        if !page.is_active() {
            return None;
        }
        page.shelves.seal_free_serial()
    }

    /// Advances the proven-completed GPU retirement serial on page `index` once its fence signals.
    #[doc(hidden)]
    pub fn advance_page_retired_serial(&mut self, index: usize, completed: u64) {
        if let Some(page) = self.pages.get_mut(index) {
            page.shelves.advance_retired_serial(completed);
        }
    }

    /// Retires every prior free on page `index` after replacing or rotating in a fresh/idle GPU
    /// texture (`uses == 0`).
    #[doc(hidden)]
    pub fn retire_all_page_frees(&mut self, index: usize) {
        if let Some(page) = self.pages.get_mut(index) {
            page.shelves.retire_all_frees();
        }
    }

    /// Whether active page `index` still needs a follow-up GPU upload on the next frame (either a
    /// missing `with_gpu_only(true)` reload retry or non-visible shelf writes deferred by the
    /// per-frame upload budget).
    #[doc(hidden)]
    pub fn page_needs_upload_retry(&self, index: usize) -> bool {
        self.pages
            .get(index)
            .is_some_and(|p| p.is_active() && (p.needs_upload_retry() || !p.pending.is_empty()))
    }

    /// Whether active page `index` is eligible for budgeted incremental shelf uploads.
    #[doc(hidden)]
    pub fn page_can_budget_incremental(&self, index: usize) -> bool {
        self.pages.get(index).is_some_and(|p| {
            p.is_active()
                && p.is_shelf()
                && p.data().is_empty()
                && !p.full_upload
                && !p.resized
                && !p.pending.is_empty()
        })
    }

    /// Plans which pending writes on GPU-backed shelf page `index` should upload this frame under
    /// `(budget_remaining, deferred_uploaded_any)`, returning a per-write `(upload, is_urgent)`
    /// decision list.
    ///
    /// - Visible (`touched` or `shown`) slots and mid-frame resized rects held in
    ///   `deferred_this_frame` are ALWAYS marked urgent and uploaded immediately.
    /// - Non-visible writes consume `budget_remaining`, with a dedicated forward-progress slot
    ///   (`!deferred_uploaded_any`) independent of visible uploads so recurring visible traffic can
    ///   never starve deferred work.
    fn plan_budgeted_pending(
        &self,
        index: usize,
        mut budget_remaining: usize,
        mut deferred_uploaded_any: bool,
    ) -> Vec<(bool, bool)> {
        let page = &self.pages[index];
        let mid_frame = page.touched
            || !self.touched_slots.is_empty()
            || !self.deferred_this_frame.is_empty();
        let active_slots = if mid_frame { &self.touched_slots } else { &self.shown_slots };
        let active_deferred = if mid_frame { &self.deferred_this_frame } else { &self.deferred_prev_frame };
        let mut visible_rects: Vec<[u32; 4]> = Vec::new();
        for &key in active_slots {
            if let Some(slot) = self.slots.get(&key)
                && slot.page == index
                && if mid_frame { slot.exposure.is_touched() } else { slot.exposure.is_shown() }
            {
                let rect = [slot.x, slot.y, slot.w, slot.h];
                if !visible_rects.contains(&rect) {
                    visible_rects.push(rect);
                }
            }
        }
        let mut plan = vec![(false, false); page.pending.len()];
        // Pass 1: all urgent writes (visible or mid-frame resized rects retained for this frame's
        // first draw) upload immediately and debit the frame budget without consuming the
        // dedicated deferred forward-progress slot.
        for (i, p) in page.pending.iter().enumerate() {
            let slot_rect = [p.slot_x, p.slot_y, p.slot_w, p.slot_h];
            let urgent = visible_rects.contains(&slot_rect)
                || active_deferred
                    .iter()
                    .any(|&(dp, dx, dy, dw)| dp == index && p.same_slot(dx, dy, dw));
            if urgent {
                plan[i] = (true, true);
                budget_remaining = budget_remaining.saturating_sub(p.byte_len());
            }
        }
        // Pass 2: budget non-urgent writes while preserving per-slot order and guaranteeing
        // forward progress on at least one deferred write per frame.
        let mut deferred_slots: Vec<(u32, u32, u32)> = Vec::new();
        for (i, p) in page.pending.iter().enumerate() {
            if plan[i].1 {
                continue;
            }
            let slot_already_deferred = deferred_slots
                .iter()
                .any(|&(dx, dy, dw)| p.same_slot(dx, dy, dw));
            let write_bytes = p.byte_len();
            if !slot_already_deferred && (write_bytes <= budget_remaining || !deferred_uploaded_any)
            {
                plan[i] = (true, false);
                budget_remaining = budget_remaining.saturating_sub(write_bytes);
                deferred_uploaded_any = true;
            } else {
                deferred_slots.push((p.slot_x, p.slot_y, p.slot_w));
            }
        }
        plan
    }

    /// Peeks the atlas-texel rectangles of pending writes on GPU-backed page `index` that will
    /// actually upload this frame under `(budget_remaining, deferred_uploaded_any)`, returning
    /// `false` when a full-page upload is required.
    #[doc(hidden)]
    pub fn peek_budgeted_pending_write_rects(
        &self,
        index: usize,
        budget_remaining: usize,
        deferred_uploaded_any: bool,
        out: &mut Vec<[u32; 4]>,
    ) -> bool {
        out.clear();
        let Some(p) = self.pages.get(index) else { return false };
        if !p.is_active() || !p.data().is_empty() || p.full_upload || p.resized {
            return false;
        }
        if !p.is_shelf() {
            for w in &p.pending {
                out.push([w.x, w.y, w.w, w.h]);
            }
            return !out.is_empty();
        }
        if p.pending.is_empty() {
            return false;
        }
        let total = p
            .pending
            .iter()
            .fold(0usize, |acc, w| acc.saturating_add(w.byte_len()));
        if total <= budget_remaining {
            for w in &p.pending {
                out.push([w.x, w.y, w.w, w.h]);
            }
            return true;
        }
        let plan = self.plan_budgeted_pending(index, budget_remaining, deferred_uploaded_any);
        for (w, &(will_upload, _)) in p.pending.iter().zip(&plan) {
            if will_upload {
                out.push([w.x, w.y, w.w, w.h]);
            }
        }
        true
    }

    /// Like [`Self::drain_page_uploads`], but applies a per-frame byte budget to non-visible
    /// incremental pending shelf writes.
    ///
    /// - Visible (`touched` or `shown`) and mid-frame resized (`deferred_this_frame`) writes
    ///   always upload immediately (zero blank flicker).
    /// - CPU-backed, full-page, or `force_full` uploads always drain completely.
    /// - Non-visible incremental pending writes respect `budget_remaining`, while always
    ///   uploading at least one deferred write when `*deferred_uploaded_any == false` so recurring
    ///   visible uploads or oversized tiles never starve deferred work.
    /// - Returns `true` when excess non-visible writes were deferred to the next frame.
    #[doc(hidden)]
    pub fn drain_page_uploads_budgeted(
        &mut self,
        index: usize,
        force_full: bool,
        budget_remaining: &mut usize,
        deferred_uploaded_any: &mut bool,
        mut upload: impl FnMut(u32, u32, u32, u32, &[u8]),
    ) -> bool {
        if force_full || !self.page_can_budget_incremental(index) {
            self.drain_page_uploads(index, force_full, |x, y, w, h, bytes| {
                *budget_remaining = budget_remaining.saturating_sub(bytes.len());
                upload(x, y, w, h, bytes);
            });
            return false;
        }

        let (page_w, page_h, total_bytes) = {
            let page = &self.pages[index];
            let total = page
                .pending
                .iter()
                .fold(0usize, |acc, p| acc.saturating_add(p.byte_len()));
            (page.width, page.height, total)
        };
        if total_bytes <= *budget_remaining {
            self.drain_page_uploads(index, false, |x, y, w, h, bytes| {
                *budget_remaining = budget_remaining.saturating_sub(bytes.len());
                upload(x, y, w, h, bytes);
            });
            return false;
        }

        let plan = self.plan_budgeted_pending(index, *budget_remaining, *deferred_uploaded_any);
        let pending = std::mem::take(&mut self.pages[index].pending);
        let mut decoded_releases: Vec<(
            std::sync::Arc<crate::GpuOnlyImage>,
            std::sync::Arc<crate::Decoded>,
        )> = Vec::new();
        let mut pixel_releases: Vec<std::sync::Arc<crate::pixels::GpuOnlyRgbaBytes>> = Vec::new();
        let mut deferred: Vec<crate::shelf::PendingWrite> = Vec::new();

        for (p, (will_upload, is_urgent)) in pending.into_iter().zip(plan) {
            if !will_upload {
                deferred.push(p);
                continue;
            }
            if p.x + p.w <= page_w
                && p.y + p.h <= page_h
                && let Some(bytes) = p.data.slice(p.level, p.frame, p.w, p.h)
            {
                upload(p.x, p.y, p.w, p.h, bytes);
                *budget_remaining = budget_remaining.saturating_sub(bytes.len());
                if !is_urgent {
                    *deferred_uploaded_any = true;
                }
                match &p.data {
                    crate::shelf::PendingData::Frame(FrameData::GpuOnly {
                        handle,
                        decoded: Some(decoded),
                    }) => {
                        decoded_releases.push((
                            std::sync::Arc::clone(handle),
                            std::sync::Arc::clone(decoded),
                        ));
                    }
                    crate::shelf::PendingData::Frame(FrameData::RgbaGpuOnly {
                        bytes: Some(rgba),
                        ..
                    }) => {
                        pixel_releases.push(std::sync::Arc::clone(rgba));
                    }
                    _ => {}
                }
            }
        }

        let any_deferred = !deferred.is_empty();
        {
            let page = &mut self.pages[index];
            page.pending_adopt = false;
            page.dirty = None;
            page.dirty_rects.clear();
            page.dirty_overflow = false;
            if any_deferred {
                for p in &deferred {
                    page.record_dirty_rect(
                        [p.x, p.y, p.w, p.h],
                        [p.slot_x, p.slot_y, p.slot_w, p.slot_h],
                    );
                    page.mark_dirty_rows(p.y, p.y + p.h);
                }
                page.pending = deferred;
            } else {
                page.gpu_uploaded = true;
            }
        }
        if any_deferred {
            self.mark_page_dirty(index);
        }
        for (handle, decoded) in decoded_releases {
            handle.release_cpu(&decoded);
        }
        for rgba in pixel_releases {
            if let Some(inner) = rgba.release()
                && let Some(slot) = self.slots.get_mut(&(inner.source_id, 0))
            {
                slot.gpu_only_reloadable = slot.static_rgba && slot.generation != 0 && inner.is_gpu_only_reloadable();
            }
        }
        self.sync_gauge();
        any_deferred
    }
}

#[cfg(test)]
#[path = "dirty_tests.rs"]
mod tests;
