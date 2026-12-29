//! Per-piece glyph outline stroke and drop-shadow emission, painted behind normal glyph fills.

use super::*;
use crate::el::{TextCold, TextShadow, TextStroke};
use crate::runtime::paint::PaintSlotExt;

#[doc(hidden)] pub struct EffectPiece<'a> {
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub piece: &'a crate::text::Piece<'a>,
    #[doc(hidden)] pub spec: &'a TextSpec,
    #[doc(hidden)] pub run_layout: Option<&'a crate::text::RunLayout>,
    #[doc(hidden)] pub tabular: Option<&'a crate::text::TabularGlyphs>,
    #[doc(hidden)] pub origin: [f32; 2],
    #[doc(hidden)] pub r_origin: [f32; 2],
    #[doc(hidden)] pub band: std::ops::Range<f32>,
    #[doc(hidden)] pub lines: std::ops::Range<usize>,
    #[doc(hidden)] pub x_band: Option<std::ops::Range<f32>>,
    #[doc(hidden)] pub reveal: Option<crate::runtime::motion::reveal_phase::Fade<'a>>,
}

/// Emits drop-shadow and outline-stroke glyph instances for `ep` before its fill glyphs so every
/// shadow sits behind every stroke and every stroke sits behind every fill.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn paint_text_effects(
    leaf: &TextLeaf,
    ep: &EffectPiece<'_>,
    text: &mut TextSystem,
    paint: &mut paint_state::PaintState,
    instances: &mut Vec<Instance>,
    scene: &Scene,
    zoom: f32,
    glyph_count: &mut usize,
) {
    let Some(cold) = ep.spec.cold.get() else { return };
    let (s, srgb, o, raster, clip, fade) = (leaf.s, leaf.srgb, leaf.o, leaf.raster, leaf.clip, leaf.fade);
    let cycles_open = paint.keep.or_init().cycles.open.is_some();
    let cull_clip = glyph_cull_clip(clip, leaf.shown, leaf.shown_x, paint.spatial.has_open(), cycles_open);
    if !cycles_open && (cull_clip[2] <= cull_clip[0] || cull_clip[3] <= cull_clip[1]) {
        return;
    }
    if !cold.text_stroke_ranges.is_empty() || !cold.text_shadow_ranges.is_empty() {
        paint_ranged_text_effects(leaf, ep, cold, cull_clip, text, paint, instances, scene, zoom, glyph_count);
        text.set_glyph_effect(None);
        return;
    }
    let stroke = cold.text_stroke.filter(|st| st.width > 0.0 && st.color.a > 0.0);
    let stroke_px = stroke.map_or(0.0, |st| st.width * s * raster);
    let bytes = ep.reveal.is_some();

    // 1. Drop shadows (furthest behind, in authored order).
    for sh in &cold.text_shadows {
        if sh.color.a <= 0.0 {
            continue;
        }
        let sh_r_origin = [ep.r_origin[0] + sh.x * s * raster, ep.r_origin[1] + sh.y * s * raster];
        let effect = crate::text::GlyphEffect::Shadow { stroke_px, blur_px: sh.blur * s * raster };
        let color = premul(sh.color, o, srgb);
        emit_effect_pass(
            ep, sh_r_origin, effect, raster, zoom, bytes, clip, cull_clip, fade,
            text, paint, instances, scene, glyph_count, |_| Some(color),
        );
    }

    // 2. Glyph outline stroke (drawn above shadows, behind fills).
    if let Some(st) = stroke {
        let effect = crate::text::GlyphEffect::Stroke { width_px: stroke_px };
        let color = premul(st.color, o, srgb);
        emit_effect_pass(
            ep, ep.r_origin, effect, raster, zoom, bytes, clip, cull_clip, fade,
            text, paint, instances, scene, glyph_count, |_| Some(color),
        );
    }

    text.set_glyph_effect(None);
}

#[inline]
fn resolve_stroke(cold: &TextCold, base: Option<TextStroke>, byte: u32) -> Option<TextStroke> {
    for &(s, e, st) in cold.text_stroke_ranges.iter().rev() {
        if s <= byte && byte < e {
            return st.filter(|st| st.width > 0.0 && st.color.a > 0.0);
        }
    }
    base
}

