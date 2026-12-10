//! Atlas masks the GPU fills (`FontSmoothing::Windfoil`): the renderer draws each one's outline
//! coverage straight into its page (render/fill.rs), so a mask at rest and the same glyph drawn
//! from its outline in motion come from one coverage function.
//!
//! Each atlas entry's residency is a state machine ([`Residency`]). A GPU-filled mask's texels
//! live only on the GPU, so the page's CPU copy keeps zeros there, and when the renderer uploads
//! CPU rows over it (an icon placed beside it, a new texture) it is filled again.

use crate::*;
use rune_core::machine::Effects;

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
            (Residency::Filled(g, f), ResidencyEvent::RowsUploaded { page, rows: (y0, y1) })
                if u16::from(g.page) == page && u32::from(g.y) < y1 + 1 && u32::from(g.y) + u32::from(g.h) + 1 > y0 =>
            {
                *self = Residency::Pending(g, f);
                Effects::one(ResidencyEffect::Queue)
            }
            // A settled GPU-only mask has no retained outline record to refill, so evict it to
            // re-extract on demand if an overlapping upload or resend overwrites its rows.
            (Residency::GpuMask(g), ResidencyEvent::RowsUploaded { page, rows: (y0, y1) })
                if u16::from(g.page) == page && u32::from(g.y) < y1 + 1 && u32::from(g.y) + u32::from(g.h) + 1 > y0 =>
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
        matches!(self, Residency::Pending(..) | Residency::Filled(..) | Residency::GpuMask(_))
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
    BeginFrame { pinned: bool, has_pending: bool, has_records: bool },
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

