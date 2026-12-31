//! Cold-path rasterization dispatch and rare primitive handlers outlined from `raster`.
//!
//! Keeps special `Kind::LayerEnd` composites, spatial-node translation, `Kind::Dashed`,
//! `Kind::BackdropBlur`, and the remaining rare `Kind` arms out of line so `Painter::draw` stays
//! compact on the hot `Rect`/`Gradient`/`Glyph`/`Image`/`Shadow` and plain `Layer` path.

use rune_core::color_matrix::ColorMatrix;
use rune_paint::{Instance, Kind, shader_consts};

use super::super::backdrop;
use super::super::bin::{Show, Solid, TILE_W, interior};
use super::super::blend;
use super::super::shade::Clip;
use super::segments::{centres, row_segments};
use super::{Painter, f16x4, sanitize_layer_rgba, shadow_spans, unit_opacity};

struct BackdropEdge<'a> {
    inst: &'a Instance,
    half: [f32; 2],
    qy: f32,
    clip: &'a Clip,
    whole: (f32, f32),
    row_alpha: f32,
    opacity: f32,
    filter: Option<ColorMatrix>,
    srgb_blend: bool,
    py: f32,
    y: u32,
}

struct BackdropSpan {
    cov: f32,
    steps_cov: f32,
    keep: f32,
    filter: Option<ColorMatrix>,
    srgb_blend: bool,
}

impl Painter<'_, '_> {
    /// Composites a non-plain `Kind::LayerEnd` scope (turned, CPU-effect, cached, or inline cutout).
    #[cold]
    #[inline(never)]
    pub(super) fn close_special(&mut self, plan: usize, r: [u32; 4]) {
        let l = &self.bins.layers[plan];
        let (is_turn, is_effect, is_cached, is_cutout) = (
            l.turn.is_some(),
            l.cpu_effect,
            l.cache_ref.is_some(),
            matches!(l.show, Show::InlineCutout(_)),
        );
        if is_turn {
            self.turned(plan, r);
        } else if is_effect {
            self.cpu_effect_layer(plan, r);
        } else if is_cached {
            self.cached_layer(plan, r);
        } else if is_cutout {
            self.inline_cutout(plan, r);
        }
    }

    /// Evaluates a non-scope instance carrying a non-zero `SpatialNode` identifier (`sid != 0`).
    #[inline(never)]
    pub(super) fn draw_spatial(&mut self, raw: &Instance, kind: Kind, sid: u16, r: [u32; 4]) {
        let sn = self.scene.spatial_node(sid);
        if sn.opacity <= 0.0 || sn.opacity.is_nan() {
            return;
        }
        let mut shifted = *raw;
        shifted.translate(sn.offset[0], sn.offset[1]);
        let clip = Clip::of_spatial(self.scene.spatial_nodes, sid, &shifted, self.scene.fade_stops);
        match kind {
            Kind::Glyph => self.glyph(&shifted, r, &clip),
            // `shifted` already includes `sn.offset` and `clip` carries the spatial chain, so clear
            // `spatial_id` to let whole-pixel-aligned scrolled images take the 1:1 copy path.
            Kind::Image => self.image(&shifted.with_spatial_id(0), r, &clip),
            Kind::Rect | Kind::Gradient => self.shaded(&shifted, kind, r, &clip, interior(&shifted)),
            Kind::Shadow => self.shadow(&shifted, r, &clip),
            _ => self.draw_cold(&shifted, kind, sid, r, &clip),
        }
    }

