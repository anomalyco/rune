//! Rich text leaf painting: layout origin, glyph emission and translation-independent quad reuse.

mod deco;
mod effects;
mod field;
mod gradient;

pub(in crate::runtime) use gradient::GradientGlyphCache;

use super::{clip::band_line_range, icon::IconPaint, *};

/// Shared per-leaf geometry and paint state across text setup, field overlays, decorations and
/// glyph emission.
pub(in crate::runtime::paint) struct TextLeaf {
    pub(in crate::runtime::paint) i: usize,
    pub(in crate::runtime::paint) text_start: usize,
    pub(in crate::runtime::paint) s: f32,
    pub(in crate::runtime::paint) srgb: bool,
    pub(in crate::runtime::paint) now: f64,
    pub(in crate::runtime::paint) r: [f32; 4],
    pub(in crate::runtime::paint) o: f32,
    pub(in crate::runtime::paint) color: Color,
    pub(in crate::runtime::paint) tk: f32,
    pub(in crate::runtime::paint) raster: f32,
    pub(in crate::runtime::paint) scale_motion: ScaleMotion,
    pub(in crate::runtime::paint) gliding: bool,
    pub(in crate::runtime::paint) resting_image: bool,
    pub(in crate::runtime::paint) place_masks: bool,
    pub(in crate::runtime::paint) direct: bool,
    pub(in crate::runtime::paint) ins: [f32; 4],
    pub(in crate::runtime::paint) x0: f32,
    pub(in crate::runtime::paint) x1: f32,
    pub(in crate::runtime::paint) y0: f32,
    pub(in crate::runtime::paint) y1: f32,
    pub(in crate::runtime::paint) origin: [f32; 2],
    pub(in crate::runtime::paint) rest_origin: [f32; 2],
    pub(in crate::runtime::paint) still_origin: Option<[f32; 2]>,
    pub(in crate::runtime::paint) glide: [f32; 2],
    pub(in crate::runtime::paint) off: [f32; 2],
    pub(in crate::runtime::paint) clip: [f32; 4],
    pub(in crate::runtime::paint) fade: [f32; 4],
    pub(in crate::runtime::paint) shown: [f32; 2],
    pub(in crate::runtime::paint) shown_x: [f32; 2],
    pub(in crate::runtime::paint) text_fades: bool,
    pub(in crate::runtime::paint) loop_vis: bool,
    pub(in crate::runtime::paint) input_caret: Option<[f32; 4]>,
    pub(in crate::runtime::paint) caret: Option<[f32; 4]>,
    pub(in crate::runtime::paint) selected_ink: Option<(usize, usize, [f32; 4])>,
    pub(in crate::runtime::paint) rows: std::ops::Range<f32>,
    pub(in crate::runtime::paint) inline_image_wake: Option<f64>,
}

