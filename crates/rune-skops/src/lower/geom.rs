//! Geometry flattening, matrix transformation, and low-level [`Instance`] emitters.

use rune_image::ColorGamut;
use rune_image::pixels::{ImageAtlas, Placed};
use rune_paint::{
    ATLAS_SIZE, Instance, KIND_GLYPH, KIND_IMAGE, KIND_RECT, KIND_SEGMENT, KIND_TRIANGLE,
    pack_fade, shader_consts,
};
use rune_shape::{FillRule, Path, StrokeStyle, expand_stroke, triangulate_compound_in_bounds};
use rune_text::{GlyphQuad, TextSystem};

use crate::matrix::{Matrix, RRect, is_empty_ltrb, ltrb_to_xywh, normalize_ltrb};

#[inline]
pub(super) fn apply_clip_radii(inst: &mut Instance, clip_radii: Option<[f32; 4]>) {
    if let Some(radii) = clip_radii {
        inst.round_clip_corners(radii);
    }
}

#[inline]
pub(super) fn emit_rect(
    out: &mut Vec<Instance>,
    ltrb: [f32; 4],
    radii: [f32; 4],
    fill: [f32; 4],
    clip: [f32; 4],
    clip_radii: Option<[f32; 4]>,
) {
    if is_empty_ltrb(ltrb) || is_empty_ltrb(clip) {
        return;
    }
    let mut inst = Instance {
        rect: ltrb_to_xywh(ltrb),
        radii,
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade: pack_fade([0.0; 4], clip, clip),
    };
    apply_clip_radii(&mut inst, clip_radii);
    out.push(inst);
}

#[inline]
fn owns_side(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    let swap = a[0] > b[0] || (a[0] == b[0] && a[1] > b[1]);
    let (lo, hi) = if swap { (b, a) } else { (a, b) };
    (hi[0] - lo[0]) * (c[1] - lo[1]) - (hi[1] - lo[1]) * (c[0] - lo[0])
}

#[inline]
pub(super) fn emit_tri(
    out: &mut Vec<Instance>,
    a: [f32; 2],
    b: [f32; 2],
    c: [f32; 2],
    mask: u32,
    fill: [f32; 4],
    clip: [f32; 4],
    clip_radii: Option<[f32; 4]>,
) {
    if ![a[0], a[1], b[0], b[1], c[0], c[1]].iter().all(|v| v.is_finite()) {
        return;
    }
    let nz = |s: f32| s.is_finite() && s != 0.0;
    if mask == 0 && !(nz(owns_side(a, b, c)) && nz(owns_side(b, c, a)) && nz(owns_side(c, a, b))) {
        return;
    }
    let x0 = a[0].min(b[0]).min(c[0]);
    let y0 = a[1].min(b[1]).min(c[1]);
    let x1 = a[0].max(b[0]).max(c[0]);
    let y1 = a[1].max(b[1]).max(c[1]);
    if x1 + 1.0 < clip[0] || x0 - 1.0 > clip[2] || y1 + 1.0 < clip[1] || y0 - 1.0 > clip[3] {
        return;
    }
    let mut inst = Instance {
        rect: [x0, y0, x1 - x0, y1 - y0],
        radii: [a[0], a[1], b[0], b[1]],
        fill,
        border: [0.0; 4],
        params: [mask as f32, KIND_TRIANGLE, 0.0, 1.0],
        uv: [c[0], c[1], 0.0, 0.0],
        clip,
        fade: pack_fade([0.0; 4], clip, clip),
    };
    apply_clip_radii(&mut inst, clip_radii);
    out.push(inst);
}

pub(super) fn emit_triangles(
    out: &mut Vec<Instance>,
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    anti_alias: bool,
    fill: [f32; 4],
    clip: [f32; 4],
    clip_radii: Option<[f32; 4]>,
) {
    if tris.is_empty() || is_empty_ltrb(clip) {
        return;
    }
    let aa_mask = if anti_alias { u32::MAX } else { 0 };
    out.reserve(tris.len());
    for &([ia, ib, ic], aa) in tris {
        if let (Some(&a), Some(&b), Some(&c)) = (verts.get(ia), verts.get(ib), verts.get(ic)) {
            emit_tri(out, a, b, c, aa & aa_mask, fill, clip, clip_radii);
        }
    }
}

