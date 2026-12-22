//! Atlas masks the GPU fills (`FontSmoothing::Windfoil`): the renderer draws each one's outline
//! coverage straight into its page (render/fill.rs), so a mask at rest and the same glyph drawn
//! from its outline in motion come from one coverage function.
//!
//! Each atlas entry's residency is a state machine ([`Residency`]). A GPU-filled mask's texels
//! live only on the GPU, so the page's CPU copy keeps zeros there, and when the renderer uploads
//! CPU rows over it (an icon placed beside it, a new texture) it is filled again.

#[doc(hidden)]
pub mod cpu_flush;
#[doc(hidden)]
pub mod key;
#[doc(hidden)]
pub mod outline_epoch;
#[doc(hidden)]
pub mod readback;

#[doc(hidden)] pub use cpu_flush::trim_scratch as trim_cpu_flush_scratch;

use std::collections::hash_map::Entry;

use outline_epoch::{
    drain_page_gpu_keys, forget_on_shelf, push_fill, remove_gpu_key_inner, swap_remove_gpu_key_at,
};

use super::MAX_OVERFLOW_PAGES;
use crate::*;
use rune_core::machine::Effects;

#[doc(hidden)] pub use rune_paint::atlas::{COVERAGE_LCD_BGR, COVERAGE_LCD_RGB};
pub use rune_paint::atlas::{Fill, QueuedFill};

/// Tracks the CoreGraphics [`crate::ApplePipeline`] that rasterized GPU-filled Windfoil masks
/// currently resident in [`Atlas`], so settled `Residency::GpuMask` reconstruction uses the exact
/// original pipeline or yields `None` (`unavailable`) when conflicting pipelines coexist.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum CgHintPipeline {
    #[default]
    None,
    Same(crate::ApplePipeline),
    Mixed,
}

impl CgHintPipeline {
    #[inline]
    #[doc(hidden)] pub const fn exact(self) -> Option<crate::ApplePipeline> {
        match self {
            Self::Same(pipeline) => Some(pipeline),
            Self::None | Self::Mixed => None,
        }
    }
}