impl RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime::paint::content) fn paint_leaf_text(
        &mut self,
        i: usize,
        b: &LeafBox,
        group: f32,
        text_color: Color,
        link_fx: links::LinkFx,
        sel_ranges: &[(usize, usize, usize)],
        mark_ranges: &[(usize, usize, usize)],
        glyph_count: &mut usize,
    ) -> Option<usize> {
        let (s, srgb, now) = (self.env.scale, self.paint.srgb_blend, self.t);
        let LeafBox {
            r, r_exact, exact_off, snaps, sc, o, clip: outer_clip, fade, pressed, press_to,
            cover, scale_motion, rest, still_r, moving_to_one, gliding, pos_gliding, loop_vis, caret: input_caret, shown: outer_shown, shown_x: outer_shown_x, ..
        } = *b;
        let text_start = self.instances.len();
        let (node_id, color, tk, raster, zk, zr) = {
            let n = &self.tree.nodes[i];
            let color = text_tint(n, text_color, group, press_to, pressed);
            let (zk, zr) = match cover {
                Some((k, c)) => (k, [r[0] + c[0] * s, r[1] + c[1] * s,
                    r[0] + (c[0] + n.local.w * k) * s, r[1] + (c[1] + n.local.h * k) * s]),
                None => (sc, r),
            };
            let tk = if cover.is_some() { 1.0 } else { sc };
            let raster = if cover.is_some() { 1.0 } else { scale_motion.raster(sc, rest) };
            (n.id, color, tk, raster, zk, zr)
        };
        if cover.is_none() && scale_motion == ScaleMotion::Live {
            self.paint.scale_frame = Some(AnotherFrame);
        }
        let has_grad = self.tree.nodes[i].text_spec().is_some_and(TextSpec::has_text_gradient);
        let place_masks = if has_grad {
            self.text.set_emit(crate::text::outline::Emit::Atlas);
            false
        } else {
            self.text.begin_text(node_id.0, cover.is_none() && scale_motion != ScaleMotion::Still)
                .into_iter().any(|e| e == crate::text::outline::PathEffect::PlaceMasks)
        };
        if place_masks {
            self.paint.scale_frame = Some(AnotherFrame);
        }
        let direct = self.text.emit() == crate::text::outline::Emit::Outline;
        let (ins, x0, x1, y0, y1, mut origin, mut still_origin, glide, off) = {
            let n = &self.tree.nodes[i];
            let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout()) else {
                self.text.set_emit(crate::text::outline::Emit::Atlas);
                return None;
            };
            let flow = laid.view();
            let raw_ins = self.tree.tables.node_inset(n);
            let ins = raw_ins.map(|v| v * zk * s);
            let zr = if cover.is_none() && n.input.is_none() && ((sc - 1.0).abs() <= 1e-5 || moving_to_one) {
                [zr[0] + exact_off[0], zr[1] + exact_off[1], zr[2] + exact_off[0], zr[3] + exact_off[1]]
            } else {
                zr
            };
            let (x0, x1) = (zr[0] + ins[0], zr[2] - ins[2]);
            let (y0, y1) = (zr[1] + ins[1], zr[3] - ins[3]);
            let origin = [
                text_x(spec, x0, x1, text_width(flow.full_width() * tk), flow.flow()),
                text_y(spec, y0, y1, text_height(spec, flow, s) * tk),
            ];
            let still_origin = still_r.map(|sr| {
                let sins = raw_ins.map(|v| v * raster * s);
                let (sx0, sx1) = (sr[0] + sins[0], sr[2] - sins[2]);
                let (sy0, sy1) = (sr[1] + sins[1], sr[3] - sins[3]);
                [
                    text_x(spec, sx0, sx1, text_width(flow.full_width() * raster), flow.flow()),
                    text_y(spec, sy0, sy1, text_height(spec, flow, s) * raster),
                ]
            });
            let (glide, off) = if gliding && cover.is_none() && scale_motion == ScaleMotion::Still {
                ([pixel_snap::text_glide(r[0]), pixel_snap::text_glide(r[1])], [r[0] - r[0].round(), r[1] - r[1].round()])
            } else {
                ([0.0; 2], [0.0; 2])
            };
            (ins, x0, x1, y0, y1, origin, still_origin, glide, off)
        };
        let (mut clip, mut shown, mut shown_x, mut text_fades) = (outer_clip, outer_shown, outer_shown_x, false);
        let single_scroll = {
            let n = &self.tree.nodes[i];
            if let (Some(spec), Some(laid), Some(inp)) = (&n.text(), &n.text_layout(), n.input.as_ref().filter(|inp| inp.single_line))
                && (laid.single().is_some() || laid.custom().is_some())
            {
                let flow = laid.view();
                let raw_scroll = single_line_scroll(&mut self.edit.input_scroll, &n.path, inp, spec.display_str(Some(inp)), flow, s, (x1 - x0) / tk.max(1e-4));
                Some((raw_scroll, flow.full_width() * tk > x1 - x0))
            } else {
                None
            }
        };
        if let Some((raw_scroll, overflows)) = single_scroll {
            origin[0] -= raw_scroll * tk;
            if let Some(so) = &mut still_origin {
                so[0] -= raw_scroll * raster;
            }
            if overflows {
                clip = [clip[0].max(x0), clip[1], clip[2].min(x1), clip[3]];
                if clip[2] <= clip[0] || clip[3] <= clip[1] {
                    self.text.set_emit(crate::text::outline::Emit::Atlas);
                    return None;
                }
            }
        } else if let Some((tc, _, overflows)) = self.text_clip(i, (r, r_exact), sc, clip) {
            if tc[2] <= tc[0] || tc[3] <= tc[1] {
                self.text.set_emit(crate::text::outline::Emit::Atlas);
                return None;
            }
            clip = tc;
            shown = [shown[0].max(tc[1]), shown[1].min(tc[3])];
            shown_x = [shown_x[0].max(tc[0]), shown_x[1].min(tc[2])];
            text_fades = self.tree.nodes[i].text().is_some_and(|sp| sp.truncate_fade) && overflows;
        } else if let Some(tc) = self.truncate_clip(i, (r, r_exact), sc, clip) {
            if tc[2] <= tc[0] || tc[3] <= tc[1] {
                self.text.set_emit(crate::text::outline::Emit::Atlas);
                return None;
            }
            clip = tc;
            shown_x = [shown_x[0].max(tc[0]), shown_x[1].min(tc[2])];
        }
        let rest_origin = [origin[0] - off[0], origin[1] - off[1]];
        let resting_image = snaps && cover.is_none() && ((scale_motion == ScaleMotion::Still && !gliding) || (moving_to_one && !pos_gliding)) && (tk - 1.0).abs() < 1e-5;
        let mut leaf = TextLeaf {
            i, text_start, s, srgb, now, r, o, color, tk, raster, scale_motion, gliding, resting_image, place_masks, direct,
            ins, x0, x1, y0, y1, origin, rest_origin, still_origin, glide, off, clip, fade, shown, shown_x, text_fades, loop_vis,
            input_caret, caret: None, selected_ink: None, rows: 0.0..0.0, inline_image_wake: None,
        };
        self.paint_block_and_line_fills(&leaf);
        self.paint_text_field(&mut leaf);
        {
            let n = &self.tree.nodes[i];
            let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout()) else {
                self.text.set_emit(crate::text::outline::Emit::Atlas);
                return None;
            };
            leaf.rows = crate::runtime::text_fill::visible_text_rows(spec, rest_origin[1], shown, tk, raster, s);
            if let crate::text::TextLayout::Paragraphs(p) = laid && p.waiting() {
                self.paint.text_rows.insert(n.id, (leaf.rows.start, leaf.rows.end));
            }
        }
        self.paint_text_decorations(&mut leaf, &link_fx);
        self.paint_selectable_text(&mut leaf, sel_ranges, mark_ranges);
        self.paint_text_glyphs(&leaf, &link_fx, glyph_count);
        self.paint_text_carets(&leaf);
        if self.paint.is_capturing_retained() {
            self.record_captured_text_coverage(&leaf);
        }
        if let Some(at) = leaf.inline_image_wake {
            self.wake_clock(now).arm_image_wake(&mut self.paint, &mut self.motion, at);
        }
        self.text.set_glyph_effect(None);
        self.text.set_emit(crate::text::outline::Emit::Atlas);
        Some(text_start)
    }

    fn paint_text_glyphs(&mut self, leaf: &TextLeaf, link_fx: &links::LinkFx, glyph_count: &mut usize) {
        let &TextLeaf {
            i, s, srgb, o, color, tk, raster, scale_motion, place_masks, direct, rest_origin, glide, clip, fade, shown, selected_ink, ..
        } = leaf;
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout()) else { return };
        let flow = laid.view();
        let reveal = if spec.cold.advance_in.is_none() { self.motion.reveal_fade(n.id) } else { None };
        let has_fx = spec.has_glyph_effects();
        let text_grad = spec.cold.get().and_then(|c| c.text_gradient.as_deref()).filter(|g| !g.is_empty());
        let has_grad = text_grad.is_some();
        let grad_screen_box = text_grad.map(|_| {
            let w = (leaf.x1 - leaf.x0).max(flow.full_width() * tk).max(1.0);
            let h = (leaf.y1 - leaf.y0).max(text_height(spec, flow, s) * tk).max(1.0);
            [leaf.x0 - leaf.off[0] + glide[0], leaf.y0 - leaf.off[1] + glide[1], w, h]
        });
        let fx_bleed_px = if has_fx { spec.effect_bleed_pt() * s } else { 0.0 };
        let lands = self.motion.flights().iter().any(|f| f.lands(&n.path, n.key.as_deref()));
        let has_hl_fg = spec.cold.highlights.iter().any(|h| h.fg.is_some());
        let tabular = n.cold.get().and_then(|c| c.tabular_layout.as_deref());
        let secret = spec.redacted || n.input.as_ref().is_some_and(|inp| inp.edit.is_secure());
        let em = if spec.spans.proof().is_paint_only() {
            spec.style.size.max(spec.style.line_px())
        } else {
            spec.spans.iter().filter_map(|sp| sp.size).fold(spec.style.size.max(spec.style.line_px()), f32::max)
        };
        let settled_reveal_fade = reveal.filter(|_| {
            matches!(laid, crate::text::TextLayout::Paragraphs(_))
                && n.input.is_none()
                && n.elided.is_none()
                && tabular.is_none()
                && n.run_layout.is_none()
                && !secret
                && link_fx.is_empty()
                && !has_hl_fg
                && selected_ink.is_none()
                && !has_grad
                && !has_fx
                && scale_motion == ScaleMotion::Still
                && glide == [0.0; 2]
                && !lands
                && !place_masks
                && !direct
                && has_plain_paragraph_bytes(spec)
        });
        let packed_fade = crate::render::pack_fade(fade, clip, clip);
        let color_spans = spec.spans.as_color_spans();
        let color_spans_disjoint = spec.spans.proof().is_sorted_disjoint();
        let mut piece_color_scratch: Vec<crate::text::ColorSpan> = Vec::new();
        for piece in flow.pieces_in(leaf.rows.start, leaf.rows.end) {
            let layout = piece.layout;
            let origin = [rest_origin[0] + piece.x * tk, rest_origin[1] + piece.y * tk];
            let r_origin = match (scale_motion, leaf.still_origin) {
                (ScaleMotion::Still, _) => origin,
                (ScaleMotion::Moving, Some(so)) => [so[0] + piece.x * raster, so[1] + piece.y * raster],
                _ => [0.0, 0.0],
            };
            let band = if tk > 1e-4 {
                let pad = 2.0 * em * s + fx_bleed_px + 2.0 / raster.max(1e-4);
                (shown[0] - origin[1]) / tk - pad..(shown[1] - origin[1]) / tk + pad
            } else {
                f32::NEG_INFINITY..f32::INFINITY
            };
            let piece_lines = piece.line_range();
            let (band_lo, band_hi) = band_line_range(layout, &band);
            let vis_lines = band_lo.max(piece_lines.start)..band_hi.min(piece_lines.end);
            if vis_lines.is_empty() && n.run_layout.is_none() && tabular.is_none() {
                continue;
            }
            let piece_reveal = if settled_reveal_fade.is_some_and(|fade_rev| {
                is_settled_reveal_piece(&piece, spec.content_str(), fade_rev)
            }) {
                None
            } else {
                reveal
            };
            let bytes = piece_reveal.is_some() || !link_fx.is_empty() || has_hl_fg || selected_ink.is_some();
            let run_advance = match (n.run_layout.as_deref(), &spec.cold.advance_in) {
                (Some(r), Some((_, at))) => r.x(*at).map(|x| (r, *at, x)),
                _ => None,
            };
            let shared = piece.shared.or(laid.single());
            let still = scale_motion == ScaleMotion::Still
                && glide == [0.0; 2]
                && !bytes
                && !place_masks
                && !has_fx
                && !has_grad
                && !lands;
            let mut quads = None;
            if run_advance.is_none()
                && let Some(l) = shared.filter(|_| still && !direct && !secret)
                && let Some(layout_id) = self.text.layout_id(l)
            {
                use std::hash::{Hash, Hasher};
                // Relies on every `set_glide` caller resetting glide to `[0.0; 2]` on exit (`still` requires zero glide).
                let emit_key = self.text.emit_key();
                let missed_before = self.text.atlas.missed();
                let band_key = (vis_lines.start, vis_lines.end);
                let mut h = rune_motion::Fx::default();
                (band_key, [tk, raster, s].map(f32::to_bits)).hash(&mut h);
                (premul(color, o, srgb).map(f32::to_bits), color.r.to_bits(), color.g.to_bits(), color.b.to_bits(), srgb, emit_key).hash(&mut h);
                tabular.map_or(0u64, crate::text::TabularGlyphs::value_id).hash(&mut h);
                let map_elide = |start: u32, end: u32| match n.elided {
                    Some(e) => {
                        let (a, b) = e.mark(start as usize, end as usize, false);
                        (a as u32, b as u32)
                    }
                    None => (start, end),
                };
                if let Some(cspans) = color_spans {
                    hash_piece_color_spans(
                        &piece,
                        cspans,
                        color_spans_disjoint,
                        &mut h,
                        map_elide,
                        |c| premul(c, o, srgb).map(f32::to_bits),
                    );
                } else {
                    piece.hash_span_colors(
                        &spec.spans,
                        &mut h,
                        map_elide,
                        |c| premul(c, o, srgb).map(f32::to_bits),
                    );
                }
                let key = h.finish();
                let text_sys = &mut self.text;
                let instances = &mut self.instances;
                let paint = &mut self.paint;
                let (text_quads, keep, pages_scratch) = (&mut paint.text_quads, &mut paint.keep, &mut paint.pages_scratch);
                match text_quads.get(n.id, piece.index, layout_id, key, origin, clip, tk, raster) {
                    Some(d) => {
                        *glyph_count += d.emit_into(instances, &mut keep.cycles, clip, packed_fade);
                        d.pages.iter().for_each(|&(page, texels)| text_sys.touch_quad(page, texels));
                        #[cfg(test)]
                        {
                            paint.quads_copied += 1;
                        }
                        continue;
                    }
                    None => {
                        let margin = (2.0 * em * s + 4.0).max(16.0);
                        let ltr_unindented = spec.cold.text_indent >= 0.0
                            && !spec.cold.has_negative_line_layout()
                            && !layout.is_rtl()
                            && crate::runtime::commit::text_layout::line_alignment(spec) == parley::Alignment::Start;
                        let lead = band_pen_lead(layout, band_key);
                        quads = Some(((n.id, piece.index), layout_id, (key, margin, lead, ltr_unindented, em, emit_key, missed_before), instances.len()));
                        pages_scratch.clear();
                    }
                }
            }
            let use_scratch = color_spans.is_none() && !piece.is_whole() && !spec.spans.is_empty();
            if use_scratch {
                piece.spans_into(&spec.spans, &mut self.paint.piece_spans_scratch);
            }
            let drawn_spans = if color_spans.is_none() {
                n.elided.map(|e| {
                    let src = if use_scratch { self.paint.piece_spans_scratch.as_slice() } else { spec.spans.as_slice() };
                    e.spans(src)
                })
            } else {
                None
            };
            if let Some(cspans) = color_spans {
                let drawn = slice_piece_color_spans(
                    &piece,
                    cspans,
                    color_spans_disjoint,
                    n.elided.is_some(),
                    |start, end| match n.elided {
                        Some(e) => {
                            let (a, b) = e.mark(start as usize, end as usize, false);
                            (a as u32, b as u32)
                        }
                        None => (start, end),
                    },
                    &mut piece_color_scratch,
                );
                self.text.set_glyph_color_inks(color, drawn);
            } else {
                let spans = drawn_spans.as_deref().unwrap_or_else(|| {
                    if use_scratch { self.paint.piece_spans_scratch.as_slice() } else { spec.spans.as_slice() }
                });
                self.text.set_glyph_inks(color, spans);
            }
            self.paint.glyph_scratch.clear();
            self.text.set_glide(glide);
            if has_grad {
                self.paint.text_quads.remove(n.id, piece.index);
            }
            if has_fx {
                self.paint.text_quads.remove(n.id, piece.index);
                if !lands {
                    let ep = effects::EffectPiece {
                        node_id: n.id,
                        piece: &piece,
                        spec,
                        run_layout: n.run_layout.as_deref(),
                        tabular,
                        origin,
                        r_origin,
                        band: band.clone(),
                        lines: vis_lines.clone(),
                        reveal: piece_reveal,
                    };
                    effects::paint_text_effects(
                        leaf,
                        &ep,
                        &mut self.text,
                        &mut self.paint,
                        &mut self.instances,
                        &self.scene,
                        tk / raster,
                        glyph_count,
                    );
                    self.paint.glyph_scratch.clear();
                }
            }
            let zoom = if let Some((r, at, x)) = run_advance {
                let cell = [r_origin[0] - x * raster, r_origin[1]];
                self.text.glyphs_in_scaled(r, at, cell, raster, &mut self.paint.glyph_scratch);
                if place_masks {
                    let mut masks = Vec::new();
                    self.text.set_emit(crate::text::outline::Emit::Atlas);
                    self.text.glyphs_in_scaled(r, at, cell, raster, &mut masks);
                    self.text.set_emit(crate::text::outline::Emit::Outline);
                }
                tk / raster
            } else {
                if secret {
                    self.paint.text_quads.remove(n.id, piece.index);
                }
                if let Some(tab) = tabular {
                    self.text.glyphs_for_tabular(tab, r_origin, raster, bytes, band.clone(), &mut self.paint.glyph_scratch);
                } else {
                    match shared.filter(|_| !direct && !secret) {
                        Some(l) => self.text.glyphs_in_lines_cached(l, vis_lines.clone(), r_origin, raster, bytes, &mut self.paint.glyph_scratch),
                        None => self.text.glyphs_in_lines(layout, vis_lines.clone(), r_origin, raster, bytes, &mut self.paint.glyph_scratch),
                    }
                }
                if place_masks && !secret {
                    if let Some(tab) = tabular {
                        let mut masks = Vec::new();
                        self.text.set_emit(crate::text::outline::Emit::Atlas);
                        self.text.glyphs_for_tabular(tab, r_origin, raster, bytes, band, &mut masks);
                        self.text.set_emit(crate::text::outline::Emit::Outline);
                    } else if let Some(layout) = shared {
                        let mut masks = Vec::new();
                        self.text.set_emit(crate::text::outline::Emit::Atlas);
                        self.text.glyphs_in_lines_cached(layout, vis_lines, r_origin, raster, bytes, &mut masks);
                        self.text.set_emit(crate::text::outline::Emit::Outline);
                    }
                }
                tk / raster
            };
            self.text.set_glide([0.0; 2]);
            let grad_sampler = text_grad.zip(grad_screen_box).and_then(|(grad, sb)| {
                let grad_box = if zoom == 1.0 && origin == r_origin {
                    sb
                } else {
                    let inv = 1.0 / zoom.max(1e-4);
                    [(sb[0] - origin[0]) * inv + r_origin[0], (sb[1] - origin[1]) * inv + r_origin[1], sb[2] * inv, sb[3] * inv]
                };
                gradient::LinearSampler::new(grad, grad_box, srgb)
            });
            let base = premul(color, o, srgb);
            let cacheable = quads.is_some() && !has_grad && self.paint.glyph_scratch.iter().all(|q| q.color == 0 && q.outline.is_none());
            let mut any_culled = false;
            let mut cull = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
            let mut bounds = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
            let inst_start = quads.map_or(0, |q| q.3);
            let drawn_colors = color_spans.map(|cspans| {
                if piece.is_whole() && n.elided.is_none() {
                    cspans
                } else {
                    piece_color_scratch.as_slice()
                }
            });
            let spans = drawn_spans.as_deref().unwrap_or_else(|| {
                if use_scratch { self.paint.piece_spans_scratch.as_slice() } else { spec.spans.as_slice() }
            });
            let span_color = |ink: u32| -> Option<Color> {
                let idx = (ink as usize).checked_sub(1)?;
                if let Some(cs) = drawn_colors {
                    cs.get(idx).map(|sp| sp.color)
                } else {
                    spans.get(idx).and_then(|sp| sp.color)
                }
            };
            for q in if lands { &[][..] } else { &self.paint.glyph_scratch[..] } {
                let [x0, y0] = if zoom == 1.0 && origin == r_origin { [q.rect[0], q.rect[1]] } else {
                    std::array::from_fn(|k| origin[k] + (q.rect[k] - r_origin[k]) * zoom)
                };
                let (x1, y1) = (x0 + q.rect[2] * zoom, y0 + q.rect[3] * zoom);
                let out = y0 > clip[3] || y1 < clip[1] || x0 > clip[2] || x1 < clip[0];
                self.paint.keep.cycles.glyph([x0, y0, x1, y1], !out);
                if cacheable {
                    let mut f = base;
                    if let Some(c) = span_color(q.ink) {
                        f = premul(c, o, srgb);
                    }
                    let mut g = blend::glyph(q, f, clip, fade);
                    g.params[3] = self.text.coverage_exponent(f);
                    let g = zoom_glyph(g, origin, r_origin, zoom);
                    cull = [cull[0].min(x1), cull[1].min(y1), cull[2].max(x0), cull[3].max(y0)];
                    bounds = [bounds[0].min(x0), bounds[1].min(y0), bounds[2].max(x1), bounds[3].max(y1)];
                    let (page, texels) = (q.atlas_page() as u16, (q.rect[2] * if q.lcd { 3.0 } else { 1.0 } * q.rect[3]) as u32);
                    match self.paint.pages_scratch.iter_mut().find(|p| p.0 == page) {
                        Some(p) => p.1 += texels,
                        None => self.paint.pages_scratch.push((page, texels)),
                    }
                    if out {
                        if !any_culled {
                            any_culled = true;
                            self.paint.quad_inst_scratch.clear();
                            self.paint.quad_inst_scratch.extend_from_slice(&self.instances[inst_start..]);
                        }
                        self.paint.quad_inst_scratch.push(g);
                    } else {
                        if any_culled { self.paint.quad_inst_scratch.push(g); }
                        self.instances.push(g);
                        *glyph_count += 1;
                    }
                    continue;
                }
                if out { continue; }
                let mut override_color: Option<[f32; 4]> = None;
                if let Some(c) = span_color(q.ink) {
                    override_color = Some(premul(c, o, srgb));
                }
                let reveal_a = if bytes {
                    let cbyte = piece.content(q.byte as usize);
                    if let Some((a, b, c)) = selected_ink && (a..b).contains(&cbyte) {
                        override_color = Some(c);
                    }
                    if has_hl_fg
                        && let Some(c) = spec.cold.highlights.iter().rev().find_map(|h| {
                            let (a, b) = n.elided.map_or((h.start as usize, h.end as usize), |e| e.mark(h.start as usize, h.end as usize, false));
                            (a..b).contains(&cbyte).then_some(h.fg).flatten()
                        })
                    {
                        override_color = Some(premul(c, o, srgb));
                    }
                    if !link_fx.is_empty() && let Some(c) = link_fx.glyph_color(cbyte as u32) {
                        override_color = Some(premul(c, o, srgb));
                    }
                    if let Some(fade_rev) = piece_reveal {
                        let a = fade_rev.alpha(cbyte as u32, self.scene.store().node_time(n.id));
                        if a <= 0.0 { continue; }
                        a
                    } else {
                        1.0
                    }
                } else {
                    1.0
                };
                if q.color == 0
                    && override_color.is_none()
                    && let Some(sampler) = &grad_sampler
                {
                    if let Some(inst) = gradient::emit_gradient_glyph(
                        q,
                        sampler,
                        o * reveal_a,
                        clip,
                        fade,
                        &self.text,
                        &mut self.paint.gradient_glyphs,
                        &mut self.images,
                    ) {
                        self.instances.push(zoom_glyph(inst, origin, r_origin, zoom));
                        *glyph_count += 1;
                    }
                    continue;
                }
                let mut f = override_color.unwrap_or(base);
                if reveal_a < 1.0 {
                    f = f.map(|v| v * reveal_a);
                }
                self.instances.extend(glyph_or_image(q, &self.text, &mut self.images, f, clip, fade)
                    .map(|g| zoom_glyph(g, origin, r_origin, zoom)));
                *glyph_count += 1;
            }
            if let Some(((node, piece_index), layout_id, (key, margin, lead, ltr_unindented, em, emit_key, missed_before), start)) = quads {
                if cacheable {
                    let max_em_px = if self.text.atlas.lcd { 128.0 } else { 384.0 };
                    let complete = self.text.atlas.page_count() < 8
                        && self.text.atlas.missed() == missed_before
                        && em * s * raster <= max_em_px
                        && self.text.emit_key() == emit_key;
                    let meta = quads::QuadMeta { key, origin, cull, bounds, margin, lead, ltr_unindented };
                    let src = if any_culled { &self.paint.quad_inst_scratch[..] } else { &self.instances[start..] };
                    self.paint.text_quads.insert(node, piece_index, layout_id, meta, complete, src, &self.paint.pages_scratch);
                } else {
                    self.paint.text_quads.remove(node, piece_index);
                }
            }
        }
    }
}

