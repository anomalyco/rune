//! Per-primitive draw lowering methods on [`LowerCx`].

use rune_core::{BlendMode, Color};
use rune_image::pixels::Pixels;
use rune_paint::{
    BlurStyle, Instance, LayerSpec, LocalMatrix, NO_CLIP, PaintShader, ShaderSampling, TileMode,
    radius_to_sigma,
};
use rune_shape::{FillRule, LineCap, Path};
use rune_text::{ExternalGlyph, GlyphQuad};

use super::{LowerCx, geom, image};
use crate::matrix::{
    Matrix, RRect, intersect_ltrb, is_empty_ltrb, ltrb_to_xywh, normalize_ltrb, snap_out_ltrb,
};
use crate::paint::{
    ImageData, ImageId, ImageLattice, ImageSampling, LatticeRectType, Paint, PaintStyle, PointMode,
    ShadowRec, TextBlob, VertexMode, Vertices,
};

impl LowerCx {
    pub(super) fn draw_device_fill(&mut self, paint: &Paint, imgs: &[ImageData]) {
        let clip = self.state().clip_rect;
        if is_empty_ltrb(clip) || can_skip_transparent(paint) {
            return;
        }
        let scale = self.state().ctm.approx_scale();
        let effect = paint.combined_effect_chain(scale);
        let Some(wrap) = self.begin_draw_wrap(clip, paint.blend_mode, 1.0, effect, None, false)
        else {
            return;
        };
        if let Some(shader) = &paint.shader {
            if let Some(px) = snap_out_ltrb(wrap.outer_ltrb, self.frame.width, self.frame.height)
                && let Some(pixels) = image::rasterize_shader_pixels(
                    shader,
                    self.state().ctm,
                    paint.alpha(),
                    paint.color_filter.as_ref(),
                    px,
                    imgs,
                    self.frame.srgb_blend,
                )
            {
                let dst = [px[0] as f32, px[1] as f32, px[2] as f32, px[3] as f32];
                image::emit_placed_pixels(
                    &mut self.frame.instances,
                    &mut self.frame.images,
                    &pixels,
                    None,
                    dst,
                    [0.0; 4],
                    1.0,
                    ShaderSampling::Nearest,
                    wrap.inner_clip,
                    wrap.inner_clip_radii,
                );
            }
        } else {
            let fill = paint.premul_color(self.frame.srgb_blend, true);
            geom::emit_rect(
                &mut self.frame.instances,
                clip,
                [0.0; 4],
                fill,
                wrap.inner_clip,
                wrap.inner_clip_radii,
            );
        }
        self.end_draw_wrap(wrap);
    }

    pub(super) fn draw_rect(&mut self, rect: [f32; 4], paint: &Paint, imgs: &[ImageData]) {
        let r = normalize_ltrb(rect);
        if is_empty_ltrb(r) || can_skip_transparent(paint) {
            return;
        }
        if paint.style == PaintStyle::Fill && self.state().ctm.is_scale_translate() {
            if let Some(mapped) = self.state().ctm.map_rect(r) {
                self.draw_axis_aligned_rrect_fill(mapped, [0.0; 4], paint, imgs);
            }
            return;
        }
        let path = geom::rect_to_path(r);
        self.draw_path(&path, FillRule::NonZero, paint, imgs);
    }

    pub(super) fn draw_rrect(&mut self, rrect: RRect, paint: &Paint, imgs: &[ImageData]) {
        if is_empty_ltrb(normalize_ltrb(rrect.rect)) || can_skip_transparent(paint) {
            return;
        }
        let ctm = self.state().ctm;
        if paint.style == PaintStyle::Fill && ctm.is_scale_translate() && paint.anti_alias {
            let sx = ctm.0[0].abs();
            let sy = ctm.0[4].abs();
            if (sx - sy).abs() <= 1e-4
                && let Some(cr) = rrect.circular_radii()
                && let Some(mapped) = ctm.map_rect(rrect.rect)
            {
                self.draw_axis_aligned_rrect_fill(mapped, cr.map(|v| v * sx), paint, imgs);
                return;
            }
        }
        let path = rrect.to_path(ctm.approx_scale());
        self.draw_path(&path, FillRule::NonZero, paint, imgs);
    }