impl OutlineEpochState {
    pub(crate) fn step(&mut self, event: OutlineEpochEvent) -> Effects<OutlineEpochEffect> {
        use OutlineEpochEvent as E;
        match (*self, event) {
            (_, E::Cleared) => {
                *self = Self::Empty;
                Effects::none()
            }
            (Self::Pinned, E::FillQueued | E::FillsDrained { .. }) => Effects::none(),
            (_, E::FillQueued) => {
                *self = Self::Filling;
                Effects::none()
            }
            (_, E::FillsDrained { has_records }) => {
                *self = if has_records { Self::Settled { idle_trims: 0 } } else { Self::Empty };
                Effects::none()
            }
            (_, E::BeginFrame { pinned: true, .. }) => {
                *self = Self::Pinned;
                Effects::none()
            }
            (_, E::BeginFrame { pinned: false, has_pending: true, .. }) => {
                *self = Self::Filling;
                Effects::none()
            }
            (_, E::BeginFrame { pinned: false, has_pending: false, has_records: false }) => {
                *self = Self::Empty;
                Effects::none()
            }
            (Self::Settled { .. }, E::BeginFrame { pinned: false, has_pending: false, has_records: true }) => {
                Effects::none()
            }
            (Self::Empty | Self::Filling | Self::Pinned, E::BeginFrame { pinned: false, has_pending: false, has_records: true }) => {
                *self = Self::Settled { idle_trims: 0 };
                Effects::none()
            }
            (Self::Settled { idle_trims }, E::TrimUnused { can_release: true }) => {
                let next = idle_trims.saturating_add(1);
                if next >= QUIET_TRIMS_BEFORE_RELEASE {
                    *self = Self::Empty;
                    Effects::one(OutlineEpochEffect::PromoteAndRelease)
                } else {
                    *self = Self::Settled { idle_trims: next };
                    Effects::none()
                }
            }
            (Self::Settled { .. }, E::Rest { can_release: true }) => {
                *self = Self::Empty;
                Effects::one(OutlineEpochEffect::PromoteAndRelease)
            }
            (Self::Empty | Self::Filling | Self::Pinned | Self::Settled { .. }, E::TrimUnused { .. } | E::Rest { .. }) => {
                Effects::none()
            }
        }
    }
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
    pub(crate) fn reserve(&mut self, key: GlyphKey, w: u32, h: u32, left: i32, top: i32, fill: Fill) -> Option<AtlasGlyph> {
        let (page, ax, ay) = self.place(w, h)?;
        let data = if page == 0 { &mut self.data } else { &mut self.pages[page - 1].data };
        if !data.is_empty() {
            let max_row = (data.len() / ATLAS_SIZE as usize) as u32;
            for row in (ay - 1)..(ay + h + 1).min(max_row) {
                let line = row as usize * ATLAS_SIZE as usize;
                data[line + ax as usize - 1..line + (ax + w + 1) as usize].fill(0);
            }
        }
        self.rasterized += 1;
        self.touch(page as u16, w * h);
        let g = AtlasGlyph::new(page, ax, ay, w, h, left, top, fill.coverage == 3);
        self.map.insert(key, Residency::Pending(g, fill));
        self.outline_fills = true;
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
    pub(super) fn bump_upload_gen(&mut self) {
        self.upload_gen = self.upload_gen.wrapping_add(1).max(1);
    }

    /// Steps every entry on `page` with `event`, queueing those it asks to. Only a mask filled
    /// from its outline steps, so with none in the atlas the entries aren't visited.
    #[doc(hidden)]
    pub fn rows_uploaded(&mut self, page: usize, rows: (u32, u32)) {
        self.bump_upload_gen();
        if !self.outline_fills { return; }
        let event = ResidencyEvent::RowsUploaded { page: page as u16, rows };
        let mut queued = Vec::new();
        let mut evicted = Vec::new();
        let mut evicted_texels = 0u32;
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
                if let Some(g) = entry.mask() {
                    evicted_texels = evicted_texels.saturating_add(g.texels());
                }
                evicted.push(*key);
            } else {
                any |= entry.outline_filled();
            }
        }
        if !evicted.is_empty() {
            for key in evicted {
                self.map.remove(&key);
            }
            if page < self.page_count() {
                let s = self.shelf_mut(page);
                s.live_texels = s.live_texels.saturating_sub(evicted_texels);
            }
            self.clock += 1;
            self.outlines.bump_generation();
        }
        self.outline_fills = any;
        let requeued = !queued.is_empty();
        for key in queued { self.queue(page, key); }
        if requeued {
            self.step_outline_epoch(OutlineEpochEvent::FillQueued);
        }
    }

    /// Whether any page has queued GPU fills waiting for the renderer.
    #[doc(hidden)]
    pub fn has_pending_fills(&self) -> bool {
        self.fills.iter().any(|q| !q.is_empty())
    }

    /// Each page's queued fills, stepped as run: the renderer draws them before the frame.
    #[doc(hidden)]
    pub fn take_fills(&mut self) -> Vec<(usize, Vec<QueuedFill>)> {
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
        let mut out = Vec::with_capacity(pending.len());
        for (page, keys) in pending.into_iter().enumerate() {
            let mut fills = Vec::with_capacity(keys.len());
            for key in keys {
                // A key whose page went since may live on another page now, queued there.
                let Some(entry) = self.map.get_mut(&key) else { continue };
                if let Residency::Pending(g, fill) = *entry && usize::from(g.page) == page {
                    fills.push(QueuedFill { rect: [u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h)], fill });
                    let _ = entry.step(ran);
                }
            }
            if !fills.is_empty() { out.push((page, fills)); }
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
            for key in evicted {
                self.map.remove(&key);
            }
            self.clock += 1;
            self.outline_fills = self.map.values().any(Residency::outline_filled);
        }
        let requeued = !queued.is_empty();
        for (page, key) in queued { self.queue(page, key); }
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

    /// Drops every GPU-only outline mask (`Pending`, `Filled`, and `GpuMask`). Their texels stay
    /// until their shelves are reused.
    pub(crate) fn forget_outline_masks(&mut self) {
        self.map.retain(|_, e| !e.outline_filled());
        self.outline_fills = false;
        self.fills.clear();
        self.clock += 1;
        self.step_outline_epoch(OutlineEpochEvent::Cleared);
    }

    /// Drops masks that still reference records inside `OutlineStore` (`Pending` and `Filled`)
    /// after `OutlineStore::begin_frame` resets, preserving already-settled `Residency::GpuMask`
    /// entries whose texels remain live on `Renderer::atlas`.
    pub(crate) fn forget_outline_records(&mut self) {
        let mut any_gpu_only = false;
        self.map.retain(|_, e| {
            let keep = !e.uses_outline_record();
            if keep {
                any_gpu_only |= e.outline_filled();
            }
            keep
        });
        self.outline_fills = any_gpu_only;
        self.fills.clear();
        self.clock += 1;
        self.step_outline_epoch(OutlineEpochEvent::Cleared);
    }

    /// Whether any entry in `map` is a settled GPU-only mask (`Residency::GpuMask`).
    #[doc(hidden)]
    pub fn has_gpu_masks(&self) -> bool {
        self.outline_fills && self.map.values().any(|r| matches!(r, Residency::GpuMask(_)))
    }

    /// Whether `page` holds any settled GPU-only mask (`Residency::GpuMask`) whose texels exist
    /// only on the GPU atlas texture and must be preserved across page growth via GPU-to-GPU copy.
    #[doc(hidden)]
    pub fn has_gpu_masks_on_page(&self, page: usize) -> bool {
        self.outline_fills
            && self
                .map
                .values()
                .any(|r| matches!(r, Residency::GpuMask(g) if usize::from(g.page) == page))
    }

    /// Finds the `(GlyphKey, AtlasGlyph)` for a settled `Residency::GpuMask` sampled by `quad`.
    pub(crate) fn gpu_mask_for_quad(&self, quad: &GlyphQuad) -> Option<(GlyphKey, AtlasGlyph)> {
        if quad.color != 0 || quad.outline.is_some() || !self.outline_fills {
            return None;
        }
        let page = quad.atlas_page();
        let [uxf, uyf] = quad.atlas_uv();
        if uxf < 0.0 || uyf < 0.0 {
            return None;
        }
        let (ux, uy) = (uxf as u32, uyf as u32);
        self.map.iter().find_map(|(&key, r)| match *r {
            Residency::GpuMask(g)
                if usize::from(g.page) == page && u32::from(g.x) == ux && u32::from(g.y) == uy =>
            {
                Some((key, g))
            }
            _ => None,
        })
    }

    fn can_promote_gpu_outlines(&self) -> bool {
        !cfg!(target_arch = "wasm32")
            && self.backing == AtlasBacking::Gpu
            && self.outlines.backing() == crate::outline::OutlineBacking::Gpu
            && !self.has_pending_fills()
            && !self.outlines.has_dirty_texels()
            && self.outlines.diagram_texels_used() == 0
    }

    fn can_release_settled_outlines(&self) -> bool {
        self.can_promote_gpu_outlines()
            && self.outlines.rows() > crate::outline::OutlineStore::MIN_ROWS
    }

    /// Legacy test/caller wrapper pinning both pages and outlines when `pinned_mask != 0`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn begin_frame(&mut self, pinned_mask: u32) {
        self.begin_frame_with_pins(pinned_mask, pinned_mask != 0);
    }

    /// Resets `OutlineStore` on hard overflow (`self.full`), promotes settled GPU-backed fills
    /// without eviction when `OutlineStore` exceeds `ACTIVE_SOFT_ROWS` on an unpinned frame, and
    /// steps `outline_epoch`.
    pub(super) fn begin_outline_frame(&mut self, pin_outlines: bool) {
        if self.outlines.begin_frame(pin_outlines) {
            self.forget_outline_records();
        } else if !pin_outlines
            && self.outlines.exceeds_active_soft_rows()
            && self.can_promote_gpu_outlines()
            && self.promote_settled_outlines()
        {
            self.step_outline_epoch(OutlineEpochEvent::Cleared);
        }
        self.step_outline_epoch(OutlineEpochEvent::BeginFrame {
            pinned: pin_outlines,
            has_pending: self.has_pending_fills(),
            has_records: self.outlines.has_records(),
        });
    }

    pub(crate) fn step_outline_epoch(&mut self, event: OutlineEpochEvent) {
        for effect in self.outline_epoch.step(event) {
            match effect {
                OutlineEpochEffect::PromoteAndRelease => {
                    if !self.promote_settled_outlines() {
                        self.outline_epoch = OutlineEpochState::Filling;
                    }
                }
            }
        }
    }

    /// Advances the outline epoch machine on periodic active `trim_unused`.
    pub(super) fn trim_settled_outlines(&mut self) {
        let can_release = self.can_release_settled_outlines();
        self.step_outline_epoch(OutlineEpochEvent::TrimUnused { can_release });
    }

    /// Immediately promotes settled GPU-resident masks and releases `OutlineStore` on idle
    /// `rest()` when eligible.
    pub(crate) fn rest_outlines(&mut self) {
        let can_release = self.can_release_settled_outlines();
        self.step_outline_epoch(OutlineEpochEvent::Rest { can_release });
    }

    fn promote_settled_outlines(&mut self) -> bool {
        if self.has_pending_fills()
            || self.map.values().any(|r| matches!(r, Residency::Pending(..)))
        {
            return false;
        }
        let mut any_gpu_only = false;
        for entry in self.map.values_mut() {
            match *entry {
                Residency::Filled(g, _) => {
                    *entry = Residency::GpuMask(g);
                    any_gpu_only = true;
                }
                Residency::GpuMask(_) => {
                    any_gpu_only = true;
                }
                Residency::Blank | Residency::Uploaded(_) | Residency::Pending(..) => {}
            }
        }
        self.outline_fills = any_gpu_only;
        self.outlines.release_keeping_backing();
        true
    }
}

