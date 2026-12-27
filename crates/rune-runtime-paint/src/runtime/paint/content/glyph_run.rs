//! Cold paint path for [`crate::El::glyph_run`] (externally shaped, positioned glyph runs).

use super::*;

#[cold]
#[inline(never)]
pub(super) fn paint_glyph_run_cold(
    rt: &mut RuntimeCore,
    i: usize,
    b: &LeafBox,
    scale: f32,
    glyph_count: &mut usize,
) {
    let Some(spec) = rt
        .tree
        .node(i)
        .vis
        .cold
        .rare_extra_get()
        .and_then(|e| e.glyph_run.as_deref())
        .cloned()
    else {
        return;
    };
    let fill = premul(spec.color, b.o, rt.paint.srgb_blend);
    if fill[3] <= 0.0005 || !scale.is_finite() || scale <= 0.0 {
        return;
    }
    let (data, id) = spec.font.into_raw_parts();
    let blob = crate::text::FontBlob::from_raw_parts(data, id);
    let k = if spec.device_pixels { 1.0 } else { scale };
    let size_px = spec.size * k;
    let scaled_buf: Vec<crate::text::ExternalGlyph>;
    let glyphs: &[crate::text::ExternalGlyph] = if k == 1.0 {
        &spec.glyphs
    } else {
        scaled_buf = spec
            .glyphs
            .iter()
            .map(|g| crate::text::ExternalGlyph {
                glyph_id: g.glyph_id,
                pos: [g.pos[0] * k, g.pos[1] * k],
            })
            .collect();
        &scaled_buf
    };
    let mut run = crate::text::ExternalGlyphRun::new(&blob, size_px, glyphs)
        .face_index(spec.face_index)
        .normalized_coords(&spec.normalized_coords)
        .fake_bold(spec.fake_bold)
        .unhinted(spec.unhinted)
        .subpixel_y(spec.subpixel_y);
    if spec.skew_x != 0.0 {
        run = run.skew_x(spec.skew_x);
    }
    let origin = [b.r[0], b.r[1]];
    let mut quads = std::mem::take(&mut rt.paint.glyph_scratch);
    quads.clear();
    rt.text.glyphs_for_external_run(&run, origin, &mut quads);
    let linear_cov = spec.unhinted || spec.subpixel_y || spec.skew_x != 0.0;
    for q in &quads {
        if let Some(mut inst) = glyph_or_image(q, &rt.text, &mut rt.images, fill, b.clip, b.fade) {
            if q.color == 0 && linear_cov {
                inst.params[3] = 1.0;
            }
            rt.instances.push(inst);
            *glyph_count += 1;
        }
    }
    quads.clear();
    rt.paint.glyph_scratch = quads;
}
