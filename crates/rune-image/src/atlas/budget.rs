//! Budgeted GPU image residency placement, O(1) head/tail lookup, rest/unseen demotion, and OS
//! memory-pressure trimming for [`ImageAtlas`].

use std::sync::Arc;

use rune_core::{FxHashMap, FxHashSet};

mod lifecycle;

use super::{Backing, Held, ImageAtlas, ImagePage, Placed};
use crate::animated::clock::AnimClock;
use crate::blocks::BlockGpuOnlyMeta;
use crate::pixels::{FrameData, Pixels};
use crate::place::ImageFilter;
use crate::residency::{
    self, GpuBudget, GpuHeadControl, HeadLookup, HeadRegistration,
};
use crate::{ColorGamut, Decoded, GpuOnlyImage};

impl Default for ImageAtlas {
    fn default() -> Self {
        Self {
            pages: Vec::new(),
            slots: crate::slots::Slots::default(),
            starts: FxHashMap::default(),
            anim_clock: AnimClock::default(),
            frame: 0,
            next_upload_rev: 0,
            deferred_this_frame: Vec::new(),
            deferred_prev_frame: Vec::new(),
            backing: Backing::default(),
            gpu_device_key: None,
            gpu_pins: crate::gpu_upload::GpuPinSet::default(),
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
            touched_cached: Vec::new(),
            touched_cached_index: FxHashMap::default(),
            shown_cached: Vec::new(),
            head_slots_by_source: FxHashMap::default(),
            tail_slots_by_source: FxHashMap::default(),
            shared_tail_pages: FxHashMap::default(),
            residency_event_cursor: if rune_core::render_used::image_used() {
                crate::residency::current_event_seq()
            } else {
                0
            },
            unmanaged_slots: FxHashSet::default(),
            unmanaged_pages: FxHashSet::default(),
            budget_pages_dirty: false,
            budget_indices_dirty: false,
            budget_scratch: Default::default(),
            gauge: procwatch::Lease::empty(&crate::IMAGE_CACHES_GAUGE),
            copies: 0,
            #[cfg(test)]
            last_lock_hold: std::time::Duration::ZERO,
            #[cfg(test)]
            frame_locks: 0,
            #[cfg(all(any(test, feature = "test-hooks"), not(all(target_arch = "wasm32", target_os = "unknown"))))]
            test_gpu_epoch: crate::gpu_upload::test_scope::current_thread_epoch(),
        }
    }
}

impl ImageAtlas {
    #[doc(hidden)]
    #[inline]
    pub fn is_gpu_budget_active(&self) -> bool {
        self.gpu_budget_active()
    }

    #[inline]
    pub(super) fn budget_scope(&self) -> u64 {
        self.gpu_device_key
            .map_or_else(|| residency::atlas_scope(self.atlas_id), residency::device_scope)
    }

    /// Current non-volatile resident head GPU bytes associated with this atlas (heads in its
    /// device or atlas scope when a budget is active, or total logical atlas page bytes when no
    /// budget is configured).
    pub fn resident_bytes(&self) -> u64 {
        if self.gpu_budget_active() {
            residency::resident_bytes_for_atlas(self.atlas_id, self.budget_scope())
        } else {
            self.total_bytes() as u64
        }
    }

    /// Returns the currently configured process-wide GPU residency budget, if any.
    pub fn residency_budget(&self) -> Option<GpuBudget> {
        residency::gpu_budget()
    }

    /// Attaches a renderer-owned [`GpuHeadControl`] handle and exact GPU logical byte size to a
    /// budgeted standalone/block head texture uploaded synchronously on this atlas.
    #[doc(hidden)]
    pub fn attach_budget_head_control(
        &self,
        source_id: u64,
        generation: u64,
        bytes: u64,
        control: Arc<dyn GpuHeadControl>,
        supports_purgeable: bool,
    ) {
        if !self.gpu_budget_active() {
            return;
        }
        residency::attach_head_control(
            self.budget_scope(),
            source_id,
            generation,
            bytes,
            control,
            supports_purgeable,
        );
    }

