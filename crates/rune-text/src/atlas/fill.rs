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
    /// Filled on the GPU.
    Filled(AtlasGlyph, Fill),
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
                if u16::from(g.page) == page && u32::from(g.y) < y1 + 1 && u32::from(g.y) + u32::from(g.h) + 1 > y0 => {
                *self = Residency::Pending(g, f);
                Effects::one(ResidencyEffect::Queue)
            }
            _ => Effects::none(),
        }
    }

    /// The mask a quad samples, if it draws.
    pub(crate) fn mask(&self) -> Option<AtlasGlyph> {
        match *self {
            Residency::Blank => None,
            Residency::Uploaded(g) | Residency::Pending(g, _) | Residency::Filled(g, _) => Some(g),
        }
    }

    /// Whether its texels come from an outline record.
    pub(super) fn outline_filled(&self) -> bool {
        matches!(self, Residency::Pending(..) | Residency::Filled(..))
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
        let mut any = false;
        for (key, entry) in self.map.iter_mut() {
            if entry.step(event).into_iter().any(|e| e == ResidencyEffect::Queue) { queued.push(*key); }
            any |= entry.outline_filled();
        }
        self.outline_fills = any;
        for key in queued { self.queue(page, key); }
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
        out
    }

    /// Every mask the GPU filled goes back in its page's queue, for the CPU to fill
    /// (`render::cpu_boot::fill_masks`): the GPU that held its texels is gone (a page whose
    /// device was lost), and the page's CPU copy has zeros under it.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)]
    pub fn refill_gpu_masks(&mut self) {
        let mut queued = Vec::new();
        for (key, entry) in self.map.iter_mut() {
            if let Residency::Filled(g, fill) = *entry {
                *entry = Residency::Pending(g, fill);
                queued.push((usize::from(g.page), *key));
            }
        }
        for (page, key) in queued { self.queue(page, key); }
    }

    /// Invalidates outline records for re-upload, forgetting GPU-filled outline masks if
    /// GPU-backed storage had already dropped CPU texels and reset the store.
    #[doc(hidden)]
    pub fn invalidate_outlines(&mut self) {
        if self.outlines.invalidate() {
            self.forget_outline_masks();
        }
    }

    /// Drops every mask an outline record filled: the outline store started again, so their
    /// records are gone. Their texels stay until their shelves are reused.
    pub(crate) fn forget_outline_masks(&mut self) {
        self.map.retain(|_, e| !e.outline_filled());
        self.outline_fills = false;
        self.fills.clear();
        self.clock += 1;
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
