use std::cell::{Cell, RefCell};
use std::f32::consts::{FRAC_PI_2, PI, TAU};

use super::{MAX_RETAINED_SOLID_VERTS, SOLID_VERTS_SCRATCH, gradient, owns_side, push_triangles};
use crate::render::{Instance, KIND_TRIANGLE};
use crate::runtime::paint::blend::premul;
use crate::runtime::paint::pixel_snap::quantize_px;
use crate::shape::{Gradient, GradientKind, triangulate, triangulate_compound};
use crate::{Color, FillRule};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 0.9, b: 0.2, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const AMBER: Color = Color { r: 0.95, g: 0.65, b: 0.1, a: 0.75 };
const AREA_EPS: f32 = 1e-4;
const MAX_LINEAR_CUTS: usize = 256;

#[derive(Clone, Copy)]
struct RefClipVert {
    p: [f32; 2],
    t: f32,
    edge_aa: bool,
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
        let wave =
            ((i as f32 * 0.37).sin() * 0.35 + (i as f32 * 1.13).cos() * 0.2).clamp(-0.45, 0.45);
        let y = h * (0.5 - wave);
        pts.push([x, y]);
    }
    pts.push([w, h]);
    pts.push([0.0, h]);
    pts
}

fn rot_px(p: [f32; 2], pivot: [f32; 2], sin: f32, cos: f32) -> [f32; 2] {
    let (dx, dy) = (p[0] - pivot[0], p[1] - pivot[1]);
    [pivot[0] + cos * dx - sin * dy, pivot[1] + sin * dx + cos * dy]
}

/// Exact legacy per-ear solid triangle emitter (pre-hoist, per-ear `at` and `pack_fade`).
#[allow(clippy::too_many_arguments)]
fn ref_push_triangles(
    out: &mut Vec<Instance>,
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    anti_alias: bool,
    at: impl Fn([f32; 2]) -> [f32; 2],
    fill: impl Fn(usize) -> [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) {
    let nz = |s: f32| s.is_finite() && s != 0.0;
    for (ti, &([ia, ib, ic], aa)) in tris.iter().enumerate() {
        let (a, b, c) = (at(verts[ia]), at(verts[ib]), at(verts[ic]));
        let mask = if anti_alias { aa } else { 0 };
        if mask == 0 && !(nz(owns_side(a, b, c)) && nz(owns_side(b, c, a)) && nz(owns_side(c, a, b))) {
            continue;
        }
        let (x0, y0) = (a[0].min(b[0]).min(c[0]), a[1].min(b[1]).min(c[1]));
        let (x1, y1) = (a[0].max(b[0]).max(c[0]), a[1].max(b[1]).max(c[1]));
        out.push(Instance {
            rect: [x0, y0, x1 - x0, y1 - y0],
            radii: [a[0], a[1], b[0], b[1]],
            fill: fill(ti),
            border: [0.0; 4],
            params: [mask as f32, KIND_TRIANGLE, 0.0, 1.0],
            uv: [c[0], c[1], 0.0, 0.0],
            clip,
            fade: crate::render::pack_fade(fade, clip, clip),
        });
    }
}

fn ref_max_channel_diff(a: [f32; 4], b: [f32; 4]) -> f32 {
    (a[0] - b[0])
        .abs()
        .max((a[1] - b[1]).abs())
        .max((a[2] - b[2]).abs())
        .max((a[3] - b[3]).abs())
}

fn ref_sample_premul(stops: &[(f32, [f32; 4])], t: f32) -> [f32; 4] {
    if stops.is_empty() {
        return [0.0; 4];
    }
    if t <= stops[0].0 {
        return stops[0].1;
    }
    let last = stops[stops.len() - 1];
    if t >= last.0 {
        return last.1;
    }
    for w in stops.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        if t < t1 || (t <= t1 && t1 > t0 + 1e-6) {
            let u = if t1 <= t0 + 1e-6 { 1.0 } else { ((t - t0) / (t1 - t0)).clamp(0.0, 1.0) };
            return [
                c0[0] + (c1[0] - c0[0]) * u,
                c0[1] + (c1[1] - c0[1]) * u,
                c0[2] + (c1[2] - c0[2]) * u,
                c0[3] + (c1[3] - c0[3]) * u,
            ];
        }
    }
    last.1
}

