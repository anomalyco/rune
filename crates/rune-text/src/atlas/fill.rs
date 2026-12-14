//! Atlas masks the GPU fills (`FontSmoothing::Windfoil`): the renderer draws each one's outline
//! coverage straight into its page (render/fill.rs), so a mask at rest and the same glyph drawn
//! from its outline in motion come from one coverage function.
//!
//! Each atlas entry's residency is a state machine ([`Residency`]). A GPU-filled mask's texels
//! live only on the GPU, so the page's CPU copy keeps zeros there, and when the renderer uploads
//! CPU rows over it (an icon placed beside it, a new texture) it is filled again.

mod key;
mod outline_epoch;
mod readback;

use crate::*;
use rune_core::machine::Effects;

/// Coverage mode for RGB LCD subpixel atlas masks (3 texels per pixel, `-1/3, 0, +1/3`).
pub(crate) const COVERAGE_LCD_RGB: u32 = 3;
/// Coverage mode for BGR LCD subpixel atlas masks queued for CPU `fill_masks` (3 texels per
/// pixel, outer R/B subpixels swapped inside parallel CPU workers).
pub(crate) const COVERAGE_LCD_BGR: u32 = 5;

/// One mask the renderer fills: its outline record and hint, scale (px per font unit), dilation
/// radius (px) and pen relative to the mask's top-left texel (px, y down).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fill {
    pub record: u32,
    pub hint: u32,
    pub scale: f32,
    pub radius: f32,
    pub pen: [f32; 2],
    /// The coverage function (`text::Outline::coverage`).
    pub coverage: u32,
}

impl Fill {
    /// Whether this fill writes a 3-texel-per-pixel horizontal LCD subpixel mask (RGB or BGR).
    #[inline]
    pub const fn is_lcd(self) -> bool {
        self.coverage == COVERAGE_LCD_RGB || self.coverage == COVERAGE_LCD_BGR
    }

    /// Whether this fill writes a BGR-swapped 3-texel-per-pixel horizontal LCD subpixel mask.
    #[inline]
    pub const fn is_lcd_bgr(self) -> bool {
        self.coverage == COVERAGE_LCD_BGR
    }
}

/// Tracks the CoreGraphics [`crate::ApplePipeline`] that rasterized GPU-filled Windfoil masks
/// currently resident in [`Atlas`], so settled `Residency::GpuMask` reconstruction uses the exact
/// original pipeline or yields `None` (`unavailable`) when conflicting pipelines coexist.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CgHintPipeline {
    #[default]
    None,
    Same(crate::ApplePipeline),
    Mixed,
}

impl CgHintPipeline {
    #[inline]
    pub(crate) const fn exact(self) -> Option<crate::ApplePipeline> {
        match self {
            Self::Same(pipeline) => Some(pipeline),
            Self::None | Self::Mixed => None,
        }
    }
}

