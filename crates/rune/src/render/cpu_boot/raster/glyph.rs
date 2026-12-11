use std::collections::VecDeque;

use super::Painter;
use super::segments::{centres, row_segments};
use super::super::blend;
use super::super::shade::Clip;
use crate::render::Instance;
use crate::render::instance::shader_consts;
use crate::render::variant::LCD_MEAN_EPSILON;

/// Number of distinct sums for a raw `(r, g, b)` LCD subpixel byte triplet (`0..=765`).
pub(in super::super) const LCD_MEAN_ENTRIES: usize = 255 * 3 + 1;

/// Exact original LCD mean gamma expression for a raw `(r, g, b)` triplet sum `0..=765`.
///
/// Preserves the exact two-step IEEE-754 division order (`/ OUTLINE_SUBPIXEL_STRIDE / 255.0`)
/// before `powf(e)` so table lookups match the original per-pixel expression bit-for-bit.
#[inline]
pub(in super::super) fn lcd_mean_exact(sum: usize, e: f32) -> f32 {
    (sum as f32 / shader_consts::OUTLINE_SUBPIXEL_STRIDE / 255.0).powf(e)
}

struct PowEntry {
    bits: u32,
    channel: [f32; 256],
    lcd_mean: Option<Box<[f32; LCD_MEAN_ENTRIES]>>,
}

/// `pow(cov / 255, e)` for each coverage byte and `pow((r + g + b) / 3 / 255, e)` for each raw
/// LCD triplet sum (`0..=765`), per exponent bit pattern: Skia's text gamma keys a handful of
/// exponents by the text's luminance, and a frame's text alternates between them (syntax colours),
/// so the last `POW_TABLES` stay.
#[derive(Default)]
pub(super) struct Pow {
    tables: VecDeque<PowEntry>,
    spare_lcd: Option<Box<[f32; LCD_MEAN_ENTRIES]>>,
    #[cfg(test)]
    lcd_mean_builds: u64,
}

const POW_TABLES: usize = 16;
#[cfg_attr(not(any(target_os = "windows", target_os = "linux", test)), allow(dead_code))]
const POW_REST_CAP: usize = 4;

impl Pow {
    #[inline]
    pub(super) fn len(&self) -> usize {
        self.tables.len()
    }

    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", test)), allow(dead_code))]
    pub(super) fn trim_rest(&mut self) {
        self.spare_lcd = None;
        while self.tables.len() > POW_REST_CAP {
            self.tables.pop_front();
        }
        self.tables.shrink_to_fit();
    }

    #[cfg(test)]
    pub(super) fn retained_bytes(&self) -> usize {
        let entries = self.tables.capacity() * std::mem::size_of::<PowEntry>();
        let lcd_boxes = self.tables.iter().filter(|e| e.lcd_mean.is_some()).count()
            + usize::from(self.spare_lcd.is_some());
        entries + lcd_boxes * std::mem::size_of::<[f32; LCD_MEAN_ENTRIES]>()
    }

    fn index(&mut self, e: f32) -> usize {
        let bits = e.to_bits();
        match self.tables.iter().position(|entry| entry.bits == bits) {
            Some(at) => at,
            None => {
                if self.tables.len() == POW_TABLES {
                    if let Some(evicted) = self.tables.pop_front()
                        && let Some(buf) = evicted.lcd_mean
                        && self.spare_lcd.is_none()
                    {
                        self.spare_lcd = Some(buf);
                    }
                }
                self.tables.push_back(PowEntry {
                    bits,
                    channel: std::array::from_fn(|c| {
                        if e == 1.0 { c as f32 / 255.0 } else { (c as f32 / 255.0).powf(e) }
                    }),
                    lcd_mean: None,
                });
                self.tables.len() - 1
            }
        }
    }

    fn ensure_lcd_mean(&mut self, table: usize, e: f32) {
        if self.tables[table].lcd_mean.is_some() {
            return;
        }
        #[cfg(test)]
        {
            self.lcd_mean_builds += 1;
        }
        let mut buf = self.spare_lcd.take().unwrap_or_else(|| Box::new([0.0; LCD_MEAN_ENTRIES]));
        for (sum, slot) in buf.iter_mut().enumerate() {
            *slot = lcd_mean_exact(sum, e);
        }
        self.tables[table].lcd_mean = Some(buf);
    }
}