    fn draw_axis_aligned_rrect_fill(
        &mut self,
        mapped: [f32; 4],
        radii: [f32; 4],
        paint: &Paint,
        imgs: &[ImageData],
    ) {
        let scale = self.state().ctm.approx_scale();
        let effect = paint.combined_effect_chain(scale);
        let has_shader = paint.shader.is_some();
        let is_sharp = radii.iter().all(|&v| v <= 1e-4);
        let Some(wrap) = self.begin_draw_wrap(
            mapped,
            paint.blend_mode,
            1.0,
            effect,
            None,
            has_shader && !is_sharp,
        ) else {
            return;
        };
        if let Some(shader) = &paint.shader {
            if is_sharp {
                if let Some(px) = snap_out_ltrb(
                    intersect_ltrb(mapped, wrap.inner_clip),
                    self.frame.width,
                    self.frame.height,
                ) && let Some(pixels) = image::rasterize_shader_pixels(
                    shader,
                    self.state().ctm,
                    paint.alpha(),
                    paint.color_filter.as_ref(),
                    px,
                    imgs,
                    self.frame.srgb_blend,
                ) {
                    let dst = [px[0] as f32, px[1] as f32, px[2] as f32, px[3] as f32];
                    let clip = intersect_ltrb(mapped, wrap.inner_clip);
                    image::emit_placed_pixels(
                        &mut self.frame.instances,
                        &mut self.frame.images,
                        &pixels,
                        None,
                        dst,
                        [0.0; 4],
                        1.0,
                        ShaderSampling::Nearest,
                        clip,
                        wrap.inner_clip_radii,
                    );
                }
            } else {
                geom::emit_rect(
                    &mut self.frame.instances,
                    mapped,
                    radii,
                    [1.0, 1.0, 1.0, 1.0],
                    wrap.inner_clip,
                    None,
                );
                self.emit_shader_src_in(shader, paint, wrap.outer_ltrb, imgs);
            }
        } else {
            let fill = paint.premul_color(self.frame.srgb_blend, true);
            geom::emit_rect(
                &mut self.frame.instances,
                mapped,
                radii,
                fill,
                wrap.inner_clip,
                wrap.inner_clip_radii,
            );
        }
        self.end_draw_wrap(wrap);
    }

    pub(super) fn draw_line(&mut self, p0: [f32; 2], p1: [f32; 2], paint: &Paint, imgs: &[ImageData]) {
        if can_skip_transparent(paint) {
            return;
        }
        let ctm = self.state().ctm;
        let (Some(a), Some(b)) = (ctm.map_point(p0), ctm.map_point(p1)) else { return };
        let scale = ctm.approx_scale();
        let w = if paint.stroke_width.is_finite() && paint.stroke_width > 0.0 {
            paint.stroke_width * scale
        } else {
            1.0
        };
        if paint.path_effect.is_none()
            && paint.shader.is_none()
            && matches!(paint.stroke_cap, LineCap::Butt | LineCap::Round)
        {
            let hw = (w * 0.5).max(0.5);
            let pad = hw + 1.5;
            let bounds = [a[0].min(b[0]) - pad, a[1].min(b[1]) - pad, a[0].max(b[0]) + pad, a[1].max(b[1]) + pad];
            let effect = paint.combined_effect_chain(scale);
            let Some(wrap) = self.begin_draw_wrap(bounds, paint.blend_mode, 1.0, effect, None, false)
            else {
                return;
            };
            let fill = paint.premul_color(self.frame.srgb_blend, true);
            geom::emit_segment(
                &mut self.frame.instances,
                a,
                b,
                w * 0.5,
                paint.stroke_cap == LineCap::Round,
                fill,
                wrap.inner_clip,
                wrap.inner_clip_radii,
            );
            self.end_draw_wrap(wrap);
            return;
        }
        let mut stroke_paint = paint.clone();
        stroke_paint.style = PaintStyle::Stroke;
        let path = Path::new().move_to(p0).line_to(p1);
        self.draw_path(&path, FillRule::NonZero, &stroke_paint, imgs);
    }