fn ref_build_linear_cuts(stops: &[(f32, [f32; 4])], span_px: f32) -> Vec<f32> {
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
        let diff = ref_max_channel_diff(c0, c1);
        let steps = if diff <= 1e-4 {
            1
        } else {
            let by_color = (diff * 96.0).ceil() as usize;
            let by_px = ((dt * span_px) / 2.0).ceil() as usize;
            by_color.min(by_px).clamp(1, MAX_LINEAR_CUTS)
        };
        total_steps += steps;
        raw_steps.push(steps);
    }
    let scale =
        if total_steps > MAX_LINEAR_CUTS { MAX_LINEAR_CUTS as f32 / total_steps as f32 } else { 1.0 };
    let mut cuts = Vec::with_capacity(total_steps.min(MAX_LINEAR_CUTS) + stops.len() + 2);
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

fn ref_lerp_t_edge(a: RefClipVert, b: RefClipVert, cut: f32) -> [f32; 2] {
    let (lo, hi) = if a.t <= b.t { (a, b) } else { (b, a) };
    let denom = hi.t - lo.t;
    let u = if denom.abs() <= 1e-12 { 0.0 } else { ((cut - lo.t) / denom).clamp(0.0, 1.0) };
    [lo.p[0] + (hi.p[0] - lo.p[0]) * u, lo.p[1] + (hi.p[1] - lo.p[1]) * u]
}