pub(super) fn emit_segment(
    out: &mut Vec<Instance>,
    a: [f32; 2],
    b: [f32; 2],
    hw: f32,
    round: bool,
    fill: [f32; 4],
    clip: [f32; 4],
    clip_radii: Option<[f32; 4]>,
) {
    if !hw.is_finite()
        || hw <= 0.0
        || ![a[0], a[1], b[0], b[1]].iter().all(|v| v.is_finite())
        || is_empty_ltrb(clip)
    {
        return;
    }
    let pad = hw.max(0.5) + 1.0;
    let x0 = a[0].min(b[0]) - pad;
    let y0 = a[1].min(b[1]) - pad;
    let x1 = a[0].max(b[0]) + pad;
    let y1 = a[1].max(b[1]) + pad;
    if x1 < clip[0] || x0 > clip[2] || y1 < clip[1] || y0 > clip[3] {
        return;
    }
    let mut inst = Instance {
        rect: [x0, y0, x1 - x0, y1 - y0],
        radii: [a[0], a[1], b[0], b[1]],
        fill,
        border: [0.0; 4],
        params: [hw, KIND_SEGMENT, if round { 1.0 } else { 0.0 }, 1.0],
        uv: [0.0; 4],
        clip,
        fade: pack_fade([0.0; 4], clip, clip),
    };
    apply_clip_radii(&mut inst, clip_radii);
    out.push(inst);
}

pub(super) fn emit_filled_contours(
    out: &mut Vec<Instance>,
    contours: &[Vec<[f32; 2]>],
    rule: FillRule,
    inv_bounds: [f32; 4],
    anti_alias: bool,
    fill: [f32; 4],
    clip: [f32; 4],
    clip_radii: Option<[f32; 4]>,
) {
    if is_empty_ltrb(clip) {
        return;
    }
    if contours.is_empty() {
        if rule.is_inverse() {
            emit_rect(out, inv_bounds, [0.0; 4], fill, clip, clip_radii);
        }
        return;
    }
    let (verts, tris) = triangulate_compound_in_bounds(contours, rule, inv_bounds);
    emit_triangles(out, &verts, &tris, anti_alias, fill, clip, clip_radii);
}

pub(super) fn emit_stroked_subpaths(
    out: &mut Vec<Instance>,
    subpaths: &[(Vec<[f32; 2]>, bool)],
    width_px: f32,
    style: &StrokeStyle,
    anti_alias: bool,
    fill: [f32; 4],
    clip: [f32; 4],
    clip_radii: Option<[f32; 4]>,
) {
    if is_empty_ltrb(clip) {
        return;
    }
    let w = if style.is_hairline() || !width_px.is_finite() || width_px <= 0.0 {
        1.0
    } else {
        width_px
    };
    // Sub-pixel strokes stay 1 px wide and attenuate alpha to match Skia/Rune hairline coverage.
    let (draw_w, draw_fill) = if w < 1.0 && anti_alias {
        (1.0, [fill[0] * w, fill[1] * w, fill[2] * w, fill[3] * w])
    } else {
        (w.max(1.0), fill)
    };
    for (pts, closed) in subpaths {
        if pts.len() < 2 {
            continue;
        }
        let (verts, tris) = expand_stroke(pts, *closed, draw_w, style);
        emit_triangles(out, &verts, &tris, anti_alias, draw_fill, clip, clip_radii);
    }
}

/// Transforms all subpaths of `path` by `ctm`, returning `(points, closed)` pairs in device space.
pub(super) fn transform_subpaths(path: &Path, ctm: Matrix) -> Vec<(Vec<[f32; 2]>, bool)> {
    let mut out = Vec::with_capacity(path.subpaths.len());
    for sp in &path.subpaths {
        if sp.points.is_empty() {
            continue;
        }
        let mut pts = Vec::with_capacity(sp.points.len());
        let mut valid = true;
        for &p in &sp.points {
            let Some(mp) = ctm.map_point(p) else {
                valid = false;
                break;
            };
            pts.push(mp);
        }
        if valid && !pts.is_empty() {
            out.push((pts, sp.closed));
        }
    }
    out
}

/// Extracts closed fill contours (at least 3 points) from transformed subpaths.
pub(super) fn fill_contours(subpaths: &[(Vec<[f32; 2]>, bool)]) -> Vec<Vec<[f32; 2]>> {
    subpaths
        .iter()
        .filter(|(pts, _)| pts.len() >= 3)
        .map(|(pts, _)| pts.clone())
        .collect()
}

/// Computes the tight LTRB bounding box of a slice of point lists.
pub(super) fn points_bounds<'a>(
    lists: impl IntoIterator<Item = &'a [[f32; 2]]>,
) -> Option<[f32; 4]> {
    let mut x0 = f32::INFINITY;
    let mut y0 = f32::INFINITY;
    let mut x1 = f32::NEG_INFINITY;
    let mut y1 = f32::NEG_INFINITY;
    let mut any = false;
    for pts in lists {
        for &[x, y] in pts {
            if x.is_finite() && y.is_finite() {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
                any = true;
            }
        }
    }
    any.then_some([x0, y0, x1, y1])
}

/// Converts an LTRB rectangle into a closed 4-point [`Path`].
pub(super) fn rect_to_path(rect: [f32; 4]) -> Path {
    let [l, t, r, b] = normalize_ltrb(rect);
    Path::new().polygon(vec![[l, t], [r, t], [r, b], [l, b]])
}

