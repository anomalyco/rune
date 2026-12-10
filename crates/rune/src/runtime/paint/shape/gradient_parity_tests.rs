use std::cell::{Cell, RefCell};
use std::f32::consts::{FRAC_PI_2, PI, TAU};

use crate::render::{Instance, KIND_TRIANGLE};
use crate::shape::{Gradient, GradientKind, triangulate, triangulate_compound};
use crate::{Color, FillRule};

use super::{
    AREA_EPS, ClipPoly, ClipVert, GRADIENT_SCRATCH, INLINE_CLIP_VERTS, MAX_CACHED_BANDS,
    MAX_LINEAR_CUTS, MAX_RADIAL_RINGS, MAX_RADIAL_SECTORS, MAX_RETAINED_CUTS, MAX_RETAINED_PTS,
    MAX_RETAINED_STEPS, MIN_RADIAL_SECTORS, PolyVert,
};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 0.9, b: 0.2, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const AMBER: Color = Color { r: 0.95, g: 0.65, b: 0.1, a: 0.75 };

type MeshCase<'a> = (&'a str, &'a [[f32; 2]], &'a [([usize; 3], u32)]);

#[allow(clippy::too_many_arguments)]
fn ref_emit_tri(
    out: &mut Vec<Instance>,
    a: [f32; 2],
    b: [f32; 2],
    c: [f32; 2],
    aa: u32,
    fill: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) {
    if fill[3] <= 0.0005 {
        return;
    }
    let area2 = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    if !area2.is_finite() || area2.abs() < AREA_EPS {
        return;
    }
    let (x0, y0) = (a[0].min(b[0]).min(c[0]), a[1].min(b[1]).min(c[1]));
    let (x1, y1) = (a[0].max(b[0]).max(c[0]), a[1].max(b[1]).max(c[1]));
    out.push(Instance {
        rect: [x0, y0, x1 - x0, y1 - y0],
        radii: [a[0], a[1], b[0], b[1]],
        fill,
        border: [0.0; 4],
        params: [aa as f32, KIND_TRIANGLE, 0.0, 1.0],
        uv: [c[0], c[1], 0.0, 0.0],
        clip,
        fade: crate::render::pack_fade(fade, clip, clip),
    });
}

fn ref_emit_solid_mesh(
    out: &mut Vec<Instance>,
    pts_px: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    fill: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) {
    if fill[3] <= 0.0005 {
        return;
    }
    for &([ia, ib, ic], aa) in tris {
        ref_emit_tri(out, pts_px[ia], pts_px[ib], pts_px[ic], aa, fill, clip, fade);
    }
}

fn ref_build_cuts(
    stops: &[(f32, [f32; 4])],
    span_px: f32,
    max_cuts: usize,
    min_band_px: f32,
    color_res: f32,
) -> Vec<f32> {
    let mut raw_steps = Vec::with_capacity(stops.len());
    let mut total_steps = 0usize;
    for w in stops.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        let dt = t1 - t0;
        if dt <= 1e-6 {
            raw_steps.push(0usize);
            continue;
        }
        let diff = super::max_channel_diff(c0, c1);
        let steps = if diff <= 1e-4 {
            1
        } else {
            let by_color = (diff * color_res).ceil() as usize;
            let by_px = ((dt * span_px) / min_band_px).ceil() as usize;
            by_color.min(by_px).clamp(1, max_cuts)
        };
        total_steps += steps;
        raw_steps.push(steps);
    }
    let scale = if total_steps > max_cuts { max_cuts as f32 / total_steps as f32 } else { 1.0 };
    let mut cuts = Vec::with_capacity(total_steps.min(max_cuts) + stops.len() + 2);
    cuts.push(stops[0].0);
    for (w, &steps) in stops.windows(2).zip(&raw_steps) {
        let (t0, t1) = (w[0].0, w[1].0);
        if steps == 0 {
            continue;
        }
        let n = ((steps as f32 * scale).round() as usize).max(1);
        for j in 1..=n {
            let v = t0 + (t1 - t0) * (j as f32 / n as f32);
            if cuts.last().is_none_or(|&prev| v > prev + 1e-6) {
                cuts.push(v);
            }
        }
    }
    let last_t = stops[stops.len() - 1].0;
    if cuts.last().is_none_or(|&prev| last_t > prev + 1e-6) {
        cuts.push(last_t);
    }
    cuts
}

