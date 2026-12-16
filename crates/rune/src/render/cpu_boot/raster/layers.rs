//! Layers drawn to their own scratch tile, and resident `El::cache()` bitmaps composited.

use super::super::bin::Show;
use super::super::blend;
use super::super::cache;
use super::super::shade::Clip;
use super::segments::{centres, row_segments};
use super::{Painter, Scratch, TILE_PX, f16x4, hole_alpha, sanitize_layer_rgba, unit_opacity};
use crate::render::Instance;

impl Painter<'_, '_> {
    /// A layer drawn to its own target begins: a cleared scratch tile.
    pub(super) fn open(&mut self, n: u32) {
        let Some(&plan) = self.bins.scope.get(&n) else { return };
        let l = &self.bins.layers[plan as usize];
        if l.show != Show::Render || l.turn.is_some() || l.cpu_effect { return; }
        if self.layers.len() == self.depth { self.layers.push(Scratch { px: vec![[0.0; 4]; TILE_PX], additive: false, plan: 0 }); }
        let s = &mut self.layers[self.depth];
        s.px.fill([0.0; 4]);
        s.additive = l.additive;
        s.plan = plan as usize;
        self.depth += 1;
    }

    /// The innermost layer ends: its tile composited over pixels `r` of its parent, by its
    /// opacity, clip, hole, and composite [`BlendMode`](crate::render::BlendMode).
    pub(super) fn close(&mut self, end: &Instance, r: [u32; 4]) {
        let _ = end;
        if self.depth == 0 { return; }
        self.depth -= 1;
        let plan = self.layers[self.depth].plan;
        let l = self.bins.layers[plan];
        let mode = l.blend_mode;
        let begin = &self.scene.instances[l.begin as usize];
        let clip = Clip::of_stops(begin, begin.layer_fade_stops().unwrap_or(self.scene.fade_stops));
        let opacity = unit_opacity(begin.fill[3]);
        if opacity <= 0.0 && mode.preserves_transparent_source() { return; }
        let segs = self.segments(r, None, &clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(&clip, py);
            if row_alpha <= 0.0 && mode.preserves_transparent_source() { continue; }
            let row_opacity = if row_alpha == 1.0 { opacity } else { opacity * row_alpha };
            let (whole, vis) = (seg.whole, &seg.vis);
            // Where the clip is constant across x and there's no hole, the composite is each texel
            // by `row_opacity`: a row at a time, into the window or the parent layer.
            let (fa, fb) = if !l.additive && l.hole[3] <= 0.0 { centres(whole, r[0], r[2]) } else { (r[2], r[2]) };
            for (va, vb) in vis.iter() {
                let (a, b) = (fa.max(va), fb.min(vb));
                if b <= a { continue; }
                let at = self.slot(a, y);
                let n = (b - a) as usize;
                if self.depth == 0 {
                    let src = &self.layers[0].px[at..at + n];
                    if mode.is_normal() {
                        if row_opacity == 1.0 {
                            blend::composite_row(self.surface.row(a, y, b - a), src);
                        } else if row_opacity > 0.0 {
                            blend::composite_row_by(self.surface.row(a, y, b - a), src, row_opacity);
                        }
                    } else {
                        blend::composite_row_mode(self.surface.row(a, y, b - a), src, row_opacity, mode);
                    }
                    continue;
                }
                let (outer, inner) = self.layers.split_at_mut(self.depth);
                let parent = &mut outer[self.depth - 1];
                let eff_mode = if !mode.is_normal() {
                    mode
                } else if parent.additive {
                    crate::render::BlendMode::PlusLighter
                } else {
                    crate::render::BlendMode::Normal
                };
                let skip_zero = eff_mode.preserves_transparent_source();
                for (d, s) in parent.px[at..at + n].iter_mut().zip(&inner[0].px[at..at + n]) {
                    if skip_zero && *s == [0.0; 4] { continue; }
                    let c = sanitize_layer_rgba(if row_opacity == 1.0 { *s } else { s.map(|v| v * row_opacity) });
                    // Opaque over anything is itself (a texel is already in half precision).
                    if eff_mode.is_normal() && c[3] == 1.0 && row_opacity == 1.0 { *d = c; continue; }
                    if skip_zero && c == [0.0; 4] { continue; }
                    let c = f16x4(c);
                    *d = f16x4(sanitize_layer_rgba(eff_mode.blend_premul_f32(c, *d)));
                }
            }
            let skip_zero_px = mode.preserves_transparent_source();
            for x in vis.iter().flat_map(|(a, b)| a..b).filter(|&x| x < fa || x >= fb) {
                let s = self.layers[self.depth].px[self.slot(x, y)];
                if skip_zero_px && s == [0.0; 4] { continue; }
                let px = x as f32 + 0.5;
                let s = if l.additive { s.map(|v| v.clamp(0.0, 1.0)) } else { s };
                let a = if px >= whole.0 && px <= whole.1 { row_alpha } else { clip.alpha([px, py]) };
                let h = hole_alpha([px, py], l.hole);
                // Whole and opaque over the window: the texel itself, in 8-bit steps.
                if mode.is_normal() && self.depth == 0 && s[3] == 1.0 && opacity == 1.0 && a == 1.0 && h == 1.0 {
                    self.surface.row(x, y, 1).copy_from_slice(&blend::opaque(s));
                    continue;
                }
                let c = s.map(|v| v * opacity * a * h);
                if !skip_zero_px || c != [0.0; 4] {
                    if mode.is_normal() { self.put(x, y, c); } else { self.put_mode(x, y, c, mode); }
                }
            }
        }
        self.segs = segs;
    }