/// Builds a [`Path`] for `SkCanvas::drawArc`.
pub(super) fn arc_to_path(
    oval: [f32; 4],
    start_deg: f32,
    sweep_deg: f32,
    use_center: bool,
    scale_hint: f32,
) -> Path {
    let r = normalize_ltrb(oval);
    if is_empty_ltrb(r) || !start_deg.is_finite() || !sweep_deg.is_finite() || sweep_deg == 0.0 {
        return Path::new();
    }
    if sweep_deg.abs() >= 360.0 {
        return RRect::from_oval(r).to_path(scale_hint);
    }
    let cx = (r[0] + r[2]) * 0.5;
    let cy = (r[1] + r[3]) * 0.5;
    let rx = (r[2] - r[0]) * 0.5;
    let ry = (r[3] - r[1]) * 0.5;
    let start = start_deg.to_radians();
    let sweep = sweep_deg.to_radians();
    let s = if scale_hint.is_finite() && scale_hint > 0.0 { scale_hint } else { 1.0 };
    let rmax = rx.max(ry) * s;
    let steps = ((sweep.abs() * rmax.sqrt() * 2.2).ceil() as usize).clamp(4, 128);
    let mut path = Path::new();
    if use_center {
        path = path.move_to([cx, cy]);
    }
    for i in 0..=steps {
        let a = start + sweep * (i as f32 / steps as f32);
        let (sa, ca) = a.sin_cos();
        let p = [cx + ca * rx, cy + sa * ry];
        if i == 0 && !use_center {
            path = path.move_to(p);
        } else {
            path = path.line_to(p);
        }
    }
    if use_center {
        path = path.close();
    }
    path
}

/// Base `KIND_IMAGE` flags matching `rune-runtime`'s `placed_image_flags`.
#[inline]
pub(crate) fn placed_image_flags(image: &Placed) -> u32 {
    let mut flags = if image.premultiplied { shader_consts::IMAGE_FLAG_PREMULTIPLIED } else { 0 };
    match image.gamut {
        ColorGamut::DisplayP3 => flags |= shader_consts::IMAGE_FLAG_DISPLAY_P3,
        ColorGamut::Bt2020 => flags |= shader_consts::IMAGE_FLAG_BT2020,
        _ => {}
    }
    if image.linear {
        flags |= shader_consts::IMAGE_FLAG_LINEAR;
    }
    if image.opaque {
        flags |= shader_consts::IMAGE_FLAG_OPAQUE;
    }
    flags
}

/// Converts a [`GlyphQuad`] into a `KIND_GLYPH` (or colour-glyph `KIND_IMAGE`) [`Instance`].
pub(super) fn glyph_to_instance(
    q: &GlyphQuad,
    text: &TextSystem,
    images: &mut ImageAtlas,
    fill: [f32; 4],
    clip: [f32; 4],
    clip_radii: Option<[f32; 4]>,
    linear_cov: bool,
) -> Option<Instance> {
    let packed_fade = pack_fade([0.0; 4], clip, clip);
    let mut inst = if q.color == 0 {
        let exp = if linear_cov { 1.0 } else { text.coverage_exponent(fill) };
        if let Some(o) = q.outline {
            Instance {
                rect: q.rect,
                radii: [o.pen[0], o.pen[1], o.scale, o.zoom],
                fill,
                border: [o.record as f32, o.hint as f32, o.radius, o.coverage as f32],
                params: [0.0, KIND_GLYPH, 0.0, exp],
                uv: [0.0; 4],
                clip,
                fade: packed_fade,
            }
        } else {
            let page = (q.uv[1] as u32) / ATLAS_SIZE;
            let uv = [q.uv[0], q.uv[1] - (page * ATLAS_SIZE) as f32];
            Instance {
                rect: q.rect,
                radii: [q.lcd as u8 as f32, 0.0, 0.0, 0.0],
                fill,
                border: [0.0; 4],
                params: [0.0, KIND_GLYPH, page as f32, exp],
                uv: [uv[0], uv[1], 0.0, 0.0],
                clip,
                fade: packed_fade,
            }
        }
    } else {
        let pixels = text.color_glyph_opt(q.color)?;
        let placed = images.place(pixels, [q.rect[2], q.rect[3]])?;
        Instance {
            rect: q.rect,
            radii: [0.0; 4],
            fill: [0.0, 0.0, 0.0, fill[3]],
            border: [0.0; 4],
            params: [placed.page as f32, KIND_IMAGE, placed_image_flags(&placed) as f32, 1.0],
            uv: placed.rect.map(|v| v as f32),
            clip,
            fade: packed_fade,
        }
    };
    apply_clip_radii(&mut inst, clip_radii);
    Some(inst)
}
