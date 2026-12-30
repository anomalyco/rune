//! Block-compressed (ASTC LDR and BC7) standalone page placement, O(1) GPU upload handoff, and
//! software fallback readback for [`ImageAtlas`].

use std::sync::Arc;

use super::{Held, ImageAtlas, ImagePage, Placed};
use crate::blocks::{BlockGpuOnlyMeta, BlockMipChain, BlockPageMeta};
use crate::pixels::{FrameData, Pixels};
use crate::place::ImageFilter;
use crate::shelf::{PendingData, PendingWrite};
use crate::slots::{Slot, SlotExposure};
use crate::{ColorGamut, Decoded, GpuOnlyImage};

/// Snapshot of a block-compressed image's CPU mip levels handed to the renderer during GPU upload.
///
/// Pass back to [`ImageAtlas::finish_block_upload`] once uploaded so `with_gpu_only(true)` images
/// release their CPU block buffers immediately after the first drawn frame.
#[doc(hidden)]
pub struct BlockUpload {
    decoded: Arc<Decoded>,
    gpu_only: Option<Arc<GpuOnlyImage>>,
}

impl BlockUpload {
    /// Borrows `(width, height, block_bytes)` for mip `level` (`0..mip_count`).
    #[inline]
    pub fn level(&self, level: usize) -> Option<(u32, u32, &[u8])> {
        let blocks = self.decoded.blocks.as_deref()?;
        let (w, h) = blocks.level_dimensions(level)?;
        let bytes = blocks.level_bytes(level)?;
        Some((w, h, bytes))
    }

    /// Software-decodes mip `level` into tightly packed `w × h × 4` RGBA8 bytes in the texture's
    /// native encoding (sRGB-encoded when `srgb == true`, linear UNORM otherwise) for fallback
    /// uploads when the GPU lacks native ASTC/BC7 support.
    pub fn decode_level_rgba(&self, level: usize) -> Option<(u32, u32, Vec<u8>)> {
        self.decoded.blocks.as_deref()?.decode_level_raw_rgba(level)
    }
}

impl ImageAtlas {
    fn allocate_block_page(&mut self, w: u32, h: u32, meta: BlockPageMeta) -> usize {
        let page = ImagePage::new_block(w, h, meta);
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

    /// Allocates or updates a standalone block head mip-view slot under a GPU residency budget.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn place_budgeted_block_head_slot(
        &mut self,
        pixels: &Pixels,
        level: usize,
        mw: u32,
        mh: u32,
        limit: u32,
        generation: u64,
        meta: BlockPageMeta,
        gamut: ColorGamut,
        data: Option<FrameData>,
        pre_uploaded: bool,
    ) -> Option<(Placed, Option<f64>, Option<Held>)> {
        let key = (pixels.id, level);
        if self.slots.get(&key).is_some_and(|s| {
            s.w != mw || s.h != mh || !self.pages.get(s.page).is_some_and(ImagePage::is_block)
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
            let page = self.allocate_block_page(mw, mh, meta);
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
        let meta_changed = self.pages[page_idx].block_meta() != Some(meta);
        let need_update = {
            let slot = self.slots.get(&key).unwrap();
            slot.generation != generation || slot.gpu_alloc_id != meta.gpu_alloc_id || meta_changed
        };
        if need_update {
            self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
            let upload_rev = self.next_upload_rev;
            let slot = self.slots.get_mut(&key).unwrap();
            slot.upload_rev = upload_rev;
            slot.generation = generation;
            slot.gpu_alloc_id = meta.gpu_alloc_id;
            slot.frame = 0;
            slot.gamut = gamut;
            slot.static_rgba = false;
            self.copies += 1;
            let page = &mut self.pages[page_idx];
            if !page.data().is_empty() {
                page.drop_cpu_data();
            }
            page.set_block_meta(meta);
            page.source_live = Some(Arc::downgrade(&pixels.inner));
            page.source_upload_rev = upload_rev;
            if pre_uploaded {
                page.full_upload = false;
                page.dirty = None;
                page.gpu_uploaded = true;
                page.pending_adopt = true;
                page.pending.clear();
            } else if let Some(frame_data) = data {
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
                    data: PendingData::Frame(frame_data),
                });
                page.mark_dirty_rows(0, mh);
            }
            self.mark_page_dirty(page_idx);
        }
        let placed = Placed {
            rect: [0, 0, mw, mh],
            page: page_idx,
            premultiplied: meta.premultiplied,
            gamut,
            linear: !meta.srgb,
            opaque: false,
        };
        let held = Some(Held { id: pixels.id, level, generation, gpu_alloc_id: meta.gpu_alloc_id, limit, placed });
        self.sync_gauge();
        Some((placed, None, held))
    }