impl Painter<'_, '_> {
    /// A `KIND_GLYPH` from its atlas mask: whole texels at rest, bilinear when its quad is
    /// scaled (`uv.z > 0`) or turned (`params.x`), a subpixel mask's three texels a pixel
    /// (`radii.x`).
    pub(super) fn glyph(&mut self, i: &Instance, r: [u32; 4], clip: &Clip) {
        if i.radii[3] > 0.0 { return self.outline(i, r, clip); }
        let Some(mask) = self.scene.glyph_pages.get(i.params[2] as usize).map(std::borrow::Cow::as_ref) else { return };
        let side = crate::text::ATLAS_SIZE as i32;
        let rows = (mask.len() / crate::text::ATLAS_SIZE as usize) as i32;
        let load = |x: i32, y: i32| -> u8 { if x < 0 || y < 0 || x >= side || y >= rows { 0 } else { mask[(y * side + x) as usize] } };
        let e = i.params[3];
        let turn = i.params[0];
        let rotated = turn != 0.0;
        let filtered = i.uv[2] > 0.0 || rotated;
        let lcd = i.radii[0] > shader_consts::FLAG_ON_THRESHOLD && !filtered;
        // Subpixel text blends by channel over the window; inside layers it draws grayscale.
        let by_channel = lcd && self.scene.lcd && self.depth == 0;
        let (sin, cos) = turn.sin_cos();
        let centre = [i.rect[0] + i.rect[2] * 0.5, i.rect[1] + i.rect[3] * 0.5];
        let span = if i.uv[2] > 0.0 { [i.uv[2], i.uv[3]] } else { [i.rect[2], i.rect[3]] };
        let table = self.pow.index(e);
        if lcd {
            self.pow.ensure_lcd_mean(table, e);
        }
        let mut count = 0u64;
        let segs = self.segments(r, None, clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if row_alpha <= 0.0 { continue; }
            let (whole, vis) = (seg.whole, &seg.vis);
            let fill_row = if row_alpha == 1.0 { i.fill } else { i.fill.map(|v| v * row_alpha) };
            let ty = i.uv[1] as i32 + (py - i.rect[1]).floor() as i32;
            if !lcd && !filtered {
                // A mask at rest: one texel a pixel, a row of them per row.
                if ty < 0 || ty >= rows { continue; }
                let row = &mask[(ty * side) as usize..((ty + 1) * side) as usize];
                let t0 = i.uv[0] as i32 + (r[0] as f32 + 0.5 - i.rect[0]).floor() as i32 - r[0] as i32;
                let (wa, wb) = centres(whole, r[0], r[2]);
                for (va, vb) in vis.iter() {
                    let valid_a = (0i64 - i64::from(t0)).clamp(i64::from(va), i64::from(vb)) as u32;
                    let valid_b = (i64::from(side) - i64::from(t0)).clamp(i64::from(valid_a), i64::from(vb)) as u32;
                    if valid_b <= valid_a { continue; }
                    let sa = wa.max(valid_a);
                    let sb = wb.min(valid_b);
                    for x in valid_a..sa.min(valid_b) {
                        let v = row[(i64::from(t0) + i64::from(x)) as usize];
                        if v == 0 { continue; }
                        count += 1;
                        let px = x as f32 + 0.5;
                        let a = if px >= whole.0 && px <= whole.1 { row_alpha } else { clip.alpha([px, py]) };
                        let cov = self.pow.tables[table].channel[v as usize];
                        self.put(x, y, i.fill.map(|f| f * cov * a));
                    }
                    if sb > sa {
                        let src_off = (i64::from(t0) + i64::from(sa)) as usize;
                        let n = (sb - sa) as usize;
                        let channel = &self.pow.tables[table].channel;
                        if self.depth == 0 {
                            count += blend::over_mask_row(
                                self.surface.row(sa, y, sb - sa),
                                &row[src_off..src_off + n],
                                fill_row,
                                channel,
                            );
                        } else {
                            let slot_a = self.slot(sa, y);
                            let top = &mut self.layers[self.depth - 1];
                            count += blend::over_mask_layer_row(
                                &mut top.px[slot_a..slot_a + n],
                                &row[src_off..src_off + n],
                                fill_row,
                                channel,
                                top.additive,
                            );
                        }
                    }
                    let tail_a = if sb > sa { sb } else { sa.min(valid_b) };
                    for x in tail_a..valid_b {
                        let v = row[(i64::from(t0) + i64::from(x)) as usize];
                        if v == 0 { continue; }
                        count += 1;
                        let px = x as f32 + 0.5;
                        let a = if px >= whole.0 && px <= whole.1 { row_alpha } else { clip.alpha([px, py]) };
                        let cov = self.pow.tables[table].channel[v as usize];
                        self.put(x, y, i.fill.map(|f| f * cov * a));
                    }
                }
                continue;
            }
            if lcd {
                if ty < 0 || ty >= rows { continue; }
                let row = &mask[(ty * side) as usize..((ty + 1) * side) as usize];
                let step_exact = by_channel
                    && i.rect[0].fract() == 0.0
                    && i.rect[0].abs() < 4_194_304.0
                    && r[2] < 4_194_304;
                if step_exact {
                    let stride = shader_consts::OUTLINE_SUBPIXEL_STRIDE as i64;
                    let base_tx = i64::from(i.uv[0] as i32) - (i.rect[0] as i64) * stride;
                    let (wa, wb) = centres(whole, r[0], r[2]);
                    for (va, vb) in vis.iter() {
                        let neg = -base_tx;
                        let in_a = neg.div_euclid(stride) + i64::from(neg.rem_euclid(stride) != 0);
                        let in_b = (i64::from(side) - base_tx).div_euclid(stride);
                        let full_a = in_a.clamp(i64::from(va), i64::from(vb)) as u32;
                        let full_b = in_b.clamp(i64::from(full_a), i64::from(vb)) as u32;
                        let sa = wa.max(full_a);
                        let sb = wb.min(full_b);
                        for x in va..sa.min(vb) {
                            count += self.glyph_lcd_px(i, x, y, ty, py, whole, row_alpha, clip, by_channel, table, &load);
                        }
                        if sb > sa {
                            let tx0 = (base_tx + i64::from(sa) * stride) as usize;
                            let n = (sb - sa) as usize;
                            let entry = &self.pow.tables[table];
                            if let Some(lcd_mean) = entry.lcd_mean.as_deref() {
                                count += blend::over_lcd_row(
                                    self.surface.row(sa, y, sb - sa),
                                    &row[tx0..tx0 + n * 3],
                                    fill_row,
                                    &entry.channel,
                                    lcd_mean,
                                );
                            }
                        }
                        let tail_a = if sb > sa { sb } else { sa.min(vb) };
                        for x in tail_a..vb {
                            count += self.glyph_lcd_px(i, x, y, ty, py, whole, row_alpha, clip, by_channel, table, &load);
                        }
                    }
                    continue;
                }
                for x in vis.iter().flat_map(|(a, b)| a..b) {
                    count += self.glyph_lcd_px(i, x, y, ty, py, whole, row_alpha, clip, by_channel, table, &load);
                }
                continue;
            }
            // Filtered glyphs (scaled or rotated) keep float bilinear coverage on the exact float path.
            for x in vis.iter().flat_map(|(a, b)| a..b) {
                let px = x as f32 + 0.5;
                // A turned icon samples at its unturned point; outside its quad is outside.
                let p = if rotated {
                    let d = [px - centre[0], py - centre[1]];
                    [centre[0] + cos * d[0] + sin * d[1], centre[1] - sin * d[0] + cos * d[1]]
                } else { [px, py] };
                if rotated && (p[0] < i.rect[0] || p[1] < i.rect[1] || p[0] >= i.rect[0] + i.rect[2] || p[1] >= i.rect[1] + i.rect[3]) { continue; }
                let local = [(p[0] - i.rect[0]) * span[0] / i.rect[2] - 0.5, (p[1] - i.rect[1]) * span[1] / i.rect[3] - 0.5];
                let base = [local[0].floor(), local[1].floor()];
                let f = [local[0] - base[0], local[1] - base[1]];
                let t = [(i.uv[0] + base[0]) as i32, (i.uv[1] + base[1]) as i32];
                let s = |dx: i32, dy: i32| load(t[0] + dx, t[1] + dy) as f32 / 255.0;
                let mix = |a: f32, b: f32, t: f32| a * (1.0 - t) + b * t;
                let c = mix(mix(s(0, 0), s(1, 0), f[0]), mix(s(0, 1), s(1, 1), f[0]), f[1]);
                if c <= 0.0 { continue; }
                let cov = if e == 1.0 { c } else { c.powf(e) };
                count += 1;
                let a = if px >= whole.0 && px <= whole.1 { row_alpha } else { clip.alpha([px, py]) };
                self.put(x, y, i.fill.map(|v| v * cov * a));
            }
        }
        self.stats.glyph_px += count;
        self.segs = segs;
    }