fn ref_clip_poly_t(input: &[RefClipVert], out: &mut Vec<RefClipVert>, cut: f32, keep_ge: bool) {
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
                out.push(RefClipVert { p: ref_lerp_t_edge(cur, nxt, cut), t: cut, edge_aa: false });
            }
            (false, true) => {
                out.push(RefClipVert {
                    p: ref_lerp_t_edge(cur, nxt, cut),
                    t: cut,
                    edge_aa: cur.edge_aa,
                });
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

#[allow(clippy::too_many_arguments)]
fn ref_emit_grad_tri(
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

fn ref_emit_grad_fan(
    out: &mut Vec<Instance>,
    poly: &[RefClipVert],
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
        ref_emit_grad_tri(out, poly[0].p, poly[j].p, poly[j + 1].p, aa, fill, clip, fade);
    }
}

/// Exact legacy per-half-plane linear gradient emitter (always clips against both `lo` and `hi`).
#[allow(clippy::too_many_arguments)]
fn ref_push_linear_gradient(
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
    let stops: Vec<(f32, [f32; 4])> =
        gradient.stops().iter().map(|&(t, c)| (t, premul(c, opacity, srgb))).collect();
    if stops.iter().all(|(_, c)| c[3] <= 0.0005) {
        return;
    }
    let pts_px: Vec<[f32; 2]> = verts.iter().map(|&p| at(p)).collect();
    if stops.windows(2).all(|w| ref_max_channel_diff(w[0].1, w[1].1) <= 1e-4) {
        for &([ia, ib, ic], aa) in tris {
            ref_emit_grad_tri(out, pts_px[ia], pts_px[ib], pts_px[ic], aa, stops[0].1, clip, fade);
        }
        return;
    }
    let (p0, p1) = match gradient.kind() {
        GradientKind::Linear { start, end } => (at(start), at(end)),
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
            let mut a = [cx - dx * half_span, cy - dy * half_span];
            let mut b = [cx + dx * half_span, cy + dy * half_span];
            if let Some((turn_angle, pivot)) = direct_turn {
                let (ts, tc) = turn_angle.sin_cos();
                a = rot_px(a, pivot, ts, tc);
                b = rot_px(b, pivot, ts, tc);
            }
            (a, b)
        }
        GradientKind::Radial { .. } => unreachable!("ref_push_linear_gradient is linear-only"),
    };

    let axis = [p1[0] - p0[0], p1[1] - p0[1]];
    let len_sq = axis[0] * axis[0] + axis[1] * axis[1];
    if !len_sq.is_finite() || len_sq <= 1e-8 {
        let last = stops[stops.len() - 1].1;
        for &([ia, ib, ic], aa) in tris {
            ref_emit_grad_tri(out, pts_px[ia], pts_px[ib], pts_px[ic], aa, last, clip, fade);
        }
        return;
    }
    let inv_len_sq = 1.0 / len_sq;
    let t_vals: Vec<f32> = pts_px
        .iter()
        .map(|&p| ((p[0] - p0[0]) * axis[0] + (p[1] - p0[1]) * axis[1]) * inv_len_sq)
        .collect();
    let cuts = ref_build_linear_cuts(&stops, len_sq.sqrt());
    let (t_first, t_last) = (cuts[0], cuts[cuts.len() - 1]);
    let (first_fill, last_fill) = (stops[0].1, stops[stops.len() - 1].1);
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
            ref_emit_grad_tri(out, a, b, c, aa, first_fill, clip, fade);
            continue;
        }
        if t_min >= t_last {
            ref_emit_grad_tri(out, a, b, c, aa, last_fill, clip, fade);
            continue;
        }
        let base = [
            RefClipVert { p: a, t: ta, edge_aa: (aa & 1) != 0 },
            RefClipVert { p: b, t: tb, edge_aa: (aa & 2) != 0 },
            RefClipVert { p: c, t: tc, edge_aa: (aa & 4) != 0 },
        ];
        if t_min < t_first {
            ref_clip_poly_t(&base, &mut buf_a, t_first, false);
            ref_emit_grad_fan(out, &buf_a, first_fill, clip, fade);
        }
        let start_seg = cuts.partition_point(|&v| v <= t_min).saturating_sub(1);
        for k in start_seg..cuts.len().saturating_sub(1) {
            let (lo, hi) = (cuts[k], cuts[k + 1]);
            if lo >= t_max {
                break;
            }
            if hi <= t_min {
                continue;
            }
            let fill = ref_sample_premul(&stops, (lo + hi) * 0.5);
            if fill[3] <= 0.0005 {
                continue;
            }
            ref_clip_poly_t(&base, &mut buf_a, lo, true);
            if buf_a.len() < 3 {
                continue;
            }
            ref_clip_poly_t(&buf_a, &mut buf_b, hi, false);
            ref_emit_grad_fan(out, &buf_b, fill, clip, fade);
        }
        if t_max > t_last {
            ref_clip_poly_t(&base, &mut buf_a, t_last, true);
            ref_emit_grad_fan(out, &buf_a, last_fill, clip, fade);
        }
    }
}

