//! Rich text leaf painting: layout origin, block decorations, glyph emission and carets.

mod deco;
mod field;

use super::{icon::IconPaint, *};

/// Shared per-leaf geometry and paint state across text setup, field overlays, decorations and
/// glyph emission.
pub(super) struct TextLeaf {
    pub(super) i: usize,
    pub(super) text_start: usize,
    pub(super) s: f32,
    pub(super) srgb: bool,
    pub(super) now: f64,
    pub(super) r: [f32; 4],
    pub(super) o: f32,
    pub(super) color: Color,
    pub(super) tk: f32,
    pub(super) raster: f32,
    pub(super) scale_motion: ScaleMotion,
    pub(super) gliding: bool,
    pub(super) resting_image: bool,
    pub(super) place_masks: bool,
    pub(super) direct: bool,
    pub(super) ins: [f32; 4],
    pub(super) x0: f32,
    pub(super) x1: f32,
    pub(super) y0: f32,
    pub(super) y1: f32,
    pub(super) origin: [f32; 2],
    pub(super) rest_origin: [f32; 2],
    pub(super) glide: [f32; 2],
    pub(super) off: [f32; 2],
    pub(super) clip: [f32; 4],
    pub(super) fade: [f32; 4],
    pub(super) shown: [f32; 2],
    pub(super) shown_x: [f32; 2],
    pub(super) text_fades: bool,
    pub(super) input_caret: Option<[f32; 4]>,
    pub(super) caret: Option<[f32; 4]>,
    pub(super) selected_ink: Option<(usize, usize, [f32; 4])>,
    pub(super) rows: std::ops::Range<f32>,
    pub(super) inline_image_wake: Option<f64>,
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
            cover, scale_motion, rest, gliding, caret: input_caret, shown: outer_shown, shown_x: outer_shown_x, ..
        } = *b;
        let text_start = self.instances.len();
        let (node_id, color, tk, raster, zk, zr) = {
            let n = &self.tree.nodes[i];
            let color = text_tint(n, text_color, group, press_to, pressed);
            // A matched flight places its own text in its scaled content box. Its glyphs keep
            // their rest size so a label doesn't pop at the swap.
            let (zk, zr) = match cover {
                Some((k, c)) => (k, [r[0] + c[0] * s, r[1] + c[1] * s,
                    r[0] + (c[0] + n.local.w * k) * s, r[1] + (c[1] + n.local.h * k) * s]),
                None => (sc, r),
            };
            // Everywhere else text scales with its box (`El::scale`, `live_scale`,
            // `press_scale`, transitions): `tk` about the text's origin. It rasterizes at
            // `raster` and draws filtered by the rest, `tk / raster`.
            let tk = if cover.is_some() { 1.0 } else { sc };
            let raster = if cover.is_some() { 1.0 } else { scale_motion.raster(sc, rest) };
            (n.id, color, tk, raster, zk, zr)
        };
        if cover.is_none() && scale_motion == ScaleMotion::Live {
            self.paint.scale_frame = Some(AnotherFrame);
        }
        // Text whose scale moves draws from its outlines, magnified to `tk`: crisp all the way,
        // and the same outline on the frame it lands as the atlas mask it rests as.
        let place_masks = self.text.begin_text(node_id.0, cover.is_none() && scale_motion != ScaleMotion::Still)
            .into_iter().any(|e| e == crate::text::outline::PathEffect::PlaceMasks);
        // The frame it lands draws outlines while its masks are placed; one more frame draws
        // the masks, so text never rests on its landing frame.
        if place_masks {
            self.paint.scale_frame = Some(AnotherFrame);
        }
        let direct = self.text.emit() == crate::text::outline::Emit::Outline;
        let (ins, x0, x1, y0, y1, mut origin, glide, off) = {
            let n = &self.tree.nodes[i];
            let (Some(spec), Some(laid)) = (&n.text, &n.text_layout) else {
                self.text.set_emit(crate::text::outline::Emit::Atlas);
                return None;
            };
            let flow = laid.view();
            let ins = n.inset.map(|v| v * zk * s);
            // Text lays out from its box's place moved by how far its exact resting box sits from its
            // snapped one (inside its paint containment), as Blink paints a text fragment from its
            // exact place: its glyphs then round as Skia rounds them (the baseline half up, pens to
            // a quarter pixel) where Chromium has them, rather than from a box already snapped. A
            // gliding box carries its rest's offset, so the frame a glide ends or
            // a flight lands places glyphs exactly as the resting frame after it. A field keeps its
            // snapped box, which its caret and selection share.
            let zr = if cover.is_none() && (sc - 1.0).abs() <= 1e-5 && n.input.is_none() {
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
            // A gliding box's glyphs and decorations lay out from its nearest whole pixel (plus its rest's
            // fraction, above) and move the rest. Within a 64th of a pixel they don't move, but still lay
            // out from that pixel, as at rest.
            let (glide, off) = if gliding && cover.is_none() && scale_motion == ScaleMotion::Still {
                ([pixel_snap::text_glide(r[0]), pixel_snap::text_glide(r[1])], [r[0] - r[0].round(), r[1] - r[1].round()])
            } else {
                ([0.0; 2], [0.0; 2])
            };
            (ins, x0, x1, y0, y1, origin, glide, off)
        };
        let (mut clip, mut shown, mut shown_x, mut text_fades) = (outer_clip, outer_shown, outer_shown_x, false);
        let single_scroll = {
            let n = &self.tree.nodes[i];
            if let (Some(spec), Some(laid), Some(inp)) = (&n.text, &n.text_layout, n.input.as_ref().filter(|inp| inp.single_line))
                && let Some(layout) = laid.single()
            {
                let scroll = single_line_scroll(&mut self.edit.input_scroll, &n.path, inp, &spec.content, layout, s, (x1 - x0) / tk.max(1e-4)) * tk;
                Some((scroll, layout.full_width() * tk > x1 - x0))
            } else {
                None
            }
        };
        if let Some((scroll, overflows)) = single_scroll {
            origin[0] -= scroll;
            if overflows {
                clip = [clip[0].max(x0), clip[1], clip[2].min(x1), clip[3]];
                if clip[2] <= clip[0] || clip[3] <= clip[1] {
                    self.text.set_emit(crate::text::outline::Emit::Atlas);
                    return None;
                }
            }
        } else if let Some(tc) = self.truncate_clip(i, (r, r_exact), sc, clip) {
            if tc[2] <= tc[0] || tc[3] <= tc[1] {
                self.text.set_emit(crate::text::outline::Emit::Atlas);
                return None;
            }
            clip = tc;
            shown_x = [shown_x[0].max(tc[0]), shown_x[1].min(tc[2])];
        } else if let Some((tc, _, overflows)) = self.text_clip(i, (r, r_exact), sc, clip) {
            if tc[2] <= tc[0] || tc[3] <= tc[1] {
                self.text.set_emit(crate::text::outline::Emit::Atlas);
                return None;
            }
            clip = tc;
            shown = [shown[0].max(tc[1]), shown[1].min(tc[3])];
            shown_x = [shown_x[0].max(tc[0]), shown_x[1].min(tc[2])];
            text_fades = self.tree.nodes[i].text.as_ref().is_some_and(|sp| sp.truncate_fade) && overflows;
        }
        let rest_origin = [origin[0] - off[0], origin[1] - off[1]];
        if let (Some(spec), Some(laid)) = (&self.tree.nodes[i].text, &self.tree.nodes[i].text_layout) {
            let flow = laid.view();
            // Paragraph block backgrounds, quote bars and list markers; line fills.
            let blocks = spec.cold.blocks.iter().any(|&b| b != crate::edit::Block::Paragraph);
            let line_fills = !spec.cold.line_fills.is_empty();
            if blocks || line_fills {
                let text_paint = TextPaint {
                    spec, layout: flow, origin: rest_origin, x: (x0 - glide[0], x1 - glide[0]), s, tk, raster,
                    scale_motion, glide, color, o, srgb, clip, fade,
                };
                if blocks {
                    emit_block_decorations(&mut self.instances, &mut self.text, &mut self.images, &mut self.paint.glyph_scratch, &text_paint);
                }
                if line_fills {
                    let drawn = self.tree.nodes[i].elided.map(|e| e.line_fills(&spec.cold.line_fills));
                    emit_line_fills(&mut self.instances, drawn.as_deref().unwrap_or(&spec.cold.line_fills), &text_paint);
                }
            }
        }
        let resting_image = snaps && cover.is_none() && scale_motion == ScaleMotion::Still && !gliding && (tk - 1.0).abs() < 1e-5;
        let mut leaf = TextLeaf {
            i, text_start, s, srgb, now, r, o, color, tk, raster, scale_motion, gliding, resting_image, place_masks, direct,
            ins, x0, x1, y0, y1, origin, rest_origin, glide, off, clip, fade, shown, shown_x, text_fades,
            input_caret, caret: None, selected_ink: None, rows: 0.0..0.0, inline_image_wake: None,
        };
        let mut extra_carets: Vec<[f32; 4]> = Vec::new();
        self.paint_text_field(&mut leaf, &mut extra_carets);
        {
            let n = &self.tree.nodes[i];
            let (Some(spec), Some(laid)) = (&n.text, &n.text_layout) else {
                self.text.set_emit(crate::text::outline::Emit::Atlas);
                return None;
            };
            // Each paragraph a by-paragraph field or by-line block shows (or its one layout), in
            // the rows the clip shows with two ems either side for ink past the line box.
            leaf.rows = crate::runtime::text_fill::visible_text_rows(spec, rest_origin[1], shown, tk, raster, s);
            if let crate::text::TextLayout::Paragraphs(p) = laid && p.waiting() {
                self.paint.text_rows.insert(n.id, (leaf.rows.start, leaf.rows.end));
            }
        }
        self.paint_text_decorations(&mut leaf, &link_fx);
        self.paint_selectable_text(&mut leaf, sel_ranges, mark_ranges);
        self.paint_text_glyphs(&leaf, &link_fx, glyph_count);
        self.paint_text_carets(&leaf, extra_carets);
        if let Some(at) = leaf.inline_image_wake {
            self.wake_clock(now).arm_image_wake(&mut self.paint, &mut self.motion, at);
        }
        self.text.set_emit(crate::text::outline::Emit::Atlas);
        Some(text_start)
    }

    fn paint_text_glyphs(&mut self, leaf: &TextLeaf, link_fx: &links::LinkFx, glyph_count: &mut usize) {
        let &TextLeaf {
            i, s, srgb, o, color, tk, raster, scale_motion, place_masks, direct, rest_origin, glide, clip, fade, shown, selected_ink, ..
        } = leaf;
        let n = &self.tree.nodes[i];
        let (Some(spec), Some(laid)) = (&n.text, &n.text_layout) else { return };
        let flow = laid.view();
        let reveal = if spec.cold.advance_in.is_none() { self.motion.reveal_fade(n.id) } else { None };
        for piece in flow.pieces_in(leaf.rows.start, leaf.rows.end) {
            let layout = piece.layout;
            let spans_here = piece.spans(&spec.spans);
            let drawn_spans = n.elided.map(|e| e.spans(&spans_here));
            let spans = drawn_spans.as_deref().unwrap_or(&spans_here);
            self.paint.glyph_scratch.clear();
            self.text.set_glyph_inks(color, spans);
            let origin = [rest_origin[0], rest_origin[1] + piece.y * tk];
            self.text.set_glide(glide);
            let r_origin = if scale_motion == ScaleMotion::Still { origin } else { [0.0, 0.0] };
            let has_hl_fg = spec.cold.highlights.iter().any(|h| h.fg.is_some());
            // A cell of a longer run draws its slice of the run's glyphs, shaped in context, at the
            // same raster factor as a paragraph: under a zoom its masks are made at the zoomed size
            // rather than magnified, and the frame it comes to rest places them.
            // A still text whose quads this frame would draw as the last one did copies them,
            // as `El::grid` rows do: `quads` is the entry to record them under otherwise.
            let mut copied = false;
            let mut quads = None;
            let mut pages: Option<Vec<(u16, u32)>> = None;
            let zoom = if let (Some(r), Some((_, at))) = (&n.run_layout, &spec.cold.advance_in)
                && let Some(x) = r.x(*at)
            {
                let cell = [r_origin[0] - x * raster, r_origin[1]];
                self.text.glyphs_in_scaled(r, *at, cell, raster, &mut self.paint.glyph_scratch);
                if place_masks {
                    let mut masks = Vec::new();
                    self.text.set_emit(crate::text::outline::Emit::Atlas);
                    self.text.glyphs_in_scaled(r, *at, cell, raster, &mut masks);
                    self.text.set_emit(crate::text::outline::Emit::Outline);
                }
                tk / raster
            } else {
                // Only the lines the clip shows, with two ems either side for ink past
                // the line box; the per-glyph test below still decides what draws.
                let band = if tk > 1e-4 {
                    let em = spec.spans.iter().filter_map(|sp| sp.size).fold(spec.style.size.max(spec.style.line_px()), f32::max);
                    let pad = 2.0 * em * s + 2.0 / raster.max(1e-4);
                    (shown[0] - origin[1]) / tk - pad..(shown[1] - origin[1]) / tk + pad
                } else {
                    f32::NEG_INFINITY..f32::INFINITY
                };
                let bytes = reveal.is_some() || !link_fx.is_empty() || has_hl_fg || selected_ink.is_some();
                // A secret's glyphs aren't kept past the frame that draws them.
                let secret = spec.redacted || n.input.as_ref().is_some_and(|inp| inp.edit.is_secure());
                if secret {
                    self.paint.text_quads.remove(n.id, piece.index);
                }
                let shared = piece.shared.or(laid.single());
                let still = scale_motion == ScaleMotion::Still && glide == [0.0; 2] && !bytes && !place_masks
                    && !self.motion.flights().iter().any(|f| f.lands(&n.path, n.key.as_deref()));
                let tabular = n.cold.get().and_then(|c| c.tabular_layout.as_deref());
                // A layout whose stamp the id table dropped draws from its glyphs, uncopied.
                if let Some(l) = shared.filter(|_| still && !direct && !secret)
                    && let Some(layout_id) = self.text.layout_id(l)
                {
                    use std::hash::{Hash, Hasher};
                    let mut h = rune_motion::Fx::default();
                    (origin.map(f32::to_bits), clip.map(f32::to_bits), fade.map(f32::to_bits), shown.map(f32::to_bits), [tk, raster, s].map(f32::to_bits)).hash(&mut h);
                    (premul(color, o, srgb).map(f32::to_bits), srgb, self.text.emit_key()).hash(&mut h);
                    tabular.map_or(0u64, crate::text::TabularGlyphs::value_id).hash(&mut h);
                    spans.len().hash(&mut h);
                    for sp in spans.iter() {
                        (sp.start, sp.end, sp.color.map(|c| premul(c, o, srgb).map(f32::to_bits))).hash(&mut h);
                    }
                    let key = h.finish();
                    match self.paint.text_quads.get(n.id, piece.index, layout_id, key) {
                        Some(d) => {
                            self.instances.extend_from_slice(&d.instances);
                            d.pages.iter().for_each(|&(page, texels)| self.text.touch_quad(page, texels));
                            *glyph_count += d.glyphs;
                            copied = true;
                            #[cfg(test)]
                            {
                                self.paint.quads_copied += 1;
                            }
                        }
                        None => {
                            quads = Some(((n.id, piece.index), layout_id, key, self.instances.len(), *glyph_count));
                            pages = Some(Vec::new());
                        }
                    }
                }
                if !copied {
                    if let Some(tab) = tabular {
                        self.text.glyphs_for_tabular(tab, r_origin, raster, bytes, band.clone(), &mut self.paint.glyph_scratch);
                    } else {
                        match shared.filter(|_| !direct && !secret) {
                            Some(l) => self.text.glyphs_in_band_cached(l, r_origin, raster, bytes, band.clone(), &mut self.paint.glyph_scratch),
                            None => self.text.glyphs_in_band(layout, r_origin, raster, bytes, band.clone(), &mut self.paint.glyph_scratch),
                        }
                    }
                }
                if place_masks && !secret {
                    if let Some(tab) = tabular {
                        let mut masks = Vec::new();
                        self.text.set_emit(crate::text::outline::Emit::Atlas);
                        self.text.glyphs_for_tabular(tab, r_origin, raster, bytes, band, &mut masks);
                        self.text.set_emit(crate::text::outline::Emit::Outline);
                    } else if let Some(layout) = shared {
                        // Landing: the masks the next frame draws, placed now and not drawn.
                        let mut masks = Vec::new();
                        self.text.set_emit(crate::text::outline::Emit::Atlas);
                        self.text.glyphs_in_band_cached(layout, r_origin, raster, bytes, band, &mut masks);
                        self.text.set_emit(crate::text::outline::Emit::Outline);
                    }
                }
                tk / raster
            };
            self.text.set_glide([0.0; 2]);
            let base = premul(color, o, srgb);
            let lands = self.motion.flights().iter().any(|f| f.lands(&n.path, n.key.as_deref()));
            for q in if lands { &[][..] } else { &self.paint.glyph_scratch[..] } {
                let [x0, y0] = if zoom == 1.0 && origin == r_origin { [q.rect[0], q.rect[1]] } else {
                    std::array::from_fn(|k| origin[k] + (q.rect[k] - r_origin[k]) * zoom)
                };
                let (x1, y1) = (x0 + q.rect[2] * zoom, y0 + q.rect[3] * zoom);
                // Wholly outside the clip, a glyph draws nothing: a long line in an
                // `El::scroll_x` skips the glyphs scrolled out of sight.
                let out = y0 > clip[3] || y1 < clip[1] || x0 > clip[2] || x1 < clip[0];
                self.paint.keep.cycles.glyph([x0, y0, x1, y1], !out);
                if out { continue; }
                let mut f = base;
                if q.ink > 0
                    && let Some(c) = spans.get(q.ink as usize - 1).and_then(|sp| sp.color)
                {
                    f = premul(c, o, srgb);
                }
                let cbyte = piece.content(q.byte as usize);
                if let Some((a, b, c)) = selected_ink
                    && (a..b).contains(&cbyte)
                {
                    f = c;
                }
                if has_hl_fg
                    && let Some(c) = spec.cold.highlights.iter().rev().find_map(|h| {
                        let (a, b) = n.elided.map_or((h.start as usize, h.end as usize), |e| e.mark(h.start as usize, h.end as usize, false));
                        (a..b).contains(&cbyte).then_some(h.fg).flatten()
                    })
                {
                    f = premul(c, o, srgb);
                }
                if !link_fx.is_empty() && let Some(c) = link_fx.glyph_color(cbyte as u32) {
                    f = premul(c, o, srgb);
                }
                if let Some(fade_rev) = reveal {
                    let a = fade_rev.alpha(cbyte as u32, self.scene.store().node_time(n.id));
                    if a <= 0.0 { continue; }
                    f = f.map(|v| v * a);
                }
                self.instances.extend(glyph_or_image(q, &self.text, &mut self.images, f, clip, fade)
                    .map(|g| zoom_glyph(g, origin, r_origin, zoom)));
                *glyph_count += 1;
                // A colour or outline glyph draws per frame, from another atlas or a record.
                if q.color != 0 || q.outline.is_some() {
                    pages = None;
                } else if let Some(pages) = pages.as_mut() {
                    let (page, texels) = (q.atlas_page() as u16, (q.rect[2] * if q.lcd { 3.0 } else { 1.0 } * q.rect[3]) as u32);
                    match pages.iter_mut().find(|p| p.0 == page) {
                        Some(p) => p.1 += texels,
                        None => pages.push((page, texels)),
                    }
                }
            }
            if let (Some(((node, piece_index), layout_id, key, start, glyphs)), Some(pages)) = (quads, pages) {
                let d = crate::el::grid::DrawnRow { key, instances: self.instances[start..].to_vec(), pages, glyphs: *glyph_count - glyphs };
                self.paint.text_quads.insert(node, piece_index, layout_id, d);
            }
        }
    }
}