    pub(super) fn has_uploaded_block_sibling(&self, source_id: u64, generation: u64) -> bool {
        let Some(levels) = self.head_slots_by_source.get(&source_id) else {
            return false;
        };
        levels.iter().any(|&lv| {
            self.slots.get(&(source_id, lv)).is_some_and(|s| {
                self.pages.get(s.page).is_some_and(|p| {
                    p.is_active()
                        && p.gpu_uploaded
                        && p.block_meta()
                            .is_some_and(|m| m.source_id == source_id && m.generation == generation)
                })
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn place_block_image(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        filter: ImageFilter,
        limit: u32,
        generation: u64,
        data: FrameData,
        blocks: &BlockMipChain,
        gamut: ColorGamut,
    ) -> Option<(Placed, Option<f64>, Option<Held>)> {
        let (level, mw, mh) = blocks.pick_level(drawn, filter, limit);
        if mw == 0 || mh == 0 || mw > limit || mh > limit {
            return None;
        }
        let level_bytes = blocks.level_bytes(level)?.len();
        let meta = BlockPageMeta {
            source_id: pixels.id,
            base_size: blocks.size,
            mip_level: level as u32,
            mip_count: blocks.mip_count() as u32,
            format: blocks.format,
            srgb: blocks.srgb,
            premultiplied: blocks.premultiplied,
            gamut,
            level_bytes,
            total_block_bytes: blocks.total_bytes,
            generation,
            gpu_alloc_id: 0,
            max_alloc: blocks.max_alloc,
        };
        let key = (pixels.id, level);
        if self.slots.get(&key).is_some_and(|s| {
            s.w != mw || s.h != mh || !self.pages.get(s.page).is_some_and(ImagePage::is_block)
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
            let page = self.allocate_block_page(mw, mh, meta);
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
        let meta_changed = self.pages[page_idx].block_meta() != Some(meta);
        let need_update = {
            let slot = self.slots.get(&key).unwrap();
            slot.generation != generation || slot.gpu_alloc_id != meta.gpu_alloc_id || meta_changed
        };
        if need_update {
            self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
            let upload_rev = self.next_upload_rev;
            let slot = self.slots.get_mut(&key).unwrap();
            slot.upload_rev = upload_rev;
            slot.generation = generation;
            slot.gpu_alloc_id = meta.gpu_alloc_id;
            slot.frame = 0;
            slot.gamut = gamut;
            slot.static_rgba = false;
            self.copies += 1;
            let page = &mut self.pages[page_idx];
            if !page.data().is_empty() {
                page.drop_cpu_data();
            }
            page.set_block_meta(meta);
            page.source_live = Some(Arc::downgrade(&pixels.inner));
            page.source_upload_rev = upload_rev;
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
                disjoint: false,
                data: PendingData::Frame(data),
            });
            page.mark_dirty_rows(0, mh);
            self.mark_page_dirty(page_idx);
        }
        let placed = Placed {
            rect: [0, 0, mw, mh],
            page: page_idx,
            premultiplied: blocks.premultiplied,
            gamut,
            linear: !blocks.srgb,
            opaque: false,
        };
        let held = Some(Held { id: pixels.id, level, generation, gpu_alloc_id: 0, limit, placed });
        self.sync_gauge();
        Some((placed, None, held))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn place_block_gpu_only(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        filter: ImageFilter,
        limit: u32,
        generation: u64,
        data: FrameData,
        handle: &Arc<GpuOnlyImage>,
        decoded: Option<&Arc<Decoded>>,
        bmeta: BlockGpuOnlyMeta,
        pre_uploaded: bool,
    ) -> Option<(Placed, Option<f64>, Option<Held>)> {
        if let Some(decoded) = decoded
            && let Some(blocks) = decoded.blocks.as_deref()
        {
            return self.place_block_image(
                pixels,
                drawn,
                filter,
                limit,
                generation,
                data,
                blocks,
                decoded.gamut,
            );
        }
        let gamut = handle.meta.gamut;
        let (level, mw, mh) = bmeta.pick_level(handle.meta.size, drawn, filter, limit);
        if mw == 0 || mh == 0 || mw > limit || mh > limit {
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
            let placed = Placed {
                rect: [x, y, mw, mh],
                page: page_idx,
                premultiplied: bmeta.premultiplied,
                gamut,
                linear: !bmeta.srgb,
                opaque: false,
            };
            let held = Some(Held { id: pixels.id, level, generation, gpu_alloc_id: 0, limit, placed });
            self.sync_gauge();
            return Some((placed, None, held));
        }
        if pre_uploaded || self.has_uploaded_block_sibling(pixels.id, generation) {
            let meta = BlockPageMeta {
                source_id: pixels.id,
                base_size: handle.meta.size,
                mip_level: level as u32,
                mip_count: bmeta.mip_count as u32,
                format: bmeta.format,
                srgb: bmeta.srgb,
                premultiplied: bmeta.premultiplied,
                gamut,
                level_bytes: bmeta.level_byte_len(handle.meta.size, level),
                total_block_bytes: bmeta.total_block_bytes,
                generation,
                gpu_alloc_id: 0,
                max_alloc: bmeta.max_alloc,
            };
            let page = self.allocate_block_page(mw, mh, meta);
            self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
            let upload_rev = self.next_upload_rev;
            self.pages[page].source_live = Some(Arc::downgrade(&pixels.inner));
            self.pages[page].source_upload_rev = upload_rev;
            self.insert_indexed_slot(
                key,
                Slot {
                    page,
                    x: 0,
                    y: 0,
                    w: mw,
                    h: mh,
                    generation,
                    gpu_alloc_id: 0,
                    upload_rev,
                    frame: 0,
                    live: Arc::downgrade(&pixels.inner),
                    exposure: SlotExposure::VisibleTouched,
                    last_frame: self.frame,
                    relocate: false,
                    gamut,
                    static_rgba: false,
                    gpu_only_reloadable: false,
                },
            );
            let placed = Placed {
                rect: [0, 0, mw, mh],
                page,
                premultiplied: bmeta.premultiplied,
                gamut,
                linear: !bmeta.srgb,
                opaque: false,
            };
            let held = Some(Held { id: pixels.id, level, generation, gpu_alloc_id: 0, limit, placed });
            self.sync_gauge();
            return Some((placed, None, held));
        }
        self.mark_gpu_pin_deferred(pixels);
        handle.request_reload();
        None
    }

    pub(super) fn find_block_decoded(&self, index: usize) -> Option<(Arc<Decoded>, Option<Arc<GpuOnlyImage>>)> {
        let page = self.pages.get(index)?;
        for p in page.pending.iter().rev() {
            if let PendingData::Frame(data) = &p.data {
                match data {
                    FrameData::Mips(dec) if dec.blocks.is_some() => {
                        return Some((Arc::clone(dec), None));
                    }
                    FrameData::GpuOnly { handle, decoded: Some(dec) } if dec.blocks.is_some() => {
                        return Some((Arc::clone(dec), Some(Arc::clone(handle))));
                    }
                    _ => {}
                }
            }
        }
        let inner = page.source_live.as_ref()?.upgrade()?;
        let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
        match &frame.data {
            FrameData::Mips(dec) if dec.blocks.is_some() => Some((Arc::clone(dec), None)),
            FrameData::GpuOnly { handle, decoded: Some(dec) } if dec.blocks.is_some() => {
                Some((Arc::clone(dec), Some(Arc::clone(handle))))
            }
            _ => None,
        }
    }

    /// Snapshots the CPU block mip chain for block page `index` so the renderer can upload it.
    #[doc(hidden)]
    pub fn take_block_upload(&self, index: usize) -> Option<BlockUpload> {
        let (decoded, gpu_only) = self.find_block_decoded(index)?;
        Some(BlockUpload { decoded, gpu_only })
    }

    /// Marks block page `index` uploaded and releases CPU block bytes for `with_gpu_only(true)`.
    #[doc(hidden)]
    pub fn finish_block_upload(&mut self, index: usize, upload: BlockUpload) {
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

    /// Marks block page `index` uploaded when its shared GPU texture was already resident,
    /// releasing any queued `with_gpu_only(true)` CPU block snapshot.
    #[doc(hidden)]
    pub fn mark_block_page_uploaded(&mut self, index: usize) {
        let mut to_release: Vec<(Arc<GpuOnlyImage>, Arc<Decoded>)> = Vec::new();
        if let Some(page) = self.pages.get_mut(index) {
            for p in page.pending.drain(..) {
                if let PendingData::Frame(FrameData::GpuOnly { handle, decoded: Some(decoded) }) = p.data {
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

    /// Triggers an asynchronous reload for a `with_gpu_only(true)` block page whose CPU bytes were
    /// already released and whose GPU texture was evicted or lost. Strictly O(1).
    #[doc(hidden)]
    pub fn request_block_reload(&mut self, index: usize) {
        let Some(page) = self.pages.get(index) else { return };
        let Some(meta) = page.block_meta() else { return };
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

    /// Software-decodes a block page's displayed mip level into `width × height × 4` sRGB-encoded
    /// RGBA8 bytes when CPU block bytes are resident, returning `None` if a `with_gpu_only(true)`
    /// image has already released its CPU copy.
    pub(super) fn try_read_block_page_rgba(&self, index: usize) -> Option<Vec<u8>> {
        let page = self.pages.get(index)?;
        let meta = page.block_meta()?;
        let (decoded, _) = self.find_block_decoded(index)?;
        let blocks = decoded.blocks.as_deref()?;
        let (_, _, mut rgba) = blocks.decode_level_raw_rgba(meta.mip_level as usize)?;
        if !meta.srgb {
            for px in rgba.as_chunks_mut::<4>().0 {
                for c in &mut px[..3] {
                    let lin = f32::from(*c) / 255.0;
                    *c = (rune_core::color::srgb_encode(lin) * 255.0 + 0.5) as u8;
                }
            }
        }
        Some(rgba)
    }

    /// Software-decodes a block page's displayed mip level into `width × height × 4` sRGB-encoded
    /// RGBA8 bytes for `CpuPainter` readback (`read_page_rgba`), requesting an async reload when
    /// a `with_gpu_only(true)` image's CPU copy has already been released.
    pub(super) fn read_block_page_rgba(&self, index: usize) -> Vec<u8> {
        let Some(page) = self.pages.get(index) else { return Vec::new() };
        let Some(meta) = page.block_meta() else { return Vec::new() };
        if let Some(rgba) = self.try_read_block_page_rgba(index) {
            return rgba;
        }
        if self.find_block_decoded(index).is_some() {
            return Vec::new();
        }
        let Ok(len) = crate::blocks::checked_rgba_bytes(page.width, page.height, meta.max_alloc) else {
            return Vec::new();
        };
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
        vec![0u8; len]
    }
}