#[test]
fn solid_push_triangles_byte_parity_across_meshes_transforms_and_edge_cases() {
    let empty_verts: &[[f32; 2]] = &[];
    let empty_tris: &[([usize; 3], u32)] = &[];
    let single_verts = [[10.0, 12.5], [75.25, 18.0], [34.5, 62.75]];
    let single_tris = [([0, 1, 2], 7u32)];
    let quad_verts = [[0.0, 0.0], [40.0, 0.0], [40.0, 20.0], [0.0, 20.0]];
    let quad_tris = [([0, 1, 2], 3u32), ([0, 2, 3], 6u32)];
    let hex_verts = [
        [20.0, 0.0], [50.0, 0.0], [65.0, 25.0], [50.0, 50.0], [20.0, 50.0], [5.0, 25.0],
    ];
    let hex_tris = triangulate(&hex_verts);

    let spark60 = sparkline_polygon(60, 136.0, 24.0);
    let spark60_tris = triangulate(&spark60);
    let spark140 = sparkline_polygon(140, 260.0, 44.0);
    let spark140_tris = triangulate(&spark140);
    let spark200 = sparkline_polygon(200, 320.0, 64.0);
    let spark200_tris = triangulate(&spark200);

    let donut_contours = [
        vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]],
        vec![[30.0, 30.0], [70.0, 30.0], [70.0, 70.0], [30.0, 70.0]],
    ];
    let (donut_verts, donut_tris) = triangulate_compound(&donut_contours, FillRule::EvenOdd);

    // Boundary-coincident (<= 1e-5), slivers, collinear hard-edge ears, negative zero, and non-finite coords.
    let edge_verts = [
        [0.0, 0.0], [0.0, 1e-5], [100.0, 0.0],
        [10.0, 10.0], [20.0, 10.0], [30.0, 10.0],
        [0.0, 20.0], [100.0, 20.0], [50.0, 20.0 + 1e-6],
        [-0.0, -0.0], [15.0, -0.0], [7.5, 12.0],
        [f32::NAN, 5.0], [10.0, 5.0], [5.0, 15.0],
        [f32::INFINITY, 0.0], [10.0, f32::NEG_INFINITY], [20.0, 10.0],
        [f32::NAN, f32::INFINITY], // unused non-finite vertex
    ];
    let edge_tris = [
        ([0, 1, 2], 7u32),
        ([0, 1, 2], 0u32),
        ([3, 4, 5], 0u32),
        ([3, 4, 5], 5u32),
        ([6, 7, 8], 0u32),
        ([6, 7, 8], 2u32),
        ([9, 10, 11], 7u32),
        ([12, 13, 14], 0u32),
        ([12, 13, 14], 3u32),
        ([15, 16, 17], 0u32),
        ([15, 16, 17], 1u32),
    ];

    let meshes: &[(&str, &[[f32; 2]], &[([usize; 3], u32)])] = &[
        ("empty", empty_verts, empty_tris),
        ("single", &single_verts, &single_tris),
        ("quad", &quad_verts, &quad_tris),
        ("hex", &hex_verts, &hex_tris),
        ("spark60", &spark60, &spark60_tris),
        ("spark140", &spark140, &spark140_tris),
        ("spark200", &spark200, &spark200_tris),
        ("donut", &donut_verts, &donut_tris),
        ("edge_cases", &edge_verts, &edge_tris),
    ];

    let palette = [
        premul(RED, 0.85, true),
        premul(GREEN, 0.6, true),
        premul(BLUE, 1.0, false),
        premul(AMBER, 0.9, true),
    ];
    let clip = [3.5, 4.25, 340.0, 140.0];
    let fade = [2.0, 4.0, 6.0, 8.0];
    let origin = [11.375f32, 7.125f32];
    let k = [1.25f32, 1.5f32];
    let (sin, cos) = 0.43f32.sin_cos();
    let pivot = [90.5f32, 42.25f32];

    for &(name, verts, tris) in meshes {
        for mode in 0..3u8 {
            let at = |p: [f32; 2]| match mode {
                0 => [origin[0] + p[0] * k[0], origin[1] + p[1] * k[1]],
                1 => [origin[0] + quantize_px(p[0] * k[0]), origin[1] + quantize_px(p[1] * k[1])],
                _ => rot_px([origin[0] + p[0] * k[0], origin[1] + p[1] * k[1]], pivot, sin, cos),
            };
            for anti_alias in [true, false] {
                let mut got = Vec::new();
                let mut want = Vec::new();
                push_triangles(&mut got, verts, tris, anti_alias, at, |i| palette[i % palette.len()], clip, fade);
                ref_push_triangles(&mut want, verts, tris, anti_alias, at, |i| palette[i % palette.len()], clip, fade);
                assert_instance_bytes_eq(&got, &want, &format!("solid/{name}/mode={mode}/aa={anti_alias}"));
            }
        }
    }
}