    /// Synchronizes this atlas's fallback per-atlas tail pages and unmanaged `Pixels` pages with
    /// the process-wide [`crate::GpuStats`] ledger. Skips in O(1) when unchanged; device-shared
    /// tail pages are accounted globally by the device tail pool.
    pub(super) fn sync_budget_pages(&mut self) {
        if !self.gpu_budget_active() || !self.budget_pages_dirty {
            return;
        }
        self.budget_pages_dirty = false;
        let mut tails = Vec::new();
        let mut unmanaged = Vec::new();
        for page in &self.pages {
            if !page.is_active() {
                continue;
            }
            if page.is_tail_page() {
                if !page.is_shared_tail_page() {
                    tails.push((page.page_id(), page.tail_page_bytes()));
                }
            } else if !page.is_standalone_image() {
                unmanaged.push((page.page_id(), page.pixel_bytes() as u64));
            }
        }
        residency::sync_atlas_pages(self.atlas_id, &tails, &unmanaged);
    }

    /// Drops any standalone/block head slots belonging to `source_id` in this atlas in O(1) time
    /// via `head_slots_by_source`, leaving its shared tail slots untouched.
    pub(super) fn drop_head_slots_for_source(&mut self, source_id: u64) {
        self.gpu_pins.clear_awaiting_replacement(source_id);
        let Some(levels) = self.head_slots_by_source.remove(&source_id) else {
            return;
        };
        for level in levels {
            let key = (source_id, level);
            if let Some(s) = self.slots.remove(&mut self.pages, &key) {
                if s.exposure.is_touched() {
                    self.deferred_this_frame.push((s.page, s.x, s.y, s.w));
                } else {
                    self.pages[s.page].free_rect(s.x, s.y, s.w);
                    if self.pages[s.page].live_slots == 0 && !self.is_budget_page_deferred(s.page) {
                        self.empty_page_at(s.page);
                    }
                }
            }
        }
    }

    /// Checks whether `held` (from `PaintKeep`) still references a non-volatile resident head when
    /// a budget is active. Non-head slots (tails and unmanaged shelves) always return `true`.
    pub(super) fn is_held_budget_valid(
        &self,
        source_id: u64,
        page: usize,
        generation: u64,
        gpu_alloc_id: u64,
    ) -> bool {
        if !self.gpu_budget_active() {
            return true;
        }
        if !self.pages.get(page).is_some_and(ImagePage::is_standalone_image) {
            return true;
        }
        residency::is_head_resident(self.budget_scope(), source_id, generation, gpu_alloc_id)
    }

    /// Refreshes global LRU recency and `drawn_this_frame` pinning when `PaintKeep::hold` reuses a
    /// head slot without going through `place_at_inner`.
    pub(super) fn touch_held_budget_head(&self, source_id: u64, page: usize, generation: u64) {
        if !self.gpu_budget_active() {
            return;
        }
        if self.pages.get(page).is_some_and(ImagePage::is_standalone_image) {
            let _lookup = residency::touch_or_promote_head(
                self.budget_scope(),
                source_id,
                generation,
                self.atlas_id,
            );
        }
    }