    pub(super) fn draw_points(&mut self, mode: PointMode, pts: &[[f32; 2]], paint: &Paint, imgs: &[ImageData]) {
        if pts.is_empty() || can_skip_transparent(paint) {
            return;
        }
        match mode {
            PointMode::Points => {
                let mut dot_paint = paint.clone();
                dot_paint.style = PaintStyle::Fill;
                let r = if paint.stroke_width.is_finite() && paint.stroke_width > 0.0 {
                    paint.stroke_width * 0.5
                } else {
                    0.5 / self.state().ctm.approx_scale().max(1e-3)
                };
                for &[x, y] in pts {
                    let rect = [x - r, y - r, x + r, y + r];
                    if paint.stroke_cap == LineCap::Round {
                        self.draw_rrect(RRect::from_rect_xy(rect, r, r), &dot_paint, imgs);
                    } else {
                        self.draw_rect(rect, &dot_paint, imgs);
                    }
                }
            }
            PointMode::Lines => {
                for pair in pts.chunks_exact(2) {
                    self.draw_line(pair[0], pair[1], paint, imgs);
                }
            }
            PointMode::Polygon => {
                for win in pts.windows(2) {
                    self.draw_line(win[0], win[1], paint, imgs);
                }
            }
        }
    }

    pub(super) fn draw_path(&mut self, path: &Path, fill_rule: FillRule, paint: &Paint, imgs: &[ImageData]) {
        if can_skip_transparent(paint) {
            return;
        }
        let ctm = self.state().ctm;
        let scale = ctm.approx_scale();
        let subpaths = geom::transform_subpaths(path, ctm);
        let do_fill = matches!(paint.style, PaintStyle::Fill | PaintStyle::StrokeAndFill);
        let do_stroke = matches!(paint.style, PaintStyle::Stroke | PaintStyle::StrokeAndFill);
        let stroke_w = if paint.stroke_width.is_finite() && paint.stroke_width > 0.0 {
            paint.stroke_width * scale
        } else {
            1.0
        };
        let stroke_pad = if do_stroke {
            stroke_w * 0.5 * paint.stroke_miter.clamp(1.0, 8.0) + 2.0
        } else {
            1.0
        };
        let dev_bounds = if do_fill && fill_rule.is_inverse() {
            self.state().clip_rect
        } else {
            let Some(b) = geom::points_bounds(subpaths.iter().map(|(p, _)| p.as_slice())) else {
                return;
            };
            [b[0] - stroke_pad, b[1] - stroke_pad, b[2] + stroke_pad, b[3] + stroke_pad]
        };
        let effect = paint.combined_effect_chain(scale);
        let has_shader = paint.shader.is_some();
        let stroke_and_fill_alpha = do_fill && do_stroke && !has_shader && paint.alpha() < 1.0 - 1e-5;
        let (layer_opacity, draw_fill) = if has_shader {
            (1.0, [1.0, 1.0, 1.0, 1.0])
        } else if stroke_and_fill_alpha {
            let mut opaque = paint.clone();
            opaque.color.a = 1.0;
            (paint.alpha(), opaque.premul_color(self.frame.srgb_blend, true))
        } else {
            (1.0, paint.premul_color(self.frame.srgb_blend, true))
        };
        let Some(wrap) = self.begin_draw_wrap(
            dev_bounds,
            paint.blend_mode,
            layer_opacity,
            effect,
            None,
            has_shader || stroke_and_fill_alpha,
        ) else {
            return;
        };
        if do_fill {
            let contours = geom::fill_contours(&subpaths);
            let inv = [
                wrap.outer_ltrb[0] - 2.0,
                wrap.outer_ltrb[1] - 2.0,
                wrap.outer_ltrb[2] + 2.0,
                wrap.outer_ltrb[3] + 2.0,
            ];
            geom::emit_filled_contours(
                &mut self.frame.instances,
                &contours,
                fill_rule,
                inv,
                paint.anti_alias,
                draw_fill,
                wrap.inner_clip,
                wrap.inner_clip_radii,
            );
        }
        if do_stroke {
            let style = paint.to_stroke_style(scale);
            geom::emit_stroked_subpaths(
                &mut self.frame.instances,
                &subpaths,
                stroke_w,
                &style,
                paint.anti_alias,
                draw_fill,
                wrap.inner_clip,
                wrap.inner_clip_radii,
            );
        }
        if let Some(shader) = &paint.shader {
            self.emit_shader_src_in(shader, paint, wrap.outer_ltrb, imgs);
        }
        self.end_draw_wrap(wrap);
    }

