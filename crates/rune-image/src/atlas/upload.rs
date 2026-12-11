//! Backing-mode switching, dirty-rect upload draining, and CPU page readback for [`ImageAtlas`].

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{Backing, Held, ImageAtlas, ImagePage};
use crate::animated::clock::AnimClock;
use crate::pixels::FrameData;
use crate::slots::Slot;
use crate::{Decoded, GpuOnlyImage};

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
    /// Only these bounded atlas-texel rectangles were updated in place since the last upload.
    Rects(Vec<DirtyAtlasRect>),
    /// At least one page requires a full-page upload or overflowed the dirty-rect bound.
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

impl Held {
    /// Advances this token's recorded generation after an in-place same-slot level-0 refresh so
    /// subsequent `PaintKeep` passes continue to hit cleanly.
    #[doc(hidden)]
    pub fn refresh_generation(&mut self, id: u64, generation: u64) {
        if self.id == id && self.level == 0 {
            self.generation = generation;
        }
    }
}

enum LiveSlotResult {
    None,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    StreamFallbackFrame(usize),
    GpuOnlyUploaded(Arc<GpuOnlyImage>, Arc<Decoded>, u64),
    GpuOnlyMissing(Arc<GpuOnlyImage>),
}

enum UploadLiveOutcome {
    Ok,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    StreamFallbackChanged,
    GpuOnlyUploaded(Arc<GpuOnlyImage>, Arc<Decoded>),
    GpuOnlyReloadNeeded,
}

/// Animation playback clock anchor and optional handle to trim a streamed decoder when evicted.
pub(super) struct AnimTrack {
    pub(super) start: f64,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub(super) stream: Option<(u64, std::sync::Weak<crate::animated::StreamMotion>)>,
}

impl AnimTrack {
    pub(super) fn new(start: f64, _motion: &crate::animated::Motion) -> Self {
        Self {
            start,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            stream: _motion.stream_id().zip(_motion.stream_weak()),
        }
    }

    pub(super) fn trim(&self) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if let Some((_, stream)) = &self.stream
            && let Some(stream) = stream.upgrade()
        {
            stream.trim();
        }
    }
}

impl Default for ImageAtlas {
    fn default() -> Self {
        Self {
            pages: Vec::new(),
            slots: crate::slots::Slots::default(),
            starts: HashMap::new(),
            anim_clock: AnimClock::default(),
            frame: 0,
            deferred_this_frame: Vec::new(),
            deferred_prev_frame: Vec::new(),
            backing: Backing::default(),
            layout_gen: 0,
            gauge: procwatch::Lease::empty(&crate::IMAGE_CACHES_GAUGE),
            #[cfg(debug_assertions)]
            copies: 0,
            #[cfg(test)]
            last_lock_hold: std::time::Duration::ZERO,
            #[cfg(test)]
            frame_locks: 0,
        }
    }
}

impl Drop for ImageAtlas {
    fn drop(&mut self) {
        for (_, track) in self.starts.drain() {
            track.trim();
        }
    }
}

impl ImageAtlas {
    /// Retained CPU heap bytes across atlas pages, slot/animation tables, and deferred lists
    /// (excluding `Arc`-shared `Decoded` pixel buffers tracked directly by `MipChain`).
    pub(crate) fn heap_bytes(&self) -> usize {
        let pages_vec = self.pages.capacity().saturating_mul(std::mem::size_of::<ImagePage>());
        let pages_inner: usize = self.pages.iter().map(ImagePage::heap_bytes).sum();
        let starts = self
            .starts
            .capacity()
            .saturating_mul(std::mem::size_of::<(u64, AnimTrack)>() + 1);
        let deferred = (self.deferred_this_frame.capacity() + self.deferred_prev_frame.capacity())
            .saturating_mul(std::mem::size_of::<(usize, u32, u32, u32)>());
        pages_vec
            .saturating_add(pages_inner)
            .saturating_add(self.slots.heap_bytes())
            .saturating_add(starts)
            .saturating_add(deferred)
    }