fn band_pen_lead(layout: &parley::Layout<crate::text::Ink>, (lo, hi): (usize, usize)) -> [f32; 2] {
    let (mut min_x, mut min_y) = (0.0f32, 0.0f32);
    for li in lo..hi {
        let Some(line) = layout.get(li) else { continue };
        for item in line.items() {
            let parley::PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            if crate::text::is_hidden_size(gr.run().font_size()) { continue; }
            let base = gr.baseline();
            min_y = min_y.min(base - 0.5);
            let mut rel = gr.offset();
            for g in gr.glyphs() {
                min_x = min_x.min(rel + g.x);
                min_y = min_y.min(base + g.y - 0.5);
                rel += g.advance;
            }
        }
    }
    [if min_x < 0.0 { -min_x + 1.0 / 256.0 } else { 0.0 }, (-min_y).max(0.0)]
}

/// Whether `uncopied` records any 3-byte UAX #9 isolate mark (`U+2066..=U+2069`) inserted into
/// `content` by [`TextSpec::apply_isolates`].
#[inline]
fn has_applied_isolate_marks(content: &str, uncopied: &[(u32, u32)]) -> bool {
    uncopied.iter().any(|&(a, b)| {
        b.saturating_sub(a) == 3
            && content
                .get(a as usize..b as usize)
                .is_some_and(|s| matches!(s, "\u{2066}" | "\u{2067}" | "\u{2068}" | "\u{2069}"))
    })
}

