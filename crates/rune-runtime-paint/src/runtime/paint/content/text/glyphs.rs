//! Glyph emission and quad reuse for the visible pieces of a text leaf.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;
use crate::runtime::paint::content::clip::band_line_range;

/// Maximum visual lines eligible for whole-piece `TextQuads` caching so scrolling a partially
/// clipped block keeps a stable cache key as `vis_lines` shifts line by line.
const WHOLE_PIECE_MAX_LINES: usize = 64;
/// Maximum UTF-8 bytes eligible for whole-piece `TextQuads` caching so 64 very wide lines do not
/// flood the glyph atlas on initial entry.
const WHOLE_PIECE_MAX_BYTES: usize = 4096;
/// Minimum non-hidden glyphs in `emit_lines` before horizontally overflowing lines cull offscreen
/// glyphs before `push_glyph` and cache a clip-windowed `TextQuads` entry.
const HORIZONTAL_CULL_MIN_GLYPHS: usize = 4096;

impl PaintContentTextGlyphsCoreExt for RuntimeCore {
    fn paint_text_glyphs(&mut self, leaf: &TextLeaf, link_fx: &links::LinkFx, mut opening: Option<&mut Opening>, glyph_count: &mut usize) {
        let &TextLeaf {
            i, s, srgb, o, color, tk, raster, scale_motion, place_masks, direct, rest_origin, glide, clip, fade, shown, shown_x, selected_ink, ..
        } = leaf;
        let cur_sid = self.paint.spatial.cur_sid();
        let spatial_open = self.paint.spatial.has_open();
        let cycles_open = self.paint.keep.or_init().cycles.open.is_some();
        let can_pretag = cur_sid != 0
            && !cycles_open
            && !self.paint.spatial.needs_retry
            && !self.paint.is_capturing_retained()
            && opening.is_none();
        let base_cull = glyph_cull_clip(clip, shown, shown_x, spatial_open, cycles_open);
        let base_cull_empty = spatial_open
            && !cycles_open
            && (base_cull[2] <= base_cull[0] || base_cull[3] <= base_cull[1]);
        if base_cull_empty && opening.is_none() {
            return;
        }
        let n = self.tree.node(i);
        let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout()) else { return };
        let text_str = spec.display_str(n.input.as_deref());
        let flow = laid.view();
        let wrap = self.motion.wrap_glides.get(&n.id);
        // Only a streaming growth edge uncovers whole lines. A nearer scroll
        // viewport clips normally, even when it contains a growing table.
        let ink_bottom = wrap.map_or(leaf.y1, |g| leaf.y0 + g.ink_size()[1] * s * tk);
        let growing = clip[3] < ink_bottom && n.vis.glide_wrap && n.glide_layout().is_some()
            && n.parent().is_some_and(|p| {
                let Some(edge) = self.paint.inh_cold_of(&self.paint.inh_scratch[p]).growth_bottom else { return false };
                // The card mask allows one extra pixel for its border. Include
                // the half-pixel tolerance used to clamp the presented edge.
                let clips_at = |bottom: f32| (bottom - clip[3]).abs() <= 1.5;
                if clips_at(edge) { return true; }
                let mut parent = Some(p);
                while let Some(j) = parent {
                    let a = self.tree.node(j);
                    if a.vis.growth_card.is_some() {
                        // The outer stream may already be growing past this card.
                        // Its own presented bottom includes the scale and inset.
                        let [_, y, _, h] = self.paint.drawn[j];
                        if clips_at((y + h) * s) { return true; }
                    }
                    parent = a.parent();
                }
                false
            });
        let reveal = if spec.cold.advance_in.is_none() { self.motion.reveal_fade(n.id) } else { None };
        let has_fx = spec.has_glyph_effects();
        // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
        let text_grad = if cfg!(feature = "hot") || crate::el::used::text_gradient_used() {
            spec.cold.get().and_then(|c| c.text_gradient.as_deref()).filter(|g| !g.is_empty())
        } else {
            None
        };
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
        let kind_param = if can_pretag {
            rune_paint::pack_kind_spatial(rune_paint::Kind::Glyph, cur_sid)
        } else {
            rune_paint::KIND_GLYPH
        };
        let pretag_start = self.instances.len();
        let mut all_pretagged = can_pretag;
        let color_spans = spec.spans.as_color_spans();
        let color_spans_disjoint = spec.spans.proof().is_sorted_disjoint();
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
            let (band_lo, band_hi) = if wrap.is_some() {
                (0, layout.len())
            } else {
                band_line_range(layout, &band)
            };
            let vis_lines = band_lo.max(piece_lines.start)..band_hi.min(piece_lines.end);
            if vis_lines.is_empty() && n.run_layout.is_none() && tabular.is_none() {
                continue;
            }
            let piece_reveal = if settled_reveal_fade.is_some_and(|fade_rev| {
                is_settled_reveal_piece(&piece, text_str, fade_rev)
            }) {
                None
            } else {
                reveal
            };
            let bytes = growing || opening.is_some() || wrap.is_some() || piece_reveal.is_some() || !link_fx.is_empty() || has_hl_fg || selected_ink.is_some();
            let run_advance = match (n.run_layout.as_deref(), &spec.cold.advance_in) {
                (Some(r), Some((_, at))) => r.x(*at).map(|x| (r, *at, x)),
                _ => None,
            };
            let shared = piece.shared.or(laid.single());
            let glide_key = if glide[0].to_bits() == 0 && glide[1].to_bits() == 0 {
                Some(quads::GlideKey::REST)
            } else if !direct {
                quads::quantize_glide(glide)
            } else {
                None
            };
            let cache_eligible = scale_motion == ScaleMotion::Still
                && glide_key.is_some()
                && !bytes
                && !place_masks
                && !has_fx
                && !has_grad
                && !lands;
            let max_em_px = if self.text.atlas.lcd { 128.0 } else { 384.0 };
            let layout_id = if run_advance.is_none() {
                shared
                    .filter(|_| cache_eligible && !direct && !secret)
                    .and_then(|l| self.text.layout_id(l))
            } else {
                None
            };
            let piece_bytes = if piece.end == usize::MAX {
                text_str.len()
            } else {
                piece.end.saturating_sub(piece.start)
            };
            let whole_piece = layout_id
                .is_some_and(|id| !self.paint.text_quads.or_init().is_whole_uncacheable(id))
                && self.paint.text_quads.or_init().is_enabled()
                && tabular.is_none()
                && self.paint.keep.or_init().cycles.open.is_none()
                && em * s * raster <= max_em_px
                && shown[0] <= clip[1]
                && shown[1] >= clip[3]
                && piece_lines.len() <= WHOLE_PIECE_MAX_LINES
                && piece_bytes <= WHOLE_PIECE_MAX_BYTES;
            let emit_lines = if whole_piece { piece_lines } else { vis_lines };
            let mut quads = None;
            if let (Some(layout_id), Some(glide_key)) = (layout_id, glide_key) {
                use std::hash::{Hash, Hasher};
                // Relies on every `set_glide` caller resetting glide to `[0.0; 2]` on exit;
                // quantized atlas glides key by `glide_key.phase` and track `glide_key.carry`.
                let emit_key = self.text.emit_key_alpha_atlas();
                let page_stamp = (
                    self.text.atlas.clock(),
                    self.text.atlas.resets(),
                    self.text.atlas.page_count(),
                    self.text.atlas.page_epoch(0),
                );
                if self.paint.cached_page_gens_stamp != page_stamp {
                    self.paint.cached_page_gens = self.text.atlas.page_gens();
                    self.paint.cached_page_gens_stamp = page_stamp;
                }
                let missed_before = self.text.atlas.missed();
                let band_key = (emit_lines.start, emit_lines.end);
                let mut h = rune_motion::Fx::default();
                (band_key, glide_key.phase, [tk, raster, s].map(f32::to_bits)).hash(&mut h);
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
                let (text_quads, keep, pages_scratch, page_gens_ref) = (
                    paint.text_quads.or_insert(),
                    paint.keep.or_insert(),
                    &mut paint.pages_scratch,
                    &paint.cached_page_gens,
                );
                let try_fallback = match text_quads.get_primary_glided_with_pages(
                        n.id, piece.index, glide_key, layout_id, key, origin, base_cull, tk, raster, page_gens_ref, cycles_open,
                ) {
                    Ok(Some(d)) => {
                        *glyph_count += d.emit_into_culled(instances, &mut keep.cycles, clip, base_cull, packed_fade, kind_param);
                        d.pages.iter().for_each(|&(page, texels)| text_sys.touch_quad(page, texels));
                        #[cfg(any(test, feature = "test-helpers"))]
                        {
                            paint.quads_copied += 1;
                        }
                        continue;
                    }
                    Ok(None) => false,
                    Err(()) => true,
                };
                if try_fallback
                    && let Some(d) = text_quads.get_fallback_glided_with_pages(
                        n.id, piece.index, glide_key, layout_id, key, origin, base_cull, tk, raster, page_gens_ref, cycles_open,
                    )
                {
                    *glyph_count += d.emit_into_culled(instances, &mut keep.cycles, clip, base_cull, packed_fade, kind_param);
                    d.pages.iter().for_each(|&(page, texels)| text_sys.touch_quad(page, texels));
                    #[cfg(any(test, feature = "test-helpers"))]
                    {
                        paint.quads_copied += 1;
                    }
                    continue;
                }
                let page_gens_before = *page_gens_ref;
                let margin = (2.0 * em * s + 5.0).max(16.0);
                let ltr_unindented = spec.cold.text_indent >= 0.0
                    && !spec.cold.has_negative_line_layout()
                    && !layout.is_rtl()
                    && crate::runtime::commit::text_layout::line_alignment(spec) == crate::text::Alignment::Start;
                quads = Some(((n.id, piece.index, glide_key), layout_id, (key, band_key, margin, ltr_unindented, em, emit_key, page_gens_before, missed_before), instances.len()));
                pages_scratch.clear();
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
                let cap_before = self.paint.text_quads.or_init().piece_color_scratch_cap();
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
                    self.paint.text_quads.or_insert().piece_color_scratch_mut(),
                );
                self.text.set_glyph_color_inks(color, drawn);
                self.paint.text_quads.or_insert().note_piece_color_scratch_cap(cap_before);
            } else {
                let spans = drawn_spans.as_deref().unwrap_or_else(|| {
                    if use_scratch { self.paint.piece_spans_scratch.as_slice() } else { spec.spans.as_slice() }
                });
                self.text.set_glyph_inks(color, spans);
            }
            let zoom_est = if raster > 1e-4 { tk / raster } else { 0.0 };
            let x_cull_band = if !whole_piece
                && !growing
                && opening.is_none()
                && wrap.is_none()
                && !cycles_open
                && tabular.is_none()
                && run_advance.is_none()
                && zoom_est > 1e-4
                && base_cull[0].is_finite()
                && base_cull[2].is_finite()
                && base_cull[0] < base_cull[2]
            {
                let x_pad_screen = (4.0 * em * s * tk + fx_bleed_px * tk + glide[0].abs() * zoom_est + 32.0).max(128.0);
                let (x_lo, x_hi) = (base_cull[0] - x_pad_screen, base_cull[2] + x_pad_screen);
                let overflows_x = (emit_lines.start..emit_lines.end.min(layout.len())).any(|li| {
                    layout.get(li).is_some_and(|line| {
                        let m = line.metrics();
                        let a = origin[0] + m.offset * tk;
                        let b = origin[0] + (m.offset + m.advance) * tk;
                        a.min(b) < x_lo || a.max(b) > x_hi
                    })
                });
                if overflows_x && crate::text::band_glyphs_exceed(layout, emit_lines.clone(), HORIZONTAL_CULL_MIN_GLYPHS) {
                    let (rx_lo, rx_hi) = if zoom_est == 1.0 && origin == r_origin {
                        (base_cull[0], base_cull[2])
                    } else {
                        (
                            r_origin[0] + (base_cull[0] - origin[0]) / zoom_est,
                            r_origin[0] + (base_cull[2] - origin[0]) / zoom_est,
                        )
                    };
                    Some(rx_lo.min(rx_hi)..rx_lo.max(rx_hi))
                } else {
                    None
                }
            } else {
                None
            };
            self.paint.glyph_scratch.clear();
            self.text.set_glide(glide);
            if has_grad && let Some(text_quads) = self.paint.text_quads.get_mut() {
                text_quads.remove(n.id, piece.index);
            }
            if has_fx {
                if let Some(text_quads) = self.paint.text_quads.get_mut() {
                    text_quads.remove(n.id, piece.index);
                }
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
                        lines: emit_lines.clone(),
                        x_band: x_cull_band.clone(),
                        reveal: piece_reveal,
                    };
                    all_pretagged = false;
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
                    let saved = self.paint.glyph_scratch.len();
                    self.text.set_emit(crate::text::outline::Emit::Atlas);
                    self.text.glyphs_in_scaled(r, at, cell, raster, &mut self.paint.glyph_scratch);
                    self.paint.glyph_scratch.truncate(saved);
                    self.text.set_emit(crate::text::outline::Emit::Outline);
                }
                tk / raster
            } else {
                if secret && let Some(text_quads) = self.paint.text_quads.get_mut() {
                    text_quads.remove(n.id, piece.index);
                }
                if let Some(tab) = tabular {
                    self.text.glyphs_for_tabular(tab, r_origin, raster, bytes, band.clone(), &mut self.paint.glyph_scratch);
                } else if wrap.is_some() || opening.as_ref().is_some_and(|o| o.gain[0] != 0.0 || layout.is_rtl()) {
                    // Resolve one pen before choosing either an outline or a mask.
                    // Even a run of outlines can fall back to the atlas mid-word.
                    self.text.glyphs_in_lines_with_offsets(layout, emit_lines.clone(), r_origin, raster, true,
                        &mut self.paint.glyph_scratch, Some(&|line, byte| {
                            let [x, y] = wrap.map_or([0.0; 2], |w| w.offset(byte as usize));
                            [x + opening.as_ref().map_or(0.0, |o| o.shift(line, layout.is_rtl())), y]
                        }));
                } else if let Some(xb) = x_cull_band.clone() {
                    self.text.glyphs_in_lines_in_x(layout, emit_lines.clone(), r_origin, raster, bytes, xb, &mut self.paint.glyph_scratch);
                } else {
                    match shared.filter(|_| !direct && !secret) {
                        Some(l) => self.text.glyphs_in_lines_cached(l, emit_lines.clone(), r_origin, raster, bytes, &mut self.paint.glyph_scratch),
                        None => self.text.glyphs_in_lines(layout, emit_lines.clone(), r_origin, raster, bytes, &mut self.paint.glyph_scratch),
                    }
                }
                if place_masks && !secret {
                    if let Some(tab) = tabular {
                        let saved = self.paint.glyph_scratch.len();
                        self.text.set_emit(crate::text::outline::Emit::Atlas);
                        self.text.glyphs_for_tabular(tab, r_origin, raster, bytes, band, &mut self.paint.glyph_scratch);
                        self.paint.glyph_scratch.truncate(saved);
                        self.text.set_emit(crate::text::outline::Emit::Outline);
                    } else if let Some(shared_layout) = shared {
                        let saved = self.paint.glyph_scratch.len();
                        self.text.set_emit(crate::text::outline::Emit::Atlas);
                        if let Some(xb) = x_cull_band.clone() {
                            self.text.glyphs_in_lines_in_x(shared_layout, emit_lines, r_origin, raster, bytes, xb, &mut self.paint.glyph_scratch);
                        } else {
                            self.text.glyphs_in_lines_cached(shared_layout, emit_lines, r_origin, raster, bytes, &mut self.paint.glyph_scratch);
                        }
                        self.paint.glyph_scratch.truncate(saved);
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
            let all_alpha_atlas = !has_grad
                && self.paint.glyph_scratch.iter().all(|q| q.color == 0 && q.outline.is_none());
            let cacheable = quads.is_some()
                && all_alpha_atlas
                && self.paint.text_quads.or_init().can_admit_instances(self.paint.glyph_scratch.len());
            let mut any_culled = false;
            let mut cull = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
            let mut bounds = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
            let inst_start = quads.map_or(0, |q| q.3);
            let drawn_colors = color_spans.map(|cspans| {
                if piece.is_whole() && n.elided.is_none() {
                    cspans
                } else {
                    self.paint.text_quads.or_init().piece_color_scratch()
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
            let plain_alpha_glyphs = !lands && all_alpha_atlas;
            let counter_cull = if plain_alpha_glyphs {
                self.paint
                    .keep.or_init()
                    .cycles
                    .open_counter_outer_clip(self.paint.glyph_scratch.len())
                    .map(|outer| [outer[0], clip[1], outer[2], clip[3]])
            } else {
                None
            };
            let cull_clip = counter_cull.unwrap_or(base_cull);
            let outer_culled = counter_cull.is_some();
            let base_exp = if !lands && !self.paint.glyph_scratch.is_empty() { self.text.coverage_exponent(base) } else { 1.0 };
            let mut cached_ink: (u32, Option<[f32; 4]>, f32) = (0, None, base_exp);
            let glyphs = if lands { &[][..] } else { &self.paint.glyph_scratch[..] };
            let mut lines = layout.lines().enumerate();
            let (mut line_end, mut next, mut clearance) = (0, 0, 1.0);
            let (mut line_index, mut shift, mut prev_right) = (0, 0.0, f32::NEG_INFINITY);
            for index in 0..glyphs.len() {
                if (growing || opening.is_some()) && index == next {
                    // One fade per moving line fragment, including its deepest
                    // descender. Never reveal individual letters at different times.
                    let byte = glyphs[index].byte;
                    while line_end <= byte as usize {
                        let Some((li, line)) = lines.next() else { line_end = usize::MAX; break; };
                        line_end = line.text_range().end;
                        if let Some(open) = &opening {
                            line_index = (li + flow.piece_line_offset(&piece)) as u32;
                            shift = open.shift(&line, layout.is_rtl());
                            prev_right = f32::NEG_INFINITY;
                        }
                    }
                    let dy = |at: u32| wrap.map_or(0.0, |w| w.offset(at as usize)[1]);
                    let (mut left, mut right, mut bottom) = (f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
                    let mut prev = byte;
                    for g in &glyphs[index..] {
                        if g.byte as usize >= line_end || dy(g.byte) != dy(byte) { break; }
                        if opening.is_some() {
                            // Masks omit spaces. Check between adjacent cluster
                            // starts in either reading direction so an appended
                            // word cannot hide an already visible prefix.
                            let a = piece.content(prev.min(g.byte) as usize);
                            let b = piece.content(prev.max(g.byte) as usize);
                            if wrap.is_some_and(|w| w.separates(prev, g.byte))
                                || text_str.get(a..b).is_some_and(|s| s.contains(opening::breakable_space)) { break; }
                            prev = g.byte;
                            left = left.min(g.rect[0]);
                            right = right.max(g.rect[0] + g.rect[2]);
                        }
                        bottom = bottom.max(g.rect[1] + g.rect[3]);
                        next += 1;
                    }
                    let edge = origin[1] + (bottom - r_origin[1]) * zoom;
                    let fade_px = s * tk * 4.0;
                    clearance = if growing { ((clip[3] - edge) / fade_px).clamp(0.0, 1.0) } else { 1.0 };
                    if let Some(open) = &mut opening {
                        let x = |p: f32| origin[0] + (p - r_origin[0]) * zoom;
                        let next_left = glyphs.get(next).filter(|g| (g.byte as usize) < line_end)
                            .map_or(f32::INFINITY, |g| x(g.rect[0]));
                        let bytes = [byte.min(prev), byte.max(prev)].map(|at| piece.content(at as usize) as u32);
                        let rich = !self.paint.deco_scratch.is_empty() || !spec.cold.pills.is_empty();
                        clearance = open.word(leaf, line_index, shift, [prev_right, next_left], [x(left), x(right), edge],
                            clearance, bytes, &self.paint.deco_scratch, rich);
                        prev_right = x(right);
                    }
                }
                let q = &glyphs[index];
                let [x0, y0] = if zoom == 1.0 && origin == r_origin { [q.rect[0], q.rect[1]] } else {
                    std::array::from_fn(|k| origin[k] + (q.rect[k] - r_origin[k]) * zoom)
                };
                let (x1, y1) = (x0 + q.rect[2] * zoom, y0 + q.rect[3] * zoom);
                let out = base_cull_empty || y0 > cull_clip[3] || y1 < cull_clip[1] || x0 > cull_clip[2] || x1 < cull_clip[0];
                self.paint.keep.or_insert().cycles.glyph_with([x0, y0, x1, y1], !out, outer_culled);
                if cacheable {
                    if x_cull_band.is_some() && out {
                        continue;
                    }
                    let (f, exp) = if q.ink == cached_ink.0 {
                        (cached_ink.1.unwrap_or(base), cached_ink.2)
                    } else if q.ink == 0 {
                        cached_ink = (0, None, base_exp);
                        (base, base_exp)
                    } else if let Some(c) = span_color(q.ink) {
                        let f = premul(c, o, srgb);
                        let exp = self.text.coverage_exponent(f);
                        cached_ink = (q.ink, Some(f), exp);
                        (f, exp)
                    } else {
                        cached_ink = (q.ink, None, base_exp);
                        (base, base_exp)
                    };
                    let mut g = blend::glyph_packed(q, f, clip, packed_fade, kind_param);
                    g.params[3] = exp;
                    let g = zoom_glyph(g, origin, r_origin, zoom);
                    cull = [cull[0].min(x1), cull[1].min(y1), cull[2].max(x0), cull[3].max(y0)];
                    bounds = [bounds[0].min(x0), bounds[1].min(y0), bounds[2].max(x1), bounds[3].max(y1)];
                    let (page, texels) = (q.atlas_page() as u16, (q.rect[2] * if q.lcd { 3.0 } else { 1.0 } * q.rect[3]) as u32);
                    match self.paint.pages_scratch.iter_mut().find(|p| p.0 == page) {
                        Some(p) => p.1 = p.1.saturating_add(texels),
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
                let (mut override_color, span_exp) = if q.ink == cached_ink.0 {
                    (cached_ink.1, cached_ink.2)
                } else if q.ink == 0 {
                    cached_ink = (0, None, base_exp);
                    (None, base_exp)
                } else if let Some(c) = span_color(q.ink) {
                    let f = premul(c, o, srgb);
                    let exp = self.text.coverage_exponent(f);
                    cached_ink = (q.ink, Some(f), exp);
                    (Some(f), exp)
                } else {
                    cached_ink = (q.ink, None, base_exp);
                    (None, base_exp)
                };
                let mut custom_override = false;
                let reveal_a = if bytes {
                    let cbyte = piece.content(q.byte as usize);
                    if let Some((a, b, c)) = selected_ink && Self::byte_in_selected_ink(n, (a, b), cbyte) {
                        override_color = Some(c);
                        custom_override = true;
                    }
                    if has_hl_fg
                        && let Some(c) = spec.cold.highlights.iter().rev().find_map(|h| {
                            let (a, b) = n.elided.map_or((h.start as usize, h.end as usize), |e| e.mark(h.start as usize, h.end as usize, false));
                            (a..b).contains(&cbyte).then_some(h.fg).flatten()
                        })
                    {
                        override_color = Some(premul(c, o, srgb));
                        custom_override = true;
                    }
                    if !link_fx.is_empty() && let Some(c) = link_fx.glyph_color(cbyte as u32) {
                        override_color = Some(premul(c, o, srgb));
                        custom_override = true;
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
                if clearance <= 0.0 { continue; }
                let reveal_a = reveal_a * clearance;
                // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
                if q.color == 0
                    && override_color.is_none()
                    && let Some(sampler) = &grad_sampler
                    && (cfg!(feature = "hot") || crate::el::used::text_gradient_used())
                {
                    if let Some(inst) = gradient::emit_gradient_glyph(
                        q,
                        sampler,
                        o * reveal_a,
                        clip,
                        fade,
                        &self.text,
                        self.paint.gradient_glyphs.or_insert(),
                        &mut self.images,
                    ) {
                        all_pretagged = false;
                        self.instances.push(zoom_glyph(inst, origin, r_origin, zoom));
                        *glyph_count += 1;
                    }
                    continue;
                }
                let mut f = override_color.unwrap_or(base);
                let faded = reveal_a < 1.0;
                if faded {
                    f = f.map(|v| v * reveal_a);
                }
                if q.color == 0 && !custom_override && !faded {
                    let mut g = blend::glyph_packed(q, f, clip, packed_fade, kind_param);
                    g.params[3] = span_exp;
                    self.instances.push(zoom_glyph(g, origin, r_origin, zoom));
                } else {
                    all_pretagged = false;
                    self.instances.extend(glyph_or_image(q, &self.text, &mut self.images, f, clip, fade)
                        .map(|g| zoom_glyph(g, origin, r_origin, zoom)));
                }
                *glyph_count += 1;
            }
            if let Some(((node, piece_index, glide_key), layout_id, (key, band_key, margin, ltr_unindented, em, emit_key, page_gens_before, missed_before), start)) = quads {
                if cacheable {
                    let after_stamp = (
                        self.text.atlas.clock(),
                        self.text.atlas.resets(),
                        self.text.atlas.page_count(),
                        self.text.atlas.page_epoch(0),
                    );
                    if self.paint.cached_page_gens_stamp != after_stamp {
                        self.paint.cached_page_gens = self.text.atlas.page_gens();
                        self.paint.cached_page_gens_stamp = after_stamp;
                    }
                    let page_gens_after = &self.paint.cached_page_gens;
                    let pages_intact = self.paint.pages_scratch.iter().all(|&(p, _)| {
                        let idx = usize::from(p);
                        idx < crate::text::MAX_OVERFLOW_PAGES
                            && page_gens_after[idx] != 0
                            && (page_gens_before[idx] == 0
                                || page_gens_after[idx] == page_gens_before[idx])
                    });
                    let complete = self.text.atlas.page_count() < crate::text::MAX_OVERFLOW_PAGES
                        && self.text.atlas.missed() == missed_before
                        && em * s * raster <= max_em_px
                        && self.text.emit_key_alpha_atlas() == emit_key
                        && pages_intact;
                    if whole_piece && !complete {
                        self.paint.text_quads.or_insert().mark_whole_uncacheable(layout_id);
                    }
                    let quarter_pens = quads::quarter_pens_mode(&mut self.text);
                    let (lead, min_half_dist, dyadic_pens) = quads::band_pen_metrics_in_x(
                        layout,
                        band_key,
                        origin,
                        tk,
                        raster,
                        quarter_pens,
                        x_cull_band.as_ref(),
                    );
                    let meta = quads::QuadMeta { key, origin, cull, bounds, margin, lead, min_half_dist, dyadic_pens, ltr_unindented };
                    let window = if x_cull_band.is_some() { cull_clip } else { quads::UNWINDOWED_CLIP };
                    let src = if any_culled { &self.paint.quad_inst_scratch[..] } else { &self.instances[start..] };
                    self.paint.text_quads.or_insert().insert_glided_with_pages(node, piece_index, glide_key, layout_id, meta, window, complete, src, &self.paint.pages_scratch, page_gens_after);
                } else {
                    if whole_piece {
                        self.paint.text_quads.or_insert().mark_whole_uncacheable(layout_id);
                    }
                    if let Some(text_quads) = self.paint.text_quads.get_mut() {
                        if all_alpha_atlas {
                            text_quads.remove_glided(node, piece_index, glide_key);
                        } else {
                            text_quads.remove(node, piece_index);
                        }
                    }
                }
            }
        }
        if all_pretagged && self.instances.len() > pretag_start {
            self.paint.spatial.pretagged = (cur_sid, pretag_start..self.instances.len());
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintContentTextGlyphsCoreExt {
    fn paint_text_glyphs(&mut self, leaf: &TextLeaf, link_fx: &links::LinkFx, opening: Option<&mut Opening>, glyph_count: &mut usize);
}
