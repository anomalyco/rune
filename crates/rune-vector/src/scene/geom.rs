//! Crate-internal shape-leaf extensions and Lottie geometry builders (polystars, rounded corners,
//! scale-aware Bézier/ellipse/rect flattening, and top-right rectangle orientation).

#![cfg_attr(not(feature = "json"), allow(dead_code))]

use std::f32::consts::{FRAC_PI_2, TAU};
use std::sync::Arc;

use rune_shape::{Gradient as ShapeGradient, Path, Subpath};

use crate::style::max_dur;
use crate::track::{Track, TrackActivity};

/// Embedded raster image payload on a [`VectorShape`](crate::VectorShape).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ImageLeaf {
    pub(crate) bytes: Arc<[u8]>,
    pub(crate) size: [f32; 2],
}

/// Trim-path tracks shared by Lottie fills and strokes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TrimTracks {
    pub(crate) start: Track<f32>,
    pub(crate) end: Track<f32>,
    pub(crate) offset: Track<f32>,
    pub(crate) simultaneous: bool,
}

/// Animated Bodymovin polystar (`sr`) evaluated at sample time `t`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PolyStarSpec {
    pub(crate) is_star: bool,
    pub(crate) points: Track<f32>,
    pub(crate) outer_radius: Track<f32>,
    pub(crate) inner_radius: Track<f32>,
    pub(crate) outer_round: Track<f32>,
    pub(crate) inner_round: Track<f32>,
    pub(crate) round_corners: Option<Track<f32>>,
    pub(crate) reverse: bool,
    pub(crate) flatten_scale: f32,
}

impl PolyStarSpec {
    pub(crate) fn duration(&self) -> f32 {
        let mut d = [
            self.points.duration(),
            self.outer_radius.duration(),
            self.inner_radius.duration(),
            self.outer_round.duration(),
            self.inner_round.duration(),
        ]
        .into_iter()
        .fold(0.0, max_dur);
        if let Some(rc) = &self.round_corners {
            d = max_dur(d, rc.duration());
        }
        d
    }

    pub(crate) fn is_constant(&self) -> bool {
        self.points.is_constant()
            && self.outer_radius.is_constant()
            && self.inner_radius.is_constant()
            && self.outer_round.is_constant()
            && self.inner_round.is_constant()
            && self.round_corners.as_ref().is_none_or(Track::is_constant)
    }

    pub(crate) fn activity_at(&self, t: f64, forward: bool) -> TrackActivity {
        let mut act = self
            .points
            .activity_at(t, forward)
            .merge(self.outer_radius.activity_at(t, forward), forward)
            .merge(self.inner_radius.activity_at(t, forward), forward)
            .merge(self.outer_round.activity_at(t, forward), forward)
            .merge(self.inner_round.activity_at(t, forward), forward);
        if let Some(rc) = &self.round_corners {
            act = act.merge(rc.activity_at(t, forward), forward);
        }
        act
    }

    pub(crate) fn sample_path(&self, t: f64, extra_scale: f32) -> Path {
        let scale = (self.flatten_scale.max(extra_scale)).clamp(1.0, 256.0);
        let rc = self.round_corners.as_ref().map_or(0.0, |r| r.sample(t).max(0.0));
        build_polystar_path(
            self.is_star,
            self.points.sample(t),
            self.outer_radius.sample(t),
            self.inner_radius.sample(t),
            self.outer_round.sample(t),
            self.inner_round.sample(t),
            rc,
            self.reverse,
            scale,
        )
    }
}

