//! Standalone per-image multi-mip RGBA8 page placement, O(1) off-UI-thread GPU handle adoption,
//! synchronous fallback upload handoff, and CPU readback for [`ImageAtlas`].

use std::sync::Arc;

use super::{Backing, Held, ImageAtlas, ImagePage, Placed};
use crate::gpu_upload::{GpuImageHandle, StandalonePageMeta};
use crate::pixels::{FrameData, Pixels};
use crate::place::ImageFilter;
use crate::shelf::{PendingData, PendingWrite};
use crate::slots::{Slot, SlotExposure};
use crate::{ColorGamut, Decoded, GpuOnlyImage};

/// Per-image and per-frame byte cap (32 MiB, counting the uploaded RGBA8 mip chain) for
/// synchronously re-uploading an evicted, previously resident unbudgeted standalone image on the
/// frame its view returns so it does not flash blank.
pub(crate) const SYNC_REUPLOAD_MAX_BYTES: usize = 32 * 1024 * 1024;

/// Snapshot of a standalone RGBA8 still image's CPU mip chain handed to the renderer when no
/// pre-uploaded off-UI-thread GPU texture is resident (for example on `wasm32` or synchronous
/// headless first-frame draws).
#[doc(hidden)]
pub struct StandaloneUpload {
    decoded: Arc<Decoded>,
    gpu_only: Option<Arc<GpuOnlyImage>>,
}

impl StandaloneUpload {
    /// Base mip-0 dimensions `[width, height]`.
    #[inline]
    pub fn size(&self) -> [u32; 2] {
        self.decoded.size().unwrap_or([0, 0])
    }

    /// Total mip level count in the chain.
    #[inline]
    pub fn mip_count(&self) -> usize {
        self.decoded.mip_count()
    }

    /// Dimensions `(width, height)` of mip `level` without materializing CPU pixel buffers.
    #[inline]
    pub fn mip_dimensions(&self, level: usize) -> Option<(u32, u32)> {
        self.decoded.mips.mip_dimensions(level)
    }

    /// Borrows `(width, height, premul_rgba8_bytes)` for mip `level`.
    #[inline]
    pub fn mip(&self, level: usize) -> Option<(u32, u32, &[u8])> {
        let mip = self.decoded.mips.get(level)?;
        Some((mip.width, mip.height, mip.pixels.as_ref()))
    }

    /// Returns `true` when this standalone upload currently holds a live external `ImageBitmap`
    /// that can be acquired after destination texture creation without pre-allocating a staging
    /// canvas.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    #[inline]
    pub fn has_external_gpu_source(&self) -> bool {
        #[cfg(all(feature = "web-browser", not(target_feature = "atomics")))]
        {
            self.decoded.mips.web_bitmap().is_some_and(|w| w.has_live_bitmap())
        }
        #[cfg(not(all(feature = "web-browser", not(target_feature = "atomics"))))]
        {
            false
        }
    }

    /// Returns a boxed `JsValue` (`ImageBitmap`, or a temporary GPU-accelerated scaled canvas when
    /// clamped below mip 0) for `Queue::copy_external_image_to_texture` without reading pixels back
    /// to CPU memory. Call [`Self::release_external_gpu_source`] immediately after the copy.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub fn take_external_gpu_source(
        &self,
        target_w: u32,
        target_h: u32,
    ) -> Option<Box<dyn std::any::Any>> {
        #[cfg(all(feature = "web-browser", not(target_feature = "atomics")))]
        {
            self.decoded.mips.web_bitmap()?.take_external_gpu_source(target_w, target_h)
        }
        #[cfg(not(all(feature = "web-browser", not(target_feature = "atomics"))))]
        {
            let _ = (target_w, target_h);
            None
        }
    }

    /// Releases any temporary clamped canvas allocated by [`Self::take_external_gpu_source`].
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub fn release_external_gpu_source(&self) {
        #[cfg(all(feature = "web-browser", not(target_feature = "atomics")))]
        if let Some(web) = self.decoded.mips.web_bitmap() {
            web.release_external_gpu_source();
        }
    }
}

impl ImageAtlas {
    fn allocate_standalone_page(
        &mut self,
        w: u32,
        h: u32,
        meta: StandalonePageMeta,
        pre_uploaded: bool,
    ) -> usize {
        let page = ImagePage::new_standalone(w, h, meta, pre_uploaded);
        let idx = if let Some(i) = self.pop_free_page() {
            self.pages[i] = page;
            i
        } else {
            self.pages.push(page);
            self.pages.len() - 1
        };
        self.mark_page_dirty(idx);
        idx
    }