#[inline]
fn resolve_shadow_override(cold: &TextCold, byte: u32) -> Option<Option<TextShadow>> {
    for &(s, e, sh) in cold.text_shadow_ranges.iter().rev() {
        if s <= byte && byte < e {
            return Some(sh.filter(|sh| sh.color.a > 0.0));
        }
    }
    None
}

#[inline]
fn push_unique<T: PartialEq>(out: &mut Vec<T>, item: T) {
    if !out.contains(&item) {
        out.push(item);
    }
}

/// Emits per-range drop shadows and outline strokes by grouping glyphs that share identical
/// rasterized mask geometry (`width_px` for strokes; `(dx, dy, blur_px, stroke_px)` for shadows),
/// tinting each glyph with its own range colour while keeping all shadows behind all strokes.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn paint_ranged_text_effects(
    leaf: &TextLeaf,
    ep: &EffectPiece<'_>,
    cold: &TextCold,
    cull_clip: [f32; 4],
    text: &mut TextSystem,
    paint: &mut paint_state::PaintState,
    instances: &mut Vec<Instance>,
    scene: &Scene,
    zoom: f32,
    glyph_count: &mut usize,
) {
    let len = ep.spec.content.len().min(u32::MAX as usize) as u32;
    if len == 0 {
        return;
    }
    let (s, srgb, o, raster, clip, fade) = (leaf.s, leaf.srgb, leaf.o, leaf.raster, leaf.clip, leaf.fade);
    let base_stroke = cold.text_stroke.filter(|st| st.width > 0.0 && st.color.a > 0.0);

    let mut cuts = Vec::with_capacity(2 + (cold.text_stroke_ranges.len() + cold.text_shadow_ranges.len()) * 2);
    cuts.push(0);
    cuts.push(len);
    for &(a, b, _) in &cold.text_stroke_ranges {
        cuts.push(a.min(len));
        cuts.push(b.min(len));
    }
    for &(a, b, _) in &cold.text_shadow_ranges {
        cuts.push(a.min(len));
        cuts.push(b.min(len));
    }
    cuts.sort_unstable();
    cuts.dedup();

    let mut stroke_widths: Vec<u32> = Vec::new();
    let mut base_shadow_strokes: Vec<u32> = Vec::new();
    let mut range_shadows: Vec<(u32, u32, u32, u32)> = Vec::new();
    for pair in cuts.windows(2) {
        let a = pair[0];
        if a >= pair[1] {
            continue;
        }
        let st = resolve_stroke(cold, base_stroke, a);
        let sw_bits = st.map_or(0.0, |st| st.width).to_bits();
        if st.is_some() {
            push_unique(&mut stroke_widths, sw_bits);
        }
        match resolve_shadow_override(cold, a) {
            Some(Some(sh)) => push_unique(
                &mut range_shadows,
                (sh.x.to_bits(), sh.y.to_bits(), sh.blur.to_bits(), sw_bits),
            ),
            Some(None) => {}
            None => push_unique(&mut base_shadow_strokes, sw_bits),
        }
    }

    // 1a. Element-level drop shadows on bytes without a per-range shadow override.
    for sh in &cold.text_shadows {
        if sh.color.a <= 0.0 {
            continue;
        }
        let sh_r_origin = [ep.r_origin[0] + sh.x * s * raster, ep.r_origin[1] + sh.y * s * raster];
        let color = premul(sh.color, o, srgb);
        for &sw_bits in &base_shadow_strokes {
            let stroke_px = f32::from_bits(sw_bits) * s * raster;
            let effect = crate::text::GlyphEffect::Shadow { stroke_px, blur_px: sh.blur * s * raster };
            emit_effect_pass(
                ep, sh_r_origin, effect, raster, zoom, true, clip, cull_clip, fade,
                text, paint, instances, scene, glyph_count,
                |cbyte| {
                    let sw = resolve_stroke(cold, base_stroke, cbyte).map_or(0.0, |st| st.width).to_bits();
                    (resolve_shadow_override(cold, cbyte).is_none() && sw == sw_bits).then_some(color)
                },
            );
        }
    }

    // 1b. Per-range drop shadows (still behind every outline stroke).
    for &(xb, yb, bb, sw_bits) in &range_shadows {
        let (dx, dy, blur, sw) = (f32::from_bits(xb), f32::from_bits(yb), f32::from_bits(bb), f32::from_bits(sw_bits));
        let sh_r_origin = [ep.r_origin[0] + dx * s * raster, ep.r_origin[1] + dy * s * raster];
        let effect = crate::text::GlyphEffect::Shadow { stroke_px: sw * s * raster, blur_px: blur * s * raster };
        emit_effect_pass(
            ep, sh_r_origin, effect, raster, zoom, true, clip, cull_clip, fade,
            text, paint, instances, scene, glyph_count,
            |cbyte| {
                let sh = resolve_shadow_override(cold, cbyte)??;
                if (sh.x.to_bits(), sh.y.to_bits(), sh.blur.to_bits()) != (xb, yb, bb) {
                    return None;
                }
                let cur_sw = resolve_stroke(cold, base_stroke, cbyte).map_or(0.0, |st| st.width).to_bits();
                (cur_sw == sw_bits).then(|| premul(sh.color, o, srgb))
            },
        );
    }

    // 2. Glyph outline strokes (drawn above all shadows, behind all fills).
    for &sw_bits in &stroke_widths {
        let effect = crate::text::GlyphEffect::Stroke { width_px: f32::from_bits(sw_bits) * s * raster };
        emit_effect_pass(
            ep, ep.r_origin, effect, raster, zoom, true, clip, cull_clip, fade,
            text, paint, instances, scene, glyph_count,
            |cbyte| {
                let st = resolve_stroke(cold, base_stroke, cbyte)?;
                (st.width.to_bits() == sw_bits).then(|| premul(st.color, o, srgb))
            },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_effect_pass(
    ep: &EffectPiece<'_>,
    pass_r_origin: [f32; 2],
    effect: crate::text::GlyphEffect,
    raster: f32,
    zoom: f32,
    bytes: bool,
    clip: [f32; 4],
    cull_clip: [f32; 4],
    fade: [f32; 4],
    text: &mut TextSystem,
    paint: &mut paint_state::PaintState,
    instances: &mut Vec<Instance>,
    scene: &Scene,
    glyph_count: &mut usize,
    mut color_for: impl FnMut(u32) -> Option<[f32; 4]>,
) {
    paint.glyph_scratch.clear();
    text.set_glyph_effect(Some(effect));
    if let (Some(r), Some((_, at))) = (ep.run_layout, &ep.spec.cold.advance_in)
        && let Some(x) = r.x(*at)
    {
        let cell = [pass_r_origin[0] - x * raster, pass_r_origin[1]];
        text.glyphs_in_scaled(r, *at, cell, raster, &mut paint.glyph_scratch);
    } else if let Some(tab) = ep.tabular {
        text.glyphs_for_tabular(tab, pass_r_origin, raster, bytes, ep.band.clone(), &mut paint.glyph_scratch);
    } else if let Some(xb) = ep.x_band.clone() {
        text.glyphs_in_lines_in_x(ep.piece.layout, ep.lines.clone(), pass_r_origin, raster, bytes, xb, &mut paint.glyph_scratch);
    } else {
        text.glyphs_in_lines(ep.piece.layout, ep.lines.clone(), pass_r_origin, raster, bytes, &mut paint.glyph_scratch);
    }
    text.set_glyph_effect(None);

    for q in &paint.glyph_scratch {
        let cbyte = if bytes { ep.piece.content(q.byte as usize) as u32 } else { 0 };
        let Some(mut f) = color_for(cbyte) else {
            continue;
        };
        let [x0, y0] = if zoom == 1.0 && ep.origin == ep.r_origin {
            [q.rect[0], q.rect[1]]
        } else {
            std::array::from_fn(|k| ep.origin[k] + (q.rect[k] - ep.r_origin[k]) * zoom)
        };
        let (x1, y1) = (x0 + q.rect[2] * zoom, y0 + q.rect[3] * zoom);
        let out = y0 > cull_clip[3] || y1 < cull_clip[1] || x0 > cull_clip[2] || x1 < cull_clip[0];
        paint.keep.or_insert().cycles.glyph([x0, y0, x1, y1], !out);
        if out {
            continue;
        }
        if let Some(fade_rev) = ep.reveal {
            let a = fade_rev.alpha(cbyte, scene.store().node_time(ep.node_id));
            if a <= 0.0 {
                continue;
            }
            f = f.map(|v| v * a);
        }
        // Analytic vector stroke and blurred shadow masks use exact linear coverage (`params[3] = 1.0`).
        let g = blend::glyph(q, f, clip, fade);
        instances.push(zoom_glyph(g, ep.origin, ep.r_origin, zoom));
        *glyph_count += 1;
    }
}
