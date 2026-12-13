//! Backing-mode switching, dirty-rect upload draining, and CPU page readback for [`ImageAtlas`].

use std::collections::HashMap;
use std::sync::Arc;

use super::{Backing, Held, ImageAtlas, ImagePage};
use crate::animated::clock::AnimClock;
use crate::pixels::{FrameData, FrameInner, GpuOnlyRgbaBytes};
use crate::slots::Slot;
use crate::{Decoded, GpuOnlyImage};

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

enum CpuRelease {
    Decoded(Arc<GpuOnlyImage>, Arc<Decoded>),
    Pixels(Arc<GpuOnlyRgbaBytes>),
}

impl CpuRelease {
    fn release(self) {
        match self {
            Self::Decoded(handle, decoded) => handle.release_cpu(&decoded),
            Self::Pixels(bytes) => bytes.release(),
        }
    }
}

enum LiveSlotResult {
    None,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    StreamFallbackFrame(usize),
    GpuOnlyUploaded(Arc<GpuOnlyImage>, Arc<Decoded>, u64),
    GpuOnlyMissing(Arc<GpuOnlyImage>),
    RgbaGpuOnlyUploaded(Arc<GpuOnlyRgbaBytes>, u64),
    RgbaGpuOnlyMissing(Arc<FrameInner>),
}

enum UploadLiveOutcome {
    Ok,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    StreamFallbackChanged,
    GpuOnlyUploaded(Arc<GpuOnlyImage>, Arc<Decoded>),
    GpuOnlyReloadNeeded,
    RgbaGpuOnlyUploaded(Arc<GpuOnlyRgbaBytes>),
    RgbaGpuOnlyReloadNeeded(Arc<FrameInner>),
}

struct PageReadback {
    rgba: Vec<u8>,
    missing_slots: Vec<crate::slots::SlotKey>,
    deferred_gpu_only: Vec<([u32; 4], crate::shelf::DeferredGpuOnlyTarget)>,
    decoded_reloads: Vec<Arc<GpuOnlyImage>>,
    pixel_reloads: Vec<Arc<FrameInner>>,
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
            next_upload_rev: 0,
            deferred_this_frame: Vec::new(),
            deferred_prev_frame: Vec::new(),
            backing: Backing::default(),
            gpu_device_key: None,
            atlas_id: crate::residency::next_atlas_id(),
            layout_gen: 0,
            dirty_pages: Vec::new(),
            dirty_whole: false,
            dirty_epoch: 0,
            full_sync_epoch: 0,
            free_pages: Vec::new(),
            has_cpu_page_data: false,
            touched_slots: Vec::new(),
            shown_slots: Vec::new(),
            touched_pages: Vec::new(),
            shown_pages: Vec::new(),
            head_slots_by_source: HashMap::new(),
            tail_slots_by_source: HashMap::new(),
            shared_tail_pages: HashMap::new(),
            residency_event_cursor: crate::residency::current_event_seq(),
            unmanaged_slots: std::collections::HashSet::new(),
            unmanaged_pages: std::collections::HashSet::new(),
            budget_pages_dirty: false,
            gauge: procwatch::Lease::empty(&crate::IMAGE_CACHES_GAUGE),
            copies: 0,
            #[cfg(test)]
            last_lock_hold: std::time::Duration::ZERO,
            #[cfg(test)]
            frame_locks: 0,
            #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
            test_gpu_epoch: crate::gpu_upload::test_scope::current_thread_epoch(),
        }
    }
}