    #[inline]
    fn glyph_lcd_px(
        &mut self,
        i: &Instance,
        x: u32,
        y: u32,
        ty: i32,
        py: f32,
        whole: (f32, f32),
        row_alpha: f32,
        clip: &Clip,
        by_channel: bool,
        table: usize,
        load: &impl Fn(i32, i32) -> u8,
    ) -> u64 {
        let px = x as f32 + 0.5;
        let tx = i.uv[0] as i32 + (px - i.rect[0]).floor() as i32 * shader_consts::OUTLINE_SUBPIXEL_STRIDE as i32;
        let c3 = [load(tx, ty), load(tx + 1, ty), load(tx + 2, ty)];
        if c3 == [0; 3] {
            return 0;
        }
        let a = if px >= whole.0 && px <= whole.1 { row_alpha } else { clip.alpha([px, py]) };
        let sum = c3[0] as usize + c3[1] as usize + c3[2] as usize;
        let (mean, kc) = {
            let entry = &self.pow.tables[table];
            let mean = match entry.lcd_mean.as_deref() {
                Some(lut) => lut[sum],
                None => lcd_mean_exact(sum, i.params[3]),
            };
            let kc = c3.map(|v| entry.channel[v as usize]);
            (mean, kc)
        };
        if by_channel {
            if mean < LCD_MEAN_EPSILON {
                return 1;
            }
            let f = i.fill.map(|v| v * a);
            self.surface.blend_lcd(
                x,
                y,
                [f[0] * kc[0], f[1] * kc[1], f[2] * kc[2], f[3] * mean],
                kc.map(|v| f[3] * v),
            );
        } else {
            self.put(x, y, i.fill.map(|v| v * mean * a));
        }
        1
    }