    /// Composites a resident `El::cache()` bitmap over pixels `r` of its parent: fast row blit
    /// for exact integer 1:1 translations, clamped bilinear resampling for `live_scale` or
    /// fractional offsets (matching `shader.wgsl`'s `KIND_LAYER` branch).
    pub(super) fn cached_layer(&mut self, plan: usize, r: [u32; 4]) {
        let l = self.bins.layers[plan];
        let Some(cache_ref) = l.cache_ref else { return };
        let Some(entry) = self.cached.and_then(|c| c.get(cache_ref)) else { return };
        let begin = &self.scene.instances[l.begin as usize];
        let [rx0, ry0, rw, rh] = begin.rect;
        if rw <= 0.0 || rh <= 0.0 || entry.width == 0 || entry.height == 0 { return; }
        let clip = Clip::of_stops(begin, begin.layer_fade_stops().unwrap_or(self.scene.fade_stops));
        let opacity = unit_opacity(begin.fill[3]);
        if opacity <= 0.0 { return; }
        let src_w = entry.width as usize;
        let src_h = entry.height as usize;
        let src_stride = src_w * 4;
        let segs = self.segments(r, None, &clip);
        let exact_1to1 = rx0.fract() == 0.0
            && ry0.fract() == 0.0
            && rw == entry.width as f32
            && rh == entry.height as f32;
        if exact_1to1 {
            let (ox, oy) = (rx0 as i64, ry0 as i64);
            let min_x = ox.max(0).min(i64::from(u32::MAX)) as u32;
            let max_x = (ox + src_w as i64).clamp(0, i64::from(u32::MAX)) as u32;
            for (y, seg) in row_segments(&segs, r[1]..r[3]) {
                let sy = i64::from(y) - oy;
                if sy < 0 || sy >= src_h as i64 { continue; }
                let py = y as f32 + 0.5;
                let row_alpha = seg.row_alpha(&clip, py);
                if row_alpha <= 0.0 { continue; }
                let row_opacity = if row_alpha == 1.0 { opacity } else { opacity * row_alpha };
                let row_off = sy as usize * src_stride;
                let (whole, vis) = (seg.whole, &seg.vis);
                let (fa, fb) = centres(whole, r[0], r[2]);
                for (va, vb) in vis.iter() {
                    let (a, b) = (fa.max(va).max(min_x), fb.min(vb).min(max_x));
                    if b <= a { continue; }
                    let sx0 = (i64::from(a) - ox) as usize;
                    let count = (b - a) as usize;
                    let src_row = &entry.px[row_off + sx0 * 4..row_off + (sx0 + count) * 4];
                    self.stats.span_px += count as u64;
                    if self.depth == 0 {
                        let dst_row = self.surface.row(a, y, b - a);
                        if row_opacity == 1.0 && entry.opaque {
                            dst_row.copy_from_slice(src_row);
                        } else if row_opacity == 1.0 {
                            blend::over_bgra8_row(dst_row, src_row);
                        } else {
                            blend::over_bgra8_row_by(dst_row, src_row, row_opacity);
                        }
                    } else {
                        let k = row_opacity / 255.0;
                        for (off, s) in src_row.as_chunks::<4>().0.iter().enumerate() {
                            if u32::from_ne_bytes(*s) == 0 { continue; }
                            self.put(a + off as u32, y, cache::bgra_to_rgba(*s, k));
                        }
                    }
                }
                for x in vis.iter().flat_map(|(a, b)| a..b).filter(|&x| x < fa || x >= fb) {
                    let sx = i64::from(x) - ox;
                    if sx < 0 || sx >= src_w as i64 { continue; }
                    let at = row_off + sx as usize * 4;
                    let s = [entry.px[at], entry.px[at + 1], entry.px[at + 2], entry.px[at + 3]];
                    if u32::from_ne_bytes(s) == 0 { continue; }
                    let px = x as f32 + 0.5;
                    let ca = if px >= whole.0 && px <= whole.1 { row_alpha } else { clip.alpha([px, py]) };
                    if ca <= 0.0 { continue; }
                    self.put(x, y, cache::bgra_to_rgba(s, opacity * ca / 255.0));
                }
            }
        } else {
            let (scale_x, scale_y) = (entry.width as f32 / rw, entry.height as f32 / rh);
            let (max_x, max_y) = (entry.width.saturating_sub(1) as i32, entry.height.saturating_sub(1) as i32);
            for (y, seg) in row_segments(&segs, r[1]..r[3]) {
                let py = y as f32 + 0.5;
                let row_alpha = seg.row_alpha(&clip, py);
                if row_alpha <= 0.0 { continue; }
                let rel_y = py - ry0;
                if rel_y < 0.0 || rel_y >= rh { continue; }
                let local_y = rel_y * scale_y - 0.5;
                let by = local_y.clamp(-1.0, max_y as f32).floor();
                let fy = (local_y - by).clamp(0.0, 1.0);
                let by = by as i32;
                let y0 = by.clamp(0, max_y) as usize;
                let y1 = (by + 1).clamp(0, max_y) as usize;
                let row0 = &entry.px[y0 * src_stride..(y0 + 1) * src_stride];
                let row1 = &entry.px[y1 * src_stride..(y1 + 1) * src_stride];
                let (whole, vis) = (seg.whole, &seg.vis);
                for x in vis.iter().flat_map(|(a, b)| a..b) {
                    let px = x as f32 + 0.5;
                    let rel_x = px - rx0;
                    if rel_x < 0.0 || rel_x >= rw { continue; }
                    let local_x = rel_x * scale_x - 0.5;
                    let Some((bgra, all_opaque)) = cache::sample_bilinear(row0, row1, local_x, fy, max_x) else { continue };
                    let ca = if px >= whole.0 && px <= whole.1 { row_alpha } else { clip.alpha([px, py]) };
                    if ca <= 0.0 { continue; }
                    if self.depth == 0 && opacity == 1.0 && ca == 1.0 {
                        cache::put_bilinear_opaque_or_over(self.surface.row(x, y, 1), bgra, all_opaque);
                    } else {
                        let k = opacity * ca / 255.0;
                        self.put(x, y, [bgra[2] * k, bgra[1] * k, bgra[0] * k, bgra[3] * k]);
                    }
                }
            }
        }
        self.segs = segs;
    }

