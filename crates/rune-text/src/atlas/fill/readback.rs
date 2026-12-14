//! Recover pixel coverage from filled atlas masks or retained outlines.

use super::{Fill, Residency};
use crate::{ATLAS_SIZE, Atlas, AtlasGlyph, GlyphKey, GlyphQuad};

impl Atlas {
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

    /// Every mask the GPU filled whose CPU outline texels are still retained, by page, with the
    /// bytes `outline::fill_mask` gives for it (`Renderer::fill_drift` compares the two).
    ///
    /// Masks whose outline texels were dropped by `OutlineBacking::Gpu` or promoted to settled
    /// `Residency::GpuMask` are skipped rather than emitting blank zero masks.
    #[doc(hidden)]
    pub fn gpu_fills(&self) -> Vec<(u16, [u32; 4], Vec<u8>)> {
        self.gpu_fills_with_unavailable().0
    }

    /// Like [`Self::gpu_fills`], also returning the count of GPU-filled masks whose CPU reference
    /// is unavailable from `Atlas` alone (dropped `Residency::Filled` outline records plus settled
    /// `Residency::GpuMask` entries whose outline epoch was already released).
    #[doc(hidden)]
    pub fn gpu_fills_with_unavailable(&self) -> (Vec<(u16, [u32; 4], Vec<u8>)>, usize) {
        let mut fills = Vec::new();
        let mut unavailable = 0usize;
        for r in self.map.values() {
            match *r {
                Residency::Filled(g, fill) => {
                    let (x, y, w, h) = (u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h));
                    if w == 0 || h == 0 {
                        continue;
                    }
                    let Some(need) = (w as usize).checked_mul(h as usize) else {
                        unavailable += 1;
                        continue;
                    };
                    if !self.outlines.has_cpu_record(fill.record, fill.hint) {
                        unavailable += 1;
                        continue;
                    }
                    let mut bytes = Vec::with_capacity(need);
                    crate::outline::fill_mask(&self.outlines, &fill, [x, y], w, h, &mut bytes);
                    if bytes.len() != need {
                        unavailable += 1;
                        continue;
                    }
                    fills.push((u16::from(g.page), [x, y, w, h], bytes));
                }
                Residency::GpuMask(g) => {
                    if g.w > 0 && g.h > 0 {
                        unavailable += 1;
                    }
                }
                Residency::Blank | Residency::Uploaded(_) | Residency::Pending(..) => {}
            }
        }
        (fills, unavailable)
    }
}

impl crate::TextSystem {
    /// Every mask the GPU filled, reconstructing CPU reference bytes even after
    /// [`crate::outline::OutlineBacking::Gpu`] drops CPU outline texels or an idle epoch promotes
    /// `Residency::Filled` entries to settled `Residency::GpuMask`.
    ///
    /// Returns `(masks, unavailable)`, incrementing `unavailable` only when font-blob lookup or
    /// outline extraction fails for a GPU-filled entry.
    #[doc(hidden)]
    pub fn gpu_fills_reconstructed(&self) -> (Vec<(u16, [u32; 4], Vec<u8>)>, usize) {
        let mut fills = Vec::new();
        let mut unavailable = 0usize;
        for (key, r) in &self.atlas.map {
            match *r {
                Residency::Filled(g, fill) => {
                    let (x, y, w, h) = (u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h));
                    if w == 0 || h == 0 {
                        continue;
                    }
                    let Some(need) = (w as usize).checked_mul(h as usize) else {
                        unavailable += 1;
                        continue;
                    };
                    let mut bytes = Vec::with_capacity(need);
                    if self.atlas.outlines.has_cpu_record(fill.record, fill.hint) {
                        crate::outline::fill_mask(&self.atlas.outlines, &fill, [x, y], w, h, &mut bytes);
                    } else if let Some((local_store, local_fill)) = self.rebuild_outline_fill(&fill) {
                        crate::outline::fill_mask(&local_store, &local_fill, [x, y], w, h, &mut bytes);
                    } else {
                        unavailable += 1;
                        continue;
                    }
                    if bytes.len() != need {
                        unavailable += 1;
                        continue;
                    }
                    fills.push((u16::from(g.page), [x, y, w, h], bytes));
                }
                Residency::GpuMask(g) => {
                    let (x, y, w, h) = (u32::from(g.x), u32::from(g.y), u32::from(g.w), u32::from(g.h));
                    if w == 0 || h == 0 {
                        continue;
                    }
                    let Some(need) = (w as usize).checked_mul(h as usize) else {
                        unavailable += 1;
                        continue;
                    };
                    match self.reconstruct_gpu_mask_at(key, g, [x, y]) {
                        Some(bytes) if bytes.len() == need => {
                            fills.push((u16::from(g.page), [x, y, w, h], bytes));
                        }
                        _ => unavailable += 1,
                    }
                }
                Residency::Blank | Residency::Uploaded(_) | Residency::Pending(..) => {}
            }
        }
        (fills, unavailable)
    }
}

#[cfg(test)]
#[path = "readback_tests.rs"]
mod readback_tests;
