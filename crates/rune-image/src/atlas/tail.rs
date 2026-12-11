//! Fixed-size shared tail shelf pages (`<= 64 px` RGBA8 and ASTC/BC7 mip levels) for budgeted
//! [`ImageAtlas`] residency.
//!
//! Each tail page has a fixed size per format (`256 × 256` for RGBA8, up to `512 × 512` aligned
//! to block dimensions for ASTC/BC7 — `256 KiB` for 4×4 blocks), is written once per slot, and
//! is never resized, compacted, or relocated.

use std::sync::Arc;

use super::{Backing, Held, ImageAtlas, ImagePage, Placed};
use crate::blocks::{BlockFormat, BlockGpuOnlyMeta, BlockMipChain};
use crate::gpu_upload::TailSnapshot;
use crate::pixels::{FrameData, Pixels};
use crate::shelf::{PendingData, PendingWrite, TailPageMeta};
use crate::slots::Slot;
use crate::{ColorGamut, Decoded, GpuOnlyImage};

impl ImageAtlas {
    fn allocate_tail_slot(&mut self, meta: TailPageMeta, w: u32, h: u32) -> Option<(usize, u32, u32)> {
        let retain_cpu = self.backing == Backing::Cpu && matches!(meta, TailPageMeta::Rgba8);
        for (i, page) in self.pages.iter_mut().enumerate() {
            if page.is_active()
                && page.tail_meta() == Some(meta)
                && let Some((x, y)) = page.allocate_tail(w, h)
            {
                return Some((i, x, y));
            }
        }
        // Reuse an inactive non-deferred page slot when available.
        let mut reuse_idx = None;
        for i in 0..self.pages.len() {
            if !self.pages[i].is_active() && !self.is_budget_page_deferred(i) {
                reuse_idx = Some(i);
                break;
            }
        }
        let mut page = ImagePage::new_tail(meta, retain_cpu);
        let (x, y) = page.allocate_tail(w, h)?;
        let idx = if let Some(i) = reuse_idx {
            self.pages[i] = page;
            i
        } else {
            self.pages.push(page);
            self.pages.len() - 1
        };
        Some((idx, x, y))
    }

    pub(super) fn is_budget_page_deferred(&self, page: usize) -> bool {
        self.deferred_this_frame
            .iter()
            .chain(&self.deferred_prev_frame)
            .any(|&(p, ..)| p == page)
    }