    pub(super) fn draw_vertices(&mut self, verts: &Vertices, vtx_blend: BlendMode, paint: &Paint) {
        if verts.positions.len() < 3 {
            return;
        }
        let ctm = self.state().ctm;
        let idx_len = if verts.indices.is_empty() { verts.positions.len() } else { verts.indices.len() };
        let idx_at = |k: usize| -> usize {
            if verts.indices.is_empty() { k } else { usize::from(verts.indices[k]) }
        };
        let mut tris = Vec::new();
        match verts.mode {
            VertexMode::Triangles => {
                let mut k = 0;
                while k + 2 < idx_len {
                    tris.push([idx_at(k), idx_at(k + 1), idx_at(k + 2)]);
                    k += 3;
                }
            }
            VertexMode::TriangleStrip => {
                for k in 0..idx_len.saturating_sub(2) {
                    if k % 2 == 0 {
                        tris.push([idx_at(k), idx_at(k + 1), idx_at(k + 2)]);
                    } else {
                        tris.push([idx_at(k + 1), idx_at(k), idx_at(k + 2)]);
                    }
                }
            }
            VertexMode::TriangleFan => {
                for k in 1..idx_len.saturating_sub(1) {
                    tris.push([idx_at(0), idx_at(k), idx_at(k + 1)]);
                }
            }
        }
        let mapped: Vec<Option<[f32; 2]>> =
            verts.positions.iter().map(|&p| ctm.map_point(p)).collect();
        let valid_pts: Vec<[f32; 2]> = mapped.iter().copied().flatten().collect();
        let Some(bounds) = geom::points_bounds(std::iter::once(valid_pts.as_slice())) else {
            return;
        };
        let effect = paint.combined_effect_chain(ctm.approx_scale());
        let Some(wrap) = self.begin_draw_wrap(bounds, paint.blend_mode, 1.0, effect, None, false)
        else {
            return;
        };
        let base = paint.premul_color(self.frame.srgb_blend, false);
        let has_colors = verts.colors.len() == verts.positions.len();
        let srgb = self.frame.srgb_blend;
        let to_pm = |c: Color| if srgb { c.premul_srgb(1.0) } else { c.premul(1.0) };
        for [ia, ib, ic] in tris {
            let (Some(Some(a)), Some(Some(b)), Some(Some(c))) =
                (mapped.get(ia), mapped.get(ib), mapped.get(ic))
            else {
                continue;
            };
            let mut col = if has_colors {
                let (ca, cb, cc) = (to_pm(verts.colors[ia]), to_pm(verts.colors[ib]), to_pm(verts.colors[ic]));
                let avg = std::array::from_fn(|k| (ca[k] + cb[k] + cc[k]) / 3.0);
                vtx_blend.blend_premul_unorm(base, avg)
            } else {
                base
            };
            if let Some(cf) = &paint.color_filter {
                col = cf.apply_premul(col, srgb);
            }
            geom::emit_tri(
                &mut self.frame.instances,
                *a,
                *b,
                *c,
                0,
                col,
                wrap.inner_clip,
                wrap.inner_clip_radii,
            );
        }
        self.end_draw_wrap(wrap);
    }