fn ref_clip_poly_t(input: &[ClipVert], out: &mut Vec<ClipVert>, cut: f32, keep_ge: bool) {
    out.clear();
    let n = input.len();
    if n < 3 {
        return;
    }
    let inside = |t: f32| if keep_ge { t >= cut } else { t <= cut };
    for i in 0..n {
        let cur = input[i];
        let nxt = input[(i + 1) % n];
        match (inside(cur.t), inside(nxt.t)) {
            (true, true) => out.push(cur),
            (true, false) => {
                out.push(cur);
                out.push(ClipVert { p: super::lerp_t_edge(cur, nxt, cut), t: cut, edge_aa: false });
            }
            (false, true) => {
                out.push(ClipVert { p: super::lerp_t_edge(cur, nxt, cut), t: cut, edge_aa: cur.edge_aa });
            }
            (false, false) => {}
        }
    }
    let mut write = 0usize;
    let len = out.len();
    for read in 0..len {
        let next = out[(read + 1) % len];
        let cur = out[read];
        if (cur.p[0] - next.p[0]).abs() <= 1e-5 && (cur.p[1] - next.p[1]).abs() <= 1e-5 {
            continue;
        }
        out[write] = cur;
        write += 1;
    }
    out.truncate(write);
}

fn ref_emit_clip_fan(
    out: &mut Vec<Instance>,
    poly: &[ClipVert],
    fill: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) {
    if poly.len() < 3 || fill[3] <= 0.0005 {
        return;
    }
    let last = poly.len() - 1;
    for j in 1..last {
        let aa = ((j == 1 && poly[0].edge_aa) as u32)
            | ((poly[j].edge_aa as u32) << 1)
            | (((j + 1 == last && poly[last].edge_aa) as u32) << 2);
        ref_emit_tri(out, poly[0].p, poly[j].p, poly[j + 1].p, aa, fill, clip, fade);
    }
}