/// Whether `spec` has no pills, inline replacements, widgets, or synthetic display/bidi byte
/// mappings that could decouple a shaped paragraph's bytes from `spec.content_str()`.
#[inline]
fn has_plain_paragraph_bytes(spec: &TextSpec) -> bool {
    if spec.is_input_plain_content() || spec.case().is_some() {
        return false;
    }
    let Some(rare) = spec.cold.get().and_then(|c| c.rare.get()) else {
        return true;
    };
    rare.source.is_none()
        && rare.positioned.is_none()
        && rare.live.is_none()
        && rare.advance_in.is_none()
        && !rare.text_columns.is_active()
        && rare.pills.is_empty()
        && rare.inline_boxes.is_empty()
        && rare.inline_anchors.is_empty()
        && rare.trailing_last_line.is_none()
        && rare.line_widgets.is_empty()
        && rare.case_ranges.is_empty()
        && rare.concealed.is_empty()
        && rare.replacements.is_empty()
        && rare.isolates.is_empty()
        && rare.soft_breaks.is_empty()
        && !has_applied_isolate_marks(spec.content.as_str(), &rare.uncopied)
}

/// Whether `piece` is an independently shaped, non-empty identity-mapped paragraph whose source
/// bytes `[piece.start, piece.end)` lie strictly before `fade`'s first still-fading unit.
#[inline]
fn is_settled_reveal_piece(
    piece: &crate::text::Piece<'_>,
    content: &str,
    fade: crate::runtime::motion::reveal_phase::Fade<'_>,
) -> bool {
    piece.is_shaped_identity_paragraph()
        && piece.end <= content.len()
        && content.is_char_boundary(piece.start)
        && content.is_char_boundary(piece.end)
        && u32::try_from(piece.end)
            .ok()
            .is_some_and(|end| fade.first_fading_byte().is_some_and(|first| end <= first))
}