#[test]
fn solid_push_triangles_reuses_shared_transforms_and_bounds_scratch() {
    let clip = [0.0, 0.0, 400.0, 200.0];
    let fade = [1.0, 2.0, 3.0, 4.0];
    let fill = premul(BLUE, 0.9, true);

    for samples in [60usize, 140, 200] {
        let poly = sparkline_polygon(samples, 240.0, 48.0);
        let tris = triangulate(&poly);
        let calls = Cell::new(0usize);
        let mut out = Vec::new();
        push_triangles(
            &mut out,
            &poly,
            &tris,
            true,
            |p| {
                calls.set(calls.get() + 1);
                [p[0] * 1.25 + 3.5, p[1] * 1.25 + 2.25]
            },
            |_| fill,
            clip,
            fade,
        );
        assert_eq!(calls.get(), poly.len(), "shared vertices must be transformed once for {samples}-pt sparkline");
        assert_eq!(out.len(), tris.len());
    }

    // Single ear and non-shared Op::Tris stay on the direct path.
    let single_calls = Cell::new(0usize);
    let mut single_out = Vec::new();
    push_triangles(
        &mut single_out,
        &[[0.0, 0.0], [10.0, 0.0], [5.0, 10.0]],
        &[([0, 1, 2], 7)],
        true,
        |p| {
            single_calls.set(single_calls.get() + 1);
            p
        },
        |_| fill,
        clip,
        fade,
    );
    assert_eq!(single_calls.get(), 3);

    // Non-shared Op::Tris-shaped mesh (3 * tris == verts) stays direct without extra transforms.
    let tris_verts: Vec<[f32; 2]> = (0..12).map(|i| [i as f32 * 5.0, ((i % 3) * 8) as f32]).collect();
    let tris_idx = [([0, 1, 2], 7), ([3, 4, 5], 7), ([6, 7, 8], 7), ([9, 10, 11], 7)];
    let tris_calls = Cell::new(0usize);
    let mut tris_out = Vec::new();
    push_triangles(
        &mut tris_out,
        &tris_verts,
        &tris_idx,
        true,
        |p| {
            tris_calls.set(tris_calls.get() + 1);
            p
        },
        |_| fill,
        clip,
        fade,
    );
    assert_eq!(tris_calls.get(), 12);

    // Reentrant invocation while TLS scratch is borrowed must stay panic-free and byte-identical.
    let outer_poly = sparkline_polygon(40, 140.0, 32.0);
    let outer_tris = triangulate(&outer_poly);
    let inner_poly = sparkline_polygon(24, 80.0, 20.0);
    let inner_tris = triangulate(&inner_poly);
    let inner_out = RefCell::new(Vec::new());
    let triggered = Cell::new(false);
    let mut got_outer = Vec::new();
    push_triangles(
        &mut got_outer,
        &outer_poly,
        &outer_tris,
        true,
        |p| {
            if !triggered.replace(true) {
                push_triangles(&mut inner_out.borrow_mut(), &inner_poly, &inner_tris, true, |q| q, |_| fill, clip, fade);
            }
            [p[0] + 4.0, p[1] + 2.0]
        },
        |_| fill,
        clip,
        fade,
    );
    assert!(triggered.get());
    let mut want_outer = Vec::new();
    ref_push_triangles(&mut want_outer, &outer_poly, &outer_tris, true, |p| [p[0] + 4.0, p[1] + 2.0], |_| fill, clip, fade);
    assert_instance_bytes_eq(&got_outer, &want_outer, "solid reentrant outer");
    let mut want_inner = Vec::new();
    ref_push_triangles(&mut want_inner, &inner_poly, &inner_tris, true, |q| q, |_| fill, clip, fade);
    assert_instance_bytes_eq(inner_out.borrow().as_slice(), &want_inner, "solid reentrant inner");

    // Oversized mesh exceeding MAX_RETAINED_SOLID_VERTS trims TLS capacity on return.
    let n_large = MAX_RETAINED_SOLID_VERTS + 512;
    let mut large_verts = Vec::with_capacity(n_large);
    let mut large_tris = Vec::with_capacity(n_large - 2);
    for i in 0..n_large {
        let a = TAU * (i as f32 / n_large as f32);
        large_verts.push([150.0 + 100.0 * a.cos(), 100.0 + 70.0 * a.sin()]);
    }
    for i in 1..(n_large - 1) {
        large_tris.push(([0, i, i + 1], 2));
    }
    let mut got_large = Vec::new();
    let mut want_large = Vec::new();
    push_triangles(&mut got_large, &large_verts, &large_tris, true, |p| p, |_| fill, clip, fade);
    ref_push_triangles(&mut want_large, &large_verts, &large_tris, true, |p| p, |_| fill, clip, fade);
    assert_instance_bytes_eq(&got_large, &want_large, "solid large polygon");
    SOLID_VERTS_SCRATCH.with(|cell| {
        let v = cell.borrow();
        assert!(v.is_empty() && v.capacity() <= MAX_RETAINED_SOLID_VERTS);
    });
}