    /// Composites a pre-rendered unturned isolated `Show::Render` layer containing `Kind::Effect`
    /// (`l.cpu_effect == true`) over pixels `r`, applying its opacity, rounded/faded clip,
    /// circular cutout hole, and composite `BlendMode`.
    pub(super) fn cpu_effect_layer(&mut self, plan: usize, r: [u32; 4]) {
        let Some(Some(layer)) = self.effect_layers.get(plan) else { return };
        let l = self.bins.layers[plan];
        let begin = &self.scene.instances[l.begin as usize];
        let clip = Clip::of_stops(begin, begin.layer_fade_stops().unwrap_or(self.scene.fade_stops));
        let opacity = unit_opacity(begin.fill[3]);
        if opacity <= 0.0 { return; }
        let mode = l.blend_mode;
        let skip_zero = mode.preserves_transparent_source();
        let (w, h) = (layer.bounds[2] - layer.bounds[0], layer.bounds[3] - layer.bounds[1]);
        if w <= 0 || h <= 0 { return; }
        for y in r[1]..r[3] {
            let ly = y as i32 - layer.bounds[1];
            if ly < 0 || ly >= h { continue; }
            let row_off = ly as usize * w as usize * 4;
            let py = y as f32 + 0.5;
            for x in r[0]..r[2] {
                let lx = x as i32 - layer.bounds[0];
                if lx < 0 || lx >= w { continue; }
                let at = row_off + lx as usize * 4;
                let p = [layer.px[at], layer.px[at + 1], layer.px[at + 2], layer.px[at + 3]];
                if skip_zero && u32::from_ne_bytes(p) == 0 { continue; }
                let color = [p[2] as f32 / 255.0, p[1] as f32 / 255.0, p[0] as f32 / 255.0, p[3] as f32 / 255.0];
                let pt = [x as f32 + 0.5, py];
                let a = opacity * clip.alpha(pt) * hole_alpha(pt, l.hole);
                if a <= 0.0 && skip_zero { continue; }
                let out = color.map(|v| v * a);
                if !skip_zero || out != [0.0; 4] {
                    if mode.is_normal() { self.put(x, y, out); } else { self.put_mode(x, y, out, mode); }
                }
            }
        }
    }
}