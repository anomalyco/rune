//! Analytic 2D convex polygon and polyline clipping helpers for [`ShapeSink`](super::ShapeSink).

use rune_shape::{FillRule, Path, triangulate_compound, triangulate_compound_in_bounds};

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

/// World-space clip or track-matte region stored on [`ShapeSink`](super::ShapeSink)'s clip stack.
pub(super) enum ClipRegion {
    /// Fast path: single CCW-normalized convex polygon ring (pooled in `spare_rings`).
    Convex(Vec<[f32; 2]>),
    /// General concave, multi-outline, or hole-bearing region decomposed into disjoint CCW
    /// triangles via [`rune_shape::triangulate_compound`].
    Triangles(Vec<[[f32; 2]; 3]>),
    /// Inverted single CCW-normalized convex polygon (`AlphaInverted` fast path).
    InvertedConvex {
        ring: Vec<[f32; 2]>,
        bbox: [f32; 4],
    },
    /// Inverted general region (`AlphaInverted` for concave or multi-outline mattes).
    Inverted {
        contours: Vec<Vec<[f32; 2]>>,
        rule: FillRule,
        tris: Vec<[[f32; 2]; 3]>,
        bbox: [f32; 4],
    },
}

impl ClipRegion {
    /// Returns any pooled convex ring owned by `self` to `spare_rings`.
    #[inline]
    pub(super) fn recycle(self, spare_rings: &mut Vec<Vec<[f32; 2]>>) {
        match self {
            Self::Convex(ring) | Self::InvertedConvex { ring, .. } => {
                recycle_ring(ring, spare_rings);
            }
            Self::Triangles(_) | Self::Inverted { .. } => {}
        }
    }

    /// Extracts an owned convex ring for bounded scratch trimming.
    #[inline]
    pub(super) fn into_ring(self) -> Option<Vec<[f32; 2]>> {
        match self {
            Self::Convex(ring) | Self::InvertedConvex { ring, .. } => Some(ring),
            Self::Triangles(_) | Self::Inverted { .. } => None,
        }
    }
}