#[allow(clippy::too_many_arguments)]
fn ref_push_linear(
    out: &mut Vec<Instance>,
    pts_px: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    p0: [f32; 2],
    p1: [f32; 2],
    stops: &[(f32, [f32; 4])],
    clip: [f32; 4],
    fade: [f32; 4],
) {
    let axis = [p1[0] - p0[0], p1[1] - p0[1]];
    let len_sq = axis[0] * axis[0] + axis[1] * axis[1];
    if !len_sq.is_finite() || len_sq <= 1e-8 {
        ref_emit_solid_mesh(out, pts_px, tris, stops[stops.len() - 1].1, clip, fade);
        return;
    }
    let len_px = len_sq.sqrt();
    let inv_len_sq = 1.0 / len_sq;
    let t_vals: Vec<f32> = pts_px
        .iter()
        .map(|&p| ((p[0] - p0[0]) * axis[0] + (p[1] - p0[1]) * axis[1]) * inv_len_sq)
        .collect();
    let cuts = ref_build_cuts(stops, len_px, MAX_LINEAR_CUTS, 2.0, 96.0);
    let t_first = cuts[0];
    let t_last = cuts[cuts.len() - 1];
    let first_fill = stops[0].1;
    let last_fill = stops[stops.len() - 1].1;
    let mut buf_a = Vec::with_capacity(8);
    let mut buf_b = Vec::with_capacity(8);

    for &([ia, ib, ic], aa) in tris {
        let (a, b, c) = (pts_px[ia], pts_px[ib], pts_px[ic]);
        let (ta, tb, tc) = (t_vals[ia], t_vals[ib], t_vals[ic]);
        if !ta.is_finite() || !tb.is_finite() || !tc.is_finite() {
            continue;
        }
        let t_min = ta.min(tb).min(tc);
        let t_max = ta.max(tb).max(tc);
        if t_max <= t_first {
            ref_emit_tri(out, a, b, c, aa, first_fill, clip, fade);
            continue;
        }
        if t_min >= t_last {
            ref_emit_tri(out, a, b, c, aa, last_fill, clip, fade);
            continue;
        }
        let base = [
            ClipVert { p: a, t: ta, edge_aa: (aa & 1) != 0 },
            ClipVert { p: b, t: tb, edge_aa: (aa & 2) != 0 },
            ClipVert { p: c, t: tc, edge_aa: (aa & 4) != 0 },
        ];
        if t_min < t_first {
            ref_clip_poly_t(&base, &mut buf_a, t_first, false);
            ref_emit_clip_fan(out, &buf_a, first_fill, clip, fade);
        }
        let start_seg = cuts.partition_point(|&v| v <= t_min).saturating_sub(1);
        for k in start_seg..cuts.len().saturating_sub(1) {
            let lo = cuts[k];
            let hi = cuts[k + 1];
            if lo >= t_max {
                break;
            }
            if hi <= t_min {
                continue;
            }
            let fill = super::sample_premul(stops, (lo + hi) * 0.5);
            if fill[3] <= 0.0005 {
                continue;
            }
            ref_clip_poly_t(&base, &mut buf_a, lo, true);
            if buf_a.len() < 3 {
                continue;
            }
            ref_clip_poly_t(&buf_a, &mut buf_b, hi, false);
            ref_emit_clip_fan(out, &buf_b, fill, clip, fade);
        }
        if t_max > t_last {
            ref_clip_poly_t(&base, &mut buf_a, t_last, true);
            ref_emit_clip_fan(out, &buf_a, last_fill, clip, fade);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn ref_push_radial(
    out: &mut Vec<Instance>,
    pts_px: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    center_px: [f32; 2],
    u_px: [f32; 2],
    v_px: [f32; 2],
    stops: &[(f32, [f32; 4])],
    clip: [f32; 4],
    fade: [f32; 4],
) {
    let det = u_px[0] * v_px[1] - u_px[1] * v_px[0];
    if !det.is_finite() || det.abs() <= 1e-6 {
        ref_emit_solid_mesh(out, pts_px, tris, stops[stops.len() - 1].1, clip, fade);
        return;
    }
    let inv_det = 1.0 / det;
    let to_norm = |p: [f32; 2]| -> [f32; 2] {
        let dx = p[0] - center_px[0];
        let dy = p[1] - center_px[1];
        [(v_px[1] * dx - v_px[0] * dy) * inv_det, (-u_px[1] * dx + u_px[0] * dy) * inv_det]
    };
    let norm_pts: Vec<[f32; 2]> = pts_px.iter().map(|&p| to_norm(p)).collect();
    let max_r = norm_pts.iter().map(|&q| q[0].hypot(q[1])).filter(|r| r.is_finite()).fold(0.0f32, f32::max);
    let radius_px = u_px[0].hypot(u_px[1]).max(v_px[0].hypot(v_px[1]));
    let sectors = ((radius_px * 0.4).ceil() as usize).clamp(MIN_RADIAL_SECTORS, MAX_RADIAL_SECTORS);
    let inv_cos_half = 1.0 / (PI / sectors as f32).cos();
    let mut cuts = ref_build_cuts(stops, radius_px, MAX_RADIAL_RINGS, 3.0, 48.0);
    if cuts[0] > 1e-6 {
        cuts.insert(0, 0.0);
    }
    let inner_end = cuts[cuts.len() - 1];
    if max_r > inner_end {
        cuts.push((max_r * inv_cos_half) * 1.02 + 1.0);
    }
    let dirs: Vec<[f32; 2]> = (0..sectors)
        .map(|j| {
            let (s, c) = (TAU * (j as f32 / sectors as f32)).sin_cos();
            [c * u_px[0] + s * v_px[0], c * u_px[1] + s * v_px[1]]
        })
        .collect();
    let ring_pt = |r: f32, j: usize| [center_px[0] + r * dirs[j][0], center_px[1] + r * dirs[j][1]];
    let last_fill = stops[stops.len() - 1].1;
    let mut buf_a = Vec::with_capacity(8);
    let mut buf_b = Vec::with_capacity(8);
    let mut cell = Vec::with_capacity(4);

    for &([ia, ib, ic], aa) in tris {
        let (a, mut b, mut c) = (pts_px[ia], pts_px[ib], pts_px[ic]);
        let (qa, qb, qc) = (norm_pts[ia], norm_pts[ib], norm_pts[ic]);
        let area2 = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if !area2.is_finite() || area2.abs() < AREA_EPS {
            continue;
        }
        let (aa_ab, aa_bc, aa_ca) = if area2 < 0.0 {
            std::mem::swap(&mut b, &mut c);
            ((aa & 4) != 0, (aa & 2) != 0, (aa & 1) != 0)
        } else {
            ((aa & 1) != 0, (aa & 2) != 0, (aa & 4) != 0)
        };
        let tri_r_min = super::origin_dist_to_tri(qa, qb, qc);
        if tri_r_min >= inner_end {
            let tri_aa = (aa_ab as u32) | ((aa_bc as u32) << 1) | ((aa_ca as u32) << 2);
            ref_emit_tri(out, a, b, c, tri_aa, last_fill, clip, fade);
            continue;
        }
        let tri_r_max = qa[0].hypot(qa[1]).max(qb[0].hypot(qb[1])).max(qc[0].hypot(qc[1]));
        let (tx0, ty0) = (a[0].min(b[0]).min(c[0]), a[1].min(b[1]).min(c[1]));
        let (tx1, ty1) = (a[0].max(b[0]).max(c[0]), a[1].max(b[1]).max(c[1]));
        for m in 0..cuts.len() - 1 {
            let (r_in, r_out) = (cuts[m], cuts[m + 1]);
            if tri_r_max < r_in || tri_r_min > r_out * inv_cos_half {
                continue;
            }
            let fill = if r_in >= inner_end { last_fill } else { super::sample_premul(stops, (r_in + r_out) * 0.5) };
            if fill[3] <= 0.0005 {
                continue;
            }
            for j in 0..sectors {
                let jn = (j + 1) % sectors;
                cell.clear();
                if r_in <= 1e-6 {
                    cell.push(PolyVert { p: center_px, edge_aa: false });
                    cell.push(PolyVert { p: ring_pt(r_out, j), edge_aa: false });
                    cell.push(PolyVert { p: ring_pt(r_out, jn), edge_aa: false });
                } else {
                    cell.push(PolyVert { p: ring_pt(r_in, j), edge_aa: false });
                    cell.push(PolyVert { p: ring_pt(r_out, j), edge_aa: false });
                    cell.push(PolyVert { p: ring_pt(r_out, jn), edge_aa: false });
                    cell.push(PolyVert { p: ring_pt(r_in, jn), edge_aa: false });
                }
                let (mut cx0, mut cy0, mut cx1, mut cy1) =
                    (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
                for v in &cell {
                    cx0 = cx0.min(v.p[0]);
                    cy0 = cy0.min(v.p[1]);
                    cx1 = cx1.max(v.p[0]);
                    cy1 = cy1.max(v.p[1]);
                }
                if cx1 < tx0 || cx0 > tx1 || cy1 < ty0 || cy0 > ty1 {
                    continue;
                }
                super::clip_poly_halfplane(&cell, &mut buf_a, a, b, aa_ab);
                if buf_a.len() < 3 {
                    continue;
                }
                super::clip_poly_halfplane(&buf_a, &mut buf_b, b, c, aa_bc);
                if buf_b.len() < 3 {
                    continue;
                }
                super::clip_poly_halfplane(&buf_b, &mut buf_a, c, a, aa_ca);
                if buf_a.len() < 3 {
                    continue;
                }
                let last = buf_a.len() - 1;
                for k in 1..last {
                    let tri_aa = ((k == 1 && buf_a[0].edge_aa) as u32)
                        | ((buf_a[k].edge_aa as u32) << 1)
                        | (((k + 1 == last && buf_a[last].edge_aa) as u32) << 2);
                    ref_emit_tri(out, buf_a[0].p, buf_a[k].p, buf_a[k + 1].p, tri_aa, fill, clip, fade);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn ref_push_gradient_triangles(
    out: &mut Vec<Instance>,
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    at: &impl Fn([f32; 2]) -> [f32; 2],
    at_upright: &impl Fn([f32; 2]) -> [f32; 2],
    direct_turn: Option<(f32, [f32; 2])>,
    gradient: &Gradient,
    opacity: f32,
    srgb: bool,
    clip: [f32; 4],
    fade: [f32; 4],
) {
    if tris.is_empty() || verts.is_empty() || gradient.is_empty() {
        return;
    }
    let stops_buf = super::premul_stops(gradient, opacity, srgb);
    let stops = stops_buf.as_slice();
    if stops.iter().all(|(_, c)| c[3] <= 0.0005) {
        return;
    }
    let pts_px: Vec<[f32; 2]> = verts.iter().map(|&p| at(p)).collect();
    if stops.windows(2).all(|w| super::max_channel_diff(w[0].1, w[1].1) <= 1e-4) {
        ref_emit_solid_mesh(out, &pts_px, tris, stops[0].1, clip, fade);
        return;
    }
    match gradient.kind() {
        GradientKind::Linear { start, end } => {
            ref_push_linear(out, &pts_px, tris, at(start), at(end), stops, clip, fade);
        }
        GradientKind::LinearAngle { angle } => {
            let (mut x0, mut y0, mut x1, mut y1) =
                (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
            for &v in verts {
                let p = at_upright(v);
                if p[0].is_finite() && p[1].is_finite() {
                    x0 = x0.min(p[0]);
                    y0 = y0.min(p[1]);
                    x1 = x1.max(p[0]);
                    y1 = y1.max(p[1]);
                }
            }
            if !x0.is_finite() {
                return;
            }
            let (bw, bh) = ((x1 - x0).max(0.0), (y1 - y0).max(0.0));
            let (cx, cy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
            let (sin, cos) = angle.sin_cos();
            let (dx, dy) = (sin, -cos);
            let half_span = (dx.abs() * bw + dy.abs() * bh) * 0.5;
            let mut p0 = [cx - dx * half_span, cy - dy * half_span];
            let mut p1 = [cx + dx * half_span, cy + dy * half_span];
            if let Some((turn_angle, pivot)) = direct_turn {
                let (ts, tc) = turn_angle.sin_cos();
                p0 = super::rot_px(p0, pivot, ts, tc);
                p1 = super::rot_px(p1, pivot, ts, tc);
            }
            ref_push_linear(out, &pts_px, tris, p0, p1, stops, clip, fade);
        }
        GradientKind::Radial { center, radius, rotation } => {
            let (rs, rc) = rotation.sin_cos();
            let center_px = at(center);
            let u_end = at([center[0] + radius[0] * rc, center[1] + radius[0] * rs]);
            let v_end = at([center[0] - radius[1] * rs, center[1] + radius[1] * rc]);
            let u_px = [u_end[0] - center_px[0], u_end[1] - center_px[1]];
            let v_px = [v_end[0] - center_px[0], v_end[1] - center_px[1]];
            ref_push_radial(out, &pts_px, tris, center_px, u_px, v_px, stops, clip, fade);
        }
    }
}

fn assert_instance_bytes_eq(got: &[Instance], want: &[Instance], label: &str) {
    assert_eq!(got.len(), want.len(), "instance count mismatch for {label}");
    for (idx, (a, b)) in got.iter().zip(want).enumerate() {
        assert_eq!(
            bytemuck::bytes_of(a),
            bytemuck::bytes_of(b),
            "instance byte mismatch at index {idx} for {label}",
        );
    }
}

fn sparkline_polygon(samples: usize, w: f32, h: f32) -> Vec<[f32; 2]> {
    let mut pts = Vec::with_capacity(samples + 2);
    for i in 0..samples {
        let x = w * (i as f32 / (samples - 1) as f32);
        let wave = ((i as f32 * 0.37).sin() * 0.35 + (i as f32 * 1.13).cos() * 0.2).clamp(-0.45, 0.45);
        let y = h * (0.5 - wave);
        pts.push([x, y]);
    }
    pts.push([w, h]);
    pts.push([0.0, h]);
    pts
}

fn make_stops(n: usize) -> Vec<(f32, Color)> {
    (0..n)
        .map(|i| {
            let t = if n <= 1 { 0.0 } else { i as f32 / (n - 1) as f32 };
            (t, Color { r: 1.0 - t, g: (t * 2.0).min(1.0), b: t, a: 0.25 + 0.75 * t })
        })
        .collect()
}

#[test]
fn linear_and_radial_gradient_instance_bytes_match_legacy_reference_across_cases() {
    let spark60 = sparkline_polygon(60, 240.0, 48.0);
    let spark60_tris = triangulate(&spark60);
    let spark200 = sparkline_polygon(200, 320.0, 64.0);
    let spark200_tris = triangulate(&spark200);

    let l_shape = [[10.0, 10.0], [90.0, 10.0], [90.0, 35.0], [40.0, 35.0], [40.0, 90.0], [10.0, 90.0]];
    let l_tris = triangulate(&l_shape);
    let comb = [
        [0.0, 60.0], [0.0, 0.0], [15.0, 0.0], [15.0, 45.0], [30.0, 45.0], [30.0, 5.0],
        [45.0, 5.0], [45.0, 45.0], [60.0, 45.0], [60.0, 10.0], [75.0, 10.0], [75.0, 60.0],
    ];
    let comb_tris = triangulate(&comb);

    let donut_contours = [
        vec![[10.0, 10.0], [110.0, 10.0], [110.0, 110.0], [10.0, 110.0]],
        vec![[40.0, 40.0], [80.0, 40.0], [80.0, 80.0], [40.0, 80.0]],
    ];
    let (donut_verts, donut_tris) = triangulate_compound(&donut_contours, FillRule::EvenOdd);

    let single_tri_verts = [[10.0, 10.0], [90.0, 20.0], [40.0, 85.0]];
    let single_tri = [([0, 1, 2], 7u32)];
    let degen_verts = [
        [0.0, 0.0], [100.0, 0.0], [50.0, 80.0],
        [10.0, 10.0], [10.0 + 1e-6, 10.0], [10.0, 10.0 + 1e-6],
        [f32::NAN, 5.0], [20.0, 5.0], [20.0, 30.0],
    ];
    let degen_tris = [([0, 1, 2], 7u32), ([3, 4, 5], 5u32), ([6, 7, 8], 3u32)];

    let meshes: &[MeshCase<'_>] = &[
        ("spark60", &spark60, &spark60_tris),
        ("spark200", &spark200, &spark200_tris),
        ("l_shape", &l_shape, &l_tris),
        ("comb", &comb, &comb_tris),
        ("donut", &donut_verts, &donut_tris),
        ("single_tri", &single_tri_verts, &single_tri),
        ("degen_nan", &degen_verts, &degen_tris),
    ];

    let linear_gradients = [
        ("spark_2stop_alpha", Gradient::vertical(RED.alpha(0.32), RED.alpha(0.01))),
        ("spark_2stop_linear", Gradient::linear([0.0, 0.0], [0.0, 64.0], [(0.0, BLUE.alpha(0.34)), (1.0, BLUE.alpha(0.02))])),
        ("multi_3", Gradient::linear_angle(0.65, make_stops(3))),
        ("multi_8", Gradient::linear([0.0, 0.0], [120.0, 80.0], make_stops(8))),
        ("multi_12", Gradient::linear_angle(FRAC_PI_2, make_stops(12))),
        ("dup_step", Gradient::linear([0.0, 0.0], [100.0, 0.0], [(0.0, RED), (0.5, RED), (0.5, BLUE), (1.0, BLUE)])),
        ("dup_all", Gradient::linear([0.0, 0.0], [100.0, 0.0], [(0.5, RED), (0.5, BLUE)])),
        ("dup_triple", Gradient::linear([0.0, 0.0], [100.0, 100.0], [(0.0, RED), (0.5, RED), (0.5, GREEN), (0.5, BLUE), (1.0, BLUE)])),
        ("endpoints_solid", Gradient::linear([30.0, 20.0], [70.0, 60.0], [(0.25, RED), (0.75, BLUE)])),
        ("endpoints_transparent", Gradient::linear([30.0, 20.0], [70.0, 60.0], [(0.25, Color::TRANSPARENT), (0.5, AMBER), (0.75, Color::TRANSPARENT)])),
        ("diag_angle", Gradient::linear_angle(PI * 0.31, [(0.0, RED), (0.5, GREEN), (1.0, BLUE)])),
        ("sparse_wide", Gradient::linear([-1000.0, 0.0], [1000.0, 0.0], make_stops(6))),
        ("mid_transparent", Gradient::linear([0.0, 0.0], [100.0, 0.0], [(0.0, RED), (0.35, Color::TRANSPARENT), (0.65, Color::TRANSPARENT), (1.0, BLUE)])),
        ("all_transparent", Gradient::vertical(Color::TRANSPARENT, Color::TRANSPARENT)),
        ("uniform", Gradient::vertical(RED, RED)),
        ("single_stop", Gradient::linear_angle(PI, [(0.4, GREEN)])),
        ("zero_axis", Gradient::linear([50.0, 50.0], [50.0, 50.0], [(0.0, RED), (1.0, BLUE)])),
    ];

    let clip = [2.0, 3.0, 350.0, 140.0];
    let fade = [4.0, 6.0, 8.0, 10.0];
    let scale = [1.5f32, 1.5f32];
    let origin = [11.25f32, 7.5f32];
    let turn = Some((0.42f32, [80.0f32, 50.0f32]));
    let at_upright = |p: [f32; 2]| [origin[0] + p[0] * scale[0], origin[1] + p[1] * scale[1]];

    for &(mesh_name, verts, tris) in meshes {
        for (grad_name, grad) in &linear_gradients {
            for direct_turn in [None, turn] {
                let at = |p: [f32; 2]| {
                    let q = at_upright(p);
                    match direct_turn {
                        Some((angle, pivot)) => {
                            let (s, c) = angle.sin_cos();
                            super::rot_px(q, pivot, s, c)
                        }
                        None => q,
                    }
                };
                for (opacity, srgb) in [(1.0f32, true), (0.65, false)] {
                    let mut got = Vec::new();
                    let mut want = Vec::new();
                    super::push_gradient_triangles(
                        &mut got, verts, tris, &at, &at_upright, direct_turn, grad, opacity, srgb, clip, fade,
                    );
                    ref_push_gradient_triangles(
                        &mut want, verts, tris, &at, &at_upright, direct_turn, grad, opacity, srgb, clip, fade,
                    );
                    assert_instance_bytes_eq(
                        &got,
                        &want,
                        &format!("{mesh_name}/{grad_name}/turn={}/op={opacity}/srgb={srgb}", direct_turn.is_some()),
                    );
                }
            }
        }
    }

    // Radial gradient parity (hoisted packed fade + reused pts_px/cuts scratch).
    let radial = Gradient::radial([50.0, 45.0], [40.0, 28.0], [(0.0, RED), (0.5, AMBER), (1.0, BLUE)]).rotated(0.4, [50.0, 45.0]);
    for (mesh_name, verts, tris) in [meshes[2], meshes[4], meshes[5]] {
        let mut got = Vec::new();
        let mut want = Vec::new();
        super::push_gradient_triangles(
            &mut got, verts, tris, &at_upright, &at_upright, None, &radial, 0.85, true, clip, fade,
        );
        ref_push_gradient_triangles(
            &mut want, verts, tris, &at_upright, &at_upright, None, &radial, 0.85, true, clip, fade,
        );
        assert_instance_bytes_eq(&got, &want, &format!("radial/{mesh_name}"));
    }
}

#[test]
fn reentrant_call_and_large_polygon_keep_exact_bytes_and_bounded_scratch() {
    let inner_verts = sparkline_polygon(24, 90.0, 32.0);
    let inner_tris = triangulate(&inner_verts);
    let inner_grad = Gradient::linear([0.0, 0.0], [90.0, 32.0], [(0.0, GREEN), (0.5, AMBER), (1.0, BLUE)]);

    let outer_verts = sparkline_polygon(40, 140.0, 40.0);
    let outer_tris = triangulate(&outer_verts);
    let outer_grad = Gradient::vertical(RED.alpha(0.5), BLUE.alpha(0.2));

    let clip = [0.0, 0.0, 300.0, 200.0];
    let fade = [2.0, 4.0, 6.0, 8.0];
    let inner_out = RefCell::new(Vec::new());
    let triggered = Cell::new(false);

    let at_reentrant = |p: [f32; 2]| {
        if !triggered.replace(true) {
            let mut inner = inner_out.borrow_mut();
            let id = |q: [f32; 2]| q;
            super::push_gradient_triangles(
                &mut inner, &inner_verts, &inner_tris, &id, &id, None, &inner_grad, 0.85, true, clip, fade,
            );
        }
        [p[0] + 5.0, p[1] + 3.0]
    };

    let mut got_outer = Vec::new();
    super::push_gradient_triangles(
        &mut got_outer, &outer_verts, &outer_tris, &at_reentrant, &at_reentrant, None, &outer_grad, 1.0, true, clip, fade,
    );
    assert!(triggered.get(), "reentrant hook must have executed");

    let mut want_outer = Vec::new();
    let plain_outer = |p: [f32; 2]| [p[0] + 5.0, p[1] + 3.0];
    ref_push_gradient_triangles(
        &mut want_outer, &outer_verts, &outer_tris, &plain_outer, &plain_outer, None, &outer_grad, 1.0, true, clip, fade,
    );
    assert!(!got_outer.is_empty(), "reentrant outer must emit instances");
    assert_instance_bytes_eq(&got_outer, &want_outer, "reentrant outer");

    let mut want_inner = Vec::new();
    let id = |q: [f32; 2]| q;
    ref_push_gradient_triangles(
        &mut want_inner, &inner_verts, &inner_tris, &id, &id, None, &inner_grad, 0.85, true, clip, fade,
    );
    assert!(!inner_out.borrow().is_empty(), "reentrant inner must emit instances");
    assert_instance_bytes_eq(inner_out.borrow().as_slice(), &want_inner, "reentrant inner");

    // Large polygon exceeding MAX_RETAINED_PTS: exact output and scratch capacities trimmed on return.
    let n_large = MAX_RETAINED_PTS + 952;
    let mut large_verts = Vec::with_capacity(n_large);
    let mut large_tris = Vec::with_capacity(n_large - 2);
    for i in 0..n_large {
        let a = TAU * (i as f32 / n_large as f32);
        large_verts.push([150.0 + 120.0 * a.cos(), 100.0 + 80.0 * a.sin()]);
    }
    for i in 1..(n_large - 1) {
        let aa = if i == 1 { 3 } else if i + 2 == n_large { 6 } else { 2 };
        large_tris.push(([0, i, i + 1], aa));
    }
    let large_grad = Gradient::linear([30.0, 20.0], [270.0, 180.0], make_stops(4));
    let mut got_large = Vec::new();
    let mut want_large = Vec::new();
    super::push_gradient_triangles(
        &mut got_large, &large_verts, &large_tris, &id, &id, None, &large_grad, 1.0, true, clip, fade,
    );
    ref_push_gradient_triangles(
        &mut want_large, &large_verts, &large_tris, &id, &id, None, &large_grad, 1.0, true, clip, fade,
    );
    assert!(!got_large.is_empty(), "large polygon must emit instances");
    assert_instance_bytes_eq(&got_large, &want_large, "large 3000-vert polygon");

    GRADIENT_SCRATCH.with(|cell| {
        let s = cell.borrow();
        assert!(s.pts_px.is_empty() && s.pts_px.capacity() <= MAX_RETAINED_PTS);
        assert!(s.t_vals.is_empty() && s.t_vals.capacity() <= MAX_RETAINED_PTS);
        assert!(s.raw_steps.is_empty() && s.raw_steps.capacity() <= MAX_RETAINED_STEPS);
        assert!(s.cuts.is_empty() && s.cuts.capacity() <= MAX_RETAINED_CUTS);
        assert!(s.band_fills.is_empty() && s.band_fills.capacity() <= MAX_CACHED_BANDS);
    });
}

#[test]
fn clip_poly_spills_cleanly_to_heap_above_inline_capacity() {
    let n = INLINE_CLIP_VERTS + 4;
    let poly: Vec<ClipVert> = (0..n)
        .map(|i| {
            let a = TAU * (i as f32 / n as f32);
            let p = [50.0 + 30.0 * a.cos(), 50.0 + 30.0 * a.sin()];
            ClipVert { p, t: p[0] / 100.0, edge_aa: (i & 1) == 0 }
        })
        .collect();

    let mut got = ClipPoly::new();
    let mut want = Vec::new();
    super::clip_poly_t(&poly, &mut got, 0.0, true);
    ref_clip_poly_t(&poly, &mut want, 0.0, true);
    assert!(matches!(got, ClipPoly::Heap(_)), "12-vertex clip must spill safely to Heap");
    assert_eq!(got.as_slice().len(), want.len());
    for (a, b) in got.as_slice().iter().zip(&want) {
        assert_eq!(a.p.map(f32::to_bits), b.p.map(f32::to_bits));
        assert_eq!(a.t.to_bits(), b.t.to_bits());
        assert_eq!(a.edge_aa, b.edge_aa);
    }
}