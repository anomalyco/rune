//! Dirty atlas-rectangle summarization and in-place static-RGBA slot refresh for [`ImageAtlas`].

use std::sync::atomic::Ordering;

use rune_core::FxHashSet;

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

/// Cache key validating a [`BudgetPlanScratch`] plan between `peek_budgeted_pending_write_rects`
/// and `drain_page_uploads_budgeted` without reading `Slots::probes`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct BudgetPlanKey {
    page_index: usize,
    page_id: u64,
    page_content_gen: u64,
    pending_len: usize,
    page_live_slots: usize,
    page_touched: bool,
    frame: u64,
    dirty_epoch: u64,
    full_sync_epoch: u64,
    next_upload_rev: u64,
    layout_gen: u64,
    slots_len: usize,
    touched_len: usize,
    shown_len: usize,
    deferred_this_len: usize,
    deferred_prev_len: usize,
    budget_remaining: usize,
    deferred_uploaded_any: bool,
}

/// Reusable O(1)-lookup scratch buffers and single-frame plan cache for budgeted shelf uploads.
#[derive(Default)]
pub(super) struct BudgetPlanScratch {
    visible_rects: FxHashSet<[u32; 4]>,
    deferred_slots: FxHashSet<(u32, u32, u32)>,
    plan: Vec<(bool, bool)>,
    cached_key: Option<BudgetPlanKey>,
}

impl BudgetPlanScratch {
    #[inline]
    pub(super) fn invalidate(&mut self) {
        self.cached_key = None;
    }