/// Builds a flattened Bodymovin polystar (`sy: 1`) or polygon (`sy: 2`) matching lottie-web's
/// `StarShapeProperty.js`, including `os`/`is` roundness (0..1) and optional `rd` corner rounding.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_polystar_path(
    is_star: bool,
    raw_pts: f32,
    outer_r: f32,
    inner_r: f32,
    outer_round: f32,
    inner_round: f32,
    round_corners: f32,
    reverse: bool,
    scale: f32,
) -> Path {
    if !raw_pts.is_finite() || !outer_r.is_finite() || outer_r <= 0.0 {
        return Path::new();
    }
    let dir = if reverse { -1.0f32 } else { 1.0f32 };
    let mut verts: Vec<[f32; 2]> = Vec::new();
    let mut ins: Vec<[f32; 2]> = Vec::new();
    let mut outs: Vec<[f32; 2]> = Vec::new();

    if !is_star {
        let num = (raw_pts.floor() as isize).clamp(3, 256) as usize;
        let angle = TAU / num as f32;
        let rad = outer_r.max(0.0);
        let round = if outer_round.is_finite() { outer_round } else { 0.0 };
        let perim = TAU * rad / (num as f32 * 4.0);
        let mut cur_ang = -FRAC_PI_2;
        for _ in 0..num {
            let (s, c) = cur_ang.sin_cos();
            let (x, y) = (rad * c, rad * s);
            let (ox, oy) = (-perim * s * round * dir, perim * c * round * dir);
            verts.push([x, y]);
            ins.push([-ox, -oy]);
            outs.push([ox, oy]);
            cur_ang += angle * dir;
        }
    } else {
        // Matches lottie-web's `convertStarToPath`: floor fractional point counts and scale
        // roundness handles by `2π / (4 * points)` (e.g. ~0.314 for a 5-point star).
        let num = (raw_pts.floor() as isize).clamp(3, 256) as usize;
        let pts = num as f32;
        let half_angle = TAU / (pts * 2.0);
        let round_scale = TAU / (pts * 4.0);
        let or_v = outer_r.max(0.0);
        let ir_v = if inner_r.is_finite() { inner_r.max(0.0) } else { 0.0 };
        let os_v = if outer_round.is_finite() { outer_round } else { 0.0 };
        let is_v = if inner_round.is_finite() { inner_round } else { 0.0 };
        let mut cur_ang = -FRAC_PI_2;
        let total = num * 2;
        for i in 0..total {
            let is_outer = i % 2 == 0;
            let rad = if is_outer { or_v } else { ir_v };
            let round = if is_outer { os_v } else { is_v };
            let (s, c) = cur_ang.sin_cos();
            let (x, y) = (rad * c, rad * s);
            let cp = rad * round * round_scale;
            let (ox, oy) = (-s * cp * dir, c * cp * dir);
            verts.push([x, y]);
            ins.push([-ox, -oy]);
            outs.push([ox, oy]);
            cur_ang += half_angle * dir;
        }
    }

    if round_corners.is_finite() && round_corners > 1e-4 {
        let (rv, ri, ro) = round_bezier_corners(&verts, &ins, &outs, true, round_corners);
        verts = rv;
        ins = ri;
        outs = ro;
    }
    flatten_bezier_scaled(&verts, &ins, &outs, true, scale)
}

/// Applies lottie-web's `RoundCornersModifier` to sharp vertices (`in == 0 && out == 0`).
pub(crate) fn round_bezier_corners(
    verts: &[[f32; 2]],
    ins: &[[f32; 2]],
    outs: &[[f32; 2]],
    closed: bool,
    radius: f32,
) -> (Vec<[f32; 2]>, Vec<[f32; 2]>, Vec<[f32; 2]>) {
    const ROUND_CORNER: f32 = 0.5519;
    let n = verts.len();
    if n < 3 || !radius.is_finite() || radius <= 1e-4 {
        return (verts.to_vec(), ins.to_vec(), outs.to_vec());
    }
    let mut nv = Vec::with_capacity(n * 2);
    let mut ni = Vec::with_capacity(n * 2);
    let mut no = Vec::with_capacity(n * 2);
    for i in 0..n {
        let is_end = !closed && (i == 0 || i + 1 == n);
        let sharp = ins[i][0].abs() <= 1e-5
            && ins[i][1].abs() <= 1e-5
            && outs[i][0].abs() <= 1e-5
            && outs[i][1].abs() <= 1e-5;
        if is_end || !sharp {
            nv.push(verts[i]);
            ni.push(ins[i]);
            no.push(outs[i]);
            continue;
        }
        let prev = verts[if i == 0 { n - 1 } else { i - 1 }];
        let cur = verts[i];
        let next = verts[if i + 1 == n { 0 } else { i + 1 }];
        let d1 = (prev[0] - cur[0]).hypot(prev[1] - cur[1]);
        let d2 = (next[0] - cur[0]).hypot(next[1] - cur[1]);
        if d1 <= 1e-5 || d2 <= 1e-5 {
            nv.push(cur);
            ni.push([0.0; 2]);
            no.push([0.0; 2]);
            continue;
        }
        let k1 = (d1 * 0.5).min(radius) / d1;
        let k2 = (d2 * 0.5).min(radius) / d2;
        let va = [cur[0] + (prev[0] - cur[0]) * k1, cur[1] + (prev[1] - cur[1]) * k1];
        let vb = [cur[0] + (next[0] - cur[0]) * k2, cur[1] + (next[1] - cur[1]) * k2];
        nv.push(va);
        ni.push([0.0; 2]);
        no.push([(cur[0] - va[0]) * ROUND_CORNER, (cur[1] - va[1]) * ROUND_CORNER]);
        nv.push(vb);
        ni.push([(cur[0] - vb[0]) * ROUND_CORNER, (cur[1] - vb[1]) * ROUND_CORNER]);
        no.push([0.0; 2]);
    }
    (nv, ni, no)
}