    fn cached_pixels(&mut self, id: ImageId, imgs: &[ImageData]) -> Option<Pixels> {
        let idx = id.0 as usize;
        let img = imgs.get(idx)?;
        if let Some(Some(p)) = self.image_cache.get(idx) {
            return Some(p.clone());
        }
        let p = Pixels::from_rgba(img.width, img.height, img.to_straight_rgba());
        if let Some(slot) = self.image_cache.get_mut(idx) {
            *slot = Some(p.clone());
        }
        Some(p)
    }

    pub(super) fn draw_image_rect(
        &mut self,
        id: ImageId,
        src: Option<[f32; 4]>,
        dst: [f32; 4],
        sampling: ImageSampling,
        paint: Option<&Paint>,
        imgs: &[ImageData],
    ) {
        let Some(img) = imgs.get(id.0 as usize) else { return };
        let dst = normalize_ltrb(dst);
        let src = normalize_ltrb(src.unwrap_or([0.0, 0.0, img.width as f32, img.height as f32]));
        if is_empty_ltrb(dst) || is_empty_ltrb(src) {
            return;
        }
        let alpha = paint.map_or(1.0, Paint::alpha);
        let blend = paint.map_or(BlendMode::Normal, |p| p.blend_mode);
        let cf = paint.and_then(|p| p.color_filter.as_ref()).filter(|f| !f.is_identity());
        let ctm = self.state().ctm;
        let effect = paint.and_then(|p| p.combined_effect_chain(ctm.approx_scale()));
        let in_bounds = src[0] >= 0.0
            && src[1] >= 0.0
            && src[2] <= img.width as f32
            && src[3] <= img.height as f32;
        let fast = ctm.is_scale_translate()
            && ctm.0[0] > 0.0
            && ctm.0[4] > 0.0
            && sampling.tile_x == TileMode::Clamp
            && sampling.tile_y == TileMode::Clamp
            && in_bounds
            && cf.is_none();
        if fast {
            let Some(mapped) = ctm.map_rect(dst) else { return };
            let Some(pixels) = self.cached_pixels(id, imgs) else { return };
            let Some(wrap) = self.begin_draw_wrap(mapped, blend, 1.0, effect, None, false) else {
                return;
            };
            let iw = img.width as f32;
            let ih = img.height as f32;
            let src_norm = (src != [0.0, 0.0, iw, ih])
                .then_some(([src[0] / iw, src[1] / ih], [(src[2] - src[0]) / iw, (src[3] - src[1]) / ih]));
            image::emit_placed_pixels(
                &mut self.frame.instances,
                &mut self.frame.images,
                &pixels,
                src_norm,
                mapped,
                [0.0; 4],
                alpha,
                sampling.filter,
                wrap.inner_clip,
                wrap.inner_clip_radii,
            );
            self.end_draw_wrap(wrap);
            return;
        }
        let sx = (dst[2] - dst[0]) / (src[2] - src[0]);
        let sy = (dst[3] - dst[1]) / (src[3] - src[1]);
        let local_matrix = LocalMatrix::from_affine([
            sx,
            0.0,
            0.0,
            sy,
            dst[0] - src[0] * sx,
            dst[1] - src[1] * sy,
        ]);
        let shader = PaintShader::Image {
            image: id.0,
            tile_x: sampling.tile_x,
            tile_y: sampling.tile_y,
            sampling: sampling.filter,
            local_matrix,
        };
        let mut p = paint.cloned().unwrap_or_else(|| Paint::fill(Color::WHITE));
        p.style = PaintStyle::Fill;
        p.shader = Some(shader);
        self.draw_rect(dst, &p, imgs);
    }