    fn has_standalone_sibling(&self, source_id: u64, generation: u64, uploaded_only: bool) -> bool {
        let Some(levels) = self.head_slots_by_source.get(&source_id) else {
            return false;
        };
        levels.iter().any(|&lv| {
            self.slots.get(&(source_id, lv)).is_some_and(|s| {
                self.pages.get(s.page).is_some_and(|p| {
                    p.is_active()
                        && (!uploaded_only || p.gpu_uploaded)
                        && p.standalone_meta()
                            .is_some_and(|m| m.source_id == source_id && m.generation == generation)
                })
            })
        })
    }

    pub(super) fn has_uploaded_standalone_sibling(&self, source_id: u64, generation: u64) -> bool {
        self.has_standalone_sibling(source_id, generation, true)
    }

    /// Returns `true` when an evicted, previously resident unbudgeted standalone image should
    /// re-upload synchronously in this frame instead of flashing blank while awaiting the worker.
    fn try_sync_reupload_standalone(
        &mut self,
        pixels: &Pixels,
        device_key: u64,
        generation: u64,
        decoded: &Decoded,
    ) -> bool {
        let Some(slot) = pixels.gpu_slot() else {
            return false;
        };
        if !slot.was_published_on(device_key, generation) {
            return false;
        }
        if self.has_standalone_sibling(pixels.id, generation, false) {
            return true;
        }
        let limit = super::max_side();
        let mut bytes = 0usize;
        for lv in 0..decoded.mips.len() {
            if let Some((w, h)) = decoded.mips.mip_dimensions(lv)
                && w > 0
                && h > 0
                && w.max(h) <= limit
            {
                bytes = bytes.saturating_add((w as usize).saturating_mul(h as usize).saturating_mul(4));
            }
        }
        if bytes == 0 || !self.gpu_pins.try_reserve_sync_reupload(bytes, SYNC_REUPLOAD_MAX_BYTES) {
            return false;
        }
        self.drop_head_slots_for_source(pixels.id);
        true
    }