    /// Dispatches static `ImageCache` images through the budgeted head/tail pipeline.
    /// Returns `None` for non-cache `Pixels`, animated images, or empty frames so the caller
    /// continues on the standard shelf/animation path.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_place_budgeted(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        filter: ImageFilter,
        limit: u32,
        generation: u64,
        data: &FrameData,
        pre_uploaded: bool,
    ) -> Option<Option<(Placed, Option<f64>, Option<Held>)>> {
        match data {
            FrameData::Mips(decoded) if decoded.motion.is_none() => {
                if decoded.blocks.is_some() {
                    Some(self.place_budgeted_block(
                        pixels,
                        drawn,
                        filter,
                        limit,
                        generation,
                        data.clone(),
                        Some(decoded),
                        None,
                        None,
                        pre_uploaded,
                    ))
                } else {
                    Some(self.place_budgeted_rgba(
                        pixels,
                        drawn,
                        filter,
                        limit,
                        generation,
                        data.clone(),
                        Some(decoded),
                        None,
                        pre_uploaded,
                    ))
                }
            }
            FrameData::GpuOnly { handle, decoded } => {
                if let Some(bmeta) = handle.meta.block {
                    Some(self.place_budgeted_block(
                        pixels,
                        drawn,
                        filter,
                        limit,
                        generation,
                        data.clone(),
                        decoded.as_ref(),
                        Some(handle),
                        Some(bmeta),
                        pre_uploaded,
                    ))
                } else {
                    Some(self.place_budgeted_rgba(
                        pixels,
                        drawn,
                        filter,
                        limit,
                        generation,
                        data.clone(),
                        decoded.as_ref(),
                        Some(handle),
                        pre_uploaded,
                    ))
                }
            }
            _ => None,
        }
    }

    /// Budgeted placement for a block-compressed (`ASTC` / `BC7`) image from `ImageCache`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn place_budgeted_block(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        filter: ImageFilter,
        limit: u32,
        generation: u64,
        data: FrameData,
        blocks: Option<&Arc<Decoded>>,
        gpu_only: Option<&Arc<GpuOnlyImage>>,
        bmeta: Option<BlockGpuOnlyMeta>,
        pre_uploaded: bool,
    ) -> Option<(Placed, Option<f64>, Option<Held>)> {
        let block_chain = blocks.and_then(|d| d.blocks.as_deref());
        let (base_size, mip_count, format, srgb, premultiplied, gamut) = if let Some(bc) = block_chain {
            (
                bc.size,
                bc.mip_count(),
                bc.format,
                bc.srgb,
                bc.premultiplied,
                blocks.map_or(ColorGamut::Srgb, |d| d.gamut),
            )
        } else if let (Some(h), Some(bm)) = (gpu_only, bmeta) {
            (h.meta.size, bm.mip_count, bm.format, bm.srgb, bm.premultiplied, h.meta.gamut)
        } else {
            return None;
        };
        let (level, mw, mh) = if let Some(bc) = block_chain {
            bc.pick_level(drawn, filter, limit)
        } else {
            bmeta?.pick_level(base_size, drawn, filter, limit)
        };
        if mw == 0 || mh == 0 || mw > limit || mh > limit {
            return None;
        }

        // 1. Wanted level is a tail (`<= 64 px`) -> adopt device-shared tail or fallback tail page.
        if residency::is_budget_tail_level(mw, mh) {
            let opt_data = block_chain.is_some().then_some(data);
            return self.place_block_tail(
                pixels,
                level,
                mw,
                mh,
                limit,
                generation,
                format,
                srgb,
                premultiplied,
                gamut,
                opt_data,
                gpu_only,
                true,
            );
        }

        // 2. Wanted level is a head (`> 64 px`): ensure primary tail on CPU-only / wasm32 fallback
        //    paths (O(1) no-op when the device-shared GPU tail is already published).
        self.ensure_block_primary_tail(
            pixels,
            base_size,
            mip_count,
            limit,
            generation,
            bmeta,
            block_chain,
            gamut,
            block_chain.is_some().then_some(&data),
            gpu_only,
        );

        let scope = self.budget_scope();
        let head_mips = residency::head_mip_count(base_size, mip_count).max(1);
        let head_bytes = residency::block_head_bytes(format, base_size, mip_count);

        // 3. Probe / promote an existing resident or volatile head in global LRU order.
        match residency::touch_or_promote_head(scope, pixels.id, generation, self.atlas_id) {
            HeadLookup::Resident(alloc_id) => {
                let key = (pixels.id, level);
                let hit = self
                    .slots
                    .get(&key)
                    .filter(|s| {
                        s.w == mw
                            && s.h == mh
                            && s.generation == generation
                            && s.gpu_alloc_id == alloc_id
                            && s.frame == 0
                            && self.pages.get(s.page).is_some_and(ImagePage::is_block)
                    })
                    .map(|s| (s.page, s.x, s.y));
                if let Some((page_idx, x, y)) = hit {
                    let _ = self.touch_slot_key(key);
                    let placed = Placed {
                        rect: [x, y, mw, mh],
                        page: page_idx,
                        premultiplied,
                        gamut,
                        linear: !srgb,
                        opaque: false,
                    };
                    let held = Some(Held {
                        id: pixels.id,
                        level,
                        generation,
                        gpu_alloc_id: alloc_id,
                        limit,
                        placed,
                    });
                    self.sync_gauge();
                    return Some((placed, None, held));
                }
                let meta = crate::blocks::BlockPageMeta {
                    source_id: pixels.id,
                    base_size,
                    mip_level: level as u32,
                    mip_count: head_mips as u32,
                    format,
                    srgb,
                    premultiplied,
                    gamut,
                    level_bytes: format.level_byte_len(mw, mh).unwrap_or(0),
                    total_block_bytes: head_bytes as usize,
                    generation,
                    gpu_alloc_id: alloc_id,
                    max_alloc: block_chain.map_or_else(
                        || bmeta.map_or(crate::MAX_ALLOC, |m| m.max_alloc),
                        |b| b.max_alloc,
                    ),
                };
                return self.place_budgeted_block_head_slot(
                    pixels,
                    level,
                    mw,
                    mh,
                    limit,
                    generation,
                    meta,
                    gamut,
                    None,
                    true,
                );
            }
            HeadLookup::Purged | HeadLookup::Missing => {
                self.drop_head_slots_for_source(pixels.id);
                if let Some(dev_key) = self.gpu_device_key
                    && let Some(gpu) = pixels.gpu_slot()
                    && !pre_uploaded
                {
                    gpu.evict_device_if_idle(dev_key, generation);
                }
            }
        }

        // 4. Head not resident: if CPU block bytes are available, upload off-thread (or sync).
        if let Some(bc) = block_chain {
            let mut pre = pre_uploaded;
            if !pre
                && self.backing == Backing::Gpu
                && let Some(device_key) = self.gpu_device_key
                && crate::gpu_upload::has_live_uploader(device_key)
                && crate::gpu_upload::dispatch_gpu_upload_for_pixels(pixels, device_key)
            {
                if pixels
                    .gpu_slot()
                    .is_some_and(|g| g.get_handle(device_key, generation).is_some())
                {
                    pre = true;
                } else {
                    return self
                        .place_largest_resident_tail(
                            pixels,
                            generation,
                            limit,
                            premultiplied,
                            gamut,
                            !srgb,
                            false,
                            true,
                        )
                        .map(|p| (p, None, None));
                }
            }
            let alloc_id = residency::register_head(HeadRegistration {
                scope,
                source_id: pixels.id,
                generation,
                bytes: head_bytes,
                live: Arc::downgrade(&pixels.inner),
                atlas_id: Some(self.atlas_id),
                control: None,
                supports_purgeable: false,
            });
            let meta = crate::blocks::BlockPageMeta {
                source_id: pixels.id,
                base_size,
                mip_level: level as u32,
                mip_count: head_mips as u32,
                format,
                srgb,
                premultiplied,
                gamut,
                level_bytes: bc.level_bytes(level).map_or(0, |b| b.len()),
                total_block_bytes: head_bytes as usize,
                generation,
                gpu_alloc_id: alloc_id,
                max_alloc: bc.max_alloc,
            };
            return self.place_budgeted_block_head_slot(
                pixels,
                level,
                mw,
                mh,
                limit,
                generation,
                meta,
                gamut,
                (!pre).then_some(data),
                pre,
            );
        }

        // 5. `gpu_only` with released CPU pixels: trigger async reload and draw tail if resident.
        if let Some(handle) = gpu_only {
            if let Some(device_key) = self.gpu_device_key
                && let Some(gpu) = pixels.gpu_slot()
            {
                gpu.note_pending_reload(Some(device_key));
            }
            handle.request_reload();
        }
        self.place_largest_resident_tail(
            pixels,
            generation,
            limit,
            premultiplied,
            gamut,
            !srgb,
            false,
            true,
        )
        .map(|p| (p, None, None))
    }

    /// Budgeted placement for a static RGBA8 image from `ImageCache`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn place_budgeted_rgba(
        &mut self,
        pixels: &Pixels,
        drawn: [f32; 2],
        filter: ImageFilter,
        limit: u32,
        generation: u64,
        data: FrameData,
        decoded: Option<&Arc<Decoded>>,
        gpu_only: Option<&Arc<GpuOnlyImage>>,
        pre_uploaded: bool,
    ) -> Option<(Placed, Option<f64>, Option<Held>)> {
        let (base_size, mip_count, gamut, opaque, level, mw, mh) = if let Some(dec) = decoded {
            let base = dec.size()?;
            let (lv, mw, mh) = dec.mips.pick_level(drawn, filter, limit);
            (base, dec.mip_count(), dec.gamut, dec.opaque, lv, mw, mh)
        } else {
            let handle = gpu_only?;
            let (lv, mw, mh) = handle.meta.pick_level(drawn, filter, limit);
            (handle.meta.size, handle.meta.mip_count(), handle.meta.gamut, handle.meta.opaque, lv, mw, mh)
        };
        if mw == 0 || mh == 0 || mw > limit || mh > limit || level >= mip_count {
            return None;
        }

        // 1. Wanted level is a tail (`<= 64 px`) -> adopt device-shared tail or fallback tail page.
        if residency::is_budget_tail_level(mw, mh) {
            return self.place_rgba_tail(
                pixels,
                level,
                mw,
                mh,
                limit,
                generation,
                gamut,
                opaque,
                decoded.is_some().then_some(data),
                decoded,
                gpu_only,
                true,
            );
        }

        // 2. Wanted level is a head (`> 64 px`): ensure primary tail on CPU-only / wasm32 fallback.
        self.ensure_rgba_primary_tail(
            pixels,
            base_size,
            mip_count,
            limit,
            generation,
            gamut,
            opaque,
            decoded.is_some().then_some(&data),
            decoded,
            gpu_only,
        );

        let scope = self.budget_scope();
        let head_mips = residency::head_mip_count(base_size, mip_count).max(1);
        let head_bytes = residency::rgba_head_bytes(base_size, mip_count);

        // 3. Probe / promote an existing resident or volatile head in global LRU order.
        match residency::touch_or_promote_head(scope, pixels.id, generation, self.atlas_id) {
            HeadLookup::Resident(alloc_id) => {
                let key = (pixels.id, level);
                let hit = self
                    .slots
                    .get(&key)
                    .filter(|s| {
                        s.w == mw
                            && s.h == mh
                            && s.generation == generation
                            && s.gpu_alloc_id == alloc_id
                            && s.frame == 0
                            && self.pages.get(s.page).is_some_and(ImagePage::is_standalone_rgba)
                    })
                    .map(|s| (s.page, s.x, s.y));
                if let Some((page_idx, x, y)) = hit {
                    let _ = self.touch_slot_key(key);
                    let placed = Placed {
                        rect: [x, y, mw, mh],
                        page: page_idx,
                        premultiplied: true,
                        gamut,
                        linear: false,
                        opaque,
                    };
                    let held = Some(Held {
                        id: pixels.id,
                        level,
                        generation,
                        gpu_alloc_id: alloc_id,
                        limit,
                        placed,
                    });
                    self.sync_gauge();
                    return Some((placed, None, held));
                }
                return self.place_standalone_image(
                    pixels,
                    base_size,
                    head_mips,
                    level,
                    mw,
                    mh,
                    limit,
                    generation,
                    alloc_id,
                    gamut,
                    opaque,
                    None,
                    true,
                );
            }
            HeadLookup::Purged | HeadLookup::Missing => {
                self.drop_head_slots_for_source(pixels.id);
                if let Some(dev_key) = self.gpu_device_key
                    && let Some(gpu) = pixels.gpu_slot()
                    && !pre_uploaded
                {
                    gpu.evict_device_if_idle(dev_key, generation);
                }
            }
        }

        // 4. Head not resident: if CPU pixels exist, upload off-thread (or synchronously).
        if decoded.is_some() {
            let mut pre = pre_uploaded;
            if self.defer_standalone_upload(pixels, generation, None, &mut pre) {
                return self
                    .place_largest_resident_tail(pixels, generation, limit, true, gamut, false, opaque, true)
                    .map(|p| (p, None, None));
            }
            let alloc_id = residency::register_head(HeadRegistration {
                scope,
                source_id: pixels.id,
                generation,
                bytes: head_bytes,
                live: Arc::downgrade(&pixels.inner),
                atlas_id: Some(self.atlas_id),
                control: None,
                supports_purgeable: false,
            });
            return self.place_standalone_image(
                pixels,
                base_size,
                head_mips,
                level,
                mw,
                mh,
                limit,
                generation,
                alloc_id,
                gamut,
                opaque,
                (!pre).then_some(data),
                pre,
            );
        }

        // 5. `gpu_only` with released CPU pixels: trigger async reload and draw tail if resident.
        if let Some(handle) = gpu_only {
            if let Some(device_key) = self.gpu_device_key
                && let Some(gpu) = pixels.gpu_slot()
            {
                gpu.note_pending_reload(Some(device_key));
            }
            handle.request_reload();
        }
        self.place_largest_resident_tail(pixels, generation, limit, true, gamut, false, opaque, true)
            .map(|p| (p, None, None))
    }
}