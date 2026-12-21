//! Fixed-size shared tail shelf pages (`<= 64 px` RGBA8 and ASTC/BC7 mip levels) for budgeted
//! [`ImageAtlas`] residency.
//!
//! When a live off-UI-thread GPU upload worker is active, tail pages live in a single per-device
//! pool shared by every window on that device (`ImagePage::new_shared_tail`), with zero UI-thread
//! texture creation, zero UI-thread writes, and zero CPU tail snapshots (#6505). On CPU-only tests
//! and `wasm32`, per-atlas fixed-size fallback tail pages (`256 × 256` RGBA8, `512 × 512`-aligned
//! block) preserve exact parity with O(1) per-source tail lookup.

use std::sync::Arc;

use super::{Backing, Held, ImageAtlas, ImagePage, Placed};
use crate::blocks::{BlockFormat, BlockGpuOnlyMeta, BlockMipChain};
use crate::gpu_upload::PublishedTail;
use crate::pixels::{FrameData, Pixels};
use crate::shelf::{PendingData, PendingWrite, SharedTailPageRef, TailPageMeta};
use crate::slots::{Slot, SlotExposure};
use crate::{ColorGamut, Decoded, GpuOnlyImage};

impl ImageAtlas {
    /// Looks up the largest live device-shared published tail for `(pixels, generation)` in O(1).
    pub(super) fn lookup_published_tail(
        &self,
        pixels: &Pixels,
        generation: u64,
    ) -> Option<PublishedTail> {
        let gpu = pixels.gpu_slot()?;
        match self.gpu_device_key {
            Some(dk) => gpu.get_tail(dk, generation),
            None => gpu.get_any_live_tail(generation),
        }
    }

    /// Looks up the exact live device-shared published tail mip `level` for `(pixels, generation)`.
    pub(super) fn lookup_published_tail_level(
        &self,
        pixels: &Pixels,
        generation: u64,
        level: usize,
    ) -> Option<PublishedTail> {
        let gpu = pixels.gpu_slot()?;
        match self.gpu_device_key {
            Some(dk) => gpu.get_tail_level(dk, generation, level),
            None => gpu.get_any_live_tail_level(generation, level),
        }
    }

    /// Routes any `<= 64 px` tail mip `level` through the device-shared tail pool when a live
    /// device uploader or published tail exists, returning `Some(result)` if handled (preventing
    /// any UI-thread fallback tail upload) or `None` to use per-atlas CPU/`wasm32` fallback.
    #[allow(clippy::too_many_arguments)]
    fn try_place_device_tail(&mut self, pixels: &Pixels, level: usize, limit: u32, generation: u64, opaque: bool, mark_drawn: bool) -> Option<Option<(Placed, Option<f64>, Option<Held>)>> {
        if let Some(tail) = self.lookup_published_tail_level(pixels, generation, level) {
            return Some(self.place_published_tail(pixels, tail, limit, opaque, mark_drawn));
        }
        if self.backing == Backing::Gpu
            && let Some(device_key) = self.gpu_device_key
            && crate::gpu_upload::has_live_uploader(device_key)
        {
            let _ = crate::gpu_upload::dispatch_gpu_tail_level_for_pixels(pixels, device_key, level);
            if let Some(tail) = self.lookup_published_tail_level(pixels, generation, level) {
                return Some(self.place_published_tail(pixels, tail, limit, opaque, mark_drawn));
            }
            if let Some(fallback) = self.lookup_published_tail(pixels, generation) {
                return Some(
                    self.place_published_tail(pixels, fallback, limit, opaque, mark_drawn)
                        .map(|(p, _, _)| (p, None, None)),
                );
            }
            return Some(None);
        }
        if let Some(fallback) = self.lookup_published_tail(pixels, generation) {
            return Some(
                self.place_published_tail(pixels, fallback, limit, opaque, mark_drawn)
                    .map(|(p, _, _)| (p, None, None)),
            );
        }
        None
    }