/// Where an atlas entry's texels are.
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum Residency {
    /// It draws nothing (a space).
    Blank,
    /// In the page's CPU copy, which goes up with its rows.
    Uploaded(AtlasGlyph),
    /// Its fill hasn't run since its texels last changed; it's in its page's queue.
    Pending(AtlasGlyph, Fill),
    /// Filled on the GPU, with its outline record still live in `OutlineStore`.
    Filled(AtlasGlyph, Fill),
    /// Filled on the GPU (`Renderer::atlas` holds its texels) after its settled outline epoch was
    /// released (`OutlineStore::release_keeping_backing`). Keeps `AtlasGlyph` hits warm with zero
    /// re-rasterization and zero retained `OutlineStore` rows.
    GpuMask(AtlasGlyph),
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub enum ResidencyEvent {
    /// The renderer ran the fills queued for its page.
    FillRan,
    /// The renderer uploaded rows `y0..y1` of `page` from the CPU copy.
    RowsUploaded { page: u16, rows: (u32, u32) },
    /// The CPU filled it in the page's CPU copy (`render::cpu_boot::fill_masks`), as a renderer
    /// would have: its texels now go up with their rows, and no renderer fills it again.
    FilledOnCpu,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub enum ResidencyEffect {
    /// Queue the entry's fill on its page.
    Queue,
    /// Drop the entry from `Atlas::map` (its GPU-only texels were overwritten without a `Fill`).
    Evict,
}

impl Residency {
    #[doc(hidden)] pub fn step(&mut self, event: ResidencyEvent) -> Effects<ResidencyEffect> {
        match (*self, event) {
            (Residency::Pending(g, _), ResidencyEvent::FilledOnCpu) => {
                *self = Residency::Uploaded(g);
                Effects::none()
            }
            (Residency::Pending(g, f), ResidencyEvent::FillRan) => {
                *self = Residency::Filled(g, f);
                Effects::none()
            }
            // The rows hold the CPU copy's zeros over its texels (and their one-texel border).
            (
                Residency::Filled(g, f),
                ResidencyEvent::RowsUploaded {
                    page,
                    rows: (y0, y1),
                },
            ) if u16::from(g.page) == page
                && u32::from(g.y) < y1 + 1
                && u32::from(g.y) + u32::from(g.h) + 1 > y0 =>
            {
                *self = Residency::Pending(g, f);
                Effects::one(ResidencyEffect::Queue)
            }
            // A settled GPU-only mask has no retained outline record to refill, so evict it to
            // re-extract on demand if an overlapping upload or resend overwrites its rows.
            (
                Residency::GpuMask(g),
                ResidencyEvent::RowsUploaded {
                    page,
                    rows: (y0, y1),
                },
            ) if u16::from(g.page) == page
                && u32::from(g.y) < y1 + 1
                && u32::from(g.y) + u32::from(g.h) + 1 > y0 =>
            {
                Effects::one(ResidencyEffect::Evict)
            }
            _ => Effects::none(),
        }
    }

    /// The mask a quad samples, if it draws.
    #[doc(hidden)] pub fn mask(&self) -> Option<AtlasGlyph> {
        match *self {
            Residency::Blank => None,
            Residency::Uploaded(g)
            | Residency::Pending(g, _)
            | Residency::Filled(g, _)
            | Residency::GpuMask(g) => Some(g),
        }
    }

    /// Whether its texels live only on the GPU (not in the page's CPU copy), so `rows_uploaded`
    /// must visit it.
    #[doc(hidden)] pub fn outline_filled(&self) -> bool {
        matches!(
            self,
            Residency::Pending(..) | Residency::Filled(..) | Residency::GpuMask(_)
        )
    }

    /// Whether this entry still references a live record inside [`crate::outline::OutlineStore`].
    #[doc(hidden)] pub fn uses_outline_record(&self) -> bool {
        matches!(self, Residency::Pending(..) | Residency::Filled(..))
    }
}

/// Consecutive quiet `trim_unused` ticks in [`OutlineEpochState::Settled`] before promoting
/// GPU-resident `Residency::Filled` masks to `Residency::GpuMask` and releasing `OutlineStore`.
#[doc(hidden)] pub const QUIET_TRIMS_BEFORE_RELEASE: u8 = 2;