/// Where an atlas entry's texels are.
#[derive(Clone, Copy)]
pub(crate) enum Residency {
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
pub(crate) enum ResidencyEvent {
    /// The renderer ran the fills queued for its page.
    FillRan,
    /// The renderer uploaded rows `y0..y1` of `page` from the CPU copy.
    RowsUploaded { page: u16, rows: (u32, u32) },
    /// The CPU filled it in the page's CPU copy (`render::cpu_boot::fill_masks`), as a renderer
    /// would have: its texels now go up with their rows, and no renderer fills it again.
    FilledOnCpu,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResidencyEffect {
    /// Queue the entry's fill on its page.
    Queue,
    /// Drop the entry from `Atlas::map` (its GPU-only texels were overwritten without a `Fill`).
    Evict,
}

impl Residency {
    pub(crate) fn step(&mut self, event: ResidencyEvent) -> Effects<ResidencyEffect> {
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
    pub(crate) fn mask(&self) -> Option<AtlasGlyph> {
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
    pub(super) fn outline_filled(&self) -> bool {
        matches!(
            self,
            Residency::Pending(..) | Residency::Filled(..) | Residency::GpuMask(_)
        )
    }

    /// Whether this entry still references a live record inside [`crate::outline::OutlineStore`].
    pub(super) fn uses_outline_record(&self) -> bool {
        matches!(self, Residency::Pending(..) | Residency::Filled(..))
    }
}

/// Consecutive quiet `trim_unused` ticks in [`OutlineEpochState::Settled`] before promoting
/// GPU-resident `Residency::Filled` masks to `Residency::GpuMask` and releasing `OutlineStore`.
pub(crate) const QUIET_TRIMS_BEFORE_RELEASE: u8 = 2;

/// Explicit lifecycle state machine for the active [`crate::outline::OutlineStore`] epoch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OutlineEpochState {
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
pub(crate) enum OutlineEpochEvent {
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
pub(crate) enum OutlineEpochEffect {
    /// Promote `Residency::Filled(g, _)` to `Residency::GpuMask(g)` and call
    /// `outlines.release_keeping_backing()`.
    PromoteAndRelease,
}

/// One fill for the renderer: the mask's place on its page and its outline.
#[derive(Clone, Copy, Debug)]
pub struct QueuedFill {
    /// Texels `[x, y, w, h]`, the one-texel border not included.
    pub rect: [u32; 4],
    pub fill: Fill,
}

impl Atlas {
    /// Room for a `w`×`h` mask the GPU fills, zeroing any already-allocated CPU shadow rows
    /// under it without growing `page.data` on GPU-filled glyphs; queued for the renderer.
    pub(crate) fn reserve(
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
        if let Some(prev) = self.map.insert(key, Residency::Pending(g, fill))
            && prev.outline_filled()
            && let Some(pg) = prev.mask()
        {
            self.dec_gpu_only(usize::from(pg.page));
        }
        self.inc_gpu_only(page);
        self.queue(page, key);
        self.step_outline_epoch(OutlineEpochEvent::FillQueued);
        rune_core::marks::add("text.gpu_fills", 1);
        Some(g)
    }

    fn queue(&mut self, page: usize, key: GlyphKey) {
        if self.fills.len() <= page {
            self.fills.resize_with(page + 1, Vec::new);
        }
        self.fills[page].push(key);
    }

    #[inline]
    pub(super) fn inc_gpu_only(&mut self, page: usize) {
        if page < MAX_OVERFLOW_PAGES {
            self.gpu_only_counts[page] = self.gpu_only_counts[page].saturating_add(1);
        }
        self.outline_fills = true;
    }

    #[inline]
    pub(super) fn set_outline_fills(&mut self, active: bool) {
        self.outline_fills = active;
        if !active {
            self.cg_hint_pipeline = CgHintPipeline::None;
        }
    }

    /// Records the CoreGraphics [`crate::ApplePipeline`] used to rasterize a GPU-filled Windfoil
    /// mask; transitions to [`CgHintPipeline::Mixed`] if a second, distinct pipeline is observed.
    #[inline]
    pub(crate) fn note_cg_hint_pipeline(&mut self, pipeline: crate::ApplePipeline) {
        self.cg_hint_pipeline = match self.cg_hint_pipeline {
            CgHintPipeline::None => CgHintPipeline::Same(pipeline),
            CgHintPipeline::Same(prev) if prev == pipeline => CgHintPipeline::Same(prev),
            CgHintPipeline::Same(_) | CgHintPipeline::Mixed => CgHintPipeline::Mixed,
        };
    }

    /// The single CoreGraphics [`crate::ApplePipeline`] that rasterized every CG-hinted GPU mask
    /// in this atlas, or `None` if none were recorded or conflicting pipelines coexist.
    #[inline]
    pub(crate) const fn cg_hint_pipeline(&self) -> Option<crate::ApplePipeline> {
        self.cg_hint_pipeline.exact()
    }

    #[inline]
    pub(super) fn dec_gpu_only(&mut self, page: usize) {
        if page < MAX_OVERFLOW_PAGES {
            self.gpu_only_counts[page] = self.gpu_only_counts[page].saturating_sub(1);
        }
        self.set_outline_fills(self.gpu_only_counts.iter().any(|&c| c > 0));
    }

    #[inline]
    pub(super) fn clear_page_gpu_only(&mut self, page: usize) {
        if page < MAX_OVERFLOW_PAGES {
            self.gpu_only_counts[page] = 0;
        }
        self.set_outline_fills(self.gpu_only_counts.iter().any(|&c| c > 0));
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn gpu_only_count(&self, page: usize) -> u32 {
        self.gpu_only_counts.get(page).copied().unwrap_or(0)
    }

    #[inline]
    pub(super) fn bump_upload_gen(&mut self) {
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
        let event = ResidencyEvent::RowsUploaded {
            page: page as u16,
            rows,
        };
        let mut queued = Vec::new();
        let mut evicted = Vec::new();
        let mut any = false;
        for (key, entry) in self.map.iter_mut() {
            let mut evict = false;
            for effect in entry.step(event) {
                match effect {
                    ResidencyEffect::Queue => queued.push(*key),
                    ResidencyEffect::Evict => evict = true,
                }
            }
            if evict {
                evicted.push(*key);
            } else {
                any |= entry.outline_filled();
            }
        }
        if !evicted.is_empty() {
            let mut evicted_mask = 0u32;
            for key in evicted {
                if let Some(Residency::GpuMask(g)) = self.map.remove(&key) {
                    let p = usize::from(g.page);
                    self.shelf_mut(p).forget(g);
                    self.dec_gpu_only(p);
                    if p < MAX_OVERFLOW_PAGES {
                        evicted_mask |= 1u32 << p;
                    }
                }
            }
            self.note_evicted_slots_on_pages(evicted_mask);
            self.clock += 1;
            self.outlines.bump_generation();
        }
        if !any {
            self.gpu_only_counts = [0; MAX_OVERFLOW_PAGES];
        }
        self.set_outline_fills(any);
        let requeued = !queued.is_empty();
        for key in queued {
            self.queue(page, key);
        }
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

    /// Flushes all queued `Residency::Pending` Windfoil fills on the CPU (via `outline::fill_mask`
    /// -> `write_cpu_fill`) so software GPU adapters (`DeviceType::Cpu`, e.g. Windows WARP) upload
    /// CPU-rasterized masks and bypass GPU `FillPass` completely.
    #[doc(hidden)]
    pub fn flush_all_fills_on_cpu(&mut self) -> bool {
        self.flush_fills_on_cpu(true)
    }

    fn flush_fills_on_cpu(&mut self, all: bool) -> bool {
        if !self.has_pending_fills() {
            return false;
        }
        let mut cpu_filled = Vec::new();
        let mut evicted = Vec::new();
        let (fills, map, outlines) = (&mut self.fills, &mut self.map, &self.outlines);
        for (page, keys) in fills.iter_mut().enumerate() {
            if keys.is_empty() {
                continue;
            }
            keys.retain(|&key| {
                let Some(entry) = map.get_mut(&key) else {
                    return !all;
                };
                if let Residency::Pending(g, fill) = *entry
                    && usize::from(g.page) == page
                    && (all || fill.is_lcd_bgr())
                {
                    if !outlines.has_cpu_record(fill.record, fill.hint) {
                        evicted.push(key);
                        return false;
                    }
                    let rect = [u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h)];
                    let mut bytes = Vec::with_capacity(g.texels() as usize);
                    crate::outline::fill_mask(outlines, &fill, [rect[0], rect[1]], rect[2], rect[3], &mut bytes);
                    for _ in entry.step(ResidencyEvent::FilledOnCpu) {}
                    cpu_filled.push((page, rect, bytes));
                    false
                } else {
                    !all
                }
            });
        }
        if cpu_filled.is_empty() && evicted.is_empty() {
            if !self.has_pending_fills() {
                self.fills.clear();
            }
            return false;
        }
        for &(page, ..) in &cpu_filled {
            self.dec_gpu_only(page);
        }
        self.evict_pending_fills(evicted);
        let flushed = !cpu_filled.is_empty();
        for (page, rect, bytes) in cpu_filled {
            self.write_cpu_fill(page, rect, &bytes);
        }
        if !self.has_pending_fills() {
            self.fills.clear();
            self.step_outline_epoch(OutlineEpochEvent::FillsDrained {
                has_records: self.outlines.has_records(),
            });
        }
        flushed
    }

    fn evict_pending_fills(&mut self, evicted: Vec<GlyphKey>) {
        if evicted.is_empty() {
            return;
        }
        let mut evicted_mask = 0u32;
        for key in evicted {
            if let Some(Residency::Pending(g, _)) = self.map.remove(&key) {
                let p = usize::from(g.page);
                self.shelf_mut(p).forget(g);
                self.dec_gpu_only(p);
                if p < MAX_OVERFLOW_PAGES {
                    evicted_mask |= 1u32 << p;
                }
            }
        }
        self.note_evicted_slots_on_pages(evicted_mask);
        self.clock += 1;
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
        if self.fills.is_empty() {
            return Vec::new();
        }
        let pending = std::mem::take(&mut self.fills);
        let page_count = pending.len();
        let cpu_only = matches!(ran, ResidencyEvent::FilledOnCpu);
        let mut deferred = Vec::new();
        let mut evicted = Vec::new();
        let mut cpu_filled = [0u32; MAX_OVERFLOW_PAGES];
        let mut out = Vec::with_capacity(page_count);
        for (page, keys) in pending.into_iter().enumerate() {
            let mut fills = Vec::with_capacity(keys.len());
            for key in keys {
                // A key whose page went since may live on another page now, queued there.
                let Some(entry) = self.map.get_mut(&key) else {
                    continue;
                };
                if let Residency::Pending(g, fill) = *entry
                    && usize::from(g.page) == page
                {
                    if cpu_only && !self.outlines.has_cpu_record(fill.record, fill.hint) {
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
                    if cpu_only && page < MAX_OVERFLOW_PAGES {
                        cpu_filled[page] = cpu_filled[page].saturating_add(1);
                    }
                }
            }
            if !fills.is_empty() {
                out.push((page, fills));
            }
        }
        if cpu_only {
            for (p, &count) in cpu_filled.iter().enumerate() {
                if count > 0 {
                    self.gpu_only_counts[p] = self.gpu_only_counts[p].saturating_sub(count);
                }
            }
            self.outline_fills = self.gpu_only_counts.iter().any(|&c| c > 0);
        }
        self.evict_pending_fills(evicted);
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
        let mut queued = Vec::new();
        let mut evicted = Vec::new();
        for (key, entry) in self.map.iter_mut() {
            match *entry {
                Residency::Filled(g, fill) => {
                    *entry = Residency::Pending(g, fill);
                    queued.push((usize::from(g.page), *key));
                }
                Residency::GpuMask(_) => evicted.push(*key),
                Residency::Blank | Residency::Uploaded(_) | Residency::Pending(..) => {}
            }
        }
        if !evicted.is_empty() {
            let mut evicted_mask = 0u32;
            for key in evicted {
                if let Some(Residency::GpuMask(g)) = self.map.remove(&key) {
                    let p = usize::from(g.page);
                    self.shelf_mut(p).forget(g);
                    self.dec_gpu_only(p);
                    if p < MAX_OVERFLOW_PAGES {
                        evicted_mask |= 1u32 << p;
                    }
                }
            }
            self.note_evicted_slots_on_pages(evicted_mask);
            self.clock += 1;
        }
        let requeued = !queued.is_empty();
        for (page, key) in queued {
            self.queue(page, key);
        }
        if requeued {
            self.step_outline_epoch(OutlineEpochEvent::FillQueued);
        }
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
    pub(crate) fn forget_outline_masks(&mut self) {
        let mut evicted_mask = 0u32;
        let (map, shelf, pages) = (&mut self.map, &mut self.shelf, &mut self.pages);
        map.retain(|_, e| {
            if e.outline_filled() {
                if let Some(g) = e.mask() {
                    let p = usize::from(g.page);
                    if p == 0 {
                        shelf.forget(g);
                    } else if let Some(page) = pages.get_mut(p - 1) {
                        page.shelf.forget(g);
                    }
                    if p < MAX_OVERFLOW_PAGES {
                        evicted_mask |= 1u32 << p;
                    }
                }
                false
            } else {
                true
            }
        });
        self.gpu_only_counts = [0; MAX_OVERFLOW_PAGES];
        self.set_outline_fills(false);
        self.fills.clear();
        self.note_evicted_slots_on_pages(evicted_mask);
        self.clock += 1;
        self.step_outline_epoch(OutlineEpochEvent::Cleared);
    }

    /// Drops masks that still reference records inside `OutlineStore` (`Pending` and `Filled`)
    /// after `OutlineStore::begin_frame` resets, preserving already-settled `Residency::GpuMask`
    /// entries whose texels remain live on `Renderer::atlas`.
    pub(crate) fn forget_outline_records(&mut self) {
        let mut counts = [0u32; MAX_OVERFLOW_PAGES];
        let mut any_gpu_only = false;
        let mut evicted_mask = 0u32;
        let (map, shelf, pages) = (&mut self.map, &mut self.shelf, &mut self.pages);
        map.retain(|_, e| {
            let keep = !e.uses_outline_record();
            if keep {
                if e.outline_filled() {
                    any_gpu_only = true;
                    if let Some(g) = e.mask() {
                        let p = usize::from(g.page);
                        if p < MAX_OVERFLOW_PAGES {
                            counts[p] = counts[p].saturating_add(1);
                        }
                    }
                }
            } else if let Some(g) = e.mask() {
                let p = usize::from(g.page);
                if p == 0 {
                    shelf.forget(g);
                } else if let Some(page) = pages.get_mut(p - 1) {
                    page.shelf.forget(g);
                }
                if p < MAX_OVERFLOW_PAGES {
                    evicted_mask |= 1u32 << p;
                }
            }
            keep
        });
        self.gpu_only_counts = counts;
        self.set_outline_fills(any_gpu_only);
        self.fills.clear();
        self.note_evicted_slots_on_pages(evicted_mask);
        self.clock += 1;
        self.step_outline_epoch(OutlineEpochEvent::Cleared);
    }

    /// Whether any entry in `map` is a settled GPU-only mask (`Residency::GpuMask`).
    #[doc(hidden)]
    pub fn has_gpu_masks(&self) -> bool {
        self.outline_fills
            && self
                .map
                .values()
                .any(|r| matches!(r, Residency::GpuMask(_)))
    }

    /// Whether `page` holds any settled GPU-only mask (`Residency::GpuMask`) whose texels exist
    /// only on the GPU atlas texture and must be preserved across page growth via GPU-to-GPU copy.
    /// Returns `false` in O(1) when `gpu_only_counts[page] == 0`.
    #[doc(hidden)]
    pub fn has_gpu_masks_on_page(&self, page: usize) -> bool {
        self.outline_fills
            && page < MAX_OVERFLOW_PAGES
            && self.gpu_only_counts[page] > 0
            && self
                .map
                .values()
                .any(|r| matches!(r, Residency::GpuMask(g) if usize::from(g.page) == page))
    }

    /// Monotonic atlas revision advanced on page eviction or outline-mask reset.
    #[doc(hidden)]
    #[inline]
    pub fn clock(&self) -> u64 {
        self.clock
    }
}