/// Flattens a cubic Bézier contour at `scale` (accounting for ancestor scaling).
pub(crate) fn flatten_bezier_scaled(
    verts: &[[f32; 2]],
    ins: &[[f32; 2]],
    outs: &[[f32; 2]],
    closed: bool,
    scale: f32,
) -> Path {
    let n = verts.len();
    if n == 0 {
        return Path::new();
    }
    let sc = if scale.is_finite() { scale.clamp(1.0, 256.0) } else { 1.0 };
    let seg_count = if closed && n > 1 { n } else { n.saturating_sub(1) };
    let mut pts = Vec::with_capacity(n * 4);
    pts.push(verts[0]);
    for idx in 0..seg_count {
        let next = (idx + 1) % n;
        let (p0, p1) = (verts[idx], verts[next]);
        let (o, i) = (outs[idx], ins[next]);
        let is_line = o[0].abs() <= 1e-6 && o[1].abs() <= 1e-6 && i[0].abs() <= 1e-6 && i[1].abs() <= 1e-6;
        let is_closing = closed && idx + 1 == seg_count;
        if is_line {
            if !is_closing {
                pts.push(p1);
            }
            continue;
        }
        let c1 = [p0[0] + o[0], p0[1] + o[1]];
        let c2 = [p1[0] + i[0], p1[1] + i[1]];
        let poly_len = ((c1[0] - p0[0]).hypot(c1[1] - p0[1])
            + (c2[0] - c1[0]).hypot(c2[1] - c1[1])
            + (p1[0] - c2[0]).hypot(p1[1] - c2[1]))
            * sc;
        let steps = if poly_len.is_finite() {
            ((poly_len / 0.1).sqrt() * 0.5).ceil().clamp(4.0, 128.0) as usize
        } else {
            8
        };
        let last_k = if is_closing { steps - 1 } else { steps };
        for k in 1..=last_k {
            if k == steps {
                pts.push(p1);
            } else {
                let u = k as f32 / steps as f32;
                let inv = 1.0 - u;
                let (b0, b1, b2, b3) = (inv * inv * inv, 3.0 * inv * inv * u, 3.0 * inv * u * u, u * u * u);
                pts.push([
                    b0 * p0[0] + b1 * c1[0] + b2 * c2[0] + b3 * p1[0],
                    b0 * p0[1] + b1 * c1[1] + b2 * c2[1] + b3 * p1[1],
                ]);
            }
        }
    }
    Path { subpaths: vec![Subpath { points: pts, closed }] }
}

/// Rotates a clockwise rounded-rect polygon (from `rune_shape::rounded_rect_points`) so it starts
/// at the top-right corner `(x + w, y + r_tr)`, matching After Effects / lottie-web `rc` shapes,
/// and optionally reverses winding (`d == 3`) while keeping the same start vertex.
pub(crate) fn orient_lottie_rect_points(pts: &mut Vec<[f32; 2]>, rect: [f32; 4], r_tr: f32, reverse: bool) {
    if pts.len() < 3 {
        return;
    }
    let [x, y, w, h] = rect;
    let r = if r_tr.is_finite() { r_tr.clamp(0.0, (w * 0.5).min(h * 0.5)) } else { 0.0 };
    let target = [x + w, y + r];
    if let Some((best, _)) = pts
        .iter()
        .enumerate()
        .min_by(|(_, a), (_, b)| {
            let (ax, ay) = (a[0] - target[0], a[1] - target[1]);
            let (bx, by) = (b[0] - target[0], b[1] - target[1]);
            let (da, db) = (ax * ax + ay * ay, bx * bx + by * by);
            da.total_cmp(&db)
        })
        && best > 0
    {
        pts.rotate_left(best);
    }
    if reverse && pts.len() > 2 {
        pts[1..].reverse();
    }
}