#[test]
fn push_triangles_all_degenerate_allocates_no_output_capacity() {
    let clip = [0.0, 0.0, 200.0, 100.0];
    let fade = [0.0; 4];
    let fill = premul(RED, 1.0, true);

    // Shared-vertex scratch path (`3 * tris > verts + 4`): 4,096 collinear hard-edged triangles.
    let shared_verts = [[0.0, 0.0], [10.0, 0.0], [20.0, 0.0]];
    let shared_tris = vec![([0, 1, 2], 0u32); 4_096];
    let mut shared_out = Vec::new();
    push_triangles(&mut shared_out, &shared_verts, &shared_tris, true, |p| p, |_| fill, clip, fade);
    assert!(shared_out.is_empty() && shared_out.capacity() == 0);

    // Same collinear batch with `anti_alias = false` and non-zero AA edge bits.
    let hard_tris = vec![([0, 1, 2], 7u32); 4_096];
    let mut hard_out = Vec::new();
    push_triangles(&mut hard_out, &shared_verts, &hard_tris, false, |p| p, |_| fill, clip, fade);
    assert!(hard_out.is_empty() && hard_out.capacity() == 0);

    // Direct non-shared path (`3 * tris <= verts + 4`): 4,096 distinct collinear triangles.
    let direct_verts: Vec<[f32; 2]> = (0..4_096)
        .flat_map(|i| {
            let y = i as f32;
            [[0.0, y], [5.0, y], [10.0, y]]
        })
        .collect();
    let direct_tris: Vec<([usize; 3], u32)> = (0..4_096).map(|i| ([i * 3, i * 3 + 1, i * 3 + 2], 0u32)).collect();
    let mut direct_out = Vec::new();
    push_triangles(&mut direct_out, &direct_verts, &direct_tris, true, |p| p, |_| fill, clip, fade);
    assert!(direct_out.is_empty() && direct_out.capacity() == 0);
}

