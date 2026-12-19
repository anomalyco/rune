//! Per-piece glyph outline stroke and drop-shadow emission, painted behind normal glyph fills.

use super::*;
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
        emit_effect_pass(
            ep,
            sh_r_origin,
            effect,
            premul(sh.color, o, srgb),
            raster,
            zoom,
            bytes,
            clip,
            cull_clip,
            fade,
            text,
            paint,
            instances,
            scene,
            glyph_count,
        );
    }

    // 2. Glyph outline stroke (drawn above shadows, behind fills).
    if let Some(st) = stroke {
        let effect = crate::text::GlyphEffect::Stroke { width_px: stroke_px };
        emit_effect_pass(
            ep,
            ep.r_origin,
            effect,
            premul(st.color, o, srgb),
            raster,
            zoom,
            bytes,
            clip,
            cull_clip,
            fade,
            text,
            paint,
            instances,
            scene,
            glyph_count,
        );
    }

    text.set_glyph_effect(None);
}

#[allow(clippy::too_many_arguments)]
fn emit_effect_pass(
    ep: &EffectPiece<'_>,
    pass_r_origin: [f32; 2],
    effect: crate::text::GlyphEffect,
    base_color: [f32; 4],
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
        let mut f = base_color;
        if let Some(fade_rev) = ep.reveal {
            let cbyte = ep.piece.content(q.byte as usize);
            let a = fade_rev.alpha(cbyte as u32, scene.store().node_time(ep.node_id));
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
