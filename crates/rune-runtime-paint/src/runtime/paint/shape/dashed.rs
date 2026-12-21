//! Fast plain-segment (`KIND_SEGMENT`) emission for strictly opaque dashed `Butt`/`Round`
//! `Op::StrokeStyled` strokes whose dashes cannot overlap, falling back to overlap-free CPU
//! expansion for corner-crossing dashes, overlapping `Round` caps (`gap < width`), or multi-edge
//! sub-pixel hairlines.

use crate::render::{Instance, KIND_SEGMENT};
use crate::runtime::paint::pixel_snap;
use crate::shape::{LineCap, StrokeStyle};

use super::stroke::with_paint_stroke_scratch;

/// Shift-safety facts returned by [`try_push_opaque_dashed_stroke`].
#[doc(hidden)] pub struct DashedEmitFlags {
    /// At least one corner-crossing or closed dash piece expanded into `KIND_TRIANGLE` instances.
    #[doc(hidden)] pub emitted_triangles: bool,
    /// Every emitted `KIND_SEGMENT` landed on the exact 1/64 px shiftable grid.
    #[doc(hidden)] pub all_on_grid: bool,
    /// At least one dashed edge was trimmed or culled against `cull_clip`.
    #[doc(hidden)] pub clip_culled: bool,
}

