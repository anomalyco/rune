//! Single-line curved text glyph placement and emission for [`El::text_path`].

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[inline]
fn grayscale_twin(mode: crate::text::FontSmoothing) -> Option<crate::text::FontSmoothing> {
    match mode {
        crate::text::FontSmoothing::WindfoilRgb => {
            Some(crate::text::FontSmoothing::WindfoilChromium)
        }
        crate::text::FontSmoothing::ClearType => Some(crate::text::FontSmoothing::DirectWrite),
        _ => None,
    }
}

impl PaintContentTextPathCoreExt for RuntimeCore {
    fn paint_text_path_glyphs(&mut self, leaf: &TextLeaf, glyph_count: &mut usize) {
        let &TextLeaf {
            i, s, srgb, o, color, tk, raster, x0, x1, y0, y1, off, glide, clip, fade, shown, shown_x, ..
        } = leaf;
        if o <= 0.0 {
            return;
        }
        let cycles_open = self.paint.keep.or_init().cycles.open.is_some();
        let cull_clip = glyph_cull_clip(clip, shown, shown_x, self.paint.spatial.has_open(), cycles_open);
        if !cycles_open && (cull_clip[2] <= cull_clip[0] || cull_clip[3] <= cull_clip[1]) {
            return;
        }
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(laid)) = (n.text_spec(), n.text_layout()) else {
            return;
        };
        let Some(tp) = spec.text_path() else {
            return;
        };
        let Some(layout) = laid.single() else {
            return;
        };
        let content_w = (x1 - x0).max(0.0);
        let content_h = (y1 - y0).max(0.0);
        let path_scale = match tp.view_box_size() {
            Some([vw, vh]) => {
                if content_w <= 0.0 || content_h <= 0.0 {
                    return;
                }
                [content_w / vw, content_h / vh]
            }
            None => [s * tk, s * tk],
        };
        let path_origin = [x0 - off[0] + glide[0], y0 - off[1] + glide[1]];
        let sampler = tp.path().transformed_sampler(path_origin, path_scale);
        let path_len = sampler.length();
        if !path_len.is_finite() || path_len <= 0.0 {
            return;
        }

        let color_spans = spec.spans.as_color_spans();
        if let Some(cspans) = color_spans {
            self.text.set_glyph_color_inks(color, cspans);
        } else {
            self.text.set_glyph_inks(color, spec.spans.as_slice());
        }
        self.text.set_glide([0.0; 2]);
        self.text.set_emit(crate::text::outline::Emit::Atlas);

        // Rotated `KIND_GLYPH` quads sample grayscale atlas masks bilinearly; temporarily switch
        // away from horizontal 3-subpixel LCD modes so masks stay 1 texel per pixel.
        let prev_req = self.text.font_smoothing();
        let prev_lcd = self.text.atlas.lcd;
        let prev_lcd_wanted = self.text.atlas.lcd_wanted;
        let switched_smoothing = if let Some(gray) = grayscale_twin(prev_req) {
            self.text.set_font_smoothing(gray);
            true
        } else if prev_lcd || prev_lcd_wanted {
            self.text.atlas.lcd = false;
            self.text.atlas.lcd_wanted = false;
            true
        } else {
            false
        };

        let mut path_glyphs = Vec::new();
        let total_advance = self.text.path_glyphs_for_layout(layout, raster, &mut path_glyphs);
        let zoom = if raster > 0.0 { tk / raster } else { 1.0 };
        let total_advance_px = total_advance * zoom;
        let start_s = tp.resolve_start_px(path_len, total_advance_px, s * tk);
        let baseline_off_px = tp.baseline_offset * s * tk;
        let packed_fade = crate::render::pack_fade(fade, clip, clip);
        let base_fill = premul(color, o, srgb);
        let base_exp = self.text.coverage_exponent(base_fill);

        let span_color = |ink: u32| -> Option<Color> {
            let idx = (ink as usize).checked_sub(1)?;
            if let Some(cs) = color_spans {
                cs.get(idx).map(|sp| sp.color)
            } else {
                spec.spans.as_slice().get(idx).and_then(|sp| sp.color)
            }
        };

