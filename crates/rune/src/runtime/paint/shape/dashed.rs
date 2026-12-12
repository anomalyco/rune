//! Fast plain-segment (`KIND_SEGMENT`) emission for opaque dashed `Butt`/`Round` `Op::StrokeStyled`
//! strokes, falling back to per-piece triangulation only for corner-crossing dashes whose join
//! style requires a `Miter`/`Bevel` (or `Butt`+`Round`) corner.

use crate::render::{Instance, KIND_SEGMENT};
use crate::runtime::paint::pixel_snap;
use crate::shape::{LineCap, StrokeStyle};

use super::stroke::with_paint_stroke_scratch;

/// Shift-safety facts returned by [`push_opaque_dashed_stroke`].
pub(super) struct DashedEmitFlags {
    /// At least one corner-crossing dash piece expanded into `KIND_TRIANGLE` instances.
    pub(super) emitted_triangles: bool,
    /// Every emitted `KIND_SEGMENT` landed on the exact 1/64 px shiftable grid.
    pub(super) all_on_grid: bool,
}

/// Scales a normalized dash pattern into `buf` without heap allocation, matching
/// [`StrokeStyle::scaled`] bit-for-bit (falling back to empty/solid on invalid or overflowing
/// input).
fn scale_dash_pattern<'a>(
    dash: &'a [f32],
    offset: f32,
    factor: f32,
    buf: &'a mut [f32; crate::shape::MAX_STROKE_DASH_ARRAY],
) -> (&'a [f32], f32) {
    if dash.is_empty() || (factor - 1.0).abs() <= f32::EPSILON {
        return (dash, offset);
    }
    if !factor.is_finite() || factor <= 0.0 || dash.len() > buf.len() {
        return (&[], 0.0);
    }
    let f = f64::from(factor);
    let mut sum = 0.0f64;
    for (dst, &v) in buf.iter_mut().zip(dash.iter()) {
        let sv = (f64::from(v) * f) as f32;
        if !sv.is_finite() || sv < 0.0 {
            return (&[], 0.0);
        }
        *dst = sv;
        sum += f64::from(sv);
    }
    let off = (f64::from(offset) * f) as f32;
    if sum.is_finite() && sum > 0.0 && off.is_finite() {
        (&buf[..dash.len()], off)
    } else {
        (&[], 0.0)
    }
}

