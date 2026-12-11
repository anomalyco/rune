//! Standalone per-image multi-mip RGBA8 page placement, off-UI-thread GPU handle adoption,
//! synchronous fallback upload handoff, and CPU readback for [`ImageAtlas`].

use std::sync::Arc;

use super::{Backing, Held, ImageAtlas, ImagePage, Placed};
use crate::gpu_upload::{GpuImageHandle, StandalonePageMeta};
use crate::pixels::{FrameData, Pixels};
use crate::place::ImageFilter;
use crate::shelf::{PendingData, PendingWrite};
use crate::slots::Slot;
use crate::{ColorGamut, Decoded, GpuOnlyImage};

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

    /// Borrows `(width, height, premul_rgba8_bytes)` for mip `level`.
    #[inline]
    pub fn mip(&self, level: usize) -> Option<(u32, u32, &[u8])> {
        let mip = self.decoded.mips.get(level)?;
        Some((mip.width, mip.height, mip.pixels.as_ref()))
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
        for i in 0..self.pages.len() {
            if !self.pages[i].is_active() && !self.is_standalone_page_deferred(i) {
                self.pages[i] = ImagePage::new_standalone(w, h, meta, pre_uploaded);
                return i;
            }
        }
        self.pages
            .push(ImagePage::new_standalone(w, h, meta, pre_uploaded));
        self.pages.len() - 1
    }

    fn is_standalone_page_deferred(&self, page: usize) -> bool {
        self.deferred_this_frame
            .iter()
            .chain(&self.deferred_prev_frame)
            .any(|&(p, ..)| p == page)
    }

    pub(super) fn has_uploaded_standalone_sibling(&self, source_id: u64, generation: u64) -> bool {
        self.pages.iter().any(|p| {
            p.is_active()
                && p.gpu_uploaded
                && p.standalone_meta()
                    .is_some_and(|m| m.source_id == source_id && m.generation == generation)
        })
    }

    /// Defers a non-resident standalone image upload to a live off-UI-thread worker when possible.
    ///
    /// Returns `true` when the upload was queued (or is already in flight) so placement should
    /// return `None` until the worker publishes. Returns `false` when off-thread dispatch cannot
    /// run (for example `ImageCache::rgba_into(Pixels::new(), ...)` without an owning `Image`
    /// state, or no live uploader) so placement falls back cleanly to synchronous standalone
    /// placement instead of drawing blank. If the worker published concurrently, flips
    /// `*pre_uploaded = true` and returns `false` so this frame adopts immediately.
    pub(super) fn defer_standalone_upload(
        &self,
        pixels: &Pixels,
        generation: u64,
        pre_uploaded: &mut bool,
    ) -> bool {
        if *pre_uploaded
            || self.backing != Backing::Gpu
            || self.has_uploaded_standalone_sibling(pixels.id, generation)
        {
            return false;
        }
        let Some(device_key) = self.gpu_device_key else {
            return false;
        };
        if !crate::gpu_upload::has_live_uploader(device_key)
            || !crate::gpu_upload::dispatch_gpu_upload_for_pixels(pixels, device_key)
        {
            return false;
        }
        if pixels
            .gpu_slot()
            .is_some_and(|g| g.get_handle(device_key, generation).is_some())
        {
            *pre_uploaded = true;
            return false;
        }
        true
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
        gamut: ColorGamut,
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
        }) && let Some(old) = self.slots.remove(&mut self.pages, &key)
        {
            if old.touched {
                self.deferred_this_frame.push((old.page, old.x, old.y, old.w));
            } else {
                self.pages[old.page].free_rect(old.x, old.y, old.w);
            }
        }
        if !self.slots.contains_key(&key) {
            let page = self.allocate_standalone_page(mw, mh, meta, pre_uploaded);
            self.slots.insert(
                &mut self.pages,
                key,
                Slot {
                    page,
                    x: 0,
                    y: 0,
                    w: mw,
                    h: mh,
                    generation: 0,
                    upload_rev: 0,
                    frame: 0,
                    live: Arc::downgrade(&pixels.inner),
                    shown: false,
                    touched: false,
                    last_frame: self.frame,
                    relocate: false,
                    gamut,
                    static_rgba: false,
                },
            );
        }
        let slot = self.slots.get_mut(&key).unwrap();
        slot.touched = true;
        slot.last_frame = self.frame;
        let page_idx = slot.page;
        let page = &mut self.pages[page_idx];
        page.touched = true;
        let meta_changed = page.standalone_meta() != Some(meta);
        if slot.generation != generation || meta_changed {
            self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
            slot.upload_rev = self.next_upload_rev;
            slot.generation = generation;
            slot.frame = 0;
            slot.gamut = gamut;
            slot.static_rgba = false;
            #[cfg(debug_assertions)]
            {
                self.copies += 1;
            }
            if !page.data().is_empty() {
                page.drop_cpu_data();
            }
            page.set_standalone_meta(meta);
            if pre_uploaded {
                page.full_upload = false;
                page.dirty = None;
                page.gpu_uploaded = true;
                page.pending.clear();
            } else if let Some(data) = data {
                page.full_upload = true;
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
                    data: PendingData::Frame(data),
                });
                page.mark_dirty_rows(0, mh);
            }
        }
        let placed = Placed {
            rect: [0, 0, mw, mh],
            page: page_idx,
            premultiplied: true,
            gamut,
            linear: false,
        };
        let held = Some(Held { id: pixels.id, level, generation, limit, placed });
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
        if let Some(slot) = self
            .slots
            .get_mut(&key)
            .filter(|s| s.w == mw && s.h == mh && s.generation == generation && s.frame == 0)
        {
            slot.touched = true;
            slot.last_frame = self.frame;
            self.pages[slot.page].touched = true;
            let placed = Placed {
                rect: [slot.x, slot.y, mw, mh],
                page: slot.page,
                premultiplied: true,
                gamut,
                linear: false,
            };
            let held = Some(Held { id: pixels.id, level, generation, limit, placed });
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
                gamut,
                None,
                true,
            );
        }
        if let Some(device_key) = self.gpu_device_key
            && let Some(gpu) = pixels.gpu_slot()
        {
            gpu.note_pending_reload(Some(device_key));
        }
        handle.request_reload();
        None
    }

    /// Returns the pre-uploaded off-UI-thread GPU texture handle for standalone or block page
    /// `index` on `device_key`, if published and still live.
    #[doc(hidden)]
    pub fn page_gpu_handle(&self, index: usize, device_key: u64) -> Option<GpuImageHandle> {
        let page = self.pages.get(index)?;
        let generation = if let Some(meta) = page.standalone_meta() {
            meta.generation
        } else if let Some(meta) = page.block_meta() {
            meta.generation
        } else {
            return None;
        };
        for slot in self.slots.values() {
            if slot.page != index {
                continue;
            }
            let Some(inner) = slot.live.upgrade() else { continue };
            if let Some(gpu) = inner.gpu_slot() {
                return gpu.get_handle(device_key, generation);
            }
        }
        None
    }

    fn find_standalone_decoded(&self, index: usize) -> Option<(Arc<Decoded>, Option<Arc<GpuOnlyImage>>)> {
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
        for slot in self.slots.values() {
            if slot.page != index {
                continue;
            }
            let Some(inner) = slot.live.upgrade() else { continue };
            let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            match &frame.data {
                FrameData::Mips(dec) if dec.blocks.is_none() => {
                    return Some((Arc::clone(dec), None));
                }
                FrameData::GpuOnly { handle, decoded: Some(dec) } if dec.blocks.is_none() => {
                    return Some((Arc::clone(dec), Some(Arc::clone(handle))));
                }
                _ => {}
            }
        }
        None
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
            page.dirty_rects.clear();
            page.dirty_overflow = false;
        }
        for (handle, decoded) in to_release {
            handle.release_cpu(&decoded);
        }
        self.sync_gauge();
    }

    /// Triggers an async reload for a `with_gpu_only(true)` standalone RGBA8 page whose CPU pixels
    /// were already released and whose GPU texture was evicted or lost.
    #[doc(hidden)]
    pub fn request_standalone_reload(&mut self, index: usize) {
        for slot in self.slots.values_mut() {
            if slot.page != index {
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
                if let Some(device_key) = self.gpu_device_key
                    && let Some(gpu) = inner.gpu_slot()
                {
                    gpu.note_pending_reload(Some(device_key));
                }
                handle.request_reload();
            }
        }
    }

    /// Reads tightly packed `width × height × 4` RGBA8 bytes for standalone RGBA8 page `index`
    /// when CPU pixels are resident, returning `None` if `with_gpu_only(true)` released them.
    pub(super) fn try_read_standalone_page_rgba(&self, index: usize) -> Option<Vec<u8>> {
        let page = self.pages.get(index)?;
        let meta = page.standalone_meta()?;
        let (decoded, _) = self.find_standalone_decoded(index)?;
        let mip = decoded.mips.get(meta.mip_level as usize)?;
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
        for slot in self.slots.values() {
            if slot.page != index {
                continue;
            }
            if let Some(inner) = slot.live.upgrade() {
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
        }
        vec![0u8; page.pixel_bytes()]
    }
}