#[inline]
fn poly_bbox(pts: &[[f32; 2]]) -> [f32; 4] {
    let (mut x0, mut y0, mut x1, mut y1) =
        (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for &[x, y] in pts {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    [x0, y0, x1, y1]
}

#[inline]
fn bbox_overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

#[inline]
fn poly_area2_abs(pts: &[[f32; 2]]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut area2 = 0.0f64;
    let mut prev = pts[pts.len() - 1];
    for &curr in pts {
        area2 += (prev[0] as f64) * (curr[1] as f64) - (curr[0] as f64) * (prev[1] as f64);
        prev = curr;
    }
    if area2.is_finite() { area2.abs() } else { 0.0 }
}

fn ccw_triangles(verts: &[[f32; 2]], tris: &[([usize; 3], u32)]) -> Vec<[[f32; 2]; 3]> {
    let mut out = Vec::with_capacity(tris.len());
    for &([ia, ib, ic], _) in tris {
        let (Some(&a), Some(&b), Some(&c)) = (verts.get(ia), verts.get(ib), verts.get(ic)) else {
            continue;
        };
        if !(a[0].is_finite()
            && a[1].is_finite()
            && b[0].is_finite()
            && b[1].is_finite()
            && c[0].is_finite()
            && c[1].is_finite())
        {
            continue;
        }
        let cr = cross2(a, b, c);
        if !cr.is_finite() || cr.abs() <= 1e-6 {
            continue;
        }
        if cr > 0.0 {
            out.push([a, b, c]);
        } else {
            out.push([a, c, b]);
        }
    }
    out
}

/// Extracts a world-space [`ClipRegion`] from `path` (convex, concave, multi-outline, or inverted),
/// reusing `spare_rings` on the single-convex fast path. Returns `None` when `path` is empty,
/// degenerate, or non-finite.
pub(super) fn extract_clip_region_into(
    path: &Path,
    rule: FillRule,
    world_transform: Affine2,
    inverted: bool,
    spare_rings: &mut Vec<Vec<[f32; 2]>>,
) -> Option<ClipRegion> {
    if !world_transform.is_finite() {
        return None;
    }
    let valid_count = path.subpaths.iter().filter(|s| s.points.len() >= 3).count();
    if valid_count == 0 {
        return None;
    }
    let eff_inverted = inverted ^ rule.is_inverse();
    let base_rule = rule.non_inverse();
    if valid_count == 1
        && let Some(ring) = extract_convex_clip_into(path, world_transform, spare_rings)
    {
        return Some(if eff_inverted {
            let bbox = poly_bbox(&ring);
            ClipRegion::InvertedConvex { ring, bbox }
        } else {
            ClipRegion::Convex(ring)
        });
    }
    let mut contours: Vec<Vec<[f32; 2]>> = Vec::with_capacity(valid_count);
    let (mut x0, mut y0, mut x1, mut y1) =
        (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for sub in &path.subpaths {
        if sub.points.len() < 3 {
            continue;
        }
        let mut pts = Vec::with_capacity(sub.points.len());
        for &p in &sub.points {
            let q = world_transform.transform_point(p);
            if !q[0].is_finite() || !q[1].is_finite() {
                return None;
            }
            if pts.last().is_none_or(|&prev| dist_sq(prev, q) > CLIP_DEDUP_SQ) {
                x0 = x0.min(q[0]);
                y0 = y0.min(q[1]);
                x1 = x1.max(q[0]);
                y1 = y1.max(q[1]);
                pts.push(q);
            }
        }
        while pts.len() > 2 && dist_sq(pts[0], pts[pts.len() - 1]) <= CLIP_DEDUP_SQ {
            pts.pop();
        }
        if pts.len() >= 3 {
            contours.push(pts);
        }
    }
    if contours.is_empty() {
        return None;
    }
    let (verts, raw_tris) = triangulate_compound(&contours, base_rule);
    let tris = ccw_triangles(&verts, &raw_tris);
    if tris.is_empty() {
        return None;
    }
    Some(if eff_inverted {
        ClipRegion::Inverted { contours, rule: base_rule, tris, bbox: [x0, y0, x1, y1] }
    } else {
        ClipRegion::Triangles(tris)
    })
}

fn subtract_convex_from_poly(
    poly: &[[f32; 2]],
    ring: &[[f32; 2]],
    out: &mut Vec<Vec<[f32; 2]>>,
    clip_a: &mut Vec<[f32; 2]>,
    clip_b: &mut Vec<[f32; 2]>,
) {
    let mut rem = poly.to_vec();
    let cn = ring.len();
    for i in 0..cn {
        let a = ring[i];
        let b = ring[(i + 1) % cn];
        // Keep the half-plane outside CCW edge `a -> b`.
        clip_poly_edge(&rem, b, a, clip_a);
        if clip_a.len() >= 3 && poly_area2_abs(clip_a) > 1e-6 {
            out.push(clip_a.clone());
        }
        // Continue carving only the portion inside `a -> b`.
        clip_poly_edge(&rem, a, b, clip_b);
        if clip_b.len() < 3 || poly_area2_abs(clip_b) <= 1e-6 {
            return;
        }
        std::mem::swap(&mut rem, clip_b);
    }
}

/// Clips `poly` against `region`, appending every surviving non-degenerate polygon (preserving
/// `poly`'s winding direction) to `out`.
pub(super) fn clip_poly_against_region(
    poly: &[[f32; 2]],
    region: &ClipRegion,
    out: &mut Vec<Vec<[f32; 2]>>,
    clip_a: &mut Vec<[f32; 2]>,
    clip_b: &mut Vec<[f32; 2]>,
) {
    if poly.len() < 3 {
        return;
    }
    match region {
        ClipRegion::Convex(ring) => {
            clip_poly_against_convex_with(poly, ring, clip_a, clip_b);
            if clip_a.len() >= 3 && poly_area2_abs(clip_a) > 1e-6 {
                out.push(clip_a.clone());
            }
        }
        ClipRegion::Triangles(tris) => {
            let pb = poly_bbox(poly);
            for tri in tris {
                if !bbox_overlaps(pb, poly_bbox(tri)) {
                    continue;
                }
                clip_poly_against_convex_with(poly, tri, clip_a, clip_b);
                if clip_a.len() >= 3 && poly_area2_abs(clip_a) > 1e-6 {
                    out.push(clip_a.clone());
                }
            }
        }
        ClipRegion::InvertedConvex { ring, bbox } => {
            if !bbox_overlaps(poly_bbox(poly), *bbox) {
                out.push(poly.to_vec());
                return;
            }
            subtract_convex_from_poly(poly, ring, out, clip_a, clip_b);
        }
        ClipRegion::Inverted { contours, rule, bbox, .. } => {
            let pb = poly_bbox(poly);
            if !bbox_overlaps(pb, *bbox) {
                out.push(poly.to_vec());
                return;
            }
            let (verts, raw_tris) = triangulate_compound_in_bounds(contours, rule.inverted(), pb);
            for tri in ccw_triangles(&verts, &raw_tris) {
                if !bbox_overlaps(pb, poly_bbox(&tri)) {
                    continue;
                }
                clip_poly_against_convex_with(poly, &tri, clip_a, clip_b);
                if clip_a.len() >= 3 && poly_area2_abs(clip_a) > 1e-6 {
                    out.push(clip_a.clone());
                }
            }
        }
    }
}

fn clip_segment_interval(p0: [f32; 2], p1: [f32; 2], clip: &[[f32; 2]]) -> Option<(f32, f32)> {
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
    (t1 > t0 + 1e-6).then_some((t0, t1))
}

#[inline]
fn lerp_pt(p0: [f32; 2], p1: [f32; 2], t: f32) -> [f32; 2] {
    [p0[0] + (p1[0] - p0[0]) * t, p0[1] + (p1[1] - p0[1]) * t]
}

fn merge_intervals(intervals: &mut Vec<(f32, f32)>) {
    if intervals.len() <= 1 {
        return;
    }
    rune_core::sort::small_sort_unstable_by(intervals, |a, b| a.0.total_cmp(&b.0).is_lt());
    let mut write = 0usize;
    for i in 1..intervals.len() {
        let next = intervals[i];
        if next.0 <= intervals[write].1 + 1e-5 {
            intervals[write].1 = intervals[write].1.max(next.1);
        } else {
            write += 1;
            intervals[write] = next;
        }
    }
    intervals.truncate(write + 1);
}

/// Clips segment `(p0, p1)` against `region`, appending surviving sub-segments to `out`.
pub(super) fn clip_segment_against_region(
    p0: [f32; 2],
    p1: [f32; 2],
    region: &ClipRegion,
    out: &mut Vec<([f32; 2], [f32; 2])>,
) {
    match region {
        ClipRegion::Convex(ring) => {
            if let Some(seg) = clip_segment_against_convex(p0, p1, ring) {
                out.push(seg);
            }
        }
        ClipRegion::InvertedConvex { ring, .. } => {
            let Some((t0, t1)) = clip_segment_interval(p0, p1, ring) else {
                out.push((p0, p1));
                return;
            };
            if t0 > 1e-6 {
                out.push((p0, lerp_pt(p0, p1, t0)));
            }
            if t1 < 1.0 - 1e-6 {
                out.push((lerp_pt(p0, p1, t1), p1));
            }
        }
        ClipRegion::Triangles(tris) => {
            let mut spans = Vec::new();
            for tri in tris {
                if let Some(iv) = clip_segment_interval(p0, p1, tri) {
                    spans.push(iv);
                }
            }
            merge_intervals(&mut spans);
            for (t0, t1) in spans {
                out.push((lerp_pt(p0, p1, t0), lerp_pt(p0, p1, t1)));
            }
        }
        ClipRegion::Inverted { tris, .. } => {
            let mut spans = Vec::new();
            for tri in tris {
                if let Some(iv) = clip_segment_interval(p0, p1, tri) {
                    spans.push(iv);
                }
            }
            merge_intervals(&mut spans);
            let mut cur = 0.0f32;
            for (t0, t1) in spans {
                if t0 > cur + 1e-6 {
                    out.push((lerp_pt(p0, p1, cur), lerp_pt(p0, p1, t0)));
                }
                cur = cur.max(t1);
            }
            if cur < 1.0 - 1e-6 {
                out.push((lerp_pt(p0, p1, cur), p1));
            }
        }
    }
}