    pub(super) fn draw_image_lattice(
        &mut self,
        id: ImageId,
        lattice: &ImageLattice,
        dst: [f32; 4],
        sampling: ShaderSampling,
        paint: Option<&Paint>,
        imgs: &[ImageData],
    ) {
        let Some(img) = imgs.get(id.0 as usize) else { return };
        let dst = normalize_ltrb(dst);
        if is_empty_ltrb(dst) {
            return;
        }
        let b = lattice.bounds.unwrap_or([0, 0, img.width as i32, img.height as i32]);
        let xs = image::compute_lattice_bands(&lattice.x_divs, b[0].max(0), b[2].min(img.width as i32), dst[0], dst[2]);
        let ys = image::compute_lattice_bands(&lattice.y_divs, b[1].max(0), b[3].min(img.height as i32), dst[1], dst[3]);
        let cols = lattice.x_divs.len() + 1;
        let samp = ImageSampling { filter: sampling, tile_x: TileMode::Clamp, tile_y: TileMode::Clamp };
        for yb in &ys {
            for xb in &xs {
                let cell = yb.index * cols + xb.index;
                let kind = lattice.rect_types.get(cell).copied().unwrap_or(LatticeRectType::Default);
                let cell_dst = [xb.dst[0], yb.dst[0], xb.dst[1], yb.dst[1]];
                match kind {
                    LatticeRectType::Transparent => {}
                    LatticeRectType::FixedColor => {
                        if let Some(&col) = lattice.colors.get(cell) {
                            let mut p = paint.cloned().unwrap_or_else(|| Paint::fill(col));
                            p.color = Color { a: col.a * p.alpha(), ..col };
                            p.style = PaintStyle::Fill;
                            p.shader = None;
                            self.draw_rect(cell_dst, &p, imgs);
                        }
                    }
                    LatticeRectType::Default => {
                        let cell_src = [xb.src[0], yb.src[0], xb.src[1], yb.src[1]];
                        self.draw_image_rect(id, Some(cell_src), cell_dst, samp, paint, imgs);
                    }
                }
            }
        }
    }

    pub(super) fn draw_text_blob(&mut self, blob: &TextBlob, origin: [f32; 2], paint: &Paint, imgs: &[ImageData]) {
        if blob.runs.is_empty() || can_skip_transparent(paint) {
            return;
        }
        let ctm = self.state().ctm;
        let uniform = ctm.is_scale_translate()
            && ctm.0[0] > 0.0
            && (ctm.0[0] - ctm.0[4]).abs() <= 1e-4;
        let has_shader = paint.shader.is_some();
        let fill = if has_shader {
            [1.0, 1.0, 1.0, 1.0]
        } else {
            paint.premul_color(self.frame.srgb_blend, true)
        };
        let scale = ctm.approx_scale();
        let effect = paint.combined_effect_chain(scale);
        let mut quads = std::mem::take(&mut self.glyph_scratch);
        quads.clear();
        let mut run_flags = Vec::new();
        if uniform {
            let k = ctm.0[0];
            let Some(dev_origin) = ctm.map_point(origin) else {
                self.glyph_scratch = quads;
                return;
            };
            for run in &blob.runs {
                let scaled: Vec<ExternalGlyph>;
                let gs = if (k - 1.0).abs() <= 1e-6 {
                    run.glyphs.as_slice()
                } else {
                    scaled = run
                        .glyphs
                        .iter()
                        .map(|g| ExternalGlyph { glyph_id: g.glyph_id, pos: [g.pos[0] * k, g.pos[1] * k] })
                        .collect();
                    &scaled
                };
                let ext = run.as_external(run.size * k, gs);
                self.frame.text.glyphs_for_external_run(&ext, dev_origin, &mut quads);
                let lin = run.unhinted || run.subpixel_y || run.skew_x.is_some();
                run_flags.resize(quads.len(), lin);
            }
        } else {
            for run in &blob.runs {
                let ext = run.as_external(run.size, &run.glyphs);
                self.frame.text.glyphs_for_external_run(&ext, origin, &mut quads);
                let lin = run.unhinted || run.subpixel_y || run.skew_x.is_some();
                run_flags.resize(quads.len(), lin);
            }
        }
        let Some(q_bounds) = quad_bounds(&quads) else {
            self.glyph_scratch = quads;
            return;
        };
        let dev_bounds = if uniform {
            Some(q_bounds)
        } else {
            ctm.map_rect(q_bounds)
        };
        let Some(dev_bounds) = dev_bounds else {
            self.glyph_scratch = quads;
            return;
        };
        let Some(wrap) = self.begin_draw_wrap(dev_bounds, paint.blend_mode, 1.0, effect, None, has_shader)
        else {
            self.glyph_scratch = quads;
            return;
        };
        if !uniform {
            let local_xywh = ltrb_to_xywh(q_bounds);
            let mut layer = Instance::begin_layer(local_xywh, wrap.inner_clip, LayerSpec::default());
            layer = if let Some(aff) = ctm.as_affine() {
                layer.affine(aff)
            } else {
                layer.perspective(ctm.0)
            };
            geom::apply_clip_radii(&mut layer, wrap.inner_clip_radii);
            self.frame.instances.push(layer);
        }
        let (g_clip, g_radii) = if uniform {
            (wrap.inner_clip, wrap.inner_clip_radii)
        } else {
            (NO_CLIP, None)
        };
        for (q, &lin) in quads.iter().zip(&run_flags) {
            if let Some(inst) = geom::glyph_to_instance(
                q,
                &self.frame.text,
                &mut self.frame.images,
                fill,
                g_clip,
                g_radii,
                lin,
            ) {
                self.frame.instances.push(inst);
            }
        }
        if !uniform {
            self.frame.instances.push(Instance::end_layer());
        }
        if let Some(shader) = &paint.shader {
            self.emit_shader_src_in(shader, paint, wrap.outer_ltrb, imgs);
        }
        self.end_draw_wrap(wrap);
        quads.clear();
        self.glyph_scratch = quads;
    }

