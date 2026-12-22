//! Analytic 2D convex polygon and polyline clipping helpers for [`ShapeSink`](super::ShapeSink).

use rune_shape::Path;

use super::morph::take_points;
use super::sink::recycle_ring;
use super::transform::Affine2;

const CLIP_EPS: f64 = 1e-5;
const CLIP_CONVEX_EPS: f64 = 1e-3;
const CLIP_DEDUP_SQ: f32 = 1e-10;


#[inline]
fn cross2(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f64 {
    (b[0] as f64 - a[0] as f64) * (c[1] as f64 - a[1] as f64)
        - (b[1] as f64 - a[1] as f64) * (c[0] as f64 - a[0] as f64)
}

#[inline]
pub(super) fn dist_sq(a: [f32; 2], b: [f32; 2]) -> f32 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    dx * dx + dy * dy
}

fn fill_convex_clip(points: &[[f32; 2]], world_transform: Affine2, pts: &mut Vec<[f32; 2]>) -> bool {
    pts.clear();
    for &p in points {
        let q = world_transform.transform_point(p);
        if !q[0].is_finite() || !q[1].is_finite() {
            return false;
        }
        if pts.last().is_none_or(|&prev| dist_sq(prev, q) > CLIP_DEDUP_SQ) {
            pts.push(q);
        }
    }
    while pts.len() > 2 && dist_sq(pts[0], pts[pts.len() - 1]) <= CLIP_DEDUP_SQ {
        pts.pop();
    }
    if pts.len() < 3 {
        return false;
    }
    let mut area2 = 0.0f64;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        area2 += (a[0] as f64) * (b[1] as f64) - (b[0] as f64) * (a[1] as f64);
    }
    if !area2.is_finite() || area2.abs() <= 1e-6 {
        return false;
    }
    if area2 < 0.0 {
        pts.reverse();
    }
    let n = pts.len();
    for i in 0..n {
        if cross2(pts[i], pts[(i + 1) % n], pts[(i + 2) % n]) < -CLIP_CONVEX_EPS {
            return false;
        }
    }
    true
}

/// Extracts a CCW-normalized convex polygon ring in world space from `path`, reusing a buffer from
/// `spare_rings` and returning it when `path` is empty, degenerate, non-finite, or concave.
pub(super) fn extract_convex_clip_into(
    path: &Path,
    world_transform: Affine2,
    spare_rings: &mut Vec<Vec<[f32; 2]>>,
) -> Option<Vec<[f32; 2]>> {
    if !world_transform.is_finite() {
        return None;
    }
    let sub = path.subpaths.iter().find(|s| s.points.len() >= 3)?;
    let mut pts = take_points(spare_rings, sub.points.len());
    if fill_convex_clip(&sub.points, world_transform, &mut pts) {
        Some(pts)
    } else {
        recycle_ring(pts, spare_rings);
        None
    }
}

#[inline]
fn push_intersection(
    prev: [f32; 2],
    curr: [f32; 2],
    prev_d: f64,
    curr_d: f64,
    out: &mut Vec<[f32; 2]>,
) {
    let denom = prev_d - curr_d;
    if denom.abs() > 1e-12 {
        let t = (prev_d / denom).clamp(0.0, 1.0) as f32;
        out.push([prev[0] + (curr[0] - prev[0]) * t, prev[1] + (curr[1] - prev[1]) * t]);
    }
}

#[inline]
fn clip_poly_edge(src: &[[f32; 2]], a: [f32; 2], b: [f32; 2], out: &mut Vec<[f32; 2]>) {
    out.clear();
    out.reserve(src.len() + 2);
    let mut prev = src[src.len() - 1];
    let mut prev_d = cross2(a, b, prev);
    for &curr in src {
        let curr_d = cross2(a, b, curr);
        let prev_in = prev_d >= -CLIP_EPS;
        let curr_in = curr_d >= -CLIP_EPS;
        if curr_in {
            if !prev_in {
                push_intersection(prev, curr, prev_d, curr_d, out);
            }
            out.push(curr);
        } else if prev_in {
            push_intersection(prev, curr, prev_d, curr_d, out);
        }
        prev = curr;
        prev_d = curr_d;
    }
}

/// Clips `poly` against CCW convex polygon `clip` into `out`, reusing `tmp` as ping-pong scratch.
pub(crate) fn clip_poly_against_convex_with(
    poly: &[[f32; 2]],
    clip: &[[f32; 2]],
    out: &mut Vec<[f32; 2]>,
    tmp: &mut Vec<[f32; 2]>,
) {
    out.clear();
    if poly.len() < 3 {
        return;
    }
    let cn = clip.len();
    if cn == 0 {
        out.extend_from_slice(poly);
        return;
    }
    // Seed `out` directly from `poly` on the first edge, then ping-pong with `tmp`.
    clip_poly_edge(poly, clip[0], clip[1 % cn], out);
    for i in 1..cn {
        if out.len() < 3 {
            out.clear();
            return;
        }
        std::mem::swap(out, tmp);
        clip_poly_edge(tmp, clip[i], clip[(i + 1) % cn], out);
    }
    if out.len() < 3 {
        out.clear();
    }
}

/// Clips `poly` in place against CCW convex polygon `clip`, ping-ponging with `scratch`.
pub(crate) fn clip_poly_against_convex_in_place(
    poly: &mut Vec<[f32; 2]>,
    clip: &[[f32; 2]],
    scratch: &mut Vec<[f32; 2]>,
) {
    let cn = clip.len();
    for i in 0..cn {
        if poly.len() < 3 {
            poly.clear();
            return;
        }
        clip_poly_edge(poly, clip[i], clip[(i + 1) % cn], scratch);
        std::mem::swap(poly, scratch);
    }
    if poly.len() < 3 {
        poly.clear();
    }
}

pub(super) fn clip_segment_against_convex(
    p0: [f32; 2],
    p1: [f32; 2],
    clip: &[[f32; 2]],
) -> Option<([f32; 2], [f32; 2])> {
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    let cn = clip.len();
    for i in 0..cn {
        let a = clip[i];
        let b = clip[(i + 1) % cn];
        let d0 = cross2(a, b, p0);
        let d1 = cross2(a, b, p1);
        let denom = d1 - d0;
        if denom.abs() <= 1e-12 {
            if d0 < -CLIP_EPS {
                return None;
            }
            continue;
        }
        let t = -d0 / denom;
        if denom > 0.0 {
            t0 = t0.max(t);
        } else {
            t1 = t1.min(t);
        }
        if t0 > t1 + 1e-9 {
            return None;
        }
    }
    let t0 = t0.clamp(0.0, 1.0) as f32;
    let t1 = t1.clamp(0.0, 1.0) as f32;
    if t1 <= t0 + 1e-6 {
        return None;
    }
    Some((
        [p0[0] + (p1[0] - p0[0]) * t0, p0[1] + (p1[1] - p0[1]) * t0],
        [p0[0] + (p1[0] - p0[0]) * t1, p0[1] + (p1[1] - p0[1]) * t1],
    ))
}