/// Explicit lifecycle state machine for the active [`crate::outline::OutlineStore`] epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum OutlineEpochState {
    /// No outline records awaiting compaction (empty or already compacted into `Residency::GpuMask`).
    #[default]
    Empty,
    /// Outlines/fills were added in the current epoch and pending fills have not yet settled.
    Filling,
    /// The latest frame pinned glyph pages or text flights (`pinned_mask != 0`); blocks active
    /// `trim_unused` release until an unpinned frame runs.
    Pinned,
    /// All queued fills for this epoch have run (`take_fills`) with no pending fills and no
    /// pinned frame; counts consecutive quiet `trim_unused` ticks before promoting `Filled` ->
    /// `GpuMask` and releasing `OutlineStore`.
    Settled { idle_trims: u8 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum OutlineEpochEvent {
    /// A GPU fill was queued (`reserve`, `rows_uploaded` re-queue, or `refill_gpu_masks`).
    FillQueued,
    /// Queued GPU fills were drained by the renderer (`take_fills`), leaving zero pending fills.
    FillsDrained { has_records: bool },
    /// Frame boundary (`Atlas::begin_frame`).
    BeginFrame {
        pinned: bool,
        has_pending: bool,
        has_records: bool,
    },
    /// Periodic active soft trim (`Atlas::trim_unused`).
    TrimUnused { can_release: bool },
    /// Idle rest (`Atlas::rest_outlines` / `TextSystem::rest`).
    Rest { can_release: bool },
    /// Store or masks were explicitly cleared or reset.
    Cleared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum OutlineEpochEffect {
    /// Promote `Residency::Filled(g, _)` to `Residency::GpuMask(g)` and call
    /// `outlines.release_keeping_backing()`.
    PromoteAndRelease,
}

impl Atlas {
    /// Room for a `w`×`h` mask the GPU fills, zeroing any already-allocated CPU shadow rows
    /// under it without growing `page.data` on GPU-filled glyphs; queued for the renderer.
    #[doc(hidden)] pub fn reserve(
        &mut self,
        key: GlyphKey,
        w: u32,
        h: u32,
        left: i32,
        top: i32,
        fill: Fill,
    ) -> Option<AtlasGlyph> {
        let (page, ax, ay) = self.place(w, h)?;
        let data = if page == 0 {
            &mut self.data
        } else {
            &mut self.pages[page - 1].data
        };
        if !data.is_empty() {
            let max_row = (data.len() / ATLAS_SIZE as usize) as u32;
            for row in (ay - 1)..(ay + h + 1).min(max_row) {
                let line = row as usize * ATLAS_SIZE as usize;
                data[line + ax as usize - 1..line + (ax + w + 1) as usize].fill(0);
            }
        }
        self.bump_page_rev(page);
        self.rasterized += 1;
        let g = AtlasGlyph::new(page, ax, ay, w, h, left, top, fill.is_lcd());
        let prev = self.map.insert(key, Residency::Pending(g, fill));
        self.track_reserved_gpu_key(page, key, prev);
        self.queue(page, key);
        self.step_outline_epoch(OutlineEpochEvent::FillQueued);
        rune_core::marks::add("text.gpu_fills", 1);
        Some(g)
    }

    fn queue(&mut self, page: usize, key: GlyphKey) {
        push_fill(&mut self.fills, page, key);
    }

    #[inline]
    #[doc(hidden)] pub fn inc_gpu_only(&mut self, page: usize) {
        if page < MAX_OVERFLOW_PAGES {
            self.gpu_only_counts[page] = self.gpu_only_counts[page].saturating_add(1);
        }
        self.outline_fills = true;
    }

    #[inline]
    #[doc(hidden)] pub fn set_outline_fills(&mut self, active: bool) {
        self.outline_fills = active;
        if !active {
            self.cg_hint_pipeline = CgHintPipeline::None;
        }
    }

    /// Records the CoreGraphics [`crate::ApplePipeline`] used to rasterize a GPU-filled Windfoil
    /// mask; transitions to [`CgHintPipeline::Mixed`] if a second, distinct pipeline is observed.
    #[inline]
    #[doc(hidden)] pub fn note_cg_hint_pipeline(&mut self, pipeline: crate::ApplePipeline) {
        self.cg_hint_pipeline = match self.cg_hint_pipeline {
            CgHintPipeline::None => CgHintPipeline::Same(pipeline),
            CgHintPipeline::Same(prev) if prev == pipeline => CgHintPipeline::Same(prev),
            CgHintPipeline::Same(_) | CgHintPipeline::Mixed => CgHintPipeline::Mixed,
        };
    }

    /// The single CoreGraphics [`crate::ApplePipeline`] that rasterized every CG-hinted GPU mask
    /// in this atlas, or `None` if none were recorded or conflicting pipelines coexist.
    #[inline]
    #[doc(hidden)] pub const fn cg_hint_pipeline(&self) -> Option<crate::ApplePipeline> {
        self.cg_hint_pipeline.exact()
    }

    #[inline]
    #[doc(hidden)] pub fn dec_gpu_only(&mut self, page: usize) {
        if page < MAX_OVERFLOW_PAGES {
            self.gpu_only_counts[page] = self.gpu_only_counts[page].saturating_sub(1);
            if self.gpu_only_counts[page] == 0 {
                self.clear_page_gpu_keys(page);
            }
        }
        self.set_outline_fills(self.gpu_only_counts.iter().any(|&c| c > 0));
    }

    #[inline]
    #[doc(hidden)] pub fn clear_page_gpu_only(&mut self, page: usize) {
        if page < MAX_OVERFLOW_PAGES {
            self.gpu_only_counts[page] = 0;
            self.gpu_mask_counts[page] = 0;
        }
        self.clear_page_gpu_keys(page);
        self.set_outline_fills(self.gpu_only_counts.iter().any(|&c| c > 0));
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    #[doc(hidden)] pub fn gpu_only_count(&self, page: usize) -> u32 {
        self.gpu_only_counts.get(page).copied().unwrap_or(0)
    }

    #[inline]
    #[doc(hidden)] pub fn bump_upload_gen(&mut self) {
        self.upload_gen = self.upload_gen.wrapping_add(1).max(1);
    }

    /// Steps every entry on `page` with `event`, queueing those it asks to. Only a mask filled
    /// from its outline steps, so pages with `gpu_only_counts[page] == 0` skip in O(1).
    #[doc(hidden)]
    pub fn rows_uploaded(&mut self, page: usize, rows: (u32, u32)) {
        self.bump_upload_gen();
        if !self.outline_fills
            || (page < MAX_OVERFLOW_PAGES && self.gpu_only_counts[page] == 0)
        {
            return;
        }
        let Some(keys) = self.gpu_keys.get_mut(page) else {
            return;
        };
        let event = ResidencyEvent::RowsUploaded {
            page: page as u16,
            rows,
        };
        let mut evicted_count = 0u32;
        let mut requeued = false;
        let (map, shelf, pages, fills, gpu_key_index, pending_total) = (
            &mut self.map,
            &mut self.shelf,
            &mut self.pages,
            &mut self.fills,
            &mut self.gpu_key_index,
            &mut self.pending_fill_total,
        );
        let mut i = 0usize;
        while i < keys.len() {
            let key = keys[i];
            let Entry::Occupied(mut occ) = map.entry(key) else {
                swap_remove_gpu_key_at(keys, gpu_key_index, i);
                continue;
            };
            let current = *occ.get();
            let Some(g) = current.mask() else {
                swap_remove_gpu_key_at(keys, gpu_key_index, i);
                continue;
            };
            if usize::from(g.page) != page || !current.outline_filled() {
                swap_remove_gpu_key_at(keys, gpu_key_index, i);
                continue;
            }
            let mut evict = false;
            for effect in occ.get_mut().step(event) {
                match effect {
                    ResidencyEffect::Queue => {
                        push_fill(fills, page, key);
                        *pending_total = pending_total.saturating_add(1);
                        requeued = true;
                    }
                    ResidencyEffect::Evict => evict = true,
                }
            }
            if evict {
                if let Residency::GpuMask(mg) = occ.remove() {
                    forget_on_shelf(shelf, pages, page, mg);
                    evicted_count = evicted_count.saturating_add(1);
                }
                swap_remove_gpu_key_at(keys, gpu_key_index, i);
            } else {
                i += 1;
            }
        }
        let any_on_page = !keys.is_empty();
        if evicted_count > 0 {
            let evicted_mask = if page < MAX_OVERFLOW_PAGES {
                self.gpu_only_counts[page] =
                    self.gpu_only_counts[page].saturating_sub(evicted_count);
                self.gpu_mask_counts[page] =
                    self.gpu_mask_counts[page].saturating_sub(evicted_count);
                1u32 << page
            } else {
                0
            };
            self.note_evicted_slots_on_pages(evicted_mask);
            self.clock += 1;
            self.outlines.bump_generation();
        }
        if !any_on_page && page < MAX_OVERFLOW_PAGES {
            self.gpu_only_counts[page] = 0;
            self.gpu_mask_counts[page] = 0;
        }
        self.set_outline_fills(self.gpu_only_counts.iter().any(|&c| c > 0));
        if requeued {
            self.step_outline_epoch(OutlineEpochEvent::FillQueued);
        }
    }

    /// Whether any page has queued GPU fills waiting for the renderer.
    #[doc(hidden)]
    pub fn has_pending_fills(&self) -> bool {
        self.fills.iter().any(|q| !q.is_empty())
    }

    /// Flushes queued CPU-only fills (`COVERAGE_LCD_BGR`, which GPU `FillPass` does not render)
    /// into their atlas pages and marks touched pages dirty for upload. Returns `true` when any
    /// mask was flushed.
    #[doc(hidden)]
    pub fn flush_cpu_only_fills(&mut self) -> bool {
        self.flush_fills_on_cpu(false)
    }

    /// Flushes all queued `Residency::Pending` Windfoil fills on the CPU (via `outline::fill_shared`
    /// -> `write_cpu_fill`) so software GPU adapters (`DeviceType::Cpu`, e.g. Windows WARP) upload
    /// CPU-rasterized masks and bypass GPU `FillPass` completely.
    #[doc(hidden)]
    pub fn flush_all_fills_on_cpu(&mut self) -> bool {
        self.flush_fills_on_cpu(true)
    }

    /// Each page's queued fills, stepped as run: the renderer draws them before the frame.
    #[doc(hidden)]
    pub fn take_fills(&mut self) -> Vec<(usize, Vec<QueuedFill>)> {
        self.flush_cpu_only_fills();
        self.take_fills_as(ResidencyEvent::FillRan)
    }

    /// Each page's queued fills for the CPU to fill in the pages' CPU copy: they become masks the
    /// CPU drew, so the GPU's first frame samples exactly the texels the CPU's did.
    #[doc(hidden)]
    pub fn take_cpu_fills(&mut self) -> Vec<(usize, Vec<QueuedFill>)> {
        self.take_fills_as(ResidencyEvent::FilledOnCpu)
    }

    fn take_fills_as(&mut self, ran: ResidencyEvent) -> Vec<(usize, Vec<QueuedFill>)> {
        let (mut non_empty, mut page_count) = (0usize, 0usize);
        for (page, q) in self.fills.iter().enumerate() {
            if !q.is_empty() {
                non_empty += 1;
                page_count = page + 1;
            }
        }
        if non_empty == 0 {
            return Vec::new();
        }
        let cpu_only = matches!(ran, ResidencyEvent::FilledOnCpu);
        let mut deferred = Vec::new();
        let mut evicted = Vec::new();
        let mut cpu_filled = [0u32; MAX_OVERFLOW_PAGES];
        let mut stepped = 0u32;
        let mut out = Vec::with_capacity(non_empty);
        let (pending, map, outlines, gpu_keys, gpu_key_index) = (
            &mut self.fills,
            &mut self.map,
            &self.outlines,
            &mut self.gpu_keys,
            &mut self.gpu_key_index,
        );
        for (page, keys) in pending.iter_mut().enumerate() {
            if keys.is_empty() {
                continue;
            }
            let mut fills = Vec::with_capacity(keys.len());
            for key in keys.drain(..) {
                // A key whose page went since may live on another page now, queued there.
                let Some(entry) = map.get_mut(&key) else {
                    continue;
                };
                if let Residency::Pending(g, fill) = *entry
                    && usize::from(g.page) == page
                {
                    if cpu_only && !outlines.has_cpu_record(fill.record, fill.hint) {
                        // Never fabricate an all-zero CPU mask when the outline record was already
                        // dropped from CPU texels: keep GPU-fillable entries pending for
                        // `FillPass`, and evict CPU-only BGR entries so they re-extract cleanly.
                        if fill.is_lcd_bgr() {
                            evicted.push(key);
                        } else {
                            deferred.push((page, key));
                        }
                        continue;
                    }
                    if !cpu_only && fill.is_lcd_bgr() {
                        // GPU `FillPass` does not render BGR subpixel coverage: evict unbacked
                        // pending entries so they re-extract instead of remaining queued forever.
                        evicted.push(key);
                        continue;
                    }
                    let rect = [
                        u32::from(g.x),
                        u32::from(g.y),
                        u32::from(g.w),
                        u32::from(g.h),
                    ];
                    fills.push(QueuedFill { rect, fill });
                    for _ in entry.step(ran) {}
                    stepped = stepped.saturating_add(1);
                    if cpu_only {
                        remove_gpu_key_inner(gpu_keys, gpu_key_index, page, key);
                        if page < MAX_OVERFLOW_PAGES {
                            cpu_filled[page] = cpu_filled[page].saturating_add(1);
                        }
                    }
                }
            }
            if !fills.is_empty() {
                out.push((page, fills));
            }
        }
        if stepped > 0 {
            self.pending_fill_total = self.pending_fill_total.saturating_sub(stepped);
        }
        if cpu_only {
            for (p, &count) in cpu_filled.iter().enumerate() {
                if count > 0 {
                    self.gpu_only_counts[p] = self.gpu_only_counts[p].saturating_sub(count);
                    if self.gpu_only_counts[p] == 0 {
                        self.clear_page_gpu_keys(p);
                    }
                }
            }
            self.set_outline_fills(self.gpu_only_counts.iter().any(|&c| c > 0));
        }
        self.evict_pending_fills(&evicted);
        for (page, key) in deferred {
            self.queue(page, key);
        }
        if matches!(ran, ResidencyEvent::FillRan) {
            for page in 0..page_count {
                self.maybe_mark_page_drained(page);
            }
        }
        #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
        super::fill_bench::record(&self.outlines, &out);
        if matches!(ran, ResidencyEvent::FillRan) && !self.has_pending_fills() {
            self.step_outline_epoch(OutlineEpochEvent::FillsDrained {
                has_records: self.outlines.has_records(),
            });
        }
        out
    }

    /// Every mask the GPU filled goes back in its page's queue, for the CPU to fill
    /// (`render::cpu_boot::fill_masks`): the GPU that held its texels is gone (a page whose
    /// device was lost), and the page's CPU copy has zeros under it. Settled `Residency::GpuMask`
    /// entries whose outlines were already released are evicted so they re-extract cleanly.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)]
    pub fn refill_gpu_masks(&mut self) {
        self.refill_gpu_masks_inner();
    }

    /// Invalidates outline records for re-upload, forgetting GPU-filled outline masks if
    /// GPU-backed storage had already dropped CPU texels and reset the store, or if settled
    /// [`Residency::GpuMask`] entries had already released their outline records.
    #[doc(hidden)]
    pub fn invalidate_outlines(&mut self) {
        let reset = self.outlines.invalidate();
        let had_gpu_masks = self.has_gpu_masks();
        if reset || had_gpu_masks {
            self.forget_outline_masks();
            if !reset {
                // `outlines` was already empty after settled release; still advance generation so
                // `RuntimeCore::invalidate_text_atlas` invalidates cached runtime instances.
                self.outlines.bump_generation();
            }
        }
    }

    /// Drops every GPU-only outline mask (`Pending`, `Filled`, and `GpuMask`), reclaiming their
    /// shelf texel counts and advancing per-page eviction generations and `resets`.
    #[doc(hidden)] pub fn forget_outline_masks(&mut self) {
        let mut evicted_mask = 0u32;
        let (map, shelf, pages, gpu_keys) =
            (&mut self.map, &mut self.shelf, &mut self.pages, &mut self.gpu_keys);
        for (page, keys) in gpu_keys.drain(..).enumerate() {
            if keys.is_empty()
                || (page < MAX_OVERFLOW_PAGES && self.gpu_only_counts[page] == 0)
            {
                continue;
            }
            for key in keys {
                if let Entry::Occupied(occ) = map.entry(key)
                    && occ.get().outline_filled()
                    && let Some(g) = occ.get().mask()
                    && usize::from(g.page) == page
                {
                    occ.remove();
                    forget_on_shelf(shelf, pages, page, g);
                    if page < MAX_OVERFLOW_PAGES {
                        evicted_mask |= 1u32 << page;
                    }
                }
            }
        }
        self.gpu_key_index.clear();
        self.gpu_only_counts = [0; MAX_OVERFLOW_PAGES];
        self.gpu_mask_counts = [0; MAX_OVERFLOW_PAGES];
        self.pending_fill_total = 0;
        self.set_outline_fills(false);
        self.fills.clear();
        self.note_evicted_slots_on_pages(evicted_mask);
        self.clock += 1;
        self.step_outline_epoch(OutlineEpochEvent::Cleared);
    }

    /// Drops masks that still reference records inside `OutlineStore` (`Pending` and `Filled`)
    /// after `OutlineStore::begin_frame` resets, preserving already-settled `Residency::GpuMask`
    /// entries whose texels remain live on `Renderer::atlas`.
    #[doc(hidden)] pub fn forget_outline_records(&mut self) {
        let mut any_gpu_only = false;
        let mut evicted_mask = 0u32;
        let (map, shelf, pages, gpu_keys, gpu_key_index, gpu_only_counts) = (
            &mut self.map,
            &mut self.shelf,
            &mut self.pages,
            &mut self.gpu_keys,
            &mut self.gpu_key_index,
            &mut self.gpu_only_counts,
        );
        for (page, keys) in gpu_keys.iter_mut().enumerate() {
            if keys.is_empty() {
                continue;
            }
            if page < MAX_OVERFLOW_PAGES && gpu_only_counts[page] == 0 {
                drain_page_gpu_keys(keys, gpu_key_index);
                continue;
            }
            let mut removed = 0u32;
            let mut i = 0usize;
            while i < keys.len() {
                let key = keys[i];
                let Entry::Occupied(occ) = map.entry(key) else {
                    swap_remove_gpu_key_at(keys, gpu_key_index, i);
                    continue;
                };
                let entry = *occ.get();
                let Some(g) = entry.mask() else {
                    swap_remove_gpu_key_at(keys, gpu_key_index, i);
                    continue;
                };
                if usize::from(g.page) != page || !entry.outline_filled() {
                    swap_remove_gpu_key_at(keys, gpu_key_index, i);
                    continue;
                }
                if entry.uses_outline_record() {
                    occ.remove();
                    forget_on_shelf(shelf, pages, page, g);
                    if page < MAX_OVERFLOW_PAGES {
                        evicted_mask |= 1u32 << page;
                    }
                    removed = removed.saturating_add(1);
                    swap_remove_gpu_key_at(keys, gpu_key_index, i);
                } else {
                    any_gpu_only = true;
                    i += 1;
                }
            }
            if page < MAX_OVERFLOW_PAGES {
                gpu_only_counts[page] = gpu_only_counts[page].saturating_sub(removed);
                if gpu_only_counts[page] == 0 {
                    drain_page_gpu_keys(keys, gpu_key_index);
                }
            }
        }
        if !any_gpu_only {
            self.gpu_only_counts = [0; MAX_OVERFLOW_PAGES];
            self.gpu_mask_counts = [0; MAX_OVERFLOW_PAGES];
            self.gpu_key_index.clear();
        }
        self.pending_fill_total = 0;
        self.set_outline_fills(any_gpu_only);
        self.fills.clear();
        self.note_evicted_slots_on_pages(evicted_mask);
        self.clock += 1;
        self.step_outline_epoch(OutlineEpochEvent::Cleared);
    }

    /// Whether any entry in `map` is a settled GPU-only mask (`Residency::GpuMask`).
    #[doc(hidden)]
    pub fn has_gpu_masks(&self) -> bool {
        self.outline_fills && self.gpu_mask_counts.iter().any(|&c| c > 0)
    }

    /// Whether `page` holds any settled GPU-only mask (`Residency::GpuMask`) whose texels exist
    /// only on the GPU atlas texture and must be preserved across page growth via GPU-to-GPU copy.
    #[doc(hidden)]
    pub fn has_gpu_masks_on_page(&self, page: usize) -> bool {
        self.outline_fills
            && page < MAX_OVERFLOW_PAGES
            && self.gpu_mask_counts[page] > 0
    }

    /// Monotonic atlas revision advanced on page eviction or outline-mask reset.
    #[doc(hidden)]
    #[inline]
    pub fn clock(&self) -> u64 {
        self.clock
    }
}