    pub(super) fn draw_shadow(&mut self, rec: &ShadowRec, imgs: &[ImageData]) {
        let Some(b) = rec.path.bounds() else { return };
        let cx = (b[0] + b[2]) * 0.5;
        let cy = (b[1] + b[3]) * 0.5;
        let z = (rec.z_plane[0] * cx + rec.z_plane[1] * cy + rec.z_plane[2]).max(0.0);
        if rec.ambient_color.a > 0.001 {
            let sigma = radius_to_sigma((z * 0.08 + 1.0).min(64.0));
            let p = Paint::fill(rec.ambient_color).with_blur(BlurStyle::Normal, sigma);
            self.draw_path(&rec.path, FillRule::NonZero, &p, imgs);
        }
        if rec.spot_color.a > 0.001 && rec.light_pos[2] > z + 1e-3 {
            let s = rec.light_pos[2] / (rec.light_pos[2] - z);
            let dx = (cx - rec.light_pos[0]) * (s - 1.0);
            let dy = (cy - rec.light_pos[1]) * (s - 1.0);
            let blur_r = (rec.light_radius.max(0.0) * (s - 1.0)).min(128.0);
            let sigma = radius_to_sigma(blur_r);
            let mut saved = self.state().clone();
            saved.layer_close = None;
            self.stack.push(saved);
            self.concat(Matrix::translate(cx + dx, cy + dy));
            self.concat(Matrix::scale(s, s));
            self.concat(Matrix::translate(-cx, -cy));
            let p = Paint::fill(rec.spot_color).with_blur(BlurStyle::Normal, sigma / s.max(1e-3));
            self.draw_path(&rec.path, FillRule::NonZero, &p, imgs);
            self.pop_save();
        }
    }
}

fn quad_bounds(quads: &[GlyphQuad]) -> Option<[f32; 4]> {
    let mut x0 = f32::INFINITY;
    let mut y0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    let mut any = false;
    for q in quads {
        let [x, y, w, h] = q.rect;
        if [x, y, w, h].iter().all(|v| v.is_finite()) && w > 0.0 && h > 0.0 {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x + w);
            y1 = y1.max(y + h);
            any = true;
        }
    }
    any.then_some([x0, y0, x1, y1])
}

#[inline]
fn can_skip_transparent(paint: &Paint) -> bool {
    if paint.alpha() > 0.0 || paint.color_filter.is_some() {
        return false;
    }
    !matches!(
        paint.blend_mode,
        BlendMode::Clear
            | BlendMode::Src
            | BlendMode::SrcIn
            | BlendMode::DstIn
            | BlendMode::SrcOut
            | BlendMode::DstAtop
            | BlendMode::Modulate
    )
}