impl Drop for ImageAtlas {
    fn drop(&mut self) {
        crate::residency::unregister_atlas(self.atlas_id, self.budget_scope(), false);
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
        if backing == Backing::Gpu && self.backing == Backing::Gpu && !self.has_cpu_page_data {
            return;
        }
        self.backing = backing;
        match backing {
            Backing::Gpu => {
                let mut to_release: Vec<CpuRelease> = Vec::new();
                let mut converted_dirty = Vec::new();
                for (idx, page) in self.pages.iter_mut().enumerate() {
                    if !page.data().is_empty() {
                        if page.dirty.is_some() {
                            page.full_upload = true;
                            page.gpu_uploaded = false;
                            page.deferred_gpu_only_releases.clear();
                            converted_dirty.push(idx);
                        }
                        page.drop_cpu_data();
                    }
                    let deferred = std::mem::take(&mut page.deferred_gpu_only_releases);
                    if page.is_active()
                        && page.gpu_uploaded
                        && page.dirty.is_none()
                        && page.pending.is_empty()
                    {
                        for entry in deferred {
                            if !entry.uploaded {
                                continue;
                            }
                            match entry.target {
                                crate::shelf::DeferredGpuOnlyTarget::Decoded { handle, decoded } => {
                                    if let Some(decoded) = decoded.upgrade() {
                                        to_release.push(CpuRelease::Decoded(handle, decoded));
                                    }
                                }
                                crate::shelf::DeferredGpuOnlyTarget::Pixels(bytes) => {
                                    if let Some(bytes) = bytes.upgrade() {
                                        to_release.push(CpuRelease::Pixels(bytes));
                                    }
                                }
                            }
                        }
                    }
                }
                self.has_cpu_page_data = false;
                for idx in converted_dirty {
                    self.mark_page_dirty(idx);
                }
                for item in to_release {
                    item.release();
                }
            }
            Backing::Cpu => {
                self.has_cpu_page_data = !self.pages.is_empty();
                for index in 0..self.pages.len() {
                    if self.pages[index].is_active() && self.pages[index].data().is_empty() {
                        if self.pages[index].is_block() {
                            if let Some(buf) = self.try_read_block_page_rgba(index) {
                                *self.pages[index].data_mut() = buf;
                            } else {
                                self.request_block_reload(index);
                            }
                        } else if self.pages[index].is_standalone_rgba() {
                            if let Some(buf) = self.try_read_standalone_page_rgba(index) {
                                *self.pages[index].data_mut() = buf;
                            } else {
                                self.request_standalone_reload(index);
                            }
                        } else {
                            let rb = self.read_page_rgba_tracked(index);
                            let had_pending = !self.pages[index].pending.is_empty();
                            let any_missing = !rb.missing_slots.is_empty();
                            {
                                let page = &mut self.pages[index];
                                *page.data_mut() = rb.rgba;
                                page.pending.clear();
                                if had_pending && page.dirty.is_none() {
                                    page.dirty = Some((0, page.height));
                                }
                                for (slot_rect, target) in rb.deferred_gpu_only {
                                    page.record_deferred_gpu_only(slot_rect, target);
                                }
                                if any_missing {
                                    page.full_upload = true;
                                    page.gpu_uploaded = false;
                                    page.dirty = Some((0, page.height));
                                }
                            }
                            for key in rb.missing_slots {
                                if let Some(slot) = self.slots.get_mut(&key) {
                                    slot.generation = 0;
                                }
                            }
                            if any_missing {
                                self.mark_page_dirty(index);
                            }
                            for handle in rb.decoded_reloads {
                                handle.request_reload();
                            }
                            Self::notify_gpu_only_reloads(rb.pixel_reloads);
                        }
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

    #[inline]
    pub(super) fn collect_gpu_only_reload(slot: &Slot, out: &mut Vec<Arc<FrameInner>>) {
        if slot.static_rgba
            && let Some(inner) = slot.live.upgrade()
            && inner.is_gpu_only_released()
        {
            out.push(inner);
        }
    }

    pub(super) fn collect_page_gpu_only_reloads(
        &mut self,
        page_index: usize,
        reset_generation: bool,
        out: &mut Vec<Arc<FrameInner>>,
    ) {
        for slot in self.slots.values_mut() {
            if slot.page == page_index
                && slot.static_rgba
                && let Some(inner) = slot.live.upgrade()
                && inner.is_gpu_only_released()
            {
                if reset_generation {
                    slot.generation = 0;
                }
                out.push(inner);
            }
        }
    }

    #[inline]
    pub(super) fn notify_gpu_only_reloads(inners: Vec<Arc<FrameInner>>) {
        for inner in inners {
            inner.request_gpu_only_reload();
        }
    }

    /// Clears pending upload state on an inactive or oversized page.
    pub fn clear_page_uploads(&mut self, index: usize) {
        if let Some(page) = self.pages.get_mut(index) {
            page.dirty = None;
            page.full_upload = false;
            page.resized = false;
            page.gpu_uploaded = false;
            page.pending_adopt = false;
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
        let budget_active = self.gpu_budget_active();
        let Some(page) = self.pages.get_mut(index) else { return };
        if !page.is_active() {
            self.clear_page_uploads(index);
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
            page.pending_adopt = false;
            page.pending.clear();
            page.dirty_rects.clear();
            page.dirty_overflow = false;
            if let Some((y0, y1)) = rows {
                let row_bytes = page_w as usize * 4;
                let max_y = (page.data().len() / row_bytes.max(1)) as u32;
                let y1 = y1.min(page_h).min(max_y);
                if y1 > y0 {
                    upload(0, y0, page_w, y1 - y0, &page.data()[(y0 as usize * row_bytes)..(y1 as usize * row_bytes)]);
                    page.gpu_uploaded = true;
                    page.mark_deferred_gpu_only_uploaded(y0, y1);
                }
            }
            self.sync_gauge();
            return;
        }
        let use_unmanaged = budget_active && !page.is_tail_page() && !page.is_standalone_image();
        let need_full = force_full || page.full_upload || (page.dirty.is_some() && page.pending.is_empty());
        let pending = std::mem::take(&mut page.pending);
        page.full_upload = false;
        page.resized = false;
        page.pending_adopt = false;
        page.dirty = None;
        page.dirty_rects.clear();
        page.dirty_overflow = false;
        #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(unused_mut))]
        let mut fallback_changed = false;
        let mut to_release: Vec<CpuRelease> = Vec::new();
        let mut reload_pixels: Vec<Arc<FrameInner>> = Vec::new();
        let mut had_missing_gpu_only = false;
        if need_full {
            let mut upload_one = |next_rev: &mut u64, slot: &mut Slot, level: usize| {
                if slot.page != index || slot.x + slot.w > page_w || slot.y + slot.h > page_h
                    || pending.iter().any(|p| p.is_full_slot(slot.x, slot.y, slot.w, slot.h))
                {
                    return;
                }
                let (sx, sy, sw, sh) = (slot.x, slot.y, slot.w, slot.h);
                match Self::upload_live_slot(next_rev, slot, level, |b| upload(sx, sy, sw, sh, b)) {
                    UploadLiveOutcome::Ok => {}
                    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                    UploadLiveOutcome::StreamFallbackChanged => fallback_changed = true,
                    UploadLiveOutcome::GpuOnlyUploaded(h, d) => to_release.push(CpuRelease::Decoded(h, d)),
                    UploadLiveOutcome::GpuOnlyReloadNeeded => had_missing_gpu_only = true,
                    UploadLiveOutcome::RgbaGpuOnlyUploaded(rgba) => to_release.push(CpuRelease::Pixels(rgba)),
                    UploadLiveOutcome::RgbaGpuOnlyReloadNeeded(inner) => {
                        had_missing_gpu_only = true;
                        reload_pixels.push(inner);
                    }
                }
            };
            if use_unmanaged {
                let keys: Vec<_> = self.unmanaged_slots.iter().copied().collect();
                for key @ (_, level) in keys {
                    if let Some(slot) = self.slots.get_mut(&key) {
                        upload_one(&mut self.next_upload_rev, slot, level);
                    }
                }
            } else {
                for (&(_, level), slot) in self.slots.iter_mut() {
                    upload_one(&mut self.next_upload_rev, slot, level);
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
                match &p.data {
                    crate::shelf::PendingData::Frame(FrameData::GpuOnly { handle, decoded: Some(decoded) }) => {
                        to_release.push(CpuRelease::Decoded(Arc::clone(handle), Arc::clone(decoded)));
                    }
                    crate::shelf::PendingData::Frame(FrameData::RgbaGpuOnly { bytes: Some(rgba), .. }) => {
                        to_release.push(CpuRelease::Pixels(Arc::clone(rgba)));
                    }
                    _ => {}
                }
            }
        }
        if had_missing_gpu_only {
            self.pages[index].gpu_uploaded = false;
            self.pages[index].full_upload = true;
        } else if need_full || !pending.is_empty() {
            self.pages[index].gpu_uploaded = true;
        }
        drop(pending);
        if fallback_changed && let Some(page) = self.pages.get_mut(index) {
            page.bump_content_gen();
        }
        for item in to_release {
            item.release();
        }
        self.sync_gauge();
        Self::notify_gpu_only_reloads(reload_pixels);
    }

    /// Reconstructs a full tightly packed RGBA8 buffer (`width * height * 4` bytes) for active
    /// page `index` from its live slots and pending writes, for CPU painting after `data` was
    /// released on GPU upload. Any `with_gpu_only(true)` slot whose CPU pixels were already
    /// released triggers an async re-decode so a subsequent CPU read gets real pixels.
    pub fn read_page_rgba(&self, index: usize) -> Vec<u8> {
        let Some(page) = self.pages.get(index) else { return Vec::new() };
        if !page.is_active() { return Vec::new(); }
        if page.is_block() { return self.read_block_page_rgba(index); }
        if page.is_standalone_rgba() { return self.read_standalone_page_rgba(index); }
        if !page.data().is_empty() { return page.data().to_vec(); }
        let rb = self.read_page_rgba_tracked(index);
        for handle in rb.decoded_reloads {
            handle.request_reload();
        }
        Self::notify_gpu_only_reloads(rb.pixel_reloads);
        rb.rgba
    }

    /// Reconstructs an active shelf/raw page with `data().is_empty()` while recording every slot
    /// whose `gpu_only` CPU bytes were already released and every resident `gpu_only` buffer copied
    /// into the reconstructed page so callers can invalidate missing slots and preserve deferred
    /// CPU-release tracking without being fooled by synchronous `on_reload` callbacks.
    fn read_page_rgba_tracked(&self, index: usize) -> PageReadback {
        let page = &self.pages[index];
        let mut out = vec![0u8; page.pixel_bytes()];
        let mut missing_slots = Vec::new();
        let mut deferred_gpu_only = Vec::new();
        let mut decoded_reloads = Vec::new();
        let mut pixel_reloads = Vec::new();
        let stride = page.width as usize * 4;
        let blit = |out: &mut [u8], x: u32, y: u32, w: u32, h: u32, bytes: &[u8]| {
            let row_bytes = w as usize * 4;
            for line in 0..h as usize {
                let dst = (y as usize + line) * stride + x as usize * 4;
                let src = line * row_bytes;
                out[dst..dst + row_bytes].copy_from_slice(&bytes[src..src + row_bytes]);
            }
        };
        let mut copy_slot = |key: crate::slots::SlotKey, slot: &Slot| {
            if slot.page == index && slot.x + slot.w <= page.width && slot.y + slot.h <= page.height
                && !page.pending.iter().any(|p| p.is_full_slot(slot.x, slot.y, slot.w, slot.h))
            {
                match Self::read_live_slot(slot, key.1, false, |b| blit(&mut out, slot.x, slot.y, slot.w, slot.h, b)) {
                    LiveSlotResult::GpuOnlyMissing(handle) => {
                        missing_slots.push(key);
                        decoded_reloads.push(handle);
                    }
                    LiveSlotResult::RgbaGpuOnlyMissing(inner) => {
                        missing_slots.push(key);
                        pixel_reloads.push(inner);
                    }
                    LiveSlotResult::GpuOnlyUploaded(handle, decoded, _) => {
                        deferred_gpu_only.push((
                            [slot.x, slot.y, slot.w, slot.h],
                            crate::shelf::DeferredGpuOnlyTarget::Decoded {
                                handle,
                                decoded: Arc::downgrade(&decoded),
                            },
                        ));
                    }
                    LiveSlotResult::RgbaGpuOnlyUploaded(rgba, _) => {
                        deferred_gpu_only.push((
                            [slot.x, slot.y, slot.w, slot.h],
                            crate::shelf::DeferredGpuOnlyTarget::Pixels(Arc::downgrade(&rgba)),
                        ));
                    }
                    LiveSlotResult::None => {}
                    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
                    LiveSlotResult::StreamFallbackFrame(_) => {}
                }
            }
        };
        if self.gpu_budget_active() && !page.is_tail_page() && !page.is_standalone_image() {
            for &key in &self.unmanaged_slots {
                if let Some(slot) = self.slots.get(&key) { copy_slot(key, slot); }
            }
        } else {
            for (&key, slot) in self.slots.iter() { copy_slot(key, slot); }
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
                match &p.data {
                    crate::shelf::PendingData::Frame(FrameData::GpuOnly { handle, decoded: Some(decoded) }) => {
                        deferred_gpu_only.push((
                            [p.slot_x, p.slot_y, p.slot_w, p.slot_h],
                            crate::shelf::DeferredGpuOnlyTarget::Decoded {
                                handle: Arc::clone(handle),
                                decoded: Arc::downgrade(decoded),
                            },
                        ));
                    }
                    crate::shelf::PendingData::Frame(FrameData::RgbaGpuOnly { bytes: Some(rgba), .. }) => {
                        deferred_gpu_only.push((
                            [p.slot_x, p.slot_y, p.slot_w, p.slot_h],
                            crate::shelf::DeferredGpuOnlyTarget::Pixels(Arc::downgrade(rgba)),
                        ));
                    }
                    _ => {}
                }
            }
        }
        PageReadback { rgba: out, missing_slots, deferred_gpu_only, decoded_reloads, pixel_reloads }
    }

    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(unused_variables, unused_assignments))]
    fn upload_live_slot(
        next_upload_rev: &mut u64,
        slot: &mut Slot,
        level: usize,
        f: impl FnOnce(&[u8]),
    ) -> UploadLiveOutcome {
        let mut wrote = false;
        let result = Self::read_live_slot(slot, level, true, |bytes| {
            f(bytes);
            wrote = true;
        });
        match result {
            LiveSlotResult::None => UploadLiveOutcome::Ok,
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            LiveSlotResult::StreamFallbackFrame(actual_frame) if wrote => {
                let changed = slot.frame != actual_frame;
                slot.frame = actual_frame;
                *next_upload_rev = next_upload_rev.wrapping_add(1).max(1);
                slot.upload_rev = *next_upload_rev;
                if changed {
                    UploadLiveOutcome::StreamFallbackChanged
                } else {
                    UploadLiveOutcome::Ok
                }
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            LiveSlotResult::StreamFallbackFrame(_) => UploadLiveOutcome::Ok,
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
            LiveSlotResult::RgbaGpuOnlyUploaded(rgba, frame_gen) => {
                slot.generation = frame_gen;
                UploadLiveOutcome::RgbaGpuOnlyUploaded(rgba)
            }
            LiveSlotResult::RgbaGpuOnlyMissing(inner) => {
                slot.generation = 0;
                UploadLiveOutcome::RgbaGpuOnlyReloadNeeded(inner)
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
            FrameData::RgbaGpuOnly { bytes, .. } => match bytes {
                Some(rgba) => {
                    if level == 0
                        && slot.frame == 0
                        && frame_w == slot.w
                        && frame_h == slot.h
                        && rgba.as_slice().len() == need
                    {
                        f(rgba.as_slice());
                        LiveSlotResult::RgbaGpuOnlyUploaded(Arc::clone(rgba), frame_gen)
                    } else {
                        LiveSlotResult::None
                    }
                }
                None => LiveSlotResult::RgbaGpuOnlyMissing(inner),
            },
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
                            let mut wrote = false;
                            if let Some(bytes) = check_mip_entry(mip, slot.w, slot.h, need) {
                                f(bytes);
                                wrote = true;
                            }
                            if notify_fallback {
                                motion.notify_stream();
                            }
                            if wrote {
                                LiveSlotResult::StreamFallbackFrame(actual_frame)
                            } else {
                                LiveSlotResult::None
                            }
                        }
                    }
                }
            },
        }
    }

    /// Marks every row for upload (a new texture or lost device).
    pub fn invalidate(&mut self) {
        self.full_sync_epoch = self.full_sync_epoch.wrapping_add(1).max(1);
        self.dirty_epoch = self.dirty_epoch.wrapping_add(1).max(1);
        if self.pages.iter().any(ImagePage::is_active) || !self.dirty_pages.is_empty() {
            self.dirty_whole = true;
        }
        let mut reloads = Vec::new();
        for slot in self.slots.values_mut() {
            if self.pages.get(slot.page).is_some_and(|p| p.is_active() && p.data().is_empty())
                && slot.static_rgba
                && let Some(inner) = slot.live.upgrade()
                && inner.is_gpu_only_released()
            {
                slot.generation = 0;
                reloads.push(inner);
            }
        }
        for page in &mut self.pages {
            if page.is_active() {
                page.full_upload = true;
                page.resized = false;
                page.gpu_uploaded = false;
                if page.data().is_empty() {
                    page.deferred_gpu_only_releases.clear();
                } else {
                    page.reset_deferred_gpu_only_uploaded();
                }
                page.dirty = Some((0, page.height));
                page.dirty_rects.clear();
                page.dirty_overflow = false;
                page.bump_content_gen();
            }
        }
        Self::notify_gpu_only_reloads(reloads);
    }
}
