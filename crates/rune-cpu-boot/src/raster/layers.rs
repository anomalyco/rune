//! Layers drawn to their own scratch tile, and resident `El::cache()` bitmaps composited.

use super::super::bin::Show;
use super::super::blend;
use super::super::cache;
use super::super::shade::Clip;
use super::segments::{centres, row_segments};
use super::{Painter, Scratch, TILE_H, TILE_PX, TILE_W, f16x4, hole_alpha, sanitize_layer_rgba, unit_opacity};

/// Intersects layer `bounds` (`[x0, y0, x1, y1)`) with `tile`, clamped to `TILE_W × TILE_H`.
#[inline]
fn clamped_layer_rect(tile: [u32; 4], bounds: [i32; 4]) -> [u32; 4] {
    let tx1 = tile[2].min(tile[0].saturating_add(TILE_W));
    let ty1 = tile[3].min(tile[1].saturating_add(TILE_H));
    [
        (bounds[0].max(0) as u32).max(tile[0]),
        (bounds[1].max(0) as u32).max(tile[1]),
        (bounds[2].max(0) as u32).min(tx1),
        (bounds[3].max(0) as u32).min(ty1),
    ]
}

/// Clears only the tile-local pixels in `bounds ∩ tile`, clamped to `0..TILE_W` and `0..TILE_H`.
#[inline]
fn clear_tile_bounds(px: &mut [[f32; 4]], tile: [u32; 4], bounds: [i32; 4]) {
    let r = clamped_layer_rect(tile, bounds);
    if r[2] <= r[0] || r[3] <= r[1] {
        return;
    }
    let lx0 = (r[0] - tile[0]) as usize;
    let ly0 = (r[1] - tile[1]) as usize;
    let lx1 = (r[2] - tile[0]) as usize;
    let ly1 = (r[3] - tile[1]) as usize;
    let stride = TILE_W as usize;
    if lx0 == 0 && lx1 == stride {
        px[ly0 * stride..ly1 * stride].fill([0.0; 4]);
        return;
    }
    for y in ly0..ly1 {
        let row = y * stride;
        px[row + lx0..row + lx1].fill([0.0; 4]);
    }
}
use rune_paint::Instance;

impl Painter<'_, '_> {
    /// A layer drawn to its own target begins: a cleared scratch tile.
    #[inline(never)]
    pub(super) fn open(&mut self, n: u32) {
        let Some(&plan) = self.bins.scope.get(&n) else { return };
        let l = &self.bins.layers[plan as usize];
        if l.show != Show::Render || l.turn.is_some() || l.cpu_effect { return; }
        let bounds = l.bounds;
        let additive = l.additive;
        let fresh = self.layers.len() == self.depth;
        if fresh { self.layers.push(Scratch { px: vec![[0.0; 4]; TILE_PX], additive: false, plan: 0 }); }
        let s = &mut self.layers[self.depth];
        if !fresh { clear_tile_bounds(&mut s.px, self.tile, bounds); }
        s.additive = additive;
        s.plan = plan as usize;
        self.depth += 1;
    }