#[inline]
fn color_span_window(
    spans: &[crate::text::ColorSpan],
    a: usize,
    b: usize,
    disjoint: bool,
) -> &[crate::text::ColorSpan] {
    if !disjoint {
        return spans;
    }
    let first = spans.partition_point(|s| (s.end as usize) <= a);
    let rest = &spans[first..];
    let count = rest.partition_point(|s| (s.start as usize) < b);
    &rest[..count]
}

fn hash_piece_color_spans<H: std::hash::Hasher, C: std::hash::Hash>(
    piece: &crate::text::Piece<'_>,
    spans: &[crate::text::ColorSpan],
    disjoint: bool,
    h: &mut H,
    mut map_range: impl FnMut(u32, u32) -> (u32, u32),
    mut map_color: impl FnMut(Color) -> C,
) {
    use std::hash::Hash;
    if piece.is_whole() || spans.is_empty() {
        spans.len().hash(h);
        for sp in spans {
            let (start, end) = map_range(sp.start, sp.end);
            (start, end, Some(map_color(sp.color))).hash(h);
        }
        return;
    }
    let (a, b) = (piece.start, piece.end);
    let window = color_span_window(spans, a, b, disjoint);
    let count = window.iter().filter(|s| (s.start as usize) < b && a < s.end as usize).count();
    count.hash(h);
    if count == 0 {
        return;
    }
    for s in window {
        if (s.start as usize) < b && a < s.end as usize {
            let start = piece.shaped((s.start as usize).max(a)) as u32;
            let end = piece.shaped((s.end as usize).min(b)) as u32;
            let (start, end) = map_range(start, end);
            (start, end, Some(map_color(s.color))).hash(h);
        }
    }
}