    /// Binds a device-shared GPU tail (`PublishedTail`) into this atlas in O(1) with zero CPU
    /// copies and zero UI-thread GPU writes.
    pub(super) fn place_published_tail(&mut self, pixels: &Pixels, tail: PublishedTail, limit: u32, opaque: bool, mark_drawn: bool) -> Option<(Placed, Option<f64>, Option<Held>)> {
        if !tail.is_live() {
            return None;
        }
        let [x, y, w, h] = tail.rect;
        if w == 0 || h == 0 || w > limit || h > limit {
            return None;
        }
        let (premultiplied, linear) = match tail.meta {
            TailPageMeta::Rgba8 => (true, false),
            TailPageMeta::Block { srgb, premultiplied, .. } => (premultiplied, !srgb),
        };
        let pool_key = (tail.device_key, tail.page_id);
        let page_idx = if let Some(&existing) = self.shared_tail_pages.get(&pool_key)
            && self.pages.get(existing).is_some_and(|p| {
                p.is_active()
                    && p.shared_tail_ref().is_some_and(|r| {
                        r.device_key == tail.device_key
                            && r.tail_page_id == tail.page_id
                            && r.is_live()
                    })
            })
        {
            existing
        } else {
            let shared_ref = SharedTailPageRef {
                device_key: tail.device_key,
                tail_page_id: tail.page_id,
                texture: tail.page_texture,
                alive: tail.alive,
            };
            let page = ImagePage::new_shared_tail(
                tail.page_size[0],
                tail.page_size[1],
                tail.meta,
                shared_ref,
            );
            let idx = if let Some(i) = self.pop_free_page() {
                self.pages[i] = page;
                i
            } else {
                self.pages.push(page);
                self.pages.len() - 1
            };
            self.shared_tail_pages.insert(pool_key, idx);
            self.mark_page_dirty(idx);
            idx
        };

        let key = (pixels.id, tail.level);
        let matches = self.slots.get(&key).is_some_and(|s| {
            s.page == page_idx
                && s.x == x
                && s.y == y
                && s.w == w
                && s.h == h
                && s.generation == tail.generation
                && s.frame == 0
        });
        if !matches {
            if let Some(old) = self.remove_indexed_slot(&key) {
                if old.exposure.is_touched() {
                    self.deferred_this_frame.push((old.page, old.x, old.y, old.w));
                } else {
                    self.pages[old.page].free_rect(old.x, old.y, old.w);
                    if self.pages[old.page].live_slots == 0 && !self.is_budget_page_deferred(old.page) {
                        self.empty_page_at(old.page);
                    }
                }
            }
            self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
            let upload_rev = self.next_upload_rev;
            self.insert_indexed_slot(
                key,
                Slot {
                    page: page_idx,
                    x,
                    y,
                    w,
                    h,
                    generation: tail.generation,
                    gpu_alloc_id: 0,
                    upload_rev,
                    frame: 0,
                    live: Arc::downgrade(&pixels.inner),
                    exposure: SlotExposure::from_touched(mark_drawn),
                    last_frame: self.frame,
                    relocate: false,
                    gamut: tail.gamut,
                    static_rgba: false,
                    gpu_only_reloadable: false,
                },
            );
        } else if mark_drawn {
            let _ = self.touch_slot_key(key);
        }

        let placed = Placed { rect: [x, y, w, h], page: page_idx, premultiplied, gamut: tail.gamut, linear, opaque: opaque && matches!(tail.meta, TailPageMeta::Rgba8) };
        let held = Some(Held { id: pixels.id, level: tail.level, generation: tail.generation, gpu_alloc_id: 0, limit, placed });
        self.sync_gauge();
        Some((placed, None, held))
    }

    fn allocate_tail_slot(&mut self, meta: TailPageMeta, w: u32, h: u32) -> Option<(usize, u32, u32)> {
        let retain_cpu = self.backing == Backing::Cpu && matches!(meta, TailPageMeta::Rgba8);
        for (i, page) in self.pages.iter_mut().enumerate() {
            if page.is_active()
                && !page.is_shared_tail_page()
                && page.tail_meta() == Some(meta)
                && let Some((x, y)) = page.allocate_tail(w, h)
            {
                self.mark_page_dirty(i);
                return Some((i, x, y));
            }
        }
        let mut page = ImagePage::new_tail(meta, retain_cpu);
        let (x, y) = page.allocate_tail(w, h)?;
        if retain_cpu {
            self.has_cpu_page_data = true;
        }
        let idx = if let Some(i) = self.pop_free_page() {
            self.pages[i] = page;
            i
        } else {
            self.pages.push(page);
            self.pages.len() - 1
        };
        self.budget_pages_dirty = true;
        self.mark_page_dirty(idx);
        Some((idx, x, y))
    }

    pub(super) fn is_budget_page_deferred(&self, page: usize) -> bool {
        self.deferred_this_frame
            .iter()
            .chain(&self.deferred_prev_frame)
            .any(|&(p, ..)| p == page)
    }

