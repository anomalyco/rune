//! Direct-rotated plain leaf box geometry (`push_rotated_box`) emitted without opening an
//! offscreen turned `Kind::Layer`.

use crate::render::{Instance, KIND_SEGMENT};

/// Emits directly rotated geometry for a plain leaf box (`fill` and/or uniform solid `border`)
/// in device pixels, rotating clockwise by `direct_turn.0` radians about `direct_turn.1` without
/// opening an offscreen turned `Kind::Layer`.
///
/// Exact pills/circles and sharp rectangles of at least 1 device px emit a single analytical
/// `KIND_SEGMENT` (identical SDF to `sd_rounded`); other rounded or per-corner radii emit
/// anti-aliased `KIND_TRIANGLE` meshes whose corner clamping matches `sd_rounded`
/// (`r.clamp(0.0, min(w, h) * 0.5)`). Solid borders emit an even-odd compound ring, shrinking the
/// fill under an opaque border by `bw * 0.5` to prevent outer AA fringe bleed (`border_over`).
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn push_rotated_box(
    out: &mut Vec<Instance>,
    rect: [f32; 4],
    radii: [f32; 4],
    fill: [f32; 4],
    border: [f32; 4],
    bw: f32,
    opacity: f32,
    direct_turn: (f32, [f32; 2]),
    clip: [f32; 4],
    fade: [f32; 4],
) {
    let [x, y, w, h] = rect;
    if !(w > 0.0 && h > 0.0 && x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
        return;
    }
    let has_fill = fill[3] > 0.0005;
    let has_border = bw > 0.0 && border[3] > 0.0005;
    if !has_fill && !has_border {
        return;
    }
    let (angle, pivot) = direct_turn;
    let (sin, cos) = angle.sin_cos();
    // Triangulate in box-local `[0, 0, w, h]` coordinates for full f32 precision far from the
    // viewport origin, then translate and rotate each vertex around `pivot`.
    let at = |p: [f32; 2]| {
        let (dx, dy) = (x + p[0] - pivot[0], y + p[1] - pivot[1]);
        [pivot[0] + cos * dx - sin * dy, pivot[1] + sin * dx + cos * dy]
    };
    let half_min = w.min(h) * 0.5;
    let clamped = radii.map(|v| if v.is_finite() { v.clamp(0.0, half_min) } else { 0.0 });
    let local = [0.0, 0.0, w, h];
    let opaque_border = has_border && (border[3] / opacity.clamp(1e-6, 1.0)) > 0.999;
    let (inner_rect, inner_radii) = if has_border {
        super::super::border::inset_box(local, clamped, [bw; 4])
    } else {
        ([0.0; 4], [0.0; 4])
    };
    let border_has_hole = has_border && inner_rect[2] > 0.0 && inner_rect[3] > 0.0;

    if has_fill && !(opaque_border && !border_has_hole) {
        let (fill_rect, fill_radii) = if opaque_border {
            super::super::border::inset_box(local, clamped, [bw * 0.5; 4])
        } else {
            (local, clamped)
        };
        if fill_rect[2] > 0.0 && fill_rect[3] > 0.0 {
            let match_border_poly = has_border && (!opaque_border || bw < 1.0);
            if match_border_poly || !try_push_rotated_segment(out, fill_rect, fill_radii, fill, &at, clip, fade) {
                let pts = crate::shape::rounded_rect_points(fill_rect, fill_radii);
                let tris = crate::shape::triangulate(&pts);
                super::push_triangles(out, &pts, &tris, true, at, |_| fill, clip, fade);
            }
        }
    }

    if has_border {
        if border_has_hole {
            let outer = crate::shape::rounded_rect_points(local, clamped);
            let inner = crate::shape::rounded_rect_points(inner_rect, inner_radii);
            let (verts, tris) = crate::shape::triangulate_compound(&[outer, inner], crate::shape::FillRule::EvenOdd);
            super::push_triangles(out, &verts, &tris, true, at, |_| border, clip, fade);
        } else if !try_push_rotated_segment(out, local, clamped, border, &at, clip, fade) {
            let pts = crate::shape::rounded_rect_points(local, clamped);
            let tris = crate::shape::triangulate(&pts);
            super::push_triangles(out, &pts, &tris, true, at, |_| border, clip, fade);
        }
    }
}

/// Emits one exact analytical `KIND_SEGMENT` for a rotated pill/circle or sharp rectangle whose
/// minor axis is at least 1 device pixel (`radii` must already be clamped to `[0, min(w, h)/2]`).
fn try_push_rotated_segment(
    out: &mut Vec<Instance>,
    rect: [f32; 4],
    radii: [f32; 4],
    fill: [f32; 4],
    at: &impl Fn([f32; 2]) -> [f32; 2],
    clip: [f32; 4],
    fade: [f32; 4],
) -> bool {
    let [x, y, w, h] = rect;
    let min_dim = w.min(h);
    // Below 1 device px, `KIND_SEGMENT` clamps half-width to 0.5 and scales alpha by `min_dim`;
    // fall back to triangles there to keep exact sub-pixel coverage.
    if min_dim < 1.0 {
        return false;
    }
    let hw = min_dim * 0.5;
    let is_pill = radii.iter().all(|&r| r >= hw - 1e-4);
    let is_sharp = radii == [0.0; 4];
    if !is_pill && !is_sharp {
        return false;
    }
    let (a, b, bounds) = if is_pill {
        let (ua, ub) = if w >= h {
            ([x + hw, y + hw], [x + w - hw, y + hw])
        } else {
            ([x + hw, y + hw], [x + hw, y + h - hw])
        };
        let (a, b) = (at(ua), at(ub));
        let pad = hw + 1.0;
        let (x0, y0) = (a[0].min(b[0]) - pad, a[1].min(b[1]) - pad);
        (a, b, [x0, y0, a[0].max(b[0]) + pad - x0, a[1].max(b[1]) + pad - y0])
    } else {
        let (ua, ub) = if w >= h {
            ([x, y + hw], [x + w, y + hw])
        } else {
            ([x + hw, y], [x + hw, y + h])
        };
        let (a, b) = (at(ua), at(ub));
        let corners = [at([x, y]), at([x + w, y]), at([x + w, y + h]), at([x, y + h])];
        let x0 = corners.iter().fold(f32::INFINITY, |m, p| m.min(p[0])) - 1.0;
        let y0 = corners.iter().fold(f32::INFINITY, |m, p| m.min(p[1])) - 1.0;
        let x1 = corners.iter().fold(f32::NEG_INFINITY, |m, p| m.max(p[0])) + 1.0;
        let y1 = corners.iter().fold(f32::NEG_INFINITY, |m, p| m.max(p[1])) + 1.0;
        (a, b, [x0, y0, x1 - x0, y1 - y0])
    };
    out.push(Instance {
        rect: bounds,
        radii: [a[0], a[1], b[0], b[1]],
        fill,
        border: [0.0; 4],
        params: [hw, KIND_SEGMENT, if is_pill { 1.0 } else { 0.0 }, 1.0],
        uv: [0.0; 4],
        clip,
        fade: crate::render::pack_fade(fade, clip, clip),
    });
    true
}