impl Atlas {
    /// Monotonic atlas revision advanced on page eviction or outline-mask reset.
    #[doc(hidden)]
    #[inline]
    pub fn clock(&self) -> u64 {
        self.clock
    }

    pub(crate) fn outline_fill_for_quad(&self, quad: &GlyphQuad) -> Option<(Fill, [u32; 2], u32, u32, bool, u32, usize)> {
        if quad.color != 0 {
            return None;
        }
        let w = quad.rect[2].round() as u32;
        let h = quad.rect[3].round() as u32;
        if w == 0 || h == 0 {
            return None;
        }
        let need = (w as usize).checked_mul(h as usize)?;
        if let Some(o) = quad.outline {
            let lcd = o.coverage == 3;
            let fill = Fill {
                record: o.record,
                hint: o.hint,
                scale: o.scale,
                radius: o.radius,
                pen: [if lcd { (o.pen[0] - quad.rect[0]) * 3.0 } else { o.pen[0] - quad.rect[0] }, o.pen[1] - quad.rect[1]],
                coverage: o.coverage,
            };
            return Some((fill, [0, 0], if lcd { w * 3 } else { w }, h, lcd, w, need));
        }
        if !self.outline_fills {
            return None;
        }
        let page = quad.atlas_page();
        let [uxf, uyf] = quad.atlas_uv();
        if uxf < 0.0 || uyf < 0.0 {
            return None;
        }
        let (ux, uy) = (uxf as u32, uyf as u32);
        let (g, fill) = self.map.values().find_map(|r| match *r {
            Residency::Pending(g, fill) | Residency::Filled(g, fill)
                if usize::from(g.page) == page && u32::from(g.x) == ux && u32::from(g.y) == uy => Some((g, fill)),
            _ => None,
        })?;
        Some((fill, [u32::from(g.x), u32::from(g.y)], u32::from(g.w), u32::from(g.h), g.lcd, w, need))
    }