    pub(super) fn heap_bytes(&self) -> usize {
        let visible = self
            .visible_rects
            .capacity()
            .saturating_mul(std::mem::size_of::<[u32; 4]>() + 1);
        let deferred = self
            .deferred_slots
            .capacity()
            .saturating_mul(std::mem::size_of::<(u32, u32, u32)>() + 1);
        let plan = self
            .plan
            .capacity()
            .saturating_mul(std::mem::size_of::<(bool, bool)>());
        visible.saturating_add(deferred).saturating_add(plan)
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
        if !self.deferred_this_frame.is_empty()
            || !self.deferred_prev_frame.is_empty()
            || !self.cached_pixels_current()
        {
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

    fn budget_plan_key(
        &self,
        index: usize,
        budget_remaining: usize,
        deferred_uploaded_any: bool,
    ) -> Option<BudgetPlanKey> {
        let page = &self.pages[index];
        let page_id = page.page_id();
        let page_content_gen = page.content_gen();
        if page_id == 0 || page_content_gen == 0 {
            return None;
        }
        Some(BudgetPlanKey {
            page_index: index,
            page_id,
            page_content_gen,
            pending_len: page.pending.len(),
            page_live_slots: page.live_slots,
            page_touched: page.touched,
            frame: self.frame,
            dirty_epoch: self.dirty_epoch,
            full_sync_epoch: self.full_sync_epoch,
            next_upload_rev: self.next_upload_rev,
            layout_gen: self.layout_gen,
            slots_len: self.slots.len(),
            touched_len: self.touched_slots.len(),
            shown_len: self.shown_slots.len(),
            deferred_this_len: self.deferred_this_frame.len(),
            deferred_prev_len: self.deferred_prev_frame.len(),
            budget_remaining,
            deferred_uploaded_any,
        })
    }

    /// Plans which pending writes on GPU-backed shelf page `index` should upload this frame under
    /// `(budget_remaining, deferred_uploaded_any)`, writing per-write `(upload, is_urgent)`
    /// decisions into `self.budget_scratch.plan`.
    ///
    /// - Visible (`touched` or `shown`) slots and mid-frame resized rects held in
    ///   `deferred_this_frame` are ALWAYS marked urgent and uploaded immediately.
    /// - Non-visible writes consume `budget_remaining`, with a dedicated forward-progress slot
    ///   (`!deferred_uploaded_any`) independent of visible uploads so recurring visible traffic can
    ///   never starve deferred work.
    fn compute_budgeted_pending(
        &mut self,
        index: usize,
        mut budget_remaining: usize,
        mut deferred_uploaded_any: bool,
    ) {
        let before_bytes = self.budget_scratch.heap_bytes();
        {
            let Self {
                pages,
                slots,
                touched_slots,
                shown_slots,
                deferred_this_frame,
                deferred_prev_frame,
                budget_scratch,
                ..
            } = self;
            let page = &pages[index];
            let mid_frame = page.touched
                || !touched_slots.is_empty()
                || !deferred_this_frame.is_empty();
            let active_slots =
                if mid_frame { touched_slots.as_slice() } else { shown_slots.as_slice() };
            let active_deferred = if mid_frame {
                deferred_this_frame.as_slice()
            } else {
                deferred_prev_frame.as_slice()
            };
            let BudgetPlanScratch { visible_rects, deferred_slots, plan, .. } = budget_scratch;
            visible_rects.clear();
            for &key in active_slots {
                if let Some(slot) = slots.get(&key)
                    && slot.page == index
                    && if mid_frame {
                        slot.exposure.is_touched()
                    } else {
                        slot.exposure.is_shown()
                    }
                {
                    visible_rects.insert([slot.x, slot.y, slot.w, slot.h]);
                }
            }
            deferred_slots.clear();
            for &(dp, dx, dy, dw) in active_deferred {
                if dp == index {
                    deferred_slots.insert((dx, dy, dw));
                }
            }
            plan.clear();
            plan.resize(page.pending.len(), (false, false));
            // Pass 1: all urgent writes (visible or mid-frame resized rects retained for this
            // frame's first draw) upload immediately and debit the frame budget without consuming
            // the dedicated deferred forward-progress slot.
            for (i, p) in page.pending.iter().enumerate() {
                let urgent = visible_rects.contains(&[p.slot_x, p.slot_y, p.slot_w, p.slot_h])
                    || deferred_slots.contains(&(p.slot_x, p.slot_y, p.slot_w));
                if urgent {
                    plan[i] = (true, true);
                    budget_remaining = budget_remaining.saturating_sub(p.byte_len());
                }
            }
            // Pass 2: budget non-urgent writes while preserving per-slot order and guaranteeing
            // forward progress on at least one deferred write per frame.
            deferred_slots.clear();
            for (i, p) in page.pending.iter().enumerate() {
                if plan[i].1 {
                    continue;
                }
                let slot_key = (p.slot_x, p.slot_y, p.slot_w);
                if deferred_slots.contains(&slot_key) {
                    continue;
                }
                let write_bytes = p.byte_len();
                if write_bytes <= budget_remaining || !deferred_uploaded_any {
                    plan[i] = (true, false);
                    budget_remaining = budget_remaining.saturating_sub(write_bytes);
                    deferred_uploaded_any = true;
                } else {
                    deferred_slots.insert(slot_key);
                }
            }
        }
        if self.budget_scratch.heap_bytes() != before_bytes {
            self.sync_gauge();
        }
    }

    #[cfg(test)]
    fn plan_budgeted_pending(
        &mut self,
        index: usize,
        budget_remaining: usize,
        deferred_uploaded_any: bool,
    ) -> Vec<(bool, bool)> {
        self.budget_scratch.invalidate();
        self.compute_budgeted_pending(index, budget_remaining, deferred_uploaded_any);
        self.budget_scratch.plan.clone()
    }

    /// Peeks the atlas-texel rectangles of pending writes on GPU-backed page `index` that will
    /// actually upload this frame under `(budget_remaining, deferred_uploaded_any)`, returning
    /// `false` when a full-page upload is required.
    #[doc(hidden)]
    pub fn peek_budgeted_pending_write_rects(
        &mut self,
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
        let key = self.budget_plan_key(index, budget_remaining, deferred_uploaded_any);
        if !key.is_some_and(|k| self.budget_scratch.cached_key == Some(k)) {
            let total = self.pages[index]
                .pending
                .iter()
                .fold(0usize, |acc, w| acc.saturating_add(w.byte_len()));
            if total <= budget_remaining {
                for w in &self.pages[index].pending {
                    out.push([w.x, w.y, w.w, w.h]);
                }
                return true;
            }
            self.compute_budgeted_pending(index, budget_remaining, deferred_uploaded_any);
            self.budget_scratch.cached_key = key;
        }
        for (w, &(will_upload, _)) in
            self.pages[index].pending.iter().zip(&self.budget_scratch.plan)
        {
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
    #[inline]
    pub fn drain_page_uploads_budgeted(
        &mut self,
        index: usize,
        force_full: bool,
        budget_remaining: &mut usize,
        deferred_uploaded_any: &mut bool,
        mut upload: impl FnMut(u32, u32, u32, u32, &[u8]),
    ) -> bool {
        self.drain_page_uploads_budgeted_dyn(
            index,
            force_full,
            budget_remaining,
            deferred_uploaded_any,
            &mut upload,
        )
    }

    #[inline(never)]
    fn drain_page_uploads_budgeted_dyn(
        &mut self,
        index: usize,
        force_full: bool,
        budget_remaining: &mut usize,
        deferred_uploaded_any: &mut bool,
        upload: &mut dyn FnMut(u32, u32, u32, u32, &[u8]),
    ) -> bool {
        if force_full || !self.page_can_budget_incremental(index) {
            self.drain_page_uploads(index, force_full, |x, y, w, h, bytes| {
                *budget_remaining = budget_remaining.saturating_sub(bytes.len());
                upload(x, y, w, h, bytes);
            });
            return false;
        }

        let key = self.budget_plan_key(index, *budget_remaining, *deferred_uploaded_any);
        let cache_hit = key.is_some_and(|k| self.budget_scratch.cached_key == Some(k));
        self.budget_scratch.invalidate();
        let (page_w, page_h) = {
            let page = &self.pages[index];
            (page.width, page.height)
        };
        if !cache_hit {
            let total_bytes = self.pages[index]
                .pending
                .iter()
                .fold(0usize, |acc, p| acc.saturating_add(p.byte_len()));
            if total_bytes <= *budget_remaining {
                self.drain_page_uploads(index, false, |x, y, w, h, bytes| {
                    *budget_remaining = budget_remaining.saturating_sub(bytes.len());
                    upload(x, y, w, h, bytes);
                });
                return false;
            }
            self.compute_budgeted_pending(index, *budget_remaining, *deferred_uploaded_any);
        }

        let mut pending = std::mem::take(&mut self.pages[index].pending);
        let mut decoded_releases: Vec<(
            std::sync::Arc<crate::GpuOnlyImage>,
            std::sync::Arc<crate::Decoded>,
        )> = Vec::new();
        let mut pixel_releases: Vec<std::sync::Arc<crate::pixels::GpuOnlyRgbaBytes>> = Vec::new();

        {
            let plan = &self.budget_scratch.plan;
            let mut i = 0usize;
            pending.retain(|p| {
                let (will_upload, is_urgent) = plan[i];
                i += 1;
                if !will_upload {
                    return true;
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
                false
            });
        }

        let any_deferred = !pending.is_empty();
        {
            let page = &mut self.pages[index];
            page.pending_adopt = false;
            page.dirty = None;
            page.dirty_rects.clear();
            page.dirty_overflow = false;
            if any_deferred {
                for p in &pending {
                    page.record_dirty_rect(
                        [p.x, p.y, p.w, p.h],
                        [p.slot_x, p.slot_y, p.slot_w, p.slot_h],
                    );
                    page.mark_dirty_rows(p.y, p.y + p.h);
                }
                page.pending = pending;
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
#[cfg(test)]
#[path = "dirty_budget_tests.rs"]
mod budget_tests;