/// Flattens a rounded rectangle using `scale` for corner-arc subdivision density.
pub(crate) fn rounded_rect_points_scaled(rect: [f32; 4], radii: [f32; 4], scale: f32) -> Vec<[f32; 2]> {
    let sc = if scale.is_finite() && scale > 1.01 { scale.min(256.0) } else { 1.0 };
    if sc == 1.0 || radii.iter().all(|&r| !r.is_finite() || r <= 0.0) {
        return rune_shape::rounded_rect_points(rect, radii);
    }
    let [x, y, w, h] = rect;
    let mut pts = rune_shape::rounded_rect_points([0.0, 0.0, w * sc, h * sc], radii.map(|r| r * sc));
    let inv = 1.0 / sc;
    for p in &mut pts {
        *p = [x + p[0] * inv, y + p[1] * inv];
    }
    pts
}

/// Flattens an ellipse using `scale` for curve subdivision density.
pub(crate) fn ellipse_path_scaled(center: [f32; 2], radius: [f32; 2], scale: f32) -> Path {
    let sc = if scale.is_finite() && scale > 1.01 { scale.min(256.0) } else { 1.0 };
    if sc == 1.0 {
        return crate::morph::ellipse_path(center, radius);
    }
    let mut p = crate::morph::ellipse_path([0.0, 0.0], [radius[0] * sc, radius[1] * sc]);
    let inv = 1.0 / sc;
    for sub in &mut p.subpaths {
        for pt in &mut sub.points {
            *pt = [center[0] + pt[0] * inv, center[1] + pt[1] * inv];
        }
    }
    p
}