    /// Places a budgeted `<= 64 px` RGBA8 tail level onto a shared `256 × 256` RGBA8 tail page.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn place_rgba_tail(
        &mut self,
        pixels: &Pixels,
        level: usize,
        w: u32,
        h: u32,
        limit: u32,
        generation: u64,
        gamut: ColorGamut,
        data: Option<FrameData>,
        decoded: Option<&Arc<Decoded>>,
        gpu_only: Option<&Arc<GpuOnlyImage>>,
        mark_drawn: bool,
    ) -> Option<(Placed, Option<f64>, Option<Held>)> {
        if w == 0 || h == 0 || w > limit || h > limit {
            return None;
        }
        let key = (pixels.id, level);
        if let Some(slot) = self.slots.get_mut(&key).filter(|s| {
            s.w == w
                && s.h == h
                && s.generation == generation
                && s.frame == 0
                && self.pages.get(s.page).is_some_and(|p| p.tail_meta() == Some(TailPageMeta::Rgba8))
        }) {
            if mark_drawn {
                slot.touched = true;
                slot.last_frame = self.frame;
                self.pages[slot.page].touched = true;
            }
            let placed = Placed {
                rect: [slot.x, slot.y, w, h],
                page: slot.page,
                premultiplied: true,
                gamut: slot.gamut,
                linear: false,
            };
            let held = Some(Held { id: pixels.id, level, generation, limit, placed });
            self.sync_gauge();
            return Some((placed, None, held));
        }

        let Some(decoded) = decoded else {
            if let Some(handle) = gpu_only {
                handle.request_reload();
            }
            return self
                .place_largest_resident_tail(pixels.id, generation, true, gamut, false, mark_drawn)
                .map(|p| (p, None, None));
        };

        // Drop any mismatched prior slot for this key.
        if let Some(old) = self.slots.remove(&mut self.pages, &key) {
            if old.touched {
                self.deferred_this_frame.push((old.page, old.x, old.y, old.w));
            } else {
                self.pages[old.page].free_rect(old.x, old.y, old.w);
            }
        }
        let (page_idx, x, y) = self.allocate_tail_slot(TailPageMeta::Rgba8, w, h)?;
        self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
        let upload_rev = self.next_upload_rev;
        self.slots.insert(
            &mut self.pages,
            key,
            Slot {
                page: page_idx,
                x,
                y,
                w,
                h,
                generation,
                upload_rev,
                frame: 0,
                live: Arc::downgrade(&pixels.inner),
                shown: false,
                touched: mark_drawn,
                last_frame: self.frame,
                relocate: false,
                gamut,
                static_rgba: false,
            },
        );
        let page = &mut self.pages[page_idx];
        if mark_drawn {
            page.touched = true;
        }
        #[cfg(debug_assertions)]
        {
            self.copies += 1;
        }
        let slot_rect = [x, y, w, h];
        if !page.data().is_empty() {
            let mip = decoded.mips.get(level)?;
            page.copy_subrect_cpu(slot_rect, [0, 0, w, h], &mip.pixels, |_| {});
            if let Some(handle) = gpu_only {
                page.record_cpu_gpu_only_write(slot_rect, handle, decoded);
            }
        } else if let Some(frame_data) = data {
            page.queue_pending(PendingWrite {
                x,
                y,
                w,
                h,
                slot_x: x,
                slot_y: y,
                slot_w: w,
                slot_h: h,
                level,
                frame: 0,
                data: PendingData::Frame(frame_data),
            });
            page.mark_dirty_rows(y, y + h);
        }
        self.sync_budget_pages();
        self.sync_gauge();
        let placed = Placed { rect: [x, y, w, h], page: page_idx, premultiplied: true, gamut, linear: false };
        let held = Some(Held { id: pixels.id, level, generation, limit, placed });
        Some((placed, None, held))
    }

    /// Places a budgeted `<= 64 px` block-compressed (ASTC/BC7) tail level onto a shared
    /// fixed-size block tail page matching `(format, srgb, premultiplied)`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn place_block_tail(
        &mut self,
        pixels: &Pixels,
        level: usize,
        w: u32,
        h: u32,
        limit: u32,
        generation: u64,
        format: BlockFormat,
        srgb: bool,
        premultiplied: bool,
        gamut: ColorGamut,
        data: Option<FrameData>,
        gpu_only: Option<&Arc<GpuOnlyImage>>,
        mark_drawn: bool,
    ) -> Option<(Placed, Option<f64>, Option<Held>)> {
        if w == 0 || h == 0 || w > limit || h > limit {
            return None;
        }
        let meta = TailPageMeta::Block { format, srgb, premultiplied };
        let key = (pixels.id, level);
        if let Some(slot) = self.slots.get_mut(&key).filter(|s| {
            s.w == w
                && s.h == h
                && s.generation == generation
                && s.frame == 0
                && self.pages.get(s.page).is_some_and(|p| p.tail_meta() == Some(meta))
        }) {
            if mark_drawn {
                slot.touched = true;
                slot.last_frame = self.frame;
                self.pages[slot.page].touched = true;
            }
            let placed = Placed {
                rect: [slot.x, slot.y, w, h],
                page: slot.page,
                premultiplied,
                gamut: slot.gamut,
                linear: !srgb,
            };
            let held = Some(Held { id: pixels.id, level, generation, limit, placed });
            self.sync_gauge();
            return Some((placed, None, held));
        }

        let Some(frame_data) = data else {
            if let Some(handle) = gpu_only {
                handle.request_reload();
            }
            return self
                .place_largest_resident_tail(pixels.id, generation, premultiplied, gamut, !srgb, mark_drawn)
                .map(|p| (p, None, None));
        };

        if let Some(old) = self.slots.remove(&mut self.pages, &key) {
            if old.touched {
                self.deferred_this_frame.push((old.page, old.x, old.y, old.w));
            } else {
                self.pages[old.page].free_rect(old.x, old.y, old.w);
            }
        }
        let (page_idx, x, y) = self.allocate_tail_slot(meta, w, h)?;
        self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
        let upload_rev = self.next_upload_rev;
        self.slots.insert(
            &mut self.pages,
            key,
            Slot {
                page: page_idx,
                x,
                y,
                w,
                h,
                generation,
                upload_rev,
                frame: 0,
                live: Arc::downgrade(&pixels.inner),
                shown: false,
                touched: mark_drawn,
                last_frame: self.frame,
                relocate: false,
                gamut,
                static_rgba: false,
            },
        );
        let page = &mut self.pages[page_idx];
        if mark_drawn {
            page.touched = true;
        }
        #[cfg(debug_assertions)]
        {
            self.copies += 1;
        }
        page.queue_pending(PendingWrite {
            x,
            y,
            w,
            h,
            slot_x: x,
            slot_y: y,
            slot_w: w,
            slot_h: h,
            level,
            frame: 0,
            data: PendingData::Frame(frame_data),
        });
        page.mark_dirty_rows(y, y + h);
        self.sync_budget_pages();
        self.sync_gauge();
        let placed = Placed { rect: [x, y, w, h], page: page_idx, premultiplied, gamut, linear: !srgb };
        let held = Some(Held { id: pixels.id, level, generation, limit, placed });
        Some((placed, None, held))
    }

    /// Ensures the primary `<= 64 px` tail of a budgeted RGBA8 head image is resident on a shared
    /// tail page while CPU pixels (or a warm-captured `TailSnapshot`) are still available.
    pub(super) fn ensure_rgba_primary_tail(
        &mut self,
        pixels: &Pixels,
        base_size: [u32; 2],
        mip_count: usize,
        limit: u32,
        generation: u64,
        gamut: ColorGamut,
        data: Option<&FrameData>,
        decoded: Option<&Arc<Decoded>>,
        gpu_only: Option<&Arc<GpuOnlyImage>>,
    ) {
        let Some((tail_lv, tw, th)) = crate::residency::first_tail_level(base_size, mip_count) else {
            return;
        };
        if self.has_resident_tail_level(pixels.id, tail_lv, generation) {
            return;
        }
        if let Some(decoded) = decoded {
            let _placed = self.place_rgba_tail(
                pixels,
                tail_lv,
                tw,
                th,
                limit,
                generation,
                gamut,
                data.cloned(),
                Some(decoded),
                gpu_only,
                false,
            );
            return;
        }
        if let Some(gpu) = pixels.gpu_slot()
            && let Some(TailSnapshot::Rgba { level, w, h, generation: g, gamut: gm, bytes }) =
                gpu.take_tail_snapshot(generation)
        {
            self.insert_rgba_tail_patch(pixels, level, w, h, g, gm, bytes);
        }
    }

    /// Ensures the primary `<= 64 px` tail of a budgeted block-compressed head image is resident
    /// on a shared block tail page while CPU blocks (or a warm-captured `TailSnapshot`) are still
    /// available.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ensure_block_primary_tail(
        &mut self,
        pixels: &Pixels,
        base_size: [u32; 2],
        mip_count: usize,
        limit: u32,
        generation: u64,
        bmeta: Option<BlockGpuOnlyMeta>,
        blocks: Option<&BlockMipChain>,
        gamut: ColorGamut,
        data: Option<&FrameData>,
        gpu_only: Option<&Arc<GpuOnlyImage>>,
    ) {
        let Some((tail_lv, tw, th)) = crate::residency::first_tail_level(base_size, mip_count) else {
            return;
        };
        if self.has_resident_tail_level(pixels.id, tail_lv, generation) {
            return;
        }
        if let Some(blocks) = blocks
            && let Some(frame_data) = data
        {
            let _placed = self.place_block_tail(
                pixels,
                tail_lv,
                tw,
                th,
                limit,
                generation,
                blocks.format,
                blocks.srgb,
                blocks.premultiplied,
                gamut,
                Some(frame_data.clone()),
                gpu_only,
                false,
            );
            return;
        }
        if let Some(gpu) = pixels.gpu_slot()
            && let Some(TailSnapshot::Block {
                level,
                w,
                h,
                generation: g,
                format,
                srgb,
                premultiplied,
                gamut: gm,
                bytes,
            }) = gpu.take_tail_snapshot(generation)
        {
            self.insert_block_tail_snapshot(pixels, level, w, h, g, format, srgb, premultiplied, gm, bytes);
        } else if let Some(_meta) = bmeta {
            // No CPU bytes or snapshot available; a future reload will populate both head and tail.
        }
    }

    fn has_resident_tail_level(&self, source_id: u64, level: usize, generation: u64) -> bool {
        self.slots.get(&(source_id, level)).is_some_and(|s| {
            s.generation == generation
                && s.frame == 0
                && self.pages.get(s.page).is_some_and(ImagePage::is_tail_page)
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_rgba_tail_patch(
        &mut self,
        pixels: &Pixels,
        level: usize,
        w: u32,
        h: u32,
        generation: u64,
        gamut: ColorGamut,
        bytes: Arc<[u8]>,
    ) {
        let Some((page_idx, x, y)) = self.allocate_tail_slot(TailPageMeta::Rgba8, w, h) else {
            return;
        };
        self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
        let upload_rev = self.next_upload_rev;
        self.slots.insert(
            &mut self.pages,
            (pixels.id, level),
            Slot {
                page: page_idx,
                x,
                y,
                w,
                h,
                generation,
                upload_rev,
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
        let page = &mut self.pages[page_idx];
        if !page.data().is_empty() {
            page.copy_subrect_cpu([x, y, w, h], [0, 0, w, h], &bytes, |_| {});
        } else {
            page.queue_pending(PendingWrite {
                x,
                y,
                w,
                h,
                slot_x: x,
                slot_y: y,
                slot_w: w,
                slot_h: h,
                level,
                frame: 0,
                data: PendingData::Patch(bytes.to_vec()),
            });
            page.mark_dirty_rows(y, y + h);
        }
        self.sync_budget_pages();
        self.sync_gauge();
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_block_tail_snapshot(
        &mut self,
        pixels: &Pixels,
        level: usize,
        w: u32,
        h: u32,
        generation: u64,
        format: BlockFormat,
        srgb: bool,
        premultiplied: bool,
        gamut: ColorGamut,
        bytes: Arc<[u8]>,
    ) {
        let meta = TailPageMeta::Block { format, srgb, premultiplied };
        let Some((page_idx, x, y)) = self.allocate_tail_slot(meta, w, h) else {
            return;
        };
        self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
        let upload_rev = self.next_upload_rev;
        self.slots.insert(
            &mut self.pages,
            (pixels.id, level),
            Slot {
                page: page_idx,
                x,
                y,
                w,
                h,
                generation,
                upload_rev,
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
        let page = &mut self.pages[page_idx];
        page.queue_pending(PendingWrite {
            x,
            y,
            w,
            h,
            slot_x: x,
            slot_y: y,
            slot_w: w,
            slot_h: h,
            level,
            frame: 0,
            data: PendingData::BlockTail { format, srgb, bytes },
        });
        page.mark_dirty_rows(y, y + h);
        self.sync_budget_pages();
        self.sync_gauge();
    }

    /// Finds the largest resident tail slot (`<= 64 px`) of `source_id` at `generation` so a
    /// re-shown image whose head was evicted draws its tail scaled up immediately (zero blanks)
    /// while its head reloads asynchronously.
    pub(super) fn place_largest_resident_tail(
        &mut self,
        source_id: u64,
        generation: u64,
        premultiplied: bool,
        gamut: ColorGamut,
        linear: bool,
        mark_drawn: bool,
    ) -> Option<Placed> {
        let best_key = self
            .slots
            .iter()
            .filter(|&(&(id, _), s)| {
                id == source_id
                    && s.generation == generation
                    && s.frame == 0
                    && self.pages.get(s.page).is_some_and(ImagePage::is_tail_page)
            })
            .max_by_key(|(_, s)| (s.w.max(s.h), s.w.saturating_mul(s.h)))
            .map(|(&k, _)| k)?;
        let slot = self.slots.get_mut(&best_key)?;
        if mark_drawn {
            slot.touched = true;
            slot.last_frame = self.frame;
            self.pages[slot.page].touched = true;
        }
        Some(Placed {
            rect: [slot.x, slot.y, slot.w, slot.h],
            page: slot.page,
            premultiplied,
            gamut: slot.gamut.max_or(gamut),
            linear,
        })
    }

    /// Drains pending compressed (or software-decoded RGBA8 fallback) tail sub-rectangle writes
    /// for a `TailPageMeta::Block` page, releasing `with_gpu_only(true)` CPU buffers once uploaded.
    #[doc(hidden)]
    pub fn drain_block_tail_uploads(
        &mut self,
        index: usize,
        force_full: bool,
        native_ok: bool,
        mut write_rect: impl FnMut(u32, u32, u32, u32, &[u8]),
    ) -> bool {
        let Some(page) = self.pages.get_mut(index) else { return false };
        let Some(TailPageMeta::Block { format, .. }) = page.tail_meta() else {
            return false;
        };
        let (bw, bh) = format.block_dimensions();
        let pending = std::mem::take(&mut page.pending);
        let mut uploaded = false;
        let mut to_release: Vec<(Arc<GpuOnlyImage>, Arc<Decoded>)> = Vec::new();
        let mut uploaded_slots: Vec<(u32, u32, u32, u32)> = Vec::new();

        for p in pending {
            match p.data {
                PendingData::Frame(FrameData::Mips(dec)) => {
                    if let Some(blocks) = dec.blocks.as_deref() {
                        if native_ok {
                            if let Some(bytes) = blocks.level_bytes(p.level) {
                                let pw = p.w.next_multiple_of(bw);
                                let ph = p.h.next_multiple_of(bh);
                                write_rect(p.x, p.y, pw, ph, bytes);
                                uploaded = true;
                                uploaded_slots.push((p.x, p.y, p.w, p.h));
                            }
                        } else if let Some((w, h, rgba)) = blocks.decode_level_raw_rgba(p.level) {
                            write_rect(p.x, p.y, w, h, &rgba);
                            uploaded = true;
                            uploaded_slots.push((p.x, p.y, p.w, p.h));
                        }
                    }
                }
                PendingData::Frame(FrameData::GpuOnly { handle, decoded: Some(dec) }) => {
                    if let Some(blocks) = dec.blocks.as_deref() {
                        if native_ok {
                            if let Some(bytes) = blocks.level_bytes(p.level) {
                                let pw = p.w.next_multiple_of(bw);
                                let ph = p.h.next_multiple_of(bh);
                                write_rect(p.x, p.y, pw, ph, bytes);
                                uploaded = true;
                                uploaded_slots.push((p.x, p.y, p.w, p.h));
                                to_release.push((handle, dec));
                            }
                        } else if let Some((w, h, rgba)) = blocks.decode_level_raw_rgba(p.level) {
                            write_rect(p.x, p.y, w, h, &rgba);
                            uploaded = true;
                            uploaded_slots.push((p.x, p.y, p.w, p.h));
                            to_release.push((handle, dec));
                        }
                    }
                }
                PendingData::BlockTail { srgb, bytes, .. } => {
                    if native_ok {
                        let pw = p.w.next_multiple_of(bw);
                        let ph = p.h.next_multiple_of(bh);
                        write_rect(p.x, p.y, pw, ph, &bytes);
                        uploaded = true;
                        uploaded_slots.push((p.x, p.y, p.w, p.h));
                    } else if let Ok(rgba) =
                        crate::ktx2::decode_blocks_to_rgba(format, p.w, p.h, &bytes, srgb, crate::MAX_ALLOC)
                    {
                        write_rect(p.x, p.y, p.w, p.h, &rgba);
                        uploaded = true;
                        uploaded_slots.push((p.x, p.y, p.w, p.h));
                    }
                }
                _ => {}
            }
        }

        if force_full {
            // Re-upload live slots that weren't just written (e.g., after texture recreation).
            let live_keys: Vec<((u64, usize), u32, u32, u32, u32)> = self
                .slots
                .iter()
                .filter(|(_, s)| {
                    s.page == index
                        && !uploaded_slots.contains(&(s.x, s.y, s.w, s.h))
                })
                .map(|(&k, s)| (k, s.x, s.y, s.w, s.h))
                .collect();
            for ((id, level), x, y, w, h) in live_keys {
                let Some(slot) = self.slots.get(&(id, level)) else { continue };
                let Some(inner) = slot.live.upgrade() else { continue };
                let data = {
                    let frame = inner.frame.lock().unwrap_or_else(|e| e.into_inner());
                    frame.data.clone()
                };
                match data {
                    FrameData::Mips(dec) | FrameData::GpuOnly { decoded: Some(dec), .. } => {
                        if let Some(blocks) = dec.blocks.as_deref() {
                            if native_ok {
                                if let Some(bytes) = blocks.level_bytes(level) {
                                    write_rect(x, y, w.next_multiple_of(bw), h.next_multiple_of(bh), bytes);
                                    uploaded = true;
                                }
                            } else if let Some((dw, dh, rgba)) = blocks.decode_level_raw_rgba(level) {
                                write_rect(x, y, dw, dh, &rgba);
                                uploaded = true;
                            }
                        }
                    }
                    FrameData::GpuOnly { handle, decoded: None } => {
                        handle.request_reload();
                    }
                    _ => {}
                }
            }
        }

        if let Some(page) = self.pages.get_mut(index) {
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
        uploaded
    }
}

trait ColorGamutExt {
    fn max_or(self, fallback: ColorGamut) -> ColorGamut;
}

impl ColorGamutExt for ColorGamut {
    #[inline]
    fn max_or(self, fallback: ColorGamut) -> ColorGamut {
        match self {
            ColorGamut::Srgb => fallback,
            other => other,
        }
    }
}