    /// Syncs `rune.image.caches` with [`Self::heap_bytes`].
    #[inline]
    pub(super) fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.gauge.set(self.heap_bytes());
        }
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    #[inline]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }

    /// Current page-backing mode (`Backing::Cpu` or `Backing::Gpu`).
    pub fn backing(&self) -> Backing {
        self.backing
    }

    /// Switches how the atlas stages pixel data. `Backing::Gpu` drops all retained
    /// `ImagePage::data` buffers immediately and uploads future dirty rectangles directly from
    /// `Pixels`. `Backing::Cpu` materializes `ImagePage::data` for active pages so the CPU
    /// painter can borrow them directly.
    pub fn set_backing(&mut self, backing: Backing) {
        self.backing = backing;
        match backing {
            Backing::Gpu => {
                let mut to_release: Vec<(Arc<GpuOnlyImage>, Arc<Decoded>)> = Vec::new();
                for page in &mut self.pages {
                    if !page.data().is_empty() {
                        if page.dirty.is_some() {
                            page.full_upload = true;
                            page.gpu_uploaded = false;
                            page.deferred_gpu_only_releases.clear();
                        }
                        page.drop_cpu_data();
                    }
                    let deferred = std::mem::take(&mut page.deferred_gpu_only_releases);
                    if page.is_active()
                        && page.gpu_uploaded
                        && page.dirty.is_none()
                        && page.pending.is_empty()
                    {
                        for (handle, weak) in deferred {
                            if let Some(decoded) = weak.upgrade() {
                                to_release.push((handle, decoded));
                            }
                        }
                    }
                }
                for (handle, decoded) in to_release {
                    handle.release_cpu(&decoded);
                }
            }
            Backing::Cpu => {
                for index in 0..self.pages.len() {
                    if self.pages[index].is_active() && self.pages[index].data().is_empty() {
                        let buf = self.read_page_rgba(index);
                        *self.pages[index].data_mut() = buf;
                        self.request_reload_missing_gpu_only_slots(index);
                    }
                }
            }
        }
        self.sync_gauge();
    }

    /// Releases all retained `ImagePage::data` CPU buffers and switches to `Backing::Gpu`.
    pub fn release_cpu_pages(&mut self) {
        self.set_backing(Backing::Gpu);
    }

    /// Total CPU heap bytes currently retained in `ImagePage::data` buffers across all pages.
    pub fn cpu_bytes(&self) -> usize {
        self.pages.iter().map(ImagePage::cpu_bytes).sum()
    }

    /// Summarizes dirty image atlas writes pending upload for partial-damage planning.
    #[doc(hidden)]
    pub fn dirty_images(&self) -> DirtyImages {
        let mut rects: Option<Vec<DirtyAtlasRect>> = None;
        for (page_idx, page) in self.pages.iter().enumerate() {
            if page.dirty.is_none() {
                continue;
            }
            if !page.is_active() || page.full_upload || page.resized || page.dirty_overflow || page.dirty_rects.is_empty() {
                return DirtyImages::Whole;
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
    pub fn try_refresh_shown_in_place(&mut self) -> Option<Vec<(u64, u64)>> {
        if !self.deferred_this_frame.is_empty() || !self.deferred_prev_frame.is_empty() {
            return None;
        }
        let limit = super::max_side();
        let mut pending: Vec<(crate::slots::SlotKey, u64, FrameData, Option<Vec<[u32; 4]>>)> = Vec::new();
        for (&key @ (id, level), slot) in self.slots.iter() {
            if !slot.shown {
                continue;
            }
            if slot.frame != 0
                || slot.relocate
                || slot.w == 0
                || slot.h == 0
                || slot.w > limit
                || slot.h > limit
                || self.starts.contains_key(&id)
                || !self.pages.get(slot.page).is_some_and(ImagePage::is_active)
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
                    FrameData::Rgba(_, g) | FrameData::SharedRgba(_, g) if *g == slot.gamut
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
            } else if let Some(rects) = dirty_rects {
                let Some(bytes) = data.slice(0, 0, sw, sh) else { continue };
                for r in rects {
                    let [rx, ry, rw, rh] = r;
                    let patch = crate::pixels::extract_subrect(bytes, sw, r);
                    page.queue_pending(crate::shelf::PendingWrite {
                        x: sx + rx, y: sy + ry, w: rw, h: rh,
                        slot_x: sx, slot_y: sy, slot_w: sw, slot_h: sh,
                        level: 0, frame: 0, data: crate::shelf::PendingData::Patch(patch),
                    });
                    page.mark_dirty_rows(sy + ry, sy + ry + rh);
                }
            } else {
                page.queue_pending(crate::shelf::PendingWrite {
                    x: sx, y: sy, w: sw, h: sh,
                    slot_x: sx, slot_y: sy, slot_w: sw, slot_h: sh,
                    level: 0, frame: 0, data: crate::shelf::PendingData::Frame(data),
                });
                page.mark_dirty_rows(sy, sy + sh);
            }
            slot.generation = generation;
            slot.last_frame = self.frame;
            #[cfg(debug_assertions)]
            {
                self.copies += 1;
            }
            updated.push((id, generation));
        }
        if !updated.is_empty() {
            self.sync_gauge();
        }
        Some(updated)
    }

    /// Whether active page `index` grew since the last GPU upload while its previously uploaded
    /// rows remain intact (no pending full invalidation and no retained CPU shadow bypass) so a
    /// taller replacement texture can copy `0..old_height` GPU-to-GPU and upload only incremental
    /// pending writes.
    ///
    /// Requiring `p.resized` ensures a second renderer sharing the atlas after another renderer
    /// already drained the growth uploads (`resized == false`) falls back to `force_full = true`.
    #[doc(hidden)]
    pub fn can_copy_rows_on_grow(&self, index: usize) -> bool {
        self.pages
            .get(index)
            .is_some_and(|p| p.is_active() && p.data().is_empty() && !p.full_upload && p.resized)
    }

    /// Flags high-`y` live slots on sparse shelf pages (`height >= IMAGE_PAGE_START_ROWS * 2`,
    /// live slot area `< 25%` of `used_rows * width`) whose bottom exceeds `target_packed_rows`
    /// with `relocate = true` only when the slot actually fits in a lower band below
    /// `(height / 2).min(slot.y)`, so the next frame packs them down without stranding slots when
    /// band 0 is full or re-flagging unmovable slots every trim cycle.
    pub(super) fn flag_sparse_high_slots(&mut self, deferred: &[bool]) {
        const MIN_SPARSE_HEIGHT: u32 = super::IMAGE_PAGE_START_ROWS * 2;
        let held = |i: usize| deferred.get(i).copied().unwrap_or(false);
        let any_candidate = self.pages.iter().enumerate().any(|(i, page)| {
            i < super::IMAGE_ATLAS_MAX_PAGES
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
            if i >= super::IMAGE_ATLAS_MAX_PAGES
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

    fn record_deferred_gpu_only_releases(&mut self, page_index: usize, (y0, y1): (u32, u32)) {
        let mut uploaded = Vec::new();
        for slot in self.slots.values() {
            if slot.page != page_index || slot.y >= y1 || slot.y.saturating_add(slot.h) <= y0 {
                continue;
            }
            let Some(inner) = slot.live.upgrade() else { continue };
            let pair = {
                let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                match &frame.data {
                    FrameData::GpuOnly { handle, decoded: Some(decoded) } => {
                        Some((Arc::clone(handle), Arc::downgrade(decoded)))
                    }
                    _ => None,
                }
            };
            if let Some(pair) = pair {
                uploaded.push(pair);
            }
        }
        if !uploaded.is_empty()
            && let Some(page) = self.pages.get_mut(page_index)
        {
            page.deferred_gpu_only_releases.extend(uploaded);
        }
    }

    fn request_reload_missing_gpu_only_slots(&mut self, page_index: usize) {
        for slot in self.slots.values_mut() {
            if slot.page != page_index {
                continue;
            }
            let Some(inner) = slot.live.upgrade() else { continue };
            let missing = {
                let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                match &frame.data {
                    FrameData::GpuOnly { handle, decoded: None } => Some(Arc::clone(handle)),
                    _ => None,
                }
            };
            if let Some(handle) = missing {
                slot.generation = 0;
                handle.request_reload();
            }
        }
    }

    /// Clears pending upload state on an inactive or oversized page.
    pub fn clear_page_uploads(&mut self, index: usize) {
        if let Some(page) = self.pages.get_mut(index) {
            page.dirty = None;
            page.full_upload = false;
            page.resized = false;
            page.gpu_uploaded = false;
            page.deferred_gpu_only_releases.clear();
            page.pending.clear();
            page.dirty_rects.clear();
            page.dirty_overflow = false;
        }
        self.sync_gauge();
    }

    /// Calls `upload(x, y, width, height, rgba_bytes)` for every rectangle on active page `index`
    /// that needs to reach the GPU texture, then clears that page's pending/dirty upload state.
    /// When `force_full` is true (new/resized texture, wake from hide, or device loss) or the page
    /// was invalidated, uploads every live slot directly from `Pixels` (plus any in-frame pending
    /// snapshots) without needing a retained `ImagePage::data` buffer.
    pub fn drain_page_uploads(
        &mut self,
        index: usize,
        force_full: bool,
        mut upload: impl FnMut(u32, u32, u32, u32, &[u8]),
    ) {
        let Some(page) = self.pages.get_mut(index) else { return };
        if !page.is_active() {
            page.dirty = None;
            page.full_upload = false;
            page.resized = false;
            page.gpu_uploaded = false;
            page.deferred_gpu_only_releases.clear();
            page.pending.clear();
            page.dirty_rects.clear();
            page.dirty_overflow = false;
            self.sync_gauge();
            return;
        }
        let (page_w, page_h) = (page.width, page.height);
        if !page.data().is_empty() {
            let rows = if force_full || page.full_upload || page.resized {
                page.dirty = None;
                Some((0, page_h))
            } else {
                page.dirty.take()
            };
            page.full_upload = false;
            page.resized = false;
            page.pending.clear();
            page.dirty_rects.clear();
            page.dirty_overflow = false;
            let mut uploaded_band = None;
            if let Some((y0, y1)) = rows {
                let row_bytes = page_w as usize * 4;
                let max_y = (page.data().len() / row_bytes.max(1)) as u32;
                let y1 = y1.min(page_h).min(max_y);
                if y1 > y0 {
                    upload(0, y0, page_w, y1 - y0, &page.data()[(y0 as usize * row_bytes)..(y1 as usize * row_bytes)]);
                    page.gpu_uploaded = true;
                    uploaded_band = Some((y0, y1));
                }
            }
            if let Some(band) = uploaded_band {
                self.record_deferred_gpu_only_releases(index, band);
            }
            self.sync_gauge();
            return;
        }
        let need_full = force_full || page.full_upload || (page.dirty.is_some() && page.pending.is_empty());
        let pending = std::mem::take(&mut page.pending);
        page.full_upload = false;
        page.resized = false;
        page.dirty = None;
        page.dirty_rects.clear();
        page.dirty_overflow = false;
        #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(unused_mut))]
        let mut fallback_changed = false;
        let mut to_release: Vec<(Arc<GpuOnlyImage>, Arc<Decoded>)> = Vec::new();
        let mut had_missing_gpu_only = false;
        if need_full {
            for (&(_, level), slot) in self.slots.iter_mut() {
                if slot.page != index || slot.x + slot.w > page_w || slot.y + slot.h > page_h {
                    continue;
                }
                if pending.iter().any(|p| p.is_full_slot(slot.x, slot.y, slot.w, slot.h)) {
                    continue;
                }
                let (sx, sy, sw, sh) = (slot.x, slot.y, slot.w, slot.h);
                match Self::upload_live_slot(slot, level, |bytes| upload(sx, sy, sw, sh, bytes)) {
                    UploadLiveOutcome::Ok => {}
                    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                    UploadLiveOutcome::StreamFallbackChanged => {
                        fallback_changed = true;
                    }
                    UploadLiveOutcome::GpuOnlyUploaded(handle, decoded) => {
                        to_release.push((handle, decoded));
                    }
                    UploadLiveOutcome::GpuOnlyReloadNeeded => {
                        had_missing_gpu_only = true;
                    }
                }
            }
        }
        for p in &pending {
            if need_full
                && p.data.is_patch()
                && !pending.iter().any(|q| !q.data.is_patch() && q.same_slot(p.slot_x, p.slot_y, p.slot_w))
            {
                continue;
            }
            if p.x + p.w <= page_w && p.y + p.h <= page_h
                && let Some(bytes) = p.data.slice(p.level, p.frame, p.w, p.h)
            {
                upload(p.x, p.y, p.w, p.h, bytes);
                if let crate::shelf::PendingData::Frame(FrameData::GpuOnly { handle, decoded: Some(decoded) }) = &p.data {
                    to_release.push((Arc::clone(handle), Arc::clone(decoded)));
                }
            }
        }
        if had_missing_gpu_only {
            self.pages[index].gpu_uploaded = false;
        } else if need_full || !pending.is_empty() {
            self.pages[index].gpu_uploaded = true;
        }
        drop(pending);
        if fallback_changed && let Some(page) = self.pages.get_mut(index) {
            page.bump_content_gen();
        }
        for (handle, decoded) in to_release {
            handle.release_cpu(&decoded);
        }
        self.sync_gauge();
    }

    /// Reconstructs a full tightly packed RGBA8 buffer (`width * height * 4` bytes) for active
    /// page `index` from its live slots and pending writes, for CPU painting after `data` was
    /// released on GPU upload. Any `with_gpu_only(true)` slot whose CPU pixels were already
    /// released triggers an async re-decode so a subsequent CPU read gets real pixels.
    pub fn read_page_rgba(&self, index: usize) -> Vec<u8> {
        let Some(page) = self.pages.get(index) else { return Vec::new() };
        if !page.is_active() { return Vec::new(); }
        if !page.data().is_empty() { return page.data().to_vec(); }
        let mut out = vec![0u8; page.pixel_bytes()];
        let stride = page.width as usize * 4;
        let blit = |out: &mut [u8], x: u32, y: u32, w: u32, h: u32, bytes: &[u8]| {
            let row_bytes = w as usize * 4;
            for line in 0..h as usize {
                let dst = (y as usize + line) * stride + x as usize * 4;
                let src = line * row_bytes;
                out[dst..dst + row_bytes].copy_from_slice(&bytes[src..src + row_bytes]);
            }
        };
        for (&(_, level), slot) in self.slots.iter() {
            if slot.page != index || slot.x + slot.w > page.width || slot.y + slot.h > page.height {
                continue;
            }
            if page.pending.iter().any(|p| p.is_full_slot(slot.x, slot.y, slot.w, slot.h)) {
                continue;
            }
            self.with_live_slot_bytes(slot, level, |bytes| blit(&mut out, slot.x, slot.y, slot.w, slot.h, bytes));
        }
        for p in &page.pending {
            if p.data.is_patch()
                && !page.pending.iter().any(|q| !q.data.is_patch() && q.same_slot(p.slot_x, p.slot_y, p.slot_w))
            {
                continue;
            }
            if p.x + p.w <= page.width && p.y + p.h <= page.height
                && let Some(bytes) = p.data.slice(p.level, p.frame, p.w, p.h)
            {
                blit(&mut out, p.x, p.y, p.w, p.h, bytes);
            }
        }
        out
    }

    fn with_live_slot_bytes(&self, slot: &Slot, level: usize, f: impl FnOnce(&[u8])) {
        if let LiveSlotResult::GpuOnlyMissing(handle) = Self::read_live_slot(slot, level, false, f) {
            handle.request_reload();
        }
    }

    fn upload_live_slot(slot: &mut Slot, level: usize, f: impl FnOnce(&[u8])) -> UploadLiveOutcome {
        match Self::read_live_slot(slot, level, true, f) {
            LiveSlotResult::None => UploadLiveOutcome::Ok,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            LiveSlotResult::StreamFallbackFrame(actual_frame) => {
                let changed = slot.frame != actual_frame;
                slot.frame = actual_frame;
                if changed {
                    UploadLiveOutcome::StreamFallbackChanged
                } else {
                    UploadLiveOutcome::Ok
                }
            }
            LiveSlotResult::GpuOnlyUploaded(handle, decoded, frame_gen) => {
                if slot.generation == 0 {
                    slot.generation = frame_gen;
                }
                UploadLiveOutcome::GpuOnlyUploaded(handle, decoded)
            }
            LiveSlotResult::GpuOnlyMissing(handle) => {
                slot.generation = 0;
                handle.request_reload();
                UploadLiveOutcome::GpuOnlyReloadNeeded
            }
        }
    }

    /// Calls `f` with the bytes for `slot` at mip `level`. For streamed animations whose
    /// previously uploaded frame was trimmed or superseded, falls back to the currently held
    /// streamed frame (or frame 0), notifies the stream's live source when `notify_fallback` is
    /// set, and reports the actual frame so the caller keeps `slot.frame` accurate. For
    /// `with_gpu_only(true)` stills, reports whether CPU pixels were uploaded (and may now be
    /// released) or were already released (and must trigger an async re-decode).
    fn read_live_slot(
        slot: &Slot,
        level: usize,
        #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(unused_variables))]
        notify_fallback: bool,
        f: impl FnOnce(&[u8]),
    ) -> LiveSlotResult {
        let Some(inner) = slot.live.upgrade() else { return LiveSlotResult::None };
        let (frame_w, frame_h, frame_gen, data) = {
            let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            (frame.width, frame.height, frame.generation, frame.data.clone())
        };
        let Some(need) = (slot.w as usize).checked_mul(slot.h as usize).and_then(|n| n.checked_mul(4)) else {
            return LiveSlotResult::None;
        };
        fn check_mip_entry(mip: Option<&crate::Mip>, w: u32, h: u32, need: usize) -> Option<&[u8]> {
            let mip = mip?;
            (mip.width == w && mip.height == h && mip.pixels.len() == need)
                .then_some(mip.pixels.as_ref())
        }
        match &data {
            FrameData::Empty => LiveSlotResult::None,
            FrameData::Rgba(rgba, _) => {
                if frame_w == slot.w && frame_h == slot.h && rgba.len() == need {
                    f(rgba.as_slice());
                }
                LiveSlotResult::None
            }
            FrameData::SharedRgba(rgba, _) => {
                if frame_w == slot.w && frame_h == slot.h && rgba.len() == need {
                    f(rgba.as_ref());
                }
                LiveSlotResult::None
            }
            FrameData::GpuOnly { handle, decoded } => match decoded {
                Some(decoded) => {
                    if slot.frame == 0
                        && let Some(bytes) = check_mip_entry(decoded.mips.get(level), slot.w, slot.h, need)
                    {
                        f(bytes);
                        LiveSlotResult::GpuOnlyUploaded(Arc::clone(handle), Arc::clone(decoded), frame_gen)
                    } else {
                        LiveSlotResult::None
                    }
                }
                None => LiveSlotResult::GpuOnlyMissing(Arc::clone(handle)),
            },
            FrameData::Mips(decoded) => match &decoded.motion {
                None => {
                    if slot.frame == 0 && let Some(bytes) = check_mip_entry(decoded.mips.get(level), slot.w, slot.h, need) {
                        f(bytes);
                    }
                    LiveSlotResult::None
                }
                Some(motion) => {
                    let Some(reconstructed) = motion.reconstruct_frame(&decoded.mips, slot.frame) else {
                        return LiveSlotResult::None;
                    };
                    match reconstructed {
                        crate::animated::ReconstructedFrame::Borrowed(chain) => {
                            if let Some(bytes) = check_mip_entry(chain.get(level), slot.w, slot.h, need) { f(bytes); }
                            LiveSlotResult::None
                        }
                        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                        crate::animated::ReconstructedFrame::StreamExact(mips) => {
                            if let Some(bytes) = check_mip_entry(mips.get(level), slot.w, slot.h, need) { f(bytes); }
                            LiveSlotResult::None
                        }
                        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                        crate::animated::ReconstructedFrame::StreamFallback { actual_frame, mips } => {
                            let mip = match &mips {
                                Some(slice) => slice.get(level),
                                None => decoded.mips.get(level),
                            };
                            if let Some(bytes) = check_mip_entry(mip, slot.w, slot.h, need) {
                                f(bytes);
                            }
                            if notify_fallback {
                                motion.notify_stream();
                            }
                            LiveSlotResult::StreamFallbackFrame(actual_frame)
                        }
                    }
                }
            },
        }
    }

    /// Marks every row for upload (a new texture or lost device).
    pub fn invalidate(&mut self) {
        for page in &mut self.pages {
            if page.is_active() {
                page.full_upload = true;
                page.resized = false;
                page.gpu_uploaded = false;
                page.deferred_gpu_only_releases.clear();
                page.dirty = Some((0, page.height));
                page.dirty_rects.clear();
                page.dirty_overflow = false;
                page.bump_content_gen();
            }
        }
    }
}