fn slice_piece_color_spans<'a>(
    piece: &crate::text::Piece<'_>,
    spans: &'a [crate::text::ColorSpan],
    disjoint: bool,
    is_elided: bool,
    mut map_range: impl FnMut(u32, u32) -> (u32, u32),
    scratch: &'a mut Vec<crate::text::ColorSpan>,
) -> &'a [crate::text::ColorSpan] {
    if spans.is_empty() {
        scratch.clear();
        return &[];
    }
    if piece.is_whole() && !is_elided {
        return spans;
    }
    scratch.clear();
    if piece.is_whole() {
        scratch.extend(spans.iter().map(|sp| {
            let (start, end) = map_range(sp.start, sp.end);
            crate::text::ColorSpan::new(start, end, sp.color)
        }));
        return scratch.as_slice();
    }
    let (a, b) = (piece.start, piece.end);
    let window = color_span_window(spans, a, b, disjoint);
    for &s in window {
        if (s.start as usize) < b && a < s.end as usize {
            let start = piece.shaped((s.start as usize).max(a)) as u32;
            let end = piece.shaped((s.end as usize).min(b)) as u32;
            let (start, end) = map_range(start, end);
            scratch.push(crate::text::ColorSpan::new(start, end, s.color));
        }
    }
    scratch.as_slice()
}

#[cfg(test)]
mod reveal_tests;