    /// Defers a non-resident standalone image upload to a live off-UI-thread worker when possible.
    pub(super) fn defer_standalone_upload(
        &mut self,
        pixels: &Pixels,
        generation: u64,
        retained: Option<&Decoded>,
        pre_uploaded: &mut bool,
    ) -> bool {
        if *pre_uploaded || self.backing != Backing::Gpu {
            return false;
        }
        let Some(device_key) = self.gpu_device_key else {
            return false;
        };
        if !crate::gpu_upload::has_live_uploader(device_key) {
            return false;
        }
        let has_sibling = self.has_uploaded_standalone_sibling(pixels.id, generation);
        if pixels.image_state().is_none() && has_sibling {
            return false;
        }
        if !self.gpu_budget_active()
            && !has_sibling
            && let Some(decoded) = retained
            && self.try_sync_reupload_standalone(pixels, device_key, generation, decoded)
        {
            return false;
        }
        if !crate::gpu_upload::dispatch_gpu_upload_for_pixels(pixels, device_key) {
            return false;
        }
        let published = pixels
            .gpu_slot()
            .is_some_and(|g| g.get_handle(device_key, generation).is_some());
        if published {
            *pre_uploaded = true;
        }
        if !self.gpu_budget_active() && has_sibling {
            self.gpu_pins.mark_awaiting_replacement(pixels.id);
            return false;
        }
        self.drop_head_slots_for_source(pixels.id);
        if !published {
            self.mark_gpu_pin_deferred(pixels);
            return true;
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn place_standalone_image(
        &mut self,
        pixels: &Pixels,
        base_size: [u32; 2],
        mip_count: usize,
        level: usize,
        mw: u32,
        mh: u32,
        limit: u32,
        generation: u64,
        gpu_alloc_id: u64,
        gamut: ColorGamut,
        opaque: bool,
        data: Option<FrameData>,
        pre_uploaded: bool,
    ) -> Option<(Placed, Option<f64>, Option<Held>)> {
        if mw == 0 || mh == 0 || mw > limit || mh > limit || level >= mip_count {
            return None;
        }
        let level_bytes = (mw as usize).saturating_mul(mh as usize).saturating_mul(4);
        let meta = StandalonePageMeta {
            source_id: pixels.id,
            base_size,
            mip_level: level as u32,
            mip_count: mip_count as u32,
            gamut,
            generation,
            gpu_alloc_id,
            level_bytes,
        };
        let key = (pixels.id, level);
        if self.slots.get(&key).is_some_and(|s| {
            s.w != mw
                || s.h != mh
                || !self
                    .pages
                    .get(s.page)
                    .is_some_and(ImagePage::is_standalone_rgba)
        }) && let Some(old) = self.remove_indexed_slot(&key)
        {
            if old.exposure.is_touched() {
                self.deferred_this_frame.push((old.page, old.x, old.y, old.w));
            } else {
                self.pages[old.page].free_rect(old.x, old.y, old.w);
                if self.pages[old.page].live_slots == 0 && !self.is_budget_page_deferred(old.page) {
                    self.empty_page_at(old.page);
                }
            }
        }
        if !self.slots.contains_key(&key) {
            let page = self.allocate_standalone_page(mw, mh, meta, pre_uploaded);
            self.insert_indexed_slot(
                key,
                Slot {
                    page,
                    x: 0,
                    y: 0,
                    w: mw,
                    h: mh,
                    generation: 0,
                    gpu_alloc_id: 0,
                    upload_rev: 0,
                    frame: 0,
                    live: Arc::downgrade(&pixels.inner),
                    exposure: SlotExposure::Cold,
                    last_frame: self.frame,
                    relocate: false,
                    gamut,
                    static_rgba: false,
                    gpu_only_reloadable: false,
                },
            );
        }
        let page_idx = self.touch_slot_key(key).unwrap();
        let meta_changed = self.pages[page_idx].standalone_meta() != Some(meta);
        let adopt_replacement =
            self.take_ready_standalone_replacement(pixels, generation, pre_uploaded);
        let need_update = adopt_replacement || {
            let slot = self.slots.get(&key).unwrap();
            slot.generation != generation || slot.gpu_alloc_id != gpu_alloc_id || meta_changed
        };
        if need_update {
            self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
            let upload_rev = self.next_upload_rev;
            let slot = self.slots.get_mut(&key).unwrap();
            slot.upload_rev = upload_rev;
            slot.generation = generation;
            slot.gpu_alloc_id = gpu_alloc_id;
            slot.frame = 0;
            slot.gamut = gamut;
            slot.static_rgba = false;
            self.copies += 1;
            let page = &mut self.pages[page_idx];
            if !page.data().is_empty() {
                page.drop_cpu_data();
            }
            page.set_standalone_meta(meta);
            page.source_live = Some(Arc::downgrade(&pixels.inner));
            page.source_upload_rev = upload_rev;
            if pre_uploaded {
                page.full_upload = false;
                page.dirty = None;
                page.gpu_uploaded = true;
                page.pending_adopt = true;
                page.pending.clear();
            } else if let Some(data) = data {
                page.full_upload = true;
                page.pending_adopt = false;
                page.queue_pending(PendingWrite {
                    x: 0,
                    y: 0,
                    w: mw,
                    h: mh,
                    slot_x: 0,
                    slot_y: 0,
                    slot_w: mw,
                    slot_h: mh,
                    level,
                    frame: 0,
                    disjoint: false,
                    data: PendingData::Frame(data),
                });
                page.mark_dirty_rows(0, mh);
            }
            self.mark_page_dirty(page_idx);
        }
        let placed = Placed {
            rect: [0, 0, mw, mh],
            page: page_idx,
            premultiplied: true,
            gamut,
            linear: false,
            opaque,
        };
        let held = Some(Held { id: pixels.id, level, generation, gpu_alloc_id, limit, placed });
        self.sync_gauge();
        Some((placed, None, held))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn place_standalone_gpu_only(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        filter: ImageFilter,
        limit: u32,
        generation: u64,
        handle: &Arc<GpuOnlyImage>,
        pre_uploaded: bool,
    ) -> Option<(Placed, Option<f64>, Option<Held>)> {
        let gamut = handle.meta.gamut;
        let (level, mw, mh) = handle.meta.pick_level(drawn, filter, limit);
        let mip_count = handle.meta.mip_count();
        if mw == 0 || mh == 0 || mw > limit || mh > limit || level >= mip_count {
            return None;
        }
        let key = (pixels.id, level);
        let hit = self
            .slots
            .get(&key)
            .filter(|s| s.w == mw && s.h == mh && s.generation == generation && s.frame == 0)
            .map(|s| (s.page, s.x, s.y));
        if let Some((page_idx, x, y)) = hit {
            let _ = self.touch_slot_key(key);
            if self.take_ready_standalone_replacement(pixels, generation, pre_uploaded) {
                self.mark_page_pending_adopt(page_idx);
            }
            let placed = Placed {
                rect: [x, y, mw, mh],
                page: page_idx,
                premultiplied: true,
                gamut,
                linear: false,
                opaque: handle.meta.opaque,
            };
            let held = Some(Held { id: pixels.id, level, generation, gpu_alloc_id: 0, limit, placed });
            self.sync_gauge();
            return Some((placed, None, held));
        }
        if pre_uploaded || self.has_uploaded_standalone_sibling(pixels.id, generation) {
            return self.place_standalone_image(
                pixels,
                handle.meta.size,
                mip_count,
                level,
                mw,
                mh,
                limit,
                generation,
                0,
                gamut,
                handle.meta.opaque,
                None,
                true,
            );
        }
        if let Some(device_key) = self.gpu_device_key
            && let Some(gpu) = pixels.gpu_slot()
        {
            gpu.note_pending_reload(Some(device_key));
        }
        self.mark_gpu_pin_deferred(pixels);
        handle.request_reload();
        None
    }

    /// Returns the pre-uploaded off-UI-thread GPU texture handle for standalone or block page
    /// `index` on `device_key` in strictly O(1) time (zero slot-table scan, #6505).
    #[doc(hidden)]
    pub fn page_gpu_handle(&self, index: usize, device_key: u64) -> Option<GpuImageHandle> {
        let page = self.pages.get(index)?;
        let generation = if let Some(meta) = page.standalone_meta() {
            meta.generation
        } else {
            let meta = page.block_meta()?;
            meta.generation
        };
        let inner = page.source_live.as_ref()?.upgrade()?;
        inner.gpu_slot()?.get_handle(device_key, generation)
    }

    /// Publishes a synchronously re-uploaded standalone RGBA8 GPU handle back into its shared
    /// [`crate::gpu_upload::GpuResidentSlot`] when `(device_key, generation)` was previously
    /// published there, keeping `Image::is_resident` accurate and avoiding a duplicate worker
    /// upload on the next frame.
    #[doc(hidden)]
    pub fn publish_standalone_page_handle(
        &self,
        index: usize,
        device_key: u64,
        generation: u64,
        alive: std::sync::Weak<std::sync::atomic::AtomicBool>,
        handle: GpuImageHandle,
    ) -> Option<std::sync::Weak<crate::gpu_upload::GpuResidentSlot>> {
        let page = self.pages.get(index)?;
        let meta = page.standalone_meta()?;
        if meta.generation != generation {
            return None;
        }
        let inner = page.source_live.as_ref()?.upgrade()?;
        let slot = inner.gpu_slot()?;
        if !slot.was_published_on(device_key, generation) {
            return None;
        }
        slot.publish_entry(device_key, generation, alive, handle)
            .then(|| Arc::downgrade(slot))
    }

    pub(super) fn find_standalone_decoded(&self, index: usize) -> Option<(Arc<Decoded>, Option<Arc<GpuOnlyImage>>)> {
        let page = self.pages.get(index)?;
        for p in page.pending.iter().rev() {
            if let PendingData::Frame(data) = &p.data {
                match data {
                    FrameData::Mips(dec) if dec.blocks.is_none() => {
                        return Some((Arc::clone(dec), None));
                    }
                    FrameData::GpuOnly { handle, decoded: Some(dec) } if dec.blocks.is_none() => {
                        return Some((Arc::clone(dec), Some(Arc::clone(handle))));
                    }
                    _ => {}
                }
            }
        }
        let inner = page.source_live.as_ref()?.upgrade()?;
        let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
        match &frame.data {
            FrameData::Mips(dec) if dec.blocks.is_none() => Some((Arc::clone(dec), None)),
            FrameData::GpuOnly { handle, decoded: Some(dec) } if dec.blocks.is_none() => {
                Some((Arc::clone(dec), Some(Arc::clone(handle))))
            }
            _ => None,
        }
    }

    /// Snapshots the CPU mip chain for standalone RGBA8 page `index` for synchronous upload.
    #[doc(hidden)]
    pub fn take_standalone_upload(&self, index: usize) -> Option<StandaloneUpload> {
        let (decoded, gpu_only) = self.find_standalone_decoded(index)?;
        Some(StandaloneUpload { decoded, gpu_only })
    }

    /// Marks standalone RGBA8 page `index` uploaded and releases `with_gpu_only(true)` CPU pixels.
    #[doc(hidden)]
    pub fn finish_standalone_upload(&mut self, index: usize, upload: StandaloneUpload) {
        if let Some(page) = self.pages.get_mut(index) {
            page.dirty = None;
            page.full_upload = false;
            page.resized = false;
            page.gpu_uploaded = true;
            page.pending_adopt = false;
            page.pending.clear();
            page.dirty_rects.clear();
            page.dirty_overflow = false;
        }
        if let Some(handle) = upload.gpu_only {
            handle.release_cpu(&upload.decoded);
        }
        self.sync_gauge();
    }

    /// Marks standalone RGBA8 page `index` uploaded when its GPU texture was already resident
    /// (adopted from an off-UI-thread upload worker or sibling mip page).
    #[doc(hidden)]
    pub fn mark_standalone_page_uploaded(&mut self, index: usize) {
        let mut to_release: Vec<(Arc<GpuOnlyImage>, Arc<Decoded>)> = Vec::new();
        if let Some(page) = self.pages.get_mut(index) {
            for p in page.pending.drain(..) {
                if let PendingData::Frame(FrameData::GpuOnly { handle, decoded: Some(decoded) }) =
                    p.data
                {
                    to_release.push((handle, decoded));
                }
            }
            page.dirty = None;
            page.full_upload = false;
            page.resized = false;
            page.gpu_uploaded = true;
            page.pending_adopt = false;
            page.dirty_rects.clear();
            page.dirty_overflow = false;
        }
        for (handle, decoded) in to_release {
            handle.release_cpu(&decoded);
        }
        self.sync_gauge();
    }

    /// Triggers an async reload for a `with_gpu_only(true)` standalone RGBA8 page whose CPU pixels
    /// were already released and whose GPU texture was evicted or lost. Strictly O(1).
    #[doc(hidden)]
    pub fn request_standalone_reload(&mut self, index: usize) {
        let Some(page) = self.pages.get(index) else { return };
        let Some(meta) = page.standalone_meta() else { return };
        let Some(inner) = page.source_live.as_ref().and_then(std::sync::Weak::upgrade) else {
            return;
        };
        let missing = {
            let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            match &frame.data {
                FrameData::GpuOnly { handle, decoded: None } => Some(Arc::clone(handle)),
                _ => None,
            }
        };
        if let Some(handle) = missing {
            if let Some(slot) = self.slots.get_mut(&(meta.source_id, meta.mip_level as usize))
                && slot.page == index
            {
                slot.generation = 0;
            }
            if let Some(device_key) = self.gpu_device_key
                && let Some(gpu) = inner.gpu_slot()
            {
                gpu.note_pending_reload(Some(device_key));
            }
            handle.request_reload();
        }
    }

    /// Reads tightly packed `width × height × 4` RGBA8 bytes for standalone RGBA8 page `index`
    /// when CPU pixels are resident, returning `None` if `with_gpu_only(true)` released them.
    pub(super) fn try_read_standalone_page_rgba(&self, index: usize) -> Option<Vec<u8>> {
        let page = self.pages.get(index)?;
        let meta = page.standalone_meta()?;
        let (decoded, _) = self.find_standalone_decoded(index)?;
        let level = meta.mip_level as usize;
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser", not(target_feature = "atomics")))]
        if let Some(web) = decoded.mips.web_bitmap()
            && decoded.mips.mip_dimensions(level) == Some((page.width, page.height))
            && let Some(rgba) = web.read_scaled_premul_rgba(level, page.width, page.height)
        {
            return Some(rgba);
        }
        let mip = decoded.mips.get(level)?;
        if mip.width != page.width || mip.height != page.height {
            return None;
        }
        Some(mip.pixels.to_vec())
    }

    /// Reads tightly packed `width × height × 4` RGBA8 bytes for standalone RGBA8 page `index`
    /// (`CpuPainter` fallback), triggering an async reload if `with_gpu_only(true)` released CPU
    /// pixels.
    pub(super) fn read_standalone_page_rgba(&self, index: usize) -> Vec<u8> {
        let Some(page) = self.pages.get(index) else { return Vec::new() };
        if let Some(rgba) = self.try_read_standalone_page_rgba(index) {
            return rgba;
        }
        if let Some(inner) = page.source_live.as_ref().and_then(std::sync::Weak::upgrade) {
            let missing = {
                let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                match &frame.data {
                    FrameData::GpuOnly { handle, decoded: None } => Some(Arc::clone(handle)),
                    _ => None,
                }
            };
            if let Some(handle) = missing {
                handle.request_reload();
            }
        }
        vec![0u8; page.pixel_bytes()]
    }
}