    fn drop_existing_tail_slot(&mut self, key: &(u64, usize)) {
        if let Some(old) = self.remove_indexed_slot(key) {
            if old.exposure.is_touched() {
                self.deferred_this_frame.push((old.page, old.x, old.y, old.w));
            } else {
                self.pages[old.page].free_rect(old.x, old.y, old.w);
                if self.pages[old.page].live_slots == 0 && !self.is_budget_page_deferred(old.page) {
                    self.empty_page_at(old.page);
                }
            }
        }
    }

    /// Places a budgeted `<= 64 px` RGBA8 tail level, adopting a device-shared GPU tail in O(1)
    /// when available or falling back to a per-atlas `256 × 256` RGBA8 tail page.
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
        opaque: bool,
        data: Option<FrameData>,
        decoded: Option<&Arc<Decoded>>,
        gpu_only: Option<&Arc<GpuOnlyImage>>,
        mark_drawn: bool,
    ) -> Option<(Placed, Option<f64>, Option<Held>)> {
        if w == 0 || h == 0 || w > limit || h > limit {
            return None;
        }
        if let Some(placed) = self.try_place_device_tail(pixels, level, limit, generation, opaque, mark_drawn) {
            return placed;
        }
        let key = (pixels.id, level);
        let hit = self
            .slots
            .get(&key)
            .filter(|s| {
                s.w == w
                    && s.h == h
                    && s.generation == generation
                    && s.frame == 0
                    && self
                        .pages
                        .get(s.page)
                        .is_some_and(|p| p.tail_meta() == Some(TailPageMeta::Rgba8))
            })
            .map(|s| (s.page, s.x, s.y, s.gamut));
        if let Some((page_idx, x, y, slot_gamut)) = hit {
            if mark_drawn {
                let _ = self.touch_slot_key(key);
            }
            let placed = Placed {
                rect: [x, y, w, h],
                page: page_idx,
                premultiplied: true,
                gamut: slot_gamut,
                linear: false,
                opaque,
            };
            let held = Some(Held { id: pixels.id, level, generation, gpu_alloc_id: 0, limit, placed });
            self.sync_gauge();
            return Some((placed, None, held));
        }

        let Some(decoded) = decoded else {
            if let Some(handle) = gpu_only {
                handle.request_reload();
            }
            return self
                .place_largest_resident_tail(pixels, generation, limit, true, gamut, false, opaque, mark_drawn)
                .map(|p| (p, None, None));
        };

        self.drop_existing_tail_slot(&key);
        let (page_idx, x, y) = self.allocate_tail_slot(TailPageMeta::Rgba8, w, h)?;
        self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
        let upload_rev = self.next_upload_rev;
        self.insert_indexed_slot(
            key,
            Slot {
                page: page_idx,
                x,
                y,
                w,
                h,
                generation,
                gpu_alloc_id: 0,
                upload_rev,
                frame: 0,
                live: Arc::downgrade(&pixels.inner),
                exposure: SlotExposure::from_touched(mark_drawn),
                last_frame: self.frame,
                relocate: false,
                gamut,
                static_rgba: false,
                gpu_only_reloadable: false,
            },
        );
        let page = &mut self.pages[page_idx];
        self.copies += 1;
        let slot_rect = [x, y, w, h];
        if !page.data().is_empty() {
            let mip = decoded.mips.get(level)?;
            page.copy_subrect_cpu(slot_rect, [0, 0, w, h], &mip.pixels, |_| {});
            if let Some(handle) = gpu_only {
                page.record_cpu_gpu_only_write(slot_rect, handle, decoded);
            }
            self.has_cpu_page_data = true;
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
                level, frame: 0, disjoint: false,
                data: PendingData::Frame(frame_data),
            });
            page.mark_dirty_rows(y, y + h);
        }
        self.mark_page_dirty(page_idx);
        self.sync_budget_pages();
        self.sync_gauge();
        let placed = Placed { rect: [x, y, w, h], page: page_idx, premultiplied: true, gamut, linear: false, opaque };
        let held = Some(Held { id: pixels.id, level, generation, gpu_alloc_id: 0, limit, placed });
        Some((placed, None, held))
    }

    /// Places a budgeted `<= 64 px` block-compressed (ASTC/BC7) tail level, adopting a
    /// device-shared GPU tail in O(1) when available or falling back to a per-atlas fixed block
    /// tail page.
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
        if let Some(placed) = self.try_place_device_tail(pixels, level, limit, generation, false, mark_drawn) {
            return placed;
        }
        let meta = TailPageMeta::Block { format, srgb, premultiplied };
        let key = (pixels.id, level);
        let hit = self
            .slots
            .get(&key)
            .filter(|s| {
                s.w == w
                    && s.h == h
                    && s.generation == generation
                    && s.frame == 0
                    && self.pages.get(s.page).is_some_and(|p| p.tail_meta() == Some(meta))
            })
            .map(|s| (s.page, s.x, s.y, s.gamut));
        if let Some((page_idx, x, y, slot_gamut)) = hit {
            if mark_drawn {
                let _ = self.touch_slot_key(key);
            }
            let placed = Placed {
                rect: [x, y, w, h],
                page: page_idx,
                premultiplied,
                gamut: slot_gamut,
                linear: !srgb,
                opaque: false,
            };
            let held = Some(Held { id: pixels.id, level, generation, gpu_alloc_id: 0, limit, placed });
            self.sync_gauge();
            return Some((placed, None, held));
        }

        let Some(frame_data) = data else {
            if let Some(handle) = gpu_only {
                handle.request_reload();
            }
            return self
                .place_largest_resident_tail(
                    pixels,
                    generation,
                    limit,
                    premultiplied,
                    gamut,
                    !srgb,
                    false,
                    mark_drawn,
                )
                .map(|p| (p, None, None));
        };

        self.drop_existing_tail_slot(&key);
        let (page_idx, x, y) = self.allocate_tail_slot(meta, w, h)?;
        self.next_upload_rev = self.next_upload_rev.wrapping_add(1).max(1);
        let upload_rev = self.next_upload_rev;
        self.insert_indexed_slot(
            key,
            Slot {
                page: page_idx,
                x,
                y,
                w,
                h,
                generation,
                gpu_alloc_id: 0,
                upload_rev,
                frame: 0,
                live: Arc::downgrade(&pixels.inner),
                exposure: SlotExposure::from_touched(mark_drawn),
                last_frame: self.frame,
                relocate: false,
                gamut,
                static_rgba: false,
                gpu_only_reloadable: false,
            },
        );
        let page = &mut self.pages[page_idx];
        self.copies += 1;
        page.queue_pending(PendingWrite {
            x,
            y,
            w,
            h,
            slot_x: x,
            slot_y: y,
            slot_w: w,
            slot_h: h,
            level, frame: 0, disjoint: false,
            data: PendingData::Frame(frame_data),
        });
        page.mark_dirty_rows(y, y + h);
        self.mark_page_dirty(page_idx);
        self.sync_budget_pages();
        self.sync_gauge();
        let placed = Placed { rect: [x, y, w, h], page: page_idx, premultiplied, gamut, linear: !srgb, opaque: false };
        let held = Some(Held { id: pixels.id, level, generation, gpu_alloc_id: 0, limit, placed });
        Some((placed, None, held))
    }

    /// Ensures the primary `<= 64 px` tail of a budgeted RGBA8 head image is resident when running
    /// without a device-shared GPU tail (CPU-only tests / `wasm32`). No-op in O(1) when a
    /// device-shared GPU tail is already published in VRAM.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ensure_rgba_primary_tail(
        &mut self,
        pixels: &Pixels,
        base_size: [u32; 2],
        mip_count: usize,
        limit: u32,
        generation: u64,
        gamut: ColorGamut,
        opaque: bool,
        data: Option<&FrameData>,
        decoded: Option<&Arc<Decoded>>,
        gpu_only: Option<&Arc<GpuOnlyImage>>,
    ) {
        if self.lookup_published_tail(pixels, generation).is_some() {
            return;
        }
        if self.backing == Backing::Gpu
            && let Some(device_key) = self.gpu_device_key
            && crate::gpu_upload::has_live_uploader(device_key)
        {
            return;
        }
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
                opaque,
                data.cloned(),
                Some(decoded),
                gpu_only,
                false,
            );
        }
    }

    /// Ensures the primary `<= 64 px` tail of a budgeted block-compressed head image is resident
    /// when running without a device-shared GPU tail (CPU-only tests / `wasm32`). No-op in O(1)
    /// when a device-shared GPU tail is already published in VRAM.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ensure_block_primary_tail(
        &mut self,
        pixels: &Pixels,
        base_size: [u32; 2],
        mip_count: usize,
        limit: u32,
        generation: u64,
        _bmeta: Option<BlockGpuOnlyMeta>,
        blocks: Option<&BlockMipChain>,
        gamut: ColorGamut,
        data: Option<&FrameData>,
        gpu_only: Option<&Arc<GpuOnlyImage>>,
    ) {
        if self.lookup_published_tail(pixels, generation).is_some() {
            return;
        }
        if self.backing == Backing::Gpu
            && let Some(device_key) = self.gpu_device_key
            && crate::gpu_upload::has_live_uploader(device_key)
        {
            return;
        }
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
        }
    }

    fn has_resident_tail_level(&self, source_id: u64, level: usize, generation: u64) -> bool {
        self.slots.get(&(source_id, level)).is_some_and(|s| {
            s.generation == generation
                && s.frame == 0
                && self.pages.get(s.page).is_some_and(ImagePage::is_tail_page)
        })
    }

    /// Finds the largest resident tail (`<= 64 px`) of `pixels` at `generation` in strictly O(1)
    /// time (never scanning `self.slots`, #6505), preferring the device-shared GPU tail pool and
    /// falling back to `tail_slots_by_source` on CPU-only / `wasm32` paths.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn place_largest_resident_tail(
        &mut self,
        pixels: &Pixels,
        generation: u64,
        limit: u32,
        premultiplied: bool,
        gamut: ColorGamut,
        linear: bool,
        opaque: bool,
        mark_drawn: bool,
    ) -> Option<Placed> {
        if let Some(tail) = self.lookup_published_tail(pixels, generation)
            && let Some((placed, _, _)) = self.place_published_tail(pixels, tail, limit, opaque, mark_drawn)
        {
            return Some(placed);
        }
        let source_id = pixels.id;
        let levels = self.tail_slots_by_source.get(&source_id)?;
        let best_key = levels
            .iter()
            .filter_map(|&lv| {
                let key = (source_id, lv);
                let s = self.slots.get(&key)?;
                (s.generation == generation
                    && s.frame == 0
                    && self.pages.get(s.page).is_some_and(ImagePage::is_tail_page))
                .then_some((key, s.w.max(s.h), s.w.saturating_mul(s.h)))
            })
            .max_by_key(|&(_, max_side, area)| (max_side, area))
            .map(|(k, _, _)| k)?;
        if mark_drawn {
            let _ = self.touch_slot_key(best_key);
        }
        let slot = self.slots.get(&best_key)?;
        Some(Placed {
            rect: [slot.x, slot.y, slot.w, slot.h],
            page: slot.page,
            premultiplied,
            gamut: slot.gamut.max_or(gamut),
            linear,
            opaque,
        })
    }

    /// Drains pending compressed (or software-decoded RGBA8 fallback) tail sub-rectangle writes
    /// for a `TailPageMeta::Block` page (including foreign-device shared tail fallbacks when
    /// `force_full` is set). Validates every queued rect via `check_rect(x, y, w, h, byte_len)`
    /// (plus mip-count and block-alignment bounds) before calling `write_rect`, and releases
    /// `with_gpu_only(true)` CPU buffers only when `write_rect` returns `true`.
    #[doc(hidden)]
    #[inline]
    pub fn drain_block_tail_uploads(
        &mut self,
        index: usize,
        force_full: bool,
        native_ok: bool,
        mut check_rect: impl FnMut(u32, u32, u32, u32, usize) -> bool,
        mut write_rect: impl FnMut(u32, u32, u32, u32, &[u8]) -> bool,
    ) -> bool {
        self.drain_block_tail_uploads_dyn(index, force_full, native_ok, &mut check_rect, &mut write_rect)
    }

    #[inline(never)]
    fn drain_block_tail_uploads_dyn(
        &mut self, index: usize, force_full: bool, native_ok: bool,
        check_rect: &mut dyn FnMut(u32, u32, u32, u32, usize) -> bool,
        write_rect: &mut dyn FnMut(u32, u32, u32, u32, &[u8]) -> bool,
    ) -> bool {
        struct TailWrite {
            rect: (u32, u32, u32, u32),
            level: usize,
            dec: Arc<Decoded>,
            gpu_only: Option<Arc<GpuOnlyImage>>,
        }
        let Some(page) = self.pages.get_mut(index) else { return false };
        if page.is_shared_tail_page() && !force_full {
            return false;
        }
        let Some(TailPageMeta::Block { format, .. }) = page.tail_meta() else {
            return false;
        };
        if !format.is_valid() {
            self.clear_page_uploads(index);
            return false;
        }
        let (bw, bh) = format.block_dimensions();
        let pending = std::mem::take(&mut page.pending);
        let has_level = |b: &BlockMipChain, lv: usize| {
            if native_ok { b.level_bytes(lv).is_some() } else { b.level_dimensions(lv).is_some() }
        };
        let mut items: Vec<TailWrite> = Vec::new();
        for p in pending {
            let (dec, gpu_only) = match p.data {
                PendingData::Frame(FrameData::Mips(dec)) => (dec, None),
                PendingData::Frame(FrameData::GpuOnly { handle, decoded: Some(dec) }) => (dec, Some(handle)),
                _ => continue,
            };
            if dec.blocks.as_deref().is_some_and(|b| has_level(b, p.level)) {
                items.push(TailWrite { rect: (p.x, p.y, p.w, p.h), level: p.level, dec, gpu_only });
            }
        }
        let mut had_missing_gpu_only = false;
        if force_full {
            let live_keys: Vec<((u64, usize), (u32, u32, u32, u32))> = self
                .slots
                .iter()
                .filter(|(_, s)| s.page == index && !items.iter().any(|it| it.rect == (s.x, s.y, s.w, s.h)))
                .map(|(&k, s)| (k, (s.x, s.y, s.w, s.h)))
                .collect();
            for ((id, level), rect) in live_keys {
                let Some(inner) = self.slots.get(&(id, level)).and_then(|s| s.live.upgrade()) else { continue };
                let data = inner.frame.lock().unwrap_or_else(|e| e.into_inner()).data.clone();
                let (dec, gpu_only) = match data {
                    FrameData::Mips(dec) => (dec, None),
                    FrameData::GpuOnly { handle, decoded: Some(dec) } => (dec, Some(handle)),
                    FrameData::GpuOnly { handle, decoded: None } => {
                        if let Some(slot) = self.slots.get_mut(&(id, level)) { slot.generation = 0; }
                        handle.request_reload();
                        had_missing_gpu_only = true;
                        continue;
                    }
                    _ => continue,
                };
                if dec.blocks.as_deref().is_some_and(|b| has_level(b, level)) {
                    items.push(TailWrite { rect, level, dec, gpu_only });
                }
            }
        }
        let all_valid = items.iter().all(|it| {
            let (x, y, w, h) = it.rect;
            it.dec.blocks.as_deref().is_some_and(|b| {
                let mips_ok = b.level_dimensions(0).is_none_or(|(lw, lh)| {
                    lw > 0 && lh > 0 && b.mip_count() <= (u32::BITS - lw.max(lh).leading_zeros()) as usize
                });
                mips_ok && if native_ok {
                    b.level_bytes(it.level).is_none_or(|bytes| {
                        w.checked_next_multiple_of(bw)
                            .zip(h.checked_next_multiple_of(bh))
                            .is_some_and(|(pw, ph)| check_rect(x, y, pw, ph, bytes.len()))
                    })
                } else {
                    b.level_dimensions(it.level).is_none_or(|(dw, dh)| {
                        (dw as usize)
                            .checked_mul(dh as usize)
                            .and_then(|n| n.checked_mul(4))
                            .is_some_and(|len| check_rect(x, y, dw, dh, len))
                    })
                }
            })
        });
        let (mut uploaded, mut had_rejected) = (false, !all_valid);
        let mut to_release: Vec<(Arc<GpuOnlyImage>, Arc<Decoded>)> = Vec::new();
        if all_valid {
            for it in items {
                let (x, y, w, h) = it.rect;
                let Some(b) = it.dec.blocks.as_deref() else { continue };
                let wrote = if native_ok {
                    b.level_bytes(it.level).map(|bytes| {
                        w.checked_next_multiple_of(bw)
                            .zip(h.checked_next_multiple_of(bh))
                            .is_some_and(|(pw, ph)| write_rect(x, y, pw, ph, bytes))
                    })
                } else {
                    b.decode_level_raw_rgba(it.level).map(|(dw, dh, rgba)| write_rect(x, y, dw, dh, &rgba))
                };
                match wrote {
                    Some(true) => {
                        uploaded = true;
                        if let Some(handle) = it.gpu_only { to_release.push((handle, it.dec)); }
                    }
                    Some(false) => had_rejected = true,
                    None => {}
                }
            }
        }
        if let Some(page) = self.pages.get_mut(index) {
            page.dirty = None;
            page.full_upload = had_missing_gpu_only && !had_rejected;
            page.resized = false;
            page.gpu_uploaded = !had_missing_gpu_only && !had_rejected;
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