    /// A glyph drawn from its outline (text whose scale moves): outline.wgsl's `outline_glyph`,
    /// Windfoil's box (coverage 0), or one box about each subpixel in RGB (2) or BGR (4) order,
    /// blended by channel over the window where the frame's text is subpixel.
    fn outline(&mut self, i: &Instance, r: [u32; 4], clip: &Clip) {
        let Some(store) = self.scene.outlines else { return };
        let z = i.radii[3];
        let (rec, hint, radius, mode) = (i.border[0] as u32, i.border[1] as u32, i.border[2], (i.border[3] + 0.5) as u32);
        let hw = 0.5 / z;
        let across = if mode == shader_consts::OUTLINE_MODE_SUBPIXEL_MASK { shader_consts::OUTLINE_SUBPIXEL_STRIDE } else { 1.0 };
        let e = i.params[3];
        let bgr = mode == shader_consts::OUTLINE_MODE_BGR;
        let subpixel = (mode == shader_consts::OUTLINE_MODE_RGB || bgr) && self.scene.lcd && self.depth == 0;
        let cover = |local: [f32; 2]| crate::text::outline::coverage(store, rec, hint, local, i.radii[2], radius, hw);
        let segs = self.segments(r, None, clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if row_alpha <= 0.0 { continue; }
            let (whole, vis) = (seg.whole, &seg.vis);
            for x in vis.iter().flat_map(|(a, b)| a..b) {
                let px = x as f32 + 0.5;
                let local = [(px - i.radii[0]) / across / z, (i.radii[1] - py) / z];
                let a = if px >= whole.0 && px <= whole.1 { row_alpha } else { clip.alpha([px, py]) };
                if subpixel {
                    let dir = if bgr { -1.0 } else { 1.0 };
                    let third = dir * 2.0 * hw / shader_consts::OUTLINE_SUBPIXEL_STRIDE;
                    let c3 = [cover([local[0] - third, local[1]]), cover(local), cover([local[0] + third, local[1]])];
                    let mean = ((c3[0] + c3[1] + c3[2]) / shader_consts::OUTLINE_SUBPIXEL_STRIDE).powf(e);
                    if mean < LCD_MEAN_EPSILON { continue; }
                    let kc = c3.map(|v| v.powf(e));
                    let f = i.fill.map(|v| v * a);
                    self.surface.blend_lcd(x, y, [f[0] * kc[0], f[1] * kc[1], f[2] * kc[2], f[3] * mean], kc.map(|v| f[3] * v));
                    continue;
                }
                let cov = cover(local);
                if cov <= 0.0 { continue; }
                self.stats.glyph_px += 1;
                self.put(x, y, i.fill.map(|v| v * cov.powf(e) * a));
            }
        }
        self.segs = segs;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lcd_mean_lut_matches_original_expression_bit_for_bit() {
        let mut pow = Pow::default();
        for e in [0.0f32, 0.5, 0.72, 1.0, 1.4, 1.8, 2.2, 8.0] {
            let idx = pow.index(e);
            pow.ensure_lcd_mean(idx, e);
            let lut = pow.tables[idx].lcd_mean.as_deref().expect("lcd mean table built");
            for r in [0u8, 1, 2, 63, 127, 128, 254, 255] {
                for g in [0u8, 1, 64, 127, 128, 254, 255] {
                    for b in [0u8, 1, 127, 128, 254, 255] {
                        let original = ((r as f32 + g as f32 + b as f32)
                            / shader_consts::OUTLINE_SUBPIXEL_STRIDE
                            / 255.0)
                            .powf(e);
                        let got = lut[r as usize + g as usize + b as usize];
                        assert_eq!(got.to_bits(), original.to_bits(), "e={e} rgb=({r},{g},{b})");
                    }
                }
            }
            // Verify every single sum 0..=765 is bit-exact.
            for sum in 0..LCD_MEAN_ENTRIES {
                let r = sum.min(255) as u8;
                let g = (sum - usize::from(r)).min(255) as u8;
                let b = (sum - usize::from(r) - usize::from(g)) as u8;
                let original = ((r as f32 + g as f32 + b as f32)
                    / shader_consts::OUTLINE_SUBPIXEL_STRIDE
                    / 255.0)
                    .powf(e);
                assert_eq!(lut[sum].to_bits(), original.to_bits(), "e={e} sum={sum}");
            }
        }
    }

    #[test]
    fn lcd_mean_lut_reuses_warm_entries_without_rebuilding() {
        let mut pow = Pow::default();
        for e in [1.0f32, 1.4, 1.8, 2.2] {
            let idx = pow.index(e);
            pow.ensure_lcd_mean(idx, e);
        }
        assert_eq!(pow.lcd_mean_builds, 4);
        // Repeated lookups for cached exponents perform zero rebuilds (0 warm powf calls).
        for _ in 0..100 {
            for e in [1.0f32, 1.4, 1.8, 2.2] {
                let idx = pow.index(e);
                pow.ensure_lcd_mean(idx, e);
            }
        }
        assert_eq!(pow.lcd_mean_builds, 4);
        // Trimming at rest keeps tables bounded to POW_REST_CAP and releases spare box.
        for k in 0..20 {
            let e = 0.5 + k as f32 * 0.1;
            let idx = pow.index(e);
            pow.ensure_lcd_mean(idx, e);
        }
        assert_eq!(pow.len(), POW_TABLES);
        pow.trim_rest();
        assert!(pow.len() <= POW_REST_CAP);
        assert!(pow.spare_lcd.is_none());
    }

    #[test]
    fn cpu_boot_outline_bgr_matches_swapped_rgb_and_bgr_atlas() {
        use super::super::super::{CpuPainter, Scene, Target};
        use crate::TextStyle;
        use crate::pixels::ImageAtlas;
        use crate::render::{KIND_GLYPH, NO_CLIP};
        use crate::text::{FontSmoothing, SubpixelOrder, TextSystem, note_dual_source, outline};

        note_dual_source(true);
        let mut text = TextSystem::default();
        text.set_respect_user_font_smoothing(false);
        text.atlas.outlines.set_support(outline::Support::Drawn);
        text.set_font_smoothing(FontSmoothing::WindfoilRgb);
        text.set_emit(outline::Emit::Outline);

        let style = TextStyle::new(16.0, 400.0);
        let mut rgb_quads = Vec::new();
        text.glyphs("Hemp", style, 1.0, [4.0, 22.0], &mut rgb_quads);
        assert!(!rgb_quads.is_empty());

        assert!(text.set_subpixel_order(SubpixelOrder::Bgr));
        let mut bgr_quads = Vec::new();
        text.glyphs("Hemp", style, 1.0, [4.0, 22.0], &mut bgr_quads);
        assert_eq!(bgr_quads.len(), rgb_quads.len());

        text.set_emit(outline::Emit::Atlas);
        let mut atlas_quads = Vec::new();
        text.glyphs("Hemp", style, 1.0, [4.0, 22.0], &mut atlas_quads);
        assert_eq!(atlas_quads.len(), bgr_quads.len());

        let to_outline_insts = |quads: &[crate::text::GlyphQuad]| -> Vec<Instance> {
            quads
                .iter()
                .map(|q| {
                    let o = q.outline.expect("outline quad");
                    Instance {
                        rect: q.rect,
                        radii: [o.pen[0], o.pen[1], o.scale, o.zoom],
                        fill: [1.0, 1.0, 1.0, 1.0],
                        border: [o.record as f32, o.hint as f32, o.radius, o.coverage as f32],
                        params: [0.0, KIND_GLYPH, 0.0, 1.0],
                        uv: [0.0; 4],
                        clip: NO_CLIP,
                        fade: [0; 4],
                    }
                })
                .collect()
        };
        let to_atlas_insts = |quads: &[crate::text::GlyphQuad]| -> Vec<Instance> {
            quads
                .iter()
                .map(|q| {
                    let uv = q.atlas_uv();
                    Instance {
                        rect: q.rect,
                        radii: [q.lcd as u8 as f32, 0.0, 0.0, 0.0],
                        fill: [1.0, 1.0, 1.0, 1.0],
                        border: [0.0; 4],
                        params: [0.0, KIND_GLYPH, q.atlas_page() as f32, 1.0],
                        uv: [uv[0], uv[1], 0.0, 0.0],
                        clip: NO_CLIP,
                        fade: [0; 4],
                    }
                })
                .collect()
        };

        let size = (96u32, 36u32);
        let clear = [0.0, 0.0, 0.0, 1.0];
        let images = ImageAtlas::default();
        let render = |insts: &[Instance]| -> Vec<u8> {
            let mut painter = CpuPainter::new(1);
            let mut buf = vec![0u8; (size.0 * size.1 * 4) as usize];
            let scene = Scene::new(insts, &text.atlas, &images, size, clear);
            painter.paint(&scene, &mut Target::new(&mut buf, size.0, size.1)).expect("cpu_boot paint");
            buf
        };

        let rgb_px = render(&to_outline_insts(&rgb_quads));
        let bgr_px = render(&to_outline_insts(&bgr_quads));
        let atlas_px = render(&to_atlas_insts(&atlas_quads));

        let mut saw_asymmetric = false;
        for ((r, b), a) in rgb_px
            .as_chunks::<4>()
            .0
            .iter()
            .zip(bgr_px.as_chunks::<4>().0)
            .zip(atlas_px.as_chunks::<4>().0)
        {
            // Target buffer is BGRA: [0]=B, [1]=G, [2]=R, [3]=A.
            assert_eq!(b[2], r[0], "BGR outline R must equal RGB outline B");
            assert_eq!(b[1], r[1], "BGR outline G must equal RGB outline G");
            assert_eq!(b[0], r[2], "BGR outline B must equal RGB outline R");
            for ch in 0..3 {
                assert!(
                    b[ch].abs_diff(a[ch]) <= 1,
                    "BGR outline {b:?} must match resting BGR atlas {a:?} within 8-bit quantization",
                );
            }
            if b[0].abs_diff(b[2]) >= 16 {
                saw_asymmetric = true;
            }
        }
        assert!(saw_asymmetric, "expected asymmetric LCD subpixel edges in rendered BGR outline");
    }
}