/// One Bézier anchor's `(pos, in_handle_vec, out_handle_vec)` for exact analytical miter-limit
/// checks on curved `LineJoin::Miter` strokes without inserting near-corner polyline vertices.
/// `in_vec` points INTO the anchor (along the incoming curve tangent); `out_vec` points OUT of it.
pub(crate) type AnchorTangent = ([f32; 2], [f32; 2], [f32; 2]);

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CornerTangentKey {
    pub(crate) time: f64,
    pub(crate) easing: crate::track::TrackEasing,
    pub(crate) anchors: Vec<AnchorTangent>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CornerTangents {
    Static(Vec<AnchorTangent>),
    Animated(Vec<CornerTangentKey>),
}

impl CornerTangents {
    /// Transforms anchor positions by `m` and tangent vectors by `m`'s 2×2 linear part.
    pub(crate) fn transformed_affine(&self, m: crate::transform::Affine2) -> Self {
        let map_one = |&(p, iv, ov): &AnchorTangent| -> AnchorTangent {
            let [a, b, c, d, _, _] = m.0;
            let lv = |v: [f32; 2]| [a * v[0] + c * v[1], b * v[0] + d * v[1]];
            (m.transform_point(p), lv(iv), lv(ov))
        };
        match self {
            Self::Static(v) => Self::Static(v.iter().map(map_one).collect()),
            Self::Animated(keys) => Self::Animated(
                keys.iter()
                    .map(|k| CornerTangentKey {
                        time: k.time,
                        easing: k.easing,
                        anchors: k.anchors.iter().map(map_one).collect(),
                    })
                    .collect(),
            ),
        }
    }

    /// Transforms anchor positions and tangent vectors by an animated `Transform2D` track.
    pub(crate) fn transformed_track(
        &self,
        xform: &Track<crate::transform::Transform2D>,
        max_keys: usize,
    ) -> Self {
        if xform.is_constant() {
            return self.transformed_affine(xform.sample(0.0).to_affine());
        }
        let mut times: Vec<f32> = Vec::new();
        xform.collect_key_times(&mut times);
        if let Self::Animated(keys) = self {
            for k in keys {
                times.push(k.time.max(0.0) as f32);
            }
        }
        if times.is_empty() {
            times.push(0.0);
        }
        rune_core::sort::small_sort_unstable_by(&mut times, |a, b| a.total_cmp(b).is_lt());
        times.dedup_by(|a, b| (*a - *b).abs() <= 1e-4);
        if times.len() > max_keys && max_keys > 1 {
            let last = times.len() - 1;
            times = (0..max_keys).map(|i| times[(i * last) / (max_keys - 1)]).collect();
        }
        let out: Vec<CornerTangentKey> = times
            .into_iter()
            .map(|t| {
                let tf = t as f64;
                let m = xform.sample(tf).to_affine();
                let [a, b, c, d, _, _] = m.0;
                let lv = |v: [f32; 2]| [a * v[0] + c * v[1], b * v[0] + d * v[1]];
                let anchors = self
                    .sample_at(tf)
                    .into_iter()
                    .map(|(p, iv, ov)| (m.transform_point(p), lv(iv), lv(ov)))
                    .collect();
                CornerTangentKey { time: tf, easing: crate::track::TrackEasing::Linear, anchors }
            })
            .collect();
        Self::Animated(out)
    }

    pub(crate) fn sample_at(&self, time_secs: f64) -> Vec<AnchorTangent> {
        match self {
            Self::Static(v) => v.clone(),
            Self::Animated(keys) => {
                let Some(first) = keys.first() else { return Vec::new() };
                if keys.len() == 1 {
                    return first.anchors.clone();
                }
                let t = if time_secs.is_finite() && time_secs > 0.0 { time_secs } else { 0.0 };
                if t <= first.time {
                    return first.anchors.clone();
                }
                let last = &keys[keys.len() - 1];
                if t >= last.time {
                    return last.anchors.clone();
                }
                let mut seg = 0usize;
                while seg + 1 < keys.len() && keys[seg + 1].time <= t {
                    seg += 1;
                }
                let k0 = &keys[seg];
                let Some(k1) = keys.get(seg + 1) else { return k0.anchors.clone() };
                let span = k1.time - k0.time;
                if span <= 1e-9 || k0.anchors.len() != k1.anchors.len() {
                    return k0.anchors.clone();
                }
                let e = k0.easing.eval(((t - k0.time) / span).clamp(0.0, 1.0), span);
                let l2 = |a: [f32; 2], b: [f32; 2]| [a[0] + (b[0] - a[0]) * e, a[1] + (b[1] - a[1]) * e];
                k0.anchors
                    .iter()
                    .zip(&k1.anchors)
                    .map(|(&(p0, i0, o0), &(p1, i1, o1))| (l2(p0, p1), l2(i0, i1), l2(o0, o1)))
                    .collect()
            }
        }
    }
}

/// Returns `true` when any sharp curved corner in `corners` disagrees with the flattened chord's
/// miter-limit decision, or sits within 15% of `miter_limit` (where 1/64 px quantization could flip
/// the decision).
pub(crate) fn needs_exact_miter(path: &Path, corners: &[AnchorTangent], miter_limit: f32) -> bool {
    if corners.is_empty() || !miter_limit.is_finite() {
        return false;
    }
    let ml = f64::from(miter_limit.max(1.0));
    let ml2 = ml * ml;
    let unit = |v: [f32; 2]| -> Option<[f64; 2]> {
        let (x, y) = (f64::from(v[0]), f64::from(v[1]));
        let l = x.hypot(y);
        (l.is_finite() && l > 1e-6).then_some([x / l, y / l])
    };
    for &(cp, iv, ov) in corners {
        let (Some(di), Some(do_)) = (unit(iv), unit(ov)) else { continue };
        let t_dot = di[0] * do_[0] + di[1] * do_[1];
        if t_dot >= 0.995 {
            continue;
        }
        let t_denom = (1.0 + t_dot).max(0.0);
        let t_miter = t_denom > 1e-12 && t_denom * ml2 >= 2.0;
        let t_ratio = if t_denom > 1e-12 { (2.0 / t_denom).sqrt() } else { f64::INFINITY };
        if (t_ratio - ml).abs() <= 0.15 * ml {
            return true;
        }
        for sub in &path.subpaths {
            let n = sub.points.len();
            if n < 3 {
                continue;
            }
            for i in 0..n {
                if !sub.closed && (i == 0 || i + 1 == n) {
                    continue;
                }
                let p = sub.points[i];
                let (dx, dy) = (p[0] - cp[0], p[1] - cp[1]);
                if dx * dx + dy * dy > 1e-4 {
                    continue;
                }
                // Skip coincident vertices (e.g. a closed path whose last point duplicates points[0]).
                let find_neighbor = |step: isize| -> Option<[f32; 2]> {
                    for k in 1..n {
                        let raw = i as isize + step * k as isize;
                        let idx = if sub.closed {
                            raw.rem_euclid(n as isize) as usize
                        } else if raw >= 0 && (raw as usize) < n {
                            raw as usize
                        } else {
                            return None;
                        };
                        let q = sub.points[idx];
                        let (qx, qy) = (q[0] - p[0], q[1] - p[1]);
                        if qx * qx + qy * qy > 1e-10 {
                            return Some(q);
                        }
                    }
                    None
                };
                let (Some(prev), Some(next)) = (find_neighbor(-1), find_neighbor(1)) else {
                    continue;
                };
                let (Some(ci), Some(co)) = (
                    unit([p[0] - prev[0], p[1] - prev[1]]),
                    unit([next[0] - p[0], next[1] - p[1]]),
                ) else {
                    continue;
                };
                let c_denom = (1.0 + ci[0] * co[0] + ci[1] * co[1]).max(0.0);
                let c_miter = c_denom > 1e-12 && c_denom * ml2 >= 2.0;
                if c_miter != t_miter {
                    return true;
                }
                let c_ratio = if c_denom > 1e-12 { (2.0 / c_denom).sqrt() } else { f64::INFINITY };
                if (c_ratio - ml).abs() <= 0.15 * ml {
                    return true;
                }
            }
        }
    }
    false
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ShapeExt {
    pub(crate) image: Option<ImageLeaf>,
    pub(crate) fill_trim: Option<TrimTracks>,
    pub(crate) stroke_trim_simultaneous: bool,
    pub(crate) stroke_overlap_free: bool,
    pub(crate) rect_top_right: bool,
    pub(crate) rect_reverse: bool,
    pub(crate) stroke_gradient: Option<Track<ShapeGradient>>,
    pub(crate) dash_tracks: Vec<Track<f32>>,
    pub(crate) polystar: Option<Box<PolyStarSpec>>,
    pub(crate) corner_tangents: Option<Box<CornerTangents>>,
}

impl ShapeExt {
    pub(crate) fn duration(&self) -> f32 {
        let mut d = 0.0f32;
        if let Some(ft) = &self.fill_trim {
            d = max_dur(d, max_dur(ft.start.duration(), max_dur(ft.end.duration(), ft.offset.duration())));
        }
        if let Some(sg) = &self.stroke_gradient {
            d = max_dur(d, sg.duration());
        }
        for dt in &self.dash_tracks {
            d = max_dur(d, dt.duration());
        }
        if let Some(ps) = &self.polystar {
            d = max_dur(d, ps.duration());
        }
        d
    }

    pub(crate) fn is_constant(&self) -> bool {
        self.fill_trim.as_ref().is_none_or(|ft| {
            ft.start.is_constant() && ft.end.is_constant() && ft.offset.is_constant()
        }) && self.stroke_gradient.as_ref().is_none_or(Track::is_constant)
            && self.dash_tracks.iter().all(Track::is_constant)
            && self.polystar.as_ref().is_none_or(|ps| ps.is_constant())
    }

    pub(crate) fn activity_at(&self, t: f64, forward: bool) -> TrackActivity {
        let mut act = TrackActivity::Static;
        if let Some(ft) = &self.fill_trim {
            act = act
                .merge(ft.start.activity_at(t, forward), forward)
                .merge(ft.end.activity_at(t, forward), forward)
                .merge(ft.offset.activity_at(t, forward), forward);
        }
        if let Some(sg) = &self.stroke_gradient {
            act = act.merge(sg.activity_at(t, forward), forward);
        }
        for dt in &self.dash_tracks {
            act = act.merge(dt.activity_at(t, forward), forward);
        }
        if let Some(ps) = &self.polystar {
            act = act.merge(ps.activity_at(t, forward), forward);
        }
        act
    }
}