/// Maps a window-space cull rectangle into `origin`-relative device pixels, returning `None`
/// when culling is unbounded (`NO_CLIP`) or any input coordinate is non-finite. Preserves
/// empty/inverted clips as an empty rectangle; falls back to `None` if `f32` rounding collapses a
/// non-empty clip into an empty one.
pub(super) fn local_cull_clip(
    cull_clip: [f32; 4],
    origin: [f32; 2],
    turn_sc: Option<(f32, f32, [f32; 2])>,
) -> Option<[f32; 4]> {
    if cull_clip == crate::render::NO_CLIP
        || !cull_clip.iter().all(|v| v.is_finite())
        || !origin[0].is_finite()
        || !origin[1].is_finite()
    {
        return None;
    }
    let (cx0, cy0, cx1, cy1) = (
        f64::from(cull_clip[0]),
        f64::from(cull_clip[1]),
        f64::from(cull_clip[2]),
        f64::from(cull_clip[3]),
    );
    if cx0 >= cx1 || cy0 >= cy1 {
        return Some([0.0, 0.0, 0.0, 0.0]);
    }
    let (ox, oy) = (f64::from(origin[0]), f64::from(origin[1]));
    let out = match turn_sc {
        None => [(cx0 - ox) as f32, (cy0 - oy) as f32, (cx1 - ox) as f32, (cy1 - oy) as f32],
        Some((sin, cos, pivot)) => {
            if !sin.is_finite() || !cos.is_finite() || !pivot[0].is_finite() || !pivot[1].is_finite() {
                return None;
            }
            let (s, c, px, py) = (f64::from(sin), f64::from(cos), f64::from(pivot[0]), f64::from(pivot[1]));
            let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
            let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
            for (wx, wy) in [(cx0, cy0), (cx1, cy0), (cx1, cy1), (cx0, cy1)] {
                let (dx, dy) = (wx - px, wy - py);
                let lx = px + c * dx + s * dy - ox;
                let ly = py - s * dx + c * dy - oy;
                min_x = min_x.min(lx);
                min_y = min_y.min(ly);
                max_x = max_x.max(lx);
                max_y = max_y.max(ly);
            }
            [min_x as f32, min_y as f32, max_x as f32, max_y as f32]
        }
    };
    (out.iter().all(|v| v.is_finite()) && out[0] < out[2] && out[1] < out[3]).then_some(out)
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

/// Returns `true` when adjacent dashes along a straight edge cannot overlap each other's end caps
/// or (for sub-pixel hairlines, whose shader coverage is translucent) AA fringes.
fn dash_gaps_non_overlapping(
    dash_slice: &[f32],
    cap: LineCap,
    raw_width_px: f32,
    width_px: f32,
) -> bool {
    let hairline = raw_width_px < 1.0;
    match cap {
        LineCap::Round => {
            // Round caps extend `width_px / 2` past each endpoint (plus 0.5 px AA fringe per side
            // on translucent hairlines). Requiring every gap `>= min_gap` also prevents zero-length
            // gaps from stacking consecutive round dots at the same coordinate.
            let min_gap = if hairline { width_px + 1.0 } else { width_px };
            dash_slice.iter().skip(1).step_by(2).all(|&g| g >= min_gap)
        }
        LineCap::Butt => {
            if !hairline {
                return true;
            }
            // Sub-pixel hairlines draw at translucent `weight = raw_width_px < 1.0`, so consecutive
            // emitted Butt dashes need >= 1 px separation to avoid double-blending 0.5 px end AA
            // fringes. Zero-length gaps merge adjacent `on` intervals into one segment.
            dash_slice.iter().skip(1).step_by(2).all(|&g| g == 0.0 || g >= 1.0)
        }
        LineCap::Square => false,
    }
}

/// Attempts to emit a strictly opaque dashed `Butt`/`Round` stroke using analytical `KIND_SEGMENT`
/// instances for straight dashes, collinear runs, and single round dots, expanding only
/// corner-crossing or closed dash pieces into `KIND_TRIANGLE` instances without touching
/// `STROKE_CACHE`.
///
/// Returns `None` when the stroke must fall back to full overlap-free [`super::push_expanded_stroke`]
/// (e.g., overlapping `Round` caps where `gap < width`, or multi-edge/tight-gap sub-pixel hairlines
/// whose reduced coverage would double-blend at overlaps).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn try_push_opaque_dashed_stroke(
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
    cull_clip: [f32; 4],
    fade: [f32; 4],
) -> Option<DashedEmitFlags> {
    let raw_width_px = width * stroke_k_px;
    if !raw_width_px.is_finite()
        || raw_width_px <= 0.0
        || !origin[0].is_finite()
        || !origin[1].is_finite()
        || !k[0].is_finite()
        || !k[1].is_finite()
    {
        return Some(DashedEmitFlags { emitted_triangles: false, all_on_grid: true, clip_culled: false });
    }
    let width_px = raw_width_px.max(1.0);
    let weight = raw_width_px.min(1.0);
    let eff_fill = [fill[0] * weight, fill[1] * weight, fill[2] * weight, fill[3] * weight];
    if eff_fill[3] <= 0.0005 {
        return Some(DashedEmitFlags { emitted_triangles: false, all_on_grid: true, clip_culled: false });
    }

    let single_open = !closed && points.len() == 2;
    // Sub-pixel hairlines render with translucent coverage (`weight < 1.0`), so multi-edge or
    // closed hairlines stay on full overlap-free CPU expansion to avoid double-blending.
    if raw_width_px < 1.0 && !single_open {
        return None;
    }

    let mut scaled_buf = [0.0f32; crate::shape::MAX_STROKE_DASH_ARRAY];
    let (dash_slice, dash_offset) =
        scale_dash_pattern(style.dash_array(), style.dash_offset(), stroke_k_px, &mut scaled_buf);
    if !dash_slice.is_empty()
        && !dash_gaps_non_overlapping(dash_slice, style.cap(), raw_width_px, width_px)
    {
        return None;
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
    // When `quantize` is enabled, snap emitted `KIND_SEGMENT` endpoints onto the 1/64 px grid
    // before adding `origin` (matching `Op::Stroke` / `Op::Segment` analytical SDF AA and ensuring
    // bit-exact `PaintKeep` scroll-shift translation).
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

    let local_clip = if dash_slice.is_empty() { None } else { local_cull_clip(cull_clip, origin, turn_sc) };
    let mut all_on_grid = pad_on_grid;
    if single_open {
        let local = [to_local(points[0]), to_local(points[1])];
        let before = out.len();
        let mut empty_v = Vec::new();
        let mut empty_t = Vec::new();
        let (ok, mut clip_culled) = crate::shape::expand_opaque_dashed_stroke_clipped_into(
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
            local_clip,
        );
        if !ok {
            out.truncate(before);
            all_on_grid = pad_on_grid;
            clip_culled = false;
            if round || local[0] != local[1] {
                emit_seg(out, &mut all_on_grid, local[0], local[1]);
            }
        }
        return Some(DashedEmitFlags { emitted_triangles: false, all_on_grid, clip_culled });
    }

    let mut emitted_triangles = false;
    let mut clip_culled = false;
    with_paint_stroke_scratch(|scratch| {
        scratch.local_px.clear();
        scratch.local_px.reserve(points.len());
        for &pt in points {
            scratch.local_px.push(to_local(pt));
        }
        let (_, culled) = crate::shape::expand_opaque_dashed_stroke_clipped_into(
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
            local_clip,
        );
        clip_culled = culled;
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
    Some(DashedEmitFlags { emitted_triangles, all_on_grid, clip_culled })
}