    /// Dispatches rare primitive kinds outside `Painter::draw`'s hot path.
    #[cold]
    #[inline(never)]
    pub(super) fn draw_cold(&mut self, i: &Instance, kind: Kind, sid: u16, r: [u32; 4], clip: &Clip) {
        match kind {
            Kind::Radial => {
                let solid = (sid == 0 && (i.uv[2] != 0.0 || i.uv[3] == 0.0)).then(|| Solid {
                    edges: [i.rect[0], i.rect[1], i.rect[0] + i.rect[2], i.rect[1] + i.rect[3]],
                    radii: i.radii,
                    inset: i.params[2].max(shader_consts::SOFT_MIN),
                });
                if i.uv[2] == 0.0 {
                    self.linear_gradient(i, r, clip, solid);
                } else {
                    self.shaded(i, Kind::Radial, r, clip, solid);
                }
            }
            Kind::Segment => self.segment(i, r, clip),
            Kind::Triangle => self.triangle(i, r, clip),
            Kind::Inset => {
                if i.params[2] >= shader_consts::INSET_SHARP_SIGMA
                    && i.params[2].is_finite()
                    && i.params[0].is_finite()
                    && i.uv[0].is_finite()
                    && i.uv[1].is_finite()
                {
                    self.inset_blurred(i, r, clip);
                } else {
                    self.inset_sharp(i, r, clip);
                }
            }
            Kind::Dashed => {
                if i.uv[3] > 0.5 {
                    self.shaded(i, Kind::Dashed, r, clip, None);
                } else {
                    self.dashed(i, r, clip);
                }
            }
            Kind::BackdropBlur => self.backdrop(i, r, clip),
            Kind::Effect => {
                if !self.scene.cpu_effects && let Some(fb) = i.effect_fallback_rect() {
                    let fb_clip = Clip::of_spatial(self.scene.spatial_nodes, sid, &fb, self.scene.fade_stops);
                    self.shaded(&fb, Kind::Rect, r, &fb_clip, (sid == 0).then(|| interior(&fb)).flatten());
                }
            }
            Kind::Rect | Kind::Shadow | Kind::Glyph | Kind::Gradient | Kind::Image
            | Kind::Layer | Kind::LayerEnd => unreachable!(),
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn put_sw_root(&mut self, x: u32, y: u32, c: [f32; 4]) {
        use crate::software_fx::blend as swb;
        let linear = !self.scene.srgb_blend;
        let row = self.surface.row(x, y, 1);
        if self.scene.sw_fx.root_additive {
            if linear {
                swb::blend_rgba_linear(row, c, rune_core::BlendMode::PlusLighter);
            } else {
                blend::blend_rgba(row, c, rune_core::BlendMode::PlusLighter);
            }
        } else {
            swb::over_rgba_linear(row, c);
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn put_mode_sw_root(&mut self, x: u32, y: u32, c: [f32; 4], mode: rune_core::BlendMode) {
        use crate::software_fx::blend as swb;
        let linear = !self.scene.srgb_blend;
        if !linear && swb::skia_preserves_transparent_source(mode) && c[0].max(c[1]).max(c[2]).max(c[3]) * 255.0 <= 0.5 {
            return;
        }
        let row = self.surface.row(x, y, 1);
        if linear {
            swb::blend_rgba_linear(row, c, mode);
        } else {
            swb::blend_rgba_skia(row, c, mode);
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn put_span_sw_root(&mut self, x0: u32, x1: u32, y: u32, c: [f32; 4]) {
        use crate::software_fx::blend as swb;
        let linear = !self.scene.srgb_blend;
        let row = self.surface.row(x0, y, x1 - x0);
        if self.scene.sw_fx.root_additive {
            swb::add_row(row, c, linear);
        } else {
            swb::over_row_linear(row, c);
        }
    }

    /// Draws a single non-scope instance into a temporary scratch tile and composites it with
    /// Skia-exact `mode` (`Scene::instance_blend_modes`).
    #[cold]
    #[inline(never)]
    pub(super) fn draw_with_blend(&mut self, raw: &Instance, kind: Kind, r: [u32; 4], mode: rune_core::BlendMode) {
        let fresh = self.layers.len() == self.depth;
        if fresh {
            self.layers.push(super::Scratch { px: vec![[0.0; 4]; super::TILE_PX], additive: false, plan: 0 });
        }
        let (lx0, lx1) = ((r[0] - self.tile[0]) as usize, (r[2] - self.tile[0]) as usize);
        let (ly0, ly1) = ((r[1] - self.tile[1]) as usize, (r[3] - self.tile[1]) as usize);
        let stride = TILE_W as usize;
        {
            let s = &mut self.layers[self.depth];
            if !fresh {
                for y in ly0..ly1 {
                    s.px[y * stride + lx0..y * stride + lx1].fill([0.0; 4]);
                }
            }
            s.additive = false;
            s.plan = 0;
        }
        self.depth += 1;
        let sid = raw.spatial_id();
        if sid != 0 {
            self.draw_spatial(raw, kind, sid, r);
        } else {
            let clip = Clip::of_stops(raw, self.scene.fade_stops);
            match kind {
                Kind::Glyph => self.glyph(raw, r, &clip),
                Kind::Image => self.image(raw, r, &clip),
                Kind::Rect | Kind::Gradient => self.shaded(raw, kind, r, &clip, interior(raw)),
                Kind::Shadow => self.shadow(raw, r, &clip),
                _ => self.draw_cold(raw, kind, 0, r, &clip),
            }
        }
        self.depth -= 1;
        let skip_zero = crate::software_fx::skia_preserves_transparent_source(mode);
        let clip = if sid != 0 {
            let sn = self.scene.spatial_node(sid);
            let mut shifted = *raw;
            shifted.translate(sn.offset[0], sn.offset[1]);
            Clip::of_spatial(self.scene.spatial_nodes, sid, &shifted, self.scene.fade_stops)
        } else {
            Clip::of_stops(raw, self.scene.fade_stops)
        };
        for y in r[1]..r[3] {
            let py = y as f32 + 0.5;
            for x in r[0]..r[2] {
                let c = self.layers[self.depth].px[self.slot(x, y)];
                if skip_zero && c == [0.0; 4] { continue; }
                if !skip_zero && clip.alpha([x as f32 + 0.5, py]) <= 0.0 { continue; }
                self.put_mode(x, y, c, mode);
            }
        }
    }

    fn put_lerp(&mut self, x: u32, y: u32, col: [f32; 4], cov: f32) {
        let cov = unit_opacity(cov);
        if self.depth == 0 {
            if self.scene.linear_target() {
                return crate::software_fx::blend::lerp_rgba_linear(self.surface.row(x, y, 1), col, cov);
            }
            if cov * 255.0 <= 0.5 { return; }
            return self.surface.lerp(x, y, col, cov);
        }
        if cov <= 0.0 { return; }
        let s = self.slot(x, y);
        let top = &mut self.layers[self.depth - 1];
        let d = &mut top.px[s];
        let src = f16x4(sanitize_layer_rgba(col.map(|v| v * cov)));
        let keep = 1.0 - cov;
        *d = f16x4(sanitize_layer_rgba(std::array::from_fn(|ch| src[ch] + d[ch] * keep)));
    }

    /// A `KIND_DASHED` border (`!(i.uv[3] > 0.5)`): skips the hollow interior strictly inside
    /// `soft + bw` where `ring == 0.0`, avoiding `sd_rounded` and `ring_arc` there. Text
    /// decorations (`i.uv[3] > 0.5`) never take this path.
    #[cold]
    #[inline(never)]
    fn dashed(&mut self, i: &Instance, r: [u32; 4], clip: &Clip) {
        let bw = i.params[0];
        let soft = i.params[2].max(shader_consts::SOFT_MIN);
        let edges = [i.rect[0], i.rect[1], i.rect[0] + i.rect[2], i.rect[1] + i.rect[3]];
        if bw == 0.0 && soft.is_finite() && edges.iter().all(|v| v.is_finite()) && i.radii.iter().all(|v| v.is_finite()) {
            return;
        }
        let hole = (bw > 0.0
            && bw.is_finite()
            && soft.is_finite()
            && i.rect[2] > 0.0
            && i.rect[3] > 0.0
            && edges.iter().all(|v| v.is_finite())
            && i.radii.iter().all(|v| v.is_finite()))
        .then(|| Solid {
            edges,
            radii: shadow_spans::safe_solid_radii(i.radii, edges),
            inset: soft + bw + shadow_spans::ulp_pad(edges),
        });
        let segs = self.segments(r, None, clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            if seg.vis.is_empty() {
                continue;
            }
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if row_alpha <= 0.0 {
                continue;
            }
            let whole = seg.whole;
            let (ha, hb) = match &hole {
                Some(h) => centres(h.span(py), r[0], r[2]),
                None => (r[2], r[2]),
            };
            for (va, vb) in seg.vis.iter() {
                for x in va..ha.clamp(va, vb) {
                    self.pixel(i, Kind::Dashed, clip, whole, row_alpha, x, y);
                }
                for x in hb.clamp(va, vb)..vb {
                    self.pixel(i, Kind::Dashed, clip, whole, row_alpha, x, y);
                }
            }
        }
        self.segs = segs;
    }

    /// A `KIND_BACKDROP_BLUR`'s composite, from the blur painted before it.
    #[cold]
    #[inline(never)]
    pub(super) fn backdrop(&mut self, i: &Instance, r: [u32; 4], clip: &Clip) {
        let Some(b) = self.blurred.valid_for(self.n) else { return };
        let opacity = unit_opacity(i.fill[3]);
        if opacity <= 0.0 || (self.depth == 0 && blend::steps(opacity) <= 0.0) { return; }
        let filter = (i.params[2] == rune_paint::BACKDROP_FILTER_PARAM)
            .then(|| self.scene.backdrop_filter_at(self.n))
            .flatten();
        let srgb_blend = self.scene.srgb_blend;
        let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
        let clip_guard = backdrop::ClipGuard::new(clip, i.fade == [0; 4]);
        let segs = self.segments(r, backdrop::interior(i), clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            if seg.vis.is_empty() { continue; }
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if !(row_alpha > 0.0) { continue; }
            let cov = unit_opacity(opacity * row_alpha);
            if cov <= 0.0 { continue; }
            let (steps_cov, keep) = if self.depth == 0 {
                let sc = blend::steps(cov);
                if sc <= 0.0 { continue; }
                (sc, if sc == 255.0 { 0.0 } else { 1.0 - sc / 255.0 })
            } else {
                (0.0, 1.0 - cov)
            };
            let Some(mut row) = backdrop::BlurredRow::new(b, py) else { break };
            let qy = py - i.rect[1] - half[1];
            let (whole, (ia, ib)) = match clip_guard.narrow(seg.whole, py, seg.faded) {
                None => (seg.whole, seg.solid),
                Some(w) => {
                    let (ca, cb) = centres(w, r[0], r[2]);
                    let (sa, sb) = (seg.solid.0.max(ca), seg.solid.1.min(cb));
                    (w, if sa < sb { (sa, sb) } else { (r[2], r[2]) })
                }
            };
            let edge = BackdropEdge {
                inst: i, half, qy, clip, whole, row_alpha, opacity, filter, srgb_blend, py, y,
            };
            let span = BackdropSpan { cov, steps_cov, keep, filter, srgb_blend };
            for (va, vb) in seg.vis.iter() {
                let left_end = ia.clamp(va, vb);
                if va < left_end { self.backdrop_edge(&mut row, &edge, va..left_end); }
                let (mid_a, mid_b) = (ia.max(va), ib.min(vb));
                if mid_b > mid_a { self.backdrop_interior(&mut row, mid_a..mid_b, y, &span); }
                let right_start = ib.clamp(va, vb);
                if right_start < vb { self.backdrop_edge(&mut row, &edge, right_start..vb); }
            }
        }
        self.segs = segs;
    }

    fn backdrop_edge(&mut self, row: &mut backdrop::BlurredRow<'_>, ctx: &BackdropEdge<'_>, xs: std::ops::Range<u32>) {
        for x in xs {
            let (col, cov) = row.composite_edge(
                x as f32 + 0.5, ctx.py, ctx.qy, ctx.inst, ctx.half, ctx.clip, ctx.whole,
                ctx.row_alpha, ctx.opacity, ctx.filter, ctx.srgb_blend,
            );
            if cov > 0.0 {
                self.stats.shaded_px += 1;
                self.put_lerp(x, ctx.y, col, cov);
            }
        }
    }

    fn backdrop_interior(&mut self, row: &mut backdrop::BlurredRow<'_>, xs: std::ops::Range<u32>, y: u32, span: &BackdropSpan) {
        let (x0, x1) = (xs.start, xs.end);
        self.stats.span_px += u64::from(x1 - x0);
        if self.depth == 0 {
            if self.scene.linear_target() {
                for x in x0..x1 {
                    let col = row.sample_filtered(x as f32 + 0.5, span.filter, span.srgb_blend);
                    crate::software_fx::blend::lerp_rgba_linear(self.surface.row(x, y, 1), col, span.cov);
                }
                return;
            }
            let dst = self.surface.row(x0, y, x1 - x0);
            row.composite_bgra_row(dst, x0, span.cov, span.steps_cov, span.keep, span.filter, span.srgb_blend);
            return;
        }
        let top = &mut self.layers[self.depth - 1];
        let row_off = ((y - self.tile[1]) * TILE_W) as usize;
        let x0t = self.tile[0];
        let dst = &mut top.px[row_off + (x0 - x0t) as usize..row_off + (x1 - x0t) as usize];
        row.composite_f16_row(dst, x0, span.cov, span.keep, span.filter, span.srgb_blend);
    }
}