/// Emits an opaque dashed `Butt`/`Round` stroke directly as analytical `KIND_SEGMENT` instances
/// for every straight dash, round dot, and `Round`+`Round` piece, expanding only corner-crossing
/// pieces that require `Miter`/`Bevel` (or `Butt`+`Round`) joins into `KIND_TRIANGLE`s without
/// touching `STROKE_CACHE`.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_opaque_dashed_stroke(
    out: &mut Vec<Instance>,
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    origin: [f32; 2],
    k: [f32; 2],
    stroke_k_px: f32,
    quantize: bool,
    turn_sc: Option<(f32, f32, [f32; 2])>,
    fill: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) -> DashedEmitFlags {
    let raw_width_px = width * stroke_k_px;
    if !raw_width_px.is_finite()
        || raw_width_px <= 0.0
        || !origin[0].is_finite()
        || !origin[1].is_finite()
        || !k[0].is_finite()
        || !k[1].is_finite()
    {
        return DashedEmitFlags { emitted_triangles: false, all_on_grid: true };
    }
    let width_px = raw_width_px.max(1.0);
    let weight = raw_width_px.min(1.0);
    let eff_fill = [fill[0] * weight, fill[1] * weight, fill[2] * weight, fill[3] * weight];
    if eff_fill[3] <= 0.0005 {
        return DashedEmitFlags { emitted_triangles: false, all_on_grid: true };
    }

    let hw = raw_width_px * 0.5;
    let raw_pad = hw.max(0.5) + 1.0;
    let pad = if quantize && raw_pad < 131_072.0 {
        (raw_pad * 64.0).ceil() / 64.0
    } else {
        raw_pad
    };
    let pad_on_grid = (quantize && raw_pad < 131_072.0) || super::local_on_grid(raw_pad);
    let round = style.cap() == LineCap::Round;
    let cap_flag = if round { 1.0 } else { 0.0 };
    let packed_fade = crate::render::pack_fade(fade, clip, clip);

    let mut scaled_buf = [0.0f32; crate::shape::MAX_STROKE_DASH_ARRAY];
    let (dash_slice, dash_offset) =
        scale_dash_pattern(style.dash_array(), style.dash_offset(), stroke_k_px, &mut scaled_buf);

    let to_window = |p: [f32; 2]| {
        let q = [origin[0] + p[0], origin[1] + p[1]];
        match turn_sc {
            Some((sin, cos, pivot)) => {
                let (dx, dy) = (q[0] - pivot[0], q[1] - pivot[1]);
                [pivot[0] + cos * dx - sin * dy, pivot[1] + sin * dx + cos * dy]
            }
            None => q,
        }
    };
    let to_local = |p: [f32; 2]| {
        if quantize {
            [pixel_snap::quantize_px(p[0] * k[0]), pixel_snap::quantize_px(p[1] * k[1])]
        } else {
            [p[0] * k[0], p[1] * k[1]]
        }
    };
    let emit_seg =
        |out: &mut Vec<Instance>, all_on_grid: &mut bool, a_local: [f32; 2], b_local: [f32; 2]| {
            let (la, lb) = if quantize {
                let qa = [pixel_snap::quantize_px(a_local[0]), pixel_snap::quantize_px(a_local[1])];
                let qb = [pixel_snap::quantize_px(b_local[0]), pixel_snap::quantize_px(b_local[1])];
                *all_on_grid &= qa[0].is_finite()
                    && qa[1].is_finite()
                    && qa[0].abs() < 131_072.0
                    && qa[1].abs() < 131_072.0
                    && qb[0].is_finite()
                    && qb[1].is_finite()
                    && qb[0].abs() < 131_072.0
                    && qb[1].abs() < 131_072.0;
                (qa, qb)
            } else {
                *all_on_grid &= super::local_on_grid(a_local[0])
                    && super::local_on_grid(a_local[1])
                    && super::local_on_grid(b_local[0])
                    && super::local_on_grid(b_local[1]);
                (a_local, b_local)
            };
            let (a, b) = (to_window(la), to_window(lb));
            let (x0, y0) = (a[0].min(b[0]) - pad, a[1].min(b[1]) - pad);
            out.push(Instance {
                rect: [x0, y0, a[0].max(b[0]) + pad - x0, a[1].max(b[1]) + pad - y0],
                radii: [a[0], a[1], b[0], b[1]],
                fill,
                border: [0.0; 4],
                params: [hw, KIND_SEGMENT, cap_flag, 1.0],
                uv: [0.0; 4],
                clip,
                fade: packed_fade,
            });
        };

    let mut all_on_grid = pad_on_grid;
    if !closed && points.len() == 2 {
        let local = [to_local(points[0]), to_local(points[1])];
        let before = out.len();
        let mut empty_v = Vec::new();
        let mut empty_t = Vec::new();
        let ok = crate::shape::expand_opaque_dashed_stroke_into(
            &local,
            false,
            width_px,
            style.cap(),
            style.join(),
            style.miter_limit(),
            dash_slice,
            dash_offset,
            |a, b| emit_seg(out, &mut all_on_grid, a, b),
            &mut empty_v,
            &mut empty_t,
        );
        if !ok {
            out.truncate(before);
            all_on_grid = pad_on_grid;
            if round || local[0] != local[1] {
                emit_seg(out, &mut all_on_grid, local[0], local[1]);
            }
        }
        return DashedEmitFlags { emitted_triangles: false, all_on_grid };
    }

    let mut emitted_triangles = false;
    with_paint_stroke_scratch(|scratch| {
        scratch.local_px.clear();
        scratch.local_px.reserve(points.len());
        for &pt in points {
            scratch.local_px.push(to_local(pt));
        }
        let _ = crate::shape::expand_opaque_dashed_stroke_into(
            &scratch.local_px,
            closed,
            width_px,
            style.cap(),
            style.join(),
            style.miter_limit(),
            dash_slice,
            dash_offset,
            |a, b| emit_seg(out, &mut all_on_grid, a, b),
            &mut scratch.verts,
            &mut scratch.tris,
        );
        if !scratch.tris.is_empty() {
            emitted_triangles = true;
            super::push_triangles(
                out,
                &scratch.verts,
                &scratch.tris,
                true,
                to_window,
                |_| eff_fill,
                clip,
                fade,
            );
        }
    });
    DashedEmitFlags { emitted_triangles, all_on_grid }
}

#[cfg(test)]
#[path = "dashed_tests.rs"]
mod tests;