#[test]
fn linear_gradient_half_plane_fast_path_byte_parity_across_boundary_and_sparkline_cases() {
    let spark60 = sparkline_polygon(60, 136.0, 24.0);
    let spark60_tris = triangulate(&spark60);
    let spark140 = sparkline_polygon(140, 260.0, 44.0);
    let spark140_tris = triangulate(&spark140);
    let spark200 = sparkline_polygon(200, 320.0, 64.0);
    let spark200_tris = triangulate(&spark200);

    // Single ears exercising: whole-band double-skip, lo-skip, hi-skip, exact cut boundary hits,
    // coincident edge with area2 >= 1e-4, 2D L-inf dedup corner, slivers near AREA_EPS,
    // high AA bits (> 7), and non-finite coordinates.
    let special_verts = [
        [10.0, 10.0], [18.0, 10.0], [14.0, 14.0], // small ear inside a single band
        [0.0, 0.0], [0.0, 1e-5], [100.0, 0.0], // coincident wrap edge but area2 = 1e-3 >= AREA_EPS
        [0.0, 0.0], [1.2e-5, 0.0], [0.6e-5, 0.6e-5], // L-inf dedup corner
        [24.99999, 0.0], [25.00001, 0.0], [75.0, 50.0], // intersection within 1e-5 of vertex near t=0.25
        [0.0, 0.0], [100.0, 0.0], [50.0, 0.5e-6], // sliver area2 < AREA_EPS
        [0.0, 0.0], [100.0, 0.0], [50.0, 1.5e-6], // sliver area2 > AREA_EPS
        [25.0, 0.0], [50.0, 0.0], [37.5, 40.0], // vertices landing directly on quarter cuts
        [f32::NAN, 10.0], [20.0, 10.0], [15.0, 30.0],
        [f32::INFINITY, 5.0], [20.0, 5.0], [10.0, 25.0],
        [5.0, 1e30], [6.0, -1e30], [7.0, 0.0], // extreme finite coords
    ];
    let special_tris = [
        ([0, 1, 2], 7u32),
        ([0, 1, 2], 15u32),
        ([3, 4, 5], 7u32),
        ([6, 7, 8], 5u32),
        ([9, 10, 11], 7u32),
        ([12, 13, 14], 3u32),
        ([15, 16, 17], 6u32),
        ([18, 19, 20], 7u32),
        ([21, 22, 23], 7u32),
        ([24, 25, 26], 5u32),
        ([27, 28, 29], 3u32),
    ];

    let meshes: &[(&str, &[[f32; 2]], &[([usize; 3], u32)])] = &[
        ("special", &special_verts, &special_tris),
        ("spark60", &spark60, &spark60_tris),
        ("spark140", &spark140, &spark140_tris),
        ("spark200", &spark200, &spark200_tris),
    ];

    let grads = [
        ("horiz_4band", Gradient::linear([0.0, 0.0], [100.0, 0.0], [(0.0, RED), (1.0, BLUE)])),
        ("vert_spark", Gradient::vertical(RED.alpha(0.32), RED.alpha(0.01))),
        ("angle_mid", Gradient::linear_angle(FRAC_PI_2 * 0.6, [(0.0, RED), (0.4, AMBER), (1.0, BLUE)])),
        (
            "trans_gap",
            Gradient::linear(
                [0.0, 0.0],
                [100.0, 0.0],
                [(0.0, RED), (0.25, Color::TRANSPARENT), (0.75, Color::TRANSPARENT), (1.0, BLUE)],
            ),
        ),
        (
            "inset_stops",
            Gradient::linear([15.0, 5.0], [85.0, 55.0], [(0.2, GREEN), (0.5, AMBER), (0.8, BLUE)]),
        ),
        ("dup_step", Gradient::linear_angle(PI * 0.25, [(0.0, RED), (0.5, RED), (0.5, BLUE), (1.0, BLUE)])),
    ];

    let clip = [1.5, 2.5, 360.0, 140.0];
    let fade = [3.0, 5.0, 7.0, 9.0];
    let origin = [9.25f32, 6.75f32];
    let scale = [1.25f32, 1.25f32];
    let turn = Some((0.37f32, [70.0f32, 35.0f32]));

    for &(mesh_name, verts, tris) in meshes {
        for (grad_name, grad) in &grads {
            for (use_id, direct_turn) in [(true, None), (false, None), (false, turn)] {
                let at_upright = |p: [f32; 2]| {
                    if use_id { p } else { [origin[0] + p[0] * scale[0], origin[1] + p[1] * scale[1]] }
                };
                let at = |p: [f32; 2]| {
                    let q = at_upright(p);
                    match direct_turn {
                        Some((angle, pivot)) => {
                            let (s, c) = angle.sin_cos();
                            rot_px(q, pivot, s, c)
                        }
                        None => q,
                    }
                };
                for (opacity, srgb) in [(1.0f32, true), (0.7, false)] {
                    let mut got = Vec::new();
                    let mut want = Vec::new();
                    gradient::push_gradient_triangles(
                        &mut got, verts, tris, &at, &at_upright, direct_turn, grad, opacity, srgb, clip, fade,
                    );
                    ref_push_linear_gradient(
                        &mut want, verts, tris, &at, &at_upright, direct_turn, grad, opacity, srgb, clip, fade,
                    );
                    assert_instance_bytes_eq(
                        &got,
                        &want,
                        &format!(
                            "grad/{mesh_name}/{grad_name}/id={use_id}/turn={}/op={opacity}/srgb={srgb}",
                            direct_turn.is_some()
                        ),
                    );
                }
            }
        }
    }
}