        let mut cached_ink: (u32, [f32; 4], f32) = (0, base_fill, base_exp);
        for pg in &path_glyphs {
            let s_mid = start_s + pg.cluster_mid * zoom;
            let Some(sample) = sampler.sample_at(s_mid) else {
                continue;
            };
            let q = &pg.quad;
            if q.outline.is_some() || q.lcd {
                debug_assert!(!q.lcd, "text_path glyphs must rasterize as grayscale masks");
                continue;
            }
            let drawn_w = q.rect[2] * zoom;
            let drawn_h = q.rect[3] * zoom;
            if !drawn_w.is_finite() || !drawn_h.is_finite() || drawn_w <= 0.0 || drawn_h <= 0.0 {
                continue;
            }
            let local_cx = (pg.pen_offset[0] + q.rect[0] + 0.5 * q.rect[2]) * zoom;
            let local_cy =
                (pg.pen_offset[1] + q.rect[1] + 0.5 * q.rect[3]) * zoom + baseline_off_px;
            let [cos_a, sin_a] = sample.tangent;
            let world_cx = sample.point[0] + cos_a * local_cx - sin_a * local_cy;
            let world_cy = sample.point[1] + sin_a * local_cx + cos_a * local_cy;
            if !world_cx.is_finite() || !world_cy.is_finite() {
                continue;
            }
            let angle = if sample.angle.is_finite() && sample.angle.abs() >= 1e-6 {
                sample.angle
            } else {
                0.0
            };
            let half_x = 0.5 * (drawn_w * cos_a.abs() + drawn_h * sin_a.abs());
            let half_y = 0.5 * (drawn_w * sin_a.abs() + drawn_h * cos_a.abs());
            if world_cx + half_x < cull_clip[0]
                || world_cx - half_x > cull_clip[2]
                || world_cy + half_y < cull_clip[1]
                || world_cy - half_y > cull_clip[3]
            {
                continue;
            }
            let rect = [
                world_cx - 0.5 * drawn_w,
                world_cy - 0.5 * drawn_h,
                drawn_w,
                drawn_h,
            ];
            let (fill, exp) = if q.ink == cached_ink.0 {
                (cached_ink.1, cached_ink.2)
            } else if q.ink == 0 {
                cached_ink = (0, base_fill, base_exp);
                (base_fill, base_exp)
            } else if let Some(c) = span_color(q.ink) {
                let f = premul(c, o, srgb);
                let e = self.text.coverage_exponent(f);
                cached_ink = (q.ink, f, e);
                (f, e)
            } else {
                cached_ink = (q.ink, base_fill, base_exp);
                (base_fill, base_exp)
            };

            if q.color != 0 {
                if let Some(pixels) = self.text.color_glyph_opt(q.color)
                    && let Some(image) = self.images.place(pixels, [drawn_w, drawn_h])
                {
                    if angle != 0.0 {
                        let mut layer = Instance::begin_layer(
                            rect,
                            clip,
                            crate::render::LayerSpec::default(),
                        )
                        .turned(angle, [world_cx, world_cy]);
                        layer.fade = packed_fade;
                        self.instances.push(layer);
                        self.instances.push(Instance {
                            rect,
                            radii: [0.0; 4],
                            fill: [0.0, 0.0, 0.0, fill[3]],
                            border: [0.0; 4],
                            params: [
                                image.page as f32,
                                KIND_IMAGE,
                                placed_image_flags(&image) as f32,
                                1.0,
                            ],
                            uv: image.rect.map(|v| v as f32),
                            clip: crate::render::NO_CLIP,
                            fade: [0; 4],
                        });
                        self.instances.push(Instance::end_layer());
                    } else {
                        self.instances.push(Instance {
                            rect,
                            radii: [0.0; 4],
                            fill: [0.0, 0.0, 0.0, fill[3]],
                            border: [0.0; 4],
                            params: [
                                image.page as f32,
                                KIND_IMAGE,
                                placed_image_flags(&image) as f32,
                                1.0,
                            ],
                            uv: image.rect.map(|v| v as f32),
                            clip,
                            fade: packed_fade,
                        });
                    }
                    *glyph_count += 1;
                }
                continue;
            }

            let (uv_xy, page) = blend::glyph_uv_page(q.uv);
            self.instances.push(Instance {
                rect,
                radii: [0.0; 4],
                fill,
                border: [0.0; 4],
                params: [angle, KIND_GLYPH, page, exp],
                uv: [uv_xy[0], uv_xy[1], q.rect[2], q.rect[3]],
                clip,
                fade: packed_fade,
            });
            *glyph_count += 1;
        }

        if switched_smoothing {
            self.text.set_font_smoothing(prev_req);
            self.text.atlas.lcd = prev_lcd;
            self.text.atlas.lcd_wanted = prev_lcd_wanted;
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintContentTextPathCoreExt {
    fn paint_text_path_glyphs(&mut self, leaf: &TextLeaf, glyph_count: &mut usize);
}