    /// The innermost layer ends: its tile composited over pixels `r` of its parent, by its
    /// opacity, clip, hole, and composite [`BlendMode`](rune_core::BlendMode).
    #[inline(never)]
    pub(super) fn close(&mut self, end: &Instance, r: [u32; 4]) {
        let _ = end;
        if self.depth == 0 { return; }
        self.depth -= 1;
        let plan = self.layers[self.depth].plan;
        let l = self.bins.layers[plan];
        let clamped = clamped_layer_rect(self.tile, l.bounds);
        let r = [r[0].max(clamped[0]), r[1].max(clamped[1]), r[2].min(clamped[2]), r[3].min(clamped[3])];
        if r[2] <= r[0] || r[3] <= r[1] { return; }
        let mode = l.blend_mode;
        let begin = &self.scene.instances[l.begin as usize];
        let clip = Clip::of_spatial_layer(self.scene.spatial_nodes, begin, begin.layer_fade_stops().unwrap_or(self.scene.fade_stops));
        let opacity = unit_opacity(begin.fill[3]);
        let sw_fx = self.scene.sw_fx.enabled;
        let linear = self.scene.linear_target();
        let root_add = self.scene.sw_fx.root_additive;
        let skip_zero_mode = self.scene.preserves_zero_src(mode);
        if opacity <= 0.0 && skip_zero_mode { return; }
        let dither_mode = if self.depth == 0 && self.scene.dither { l.dither } else { rune_paint::dither::LayerDither::None };
        let dither_on = dither_mode != rune_paint::dither::LayerDither::None;
        let (origin_x, origin_y) = (l.bounds[0] as f32, l.bounds[1] as f32);
        let segs = self.segments(r, None, &clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(&clip, py);
            if row_alpha <= 0.0 && skip_zero_mode { continue; }
            let row_opacity = if row_alpha == 1.0 { opacity } else { opacity * row_alpha };
            let (whole, vis) = (seg.whole, &seg.vis);
            // Where the clip is constant across x and there's no hole, the composite is each texel
            // by `row_opacity`: a row at a time, into the window or the parent layer.
            let (fa, fb) = if !l.additive && l.hole[3] <= 0.0 && !dither_on { centres(whole, r[0], r[2]) } else { (r[2], r[2]) };
            for (va, vb) in vis.iter() {
                let (a, b) = (fa.max(va), fb.min(vb));
                if b <= a { continue; }
                let at = self.slot(a, y);
                let n = (b - a) as usize;
                if self.depth == 0 {
                    let src = &self.layers[0].px[at..at + n];
                    if sw_fx && (!mode.is_normal() || linear || root_add) {
                        let eff = if mode.is_normal() && root_add { rune_core::BlendMode::PlusLighter } else { mode };
                        crate::software_fx::blend::composite_row_skia(self.surface.row(a, y, b - a), src, row_opacity, eff, linear);
                    } else if mode.is_normal() {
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
                    rune_core::BlendMode::PlusLighter
                } else {
                    rune_core::BlendMode::Normal
                };
                let skip_zero = if sw_fx { crate::software_fx::skia_preserves_transparent_source(eff_mode) } else { eff_mode.preserves_transparent_source() };
                for (d, s) in parent.px[at..at + n].iter_mut().zip(&inner[0].px[at..at + n]) {
                    if skip_zero && *s == [0.0; 4] { continue; }
                    let c = sanitize_layer_rgba(if row_opacity == 1.0 { *s } else { s.map(|v| v * row_opacity) });
                    // Opaque over anything is itself (a texel is already in half precision).
                    if eff_mode.is_normal() && c[3] == 1.0 && row_opacity == 1.0 { *d = c; continue; }
                    if skip_zero && c == [0.0; 4] { continue; }
                    let c = f16x4(c);
                    let out = if sw_fx { crate::software_fx::skia_blend_premul_f32(eff_mode, c, *d) } else { eff_mode.blend_premul_f32(c, *d) };
                    *d = f16x4(sanitize_layer_rgba(out));
                }
            }
            let skip_zero_px = skip_zero_mode;
            for x in vis.iter().flat_map(|(a, b)| a..b).filter(|&x| x < fa || x >= fb) {
                let s = self.layers[self.depth].px[self.slot(x, y)];
                if skip_zero_px && s == [0.0; 4] { continue; }
                let px = x as f32 + 0.5;
                let s = if l.additive { s.map(|v| v.clamp(0.0, 1.0)) } else { s };
                let a = if px >= whole.0 && px <= whole.1 { row_alpha } else { clip.alpha([px, py]) };
                let h = hole_alpha([px, py], l.hole);
                // Whole and opaque over the window: the texel itself, in 8-bit steps.
                if !dither_on && !linear && !root_add && mode.is_normal() && self.depth == 0 && s[3] == 1.0 && opacity == 1.0 && a == 1.0 && h == 1.0 {
                    self.surface.row(x, y, 1).copy_from_slice(&blend::opaque(s));
                    continue;
                }
                let mut c = s.map(|v| v * opacity * a * h);
                if dither_on {
                    c = rune_paint::dither::dither_layer(c, dither_mode, [px - origin_x, py - origin_y], self.scene.srgb_blend);
                }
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
    #[inline(never)]
    pub(super) fn cached_layer(&mut self, plan: usize, r: [u32; 4]) {
        let l = self.bins.layers[plan];
        let Some(cache_ref) = l.cache_ref else { return };
        let Some(entry) = self.cached.and_then(|c| c.get(cache_ref)) else { return };
        let begin = &self.scene.instances[l.begin as usize];
        let sp_off = if begin.spatial_id() != 0 { self.scene.spatial_node(begin.spatial_id()).offset } else { [0.0, 0.0] };
        let [rx0, ry0, rw, rh] = [begin.rect[0] + sp_off[0], begin.rect[1] + sp_off[1], begin.rect[2], begin.rect[3]];
        if rw <= 0.0 || rh <= 0.0 || entry.width == 0 || entry.height == 0 { return; }
        let clip = Clip::of_spatial_layer(self.scene.spatial_nodes, begin, begin.layer_fade_stops().unwrap_or(self.scene.fade_stops));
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
                    if self.depth == 0 && !self.scene.linear_target() && !self.scene.sw_fx.root_additive {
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
                    if self.depth == 0 && !self.scene.linear_target() && !self.scene.sw_fx.root_additive && opacity == 1.0 && ca == 1.0 {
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
    #[inline(never)]
    pub(super) fn cpu_effect_layer(&mut self, plan: usize, r: [u32; 4]) {
        let Some(Some(layer)) = self.effect_layers.get(plan) else { return };
        let l = self.bins.layers[plan];
        let begin = &self.scene.instances[l.begin as usize];
        let clip = Clip::of_spatial_layer(self.scene.spatial_nodes, begin, begin.layer_fade_stops().unwrap_or(self.scene.fade_stops));
        let opacity = unit_opacity(begin.fill[3]);
        let mode = l.blend_mode;
        let skip_zero = self.scene.preserves_zero_src(mode);
        if opacity <= 0.0 && skip_zero { return; }
        let linear = self.scene.linear_target();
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
                let color = if linear {
                    crate::software_fx::blend::decode_bgra_linear(p)
                } else {
                    [p[2] as f32 / 255.0, p[1] as f32 / 255.0, p[0] as f32 / 255.0, p[3] as f32 / 255.0]
                };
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
#[cfg(test)]
mod tests {
    use bytemuck::Zeroable;
    use rune_image::pixels::ImageAtlas;
    use rune_paint::{Instance, KIND_RECT, LayerSpec, NO_CLIP};
    use rune_text::Atlas;

    use super::super::super::{Report, Scene, Target, backdrop, bin, paint};
    use super::super::{Painter, Scratch, ScratchPool, Surface, TILE_H, TILE_PX, TILE_W};
    use super::{Show, clear_tile_bounds};

    #[test]
    fn bounded_layer_clear_preserves_outside_sentinel_and_close_ignores_it() {
        const SENTINEL: [f32; 4] = [9.0; 4];
        let tile = [0, 0, TILE_W, TILE_H];
        let rect_bounds = [10.0, 6.0, 20.0, 12.0];
        let insts = [
            Instance::begin_layer(
                rect_bounds,
                NO_CLIP,
                LayerSpec { opacity: 0.5, ..Default::default() },
            ),
            Instance {
                rect: rect_bounds,
                fill: [1.0, 0.0, 0.0, 1.0],
                params: [0.0, KIND_RECT, 0.0, 1.0],
                clip: NO_CLIP,
                ..Instance::zeroed()
            },
            Instance::end_layer(),
        ];
        let (atlas, images) = (Atlas::new(), ImageAtlas::default());
        let scene = Scene::new(&insts, &atlas, &images, (TILE_W, TILE_H), [0.0; 4]);
        let bins = bin::Bins::of(&scene);
        assert_eq!(bins.layers.len(), 1);
        assert_eq!(bins.layers[0].show, Show::Render);
        // Unclipped `Kind::Rect` expands by `GROW_RECT_PAD = 1.0` on each side.
        assert_eq!(bins.layers[0].bounds, [9, 5, 31, 19]);

        let mut expected = vec![0u8; TILE_PX * 4];
        paint(&scene, &mut Target::new(&mut expected, TILE_W, TILE_H), 1).unwrap();

        let mut pixels = vec![0u8; TILE_PX * 4];
        let mut stats = Report::default();
        let blurred = backdrop::BlurredSlot::default();
        let mut guard = ScratchPool::checkout_detached();
        let scratch = &mut *guard;
        scratch.layers.push(Scratch { px: vec![SENTINEL; TILE_PX], additive: false, plan: 99 });
        {
            let mut painter = Painter {
                scene: &scene,
                bins: &bins,
                surface: Surface {
                    base: pixels.as_mut_ptr(),
                    len: pixels.len(),
                    stride: (TILE_W * 4) as usize,
                },
                stats: &mut stats,
                pow: &mut scratch.pow,
                layers: &mut scratch.layers,
                depth: 0,
                tile,
                occ: &mut scratch.occ,
                occ_row_mask: Vec::new(),
                occ_cursor: 0,
                active_occ: Vec::new(),
                n: 0,
                breaks: Vec::new(),
                segs: Vec::new(),
                blurred: &blurred,
                turned: &[],
                effect_layers: &[],
                cached: None,
            };
            painter.open(0);
            assert_eq!(painter.depth, 1);
            for y in 0..TILE_H as usize {
                for x in 0..TILE_W as usize {
                    let inside = (9..31).contains(&x) && (5..19).contains(&y);
                    let want = if inside { [0.0; 4] } else { SENTINEL };
                    assert_eq!(
                        painter.layers[0].px[y * TILE_W as usize + x],
                        want,
                        "mismatch at ({x}, {y})",
                    );
                }
            }
            painter.draw(1, [9, 5, 31, 19]);
            painter.n = 2;
            // Pass the full tile to confirm `close` clamps to `l.bounds ∩ tile`.
            painter.close(&insts[2], tile);
            assert_eq!(painter.depth, 0);
        }
        assert_eq!(pixels, expected);
        assert!(expected[(10 * TILE_W as usize + 12) * 4 + 3] > 0);
        for y in 0..TILE_H as usize {
            for x in 0..TILE_W as usize {
                if !(9..31).contains(&x) || !(5..19).contains(&y) {
                    let at = (y * TILE_W as usize + x) * 4;
                    assert_eq!(&pixels[at..at + 4], &[0, 0, 0, 0], "sentinel leaked at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn clear_tile_bounds_handles_disjoint_negative_full_width_and_edge_tiles() {
        const SENTINEL: [f32; 4] = [9.0; 4];
        let cases: [([u32; 4], [i32; 4], [usize; 4]); 4] = [
            ([0, 0, TILE_W, TILE_H], [200, 0, 220, 10], [0, 0, 0, 0]),
            ([0, 0, TILE_W, TILE_H], [-8, -4, 4, 3], [0, 0, 4, 3]),
            ([0, 0, TILE_W, TILE_H], [0, 5, TILE_W as i32, 9], [0, 5, TILE_W as usize, 9]),
            ([64, 32, 80, 44], [60, 30, 128, 64], [0, 0, 16, 12]),
        ];
        for (tile, bounds, cleared) in cases {
            let mut px = vec![SENTINEL; TILE_PX];
            clear_tile_bounds(&mut px, tile, bounds);
            for y in 0..TILE_H as usize {
                for x in 0..TILE_W as usize {
                    let inside = (cleared[0]..cleared[2]).contains(&x)
                        && (cleared[1]..cleared[3]).contains(&y);
                    let want = if inside { [0.0; 4] } else { SENTINEL };
                    assert_eq!(
                        px[y * TILE_W as usize + x],
                        want,
                        "tile={tile:?} bounds={bounds:?} ({x},{y})",
                    );
                }
            }
        }
    }
}