    /// Copies `quad`'s grayscale coverage mask (`w × h` bytes, `0..=255`, row-major) into `out`.
    ///
    /// Works for CPU-uploaded alpha and LCD masks (averaging 3-subpixel LCD masks to grayscale
    /// coverage per pixel) as well as GPU-filled Windfoil masks (`Residency::Pending` /
    /// `Residency::Filled`) and direct outline quads while their outline texels are retained on
    /// the CPU. Returns `None` for outline quads whose texels were dropped in
    /// [`crate::outline::OutlineBacking::Gpu`] (call [`crate::TextSystem::copy_glyph_mask`] to
    /// re-extract on demand).
    #[doc(hidden)]
    pub fn copy_glyph_mask(&self, quad: &GlyphQuad, out: &mut Vec<u8>) -> Option<(u32, u32)> {
        if quad.color != 0 {
            return None;
        }
        if let Some((fill, at, raw_w, h, lcd, w, need)) = self.outline_fill_for_quad(quad) {
            if !self.outlines.has_cpu_record(fill.record, fill.hint) {
                return None;
            }
            return self.fill_grayscale_mask(&fill, at, raw_w, h, lcd, w, need, out);
        }
        let w = quad.rect[2].round() as u32;
        let h = quad.rect[3].round() as u32;
        if w == 0 || h == 0 {
            return None;
        }
        let need = (w as usize).checked_mul(h as usize)?;
        let page = quad.atlas_page();
        let [uxf, uyf] = quad.atlas_uv();
        if uxf < 0.0 || uyf < 0.0 {
            return None;
        }
        let (ux, uy) = (uxf as u32, uyf as u32);
        let src_w = if quad.lcd { w.checked_mul(3)? } else { w };
        if ux.checked_add(src_w)? > ATLAS_SIZE {
            return None;
        }
        if let Some(data) = self.page_data(page).filter(|d| !d.is_empty()) {
            let stride = ATLAS_SIZE as usize;
            let end_row = (uy.checked_add(h)? as usize).checked_mul(stride)?;
            if end_row > data.len() {
                return None;
            }
            out.clear();
            out.reserve(need);
            for row in 0..h {
                let base = (uy + row) as usize * stride + ux as usize;
                if quad.lcd {
                    for x in 0..w as usize {
                        let p = base + x * 3;
                        out.push(((u16::from(data[p]) + u16::from(data[p + 1]) + u16::from(data[p + 2]) + 1) / 3) as u8);
                    }
                } else {
                    out.extend_from_slice(&data[base..base + w as usize]);
                }
            }
            return Some((w, h));
        }
        let raw = self.sparse(page)?.find_mask(ux, uy, src_w, h)?;
        out.clear();
        out.reserve(need);
        if quad.lcd {
            for px in raw.as_chunks::<3>().0 {
                out.push(((u16::from(px[0]) + u16::from(px[1]) + u16::from(px[2]) + 1) / 3) as u8);
            }
        } else {
            out.extend_from_slice(raw);
        }
        Some((w, h))
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_grayscale_mask(
        &self,
        fill: &Fill,
        at: [u32; 2],
        raw_w: u32,
        h: u32,
        lcd: bool,
        w: u32,
        need: usize,
        out: &mut Vec<u8>,
    ) -> Option<(u32, u32)> {
        if lcd {
            let mut raw = Vec::with_capacity((raw_w as usize).checked_mul(h as usize)?);
            crate::outline::fill_mask(&self.outlines, fill, at, raw_w, h, &mut raw);
            if raw.len() != need.checked_mul(3)? {
                return None;
            }
            out.clear();
            out.reserve(need);
            for px in raw.as_chunks::<3>().0 {
                out.push(((u16::from(px[0]) + u16::from(px[1]) + u16::from(px[2]) + 1) / 3) as u8);
            }
        } else {
            out.clear();
            out.reserve(need);
            crate::outline::fill_mask(&self.outlines, fill, at, raw_w, h, out);
            if out.len() != need {
                return None;
            }
        }
        Some((w, h))
    }

    /// Every mask the GPU filled, by page, with the bytes `outline::fill_mask` gives for it:
    /// what a CPU fill of the same mask writes (`Renderer::fill_drift` compares the two).
    #[doc(hidden)]
    pub fn gpu_fills(&self) -> Vec<(u16, [u32; 4], Vec<u8>)> {
        self.map.values().filter_map(|r| match *r {
            Residency::Filled(g, fill) => {
                let (x, y, w, h) = (u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h));
                let mut bytes = Vec::with_capacity(g.texels() as usize);
                crate::outline::fill_mask(&self.outlines, &fill, [x, y], w, h, &mut bytes);
                Some((u16::from(g.page), [x, y, w, h], bytes))
            }
            _ => None,
        }).collect()
    }
}
impl GlyphKey {
    pub(crate) const MAX_GLYPH: u32 = (1 << 24) - 1;
    pub(crate) const MAX_SUBPX: u8 = (1 << 6) - 1;
    pub(crate) const MAX_SUBPY: u8 = (1 << 2) - 1;
    pub(crate) const MAX_SKEW: u8 = (1 << 6) - 1;
    const COLOR_BIT: u64 = 1u64 << 63;
    const COLOR_META_MASK: u64 = (1u64 << 40) - 1;

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) const fn from_raw(
        font: u64, index: u32, glyph: u32, size: u32, coords: u64,
        subpx: u8, subpy: u8, dilation: u32, apple: u8, skew: u8, bold: bool, color: bool,
    ) -> Self {
        let mut meta = (glyph & Self::MAX_GLYPH) as u64;
        meta |= ((index & 0xFFFF) as u64) << 24;
        meta |= ((subpx & Self::MAX_SUBPX) as u64) << 40;
        meta |= ((subpy & Self::MAX_SUBPY) as u64) << 46;
        meta |= (apple as u64) << 48;
        meta |= ((skew & Self::MAX_SKEW) as u64) << 56;
        if bold { meta |= 1u64 << 62; }
        if color { meta |= Self::COLOR_BIT; }
        Self { font, coords, size, dilation, meta }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn new(
        font: u64, index: u32, glyph: u32, size: u32, coords: u64,
        subpx: u8, subpy: u8, dilation: u32, apple: u8, skew: u8, bold: bool,
    ) -> Self {
        debug_assert!(glyph <= Self::MAX_GLYPH && index <= u32::from(u16::MAX));
        debug_assert!(subpx <= Self::MAX_SUBPX && subpy <= Self::MAX_SUBPY && skew <= Self::MAX_SKEW);
        Self::from_raw(font, index, glyph, size, coords, subpx, subpy, dilation, apple, skew, bold, false)
    }

    #[inline]
    pub(crate) const fn for_color(self) -> Self {
        Self { dilation: 0, meta: self.meta & Self::COLOR_META_MASK, ..self }
    }

    #[inline]
    pub(super) const fn with_font(self, font: u64, color: bool) -> Self {
        let meta = if color { self.meta | Self::COLOR_BIT } else { self.meta & !Self::COLOR_BIT };
        Self { font, meta, ..self }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn with_glyph(self, glyph: u32) -> Self {
        debug_assert!(glyph <= Self::MAX_GLYPH);
        Self { meta: (self.meta & !u64::from(Self::MAX_GLYPH)) | u64::from(glyph & Self::MAX_GLYPH), ..self }
    }

    #[inline] pub(crate) const fn glyph(self) -> u32 { (self.meta & 0x00FF_FFFF) as u32 }
    #[inline] pub(crate) const fn index(self) -> u32 { ((self.meta >> 24) & 0xFFFF) as u32 }
    #[inline] pub(crate) const fn subpx(self) -> u8 { ((self.meta >> 40) & 0x3F) as u8 }
    #[inline] pub(crate) const fn subpy(self) -> u8 { ((self.meta >> 46) & 0x03) as u8 }
    #[inline] pub(crate) const fn apple(self) -> u8 { ((self.meta >> 48) & 0xFF) as u8 }
    #[inline] pub(crate) const fn skew(self) -> u8 { ((self.meta >> 56) & 0x3F) as u8 }
    #[inline] pub(crate) const fn bold(self) -> bool { (self.meta & (1u64 << 62)) != 0 }
    #[inline] pub(super) const fn color(self) -> bool { (self.meta & Self::COLOR_BIT) != 0 }
}
