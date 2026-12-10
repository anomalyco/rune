//! Exact legacy CPU-banded linear gradient helpers matching
//! `crates/rune/src/runtime/paint/shape/gradient.rs` for fallback routing
//! and per-ear triangle count verification.

use rune::render::{Instance, KIND_TRIANGLE};
use rune::shape::{Gradient, GradientKind};
use rune::Color;

/// Maximum linear gradient cuts matching `gradient.rs::MAX_LINEAR_CUTS`.
pub const MAX_LINEAR_CUTS: usize = 256;
/// Degenerate triangle doubled-area cutoff matching `gradient.rs::AREA_EPS`.
pub const AREA_EPS: f32 = 1e-4;

#[derive(Clone, Copy)]
pub struct ClipVert {
    pub p: [f32; 2],
    pub t: f32,
    pub edge_aa: bool,
}

/// Matches `crates/rune/src/runtime/paint/pixel_snap.rs::quantize_px`.
#[inline]
pub fn quantize_px(v: f32) -> f32 {
    if v.abs() < 131_072.0 { (v * 64.0).round() / 64.0 + 0.0 } else { v }
}

/// Matches `crates/rune/src/runtime/paint/blend.rs::premul`.
#[inline]
pub fn premul(c: Color, opacity: f32, srgb: bool) -> [f32; 4] {
    if srgb { c.premul_srgb(opacity) } else { c.premul(opacity) }
}

#[inline]
pub fn max_channel_diff(a: [f32; 4], b: [f32; 4]) -> f32 {
    (a[0] - b[0])
        .abs()
        .max((a[1] - b[1]).abs())
        .max((a[2] - b[2]).abs())
        .max((a[3] - b[3]).abs())
}

#[inline]
pub fn tri_area2(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

#[inline]
pub fn sample_premul(stops: &[(f32, [f32; 4])], t: f32) -> [f32; 4] {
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

/// Exact legacy cut builder matching `gradient.rs::build_cuts_into`.
pub fn build_linear_cuts(stops: &[(f32, [f32; 4])], span_px: f32) -> Vec<f32> {
    let mut raw_steps = Vec::with_capacity(stops.len().saturating_sub(1));
    let mut total_steps = 0usize;
    for w in stops.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        let dt = t1 - t0;
        if dt <= 1e-6 {
            raw_steps.push(0usize);
            continue;
        }
        let diff = max_channel_diff(c0, c1);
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
    let scale = if total_steps > MAX_LINEAR_CUTS {
        MAX_LINEAR_CUTS as f32 / total_steps as f32
    } else {
        1.0
    };
    let mut cuts = Vec::with_capacity(total_steps.min(MAX_LINEAR_CUTS) + stops.len() + 2);
    cuts.push(stops[0].0);
    for (w, &steps) in stops.windows(2).zip(raw_steps.iter()) {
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

#[inline]
fn coincident(a: [f32; 2], b: [f32; 2]) -> bool {
    (a[0] - b[0]).abs() <= 1e-5 && (a[1] - b[1]).abs() <= 1e-5
}

#[inline]
pub fn lerp_t_edge(a: ClipVert, b: ClipVert, cut: f32) -> [f32; 2] {
    let (lo, hi) = if a.t <= b.t { (a, b) } else { (b, a) };
    let denom = hi.t - lo.t;
    let u = if denom.abs() <= 1e-12 { 0.0 } else { ((cut - lo.t) / denom).clamp(0.0, 1.0) };
    [lo.p[0] + (hi.p[0] - lo.p[0]) * u, lo.p[1] + (hi.p[1] - lo.p[1]) * u]
}

pub fn clip_poly_t(input: &[ClipVert], out: &mut Vec<ClipVert>, cut: f32, keep_ge: bool) -> bool {
    out.clear();
    let n = input.len();
    if n < 3 {
        return true;
    }
    let inside = |t: f32| if keep_ge { t >= cut } else { t <= cut };
    let mut cur = input[0];
    let mut in_cur = inside(cur.t);
    for i in 0..n {
        let nxt = input[if i + 1 == n { 0 } else { i + 1 }];
        let in_nxt = inside(nxt.t);
        match (in_cur, in_nxt) {
            (true, true) => out.push(cur),
            (true, false) => {
                out.push(cur);
                out.push(ClipVert { p: lerp_t_edge(cur, nxt, cut), t: cut, edge_aa: false });
            }
            (false, true) => {
                out.push(ClipVert { p: lerp_t_edge(cur, nxt, cut), t: cut, edge_aa: cur.edge_aa });
            }
            (false, false) => {}
        }
        cur = nxt;
        in_cur = in_nxt;
    }
    let mut write = 0usize;
    let len = out.len();
    for read in 0..len {
        let next = out[if read + 1 == len { 0 } else { read + 1 }];
        let v = out[read];
        if coincident(v.p, next.p) {
            continue;
        }
        out[write] = v;
        write += 1;
    }
    out.truncate(write);
    write == len
}

#[inline]
pub fn emit_solid_tri(
    out: &mut Vec<Instance>,
    a: [f32; 2],
    b: [f32; 2],
    c: [f32; 2],
    aa: u32,
    fill: [f32; 4],
    clip: [f32; 4],
    packed_fade: [u32; 4],
) {
    if fill[3] <= 0.0005 {
        return;
    }
    let area2 = tri_area2(a, b, c);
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
        fade: packed_fade,
    });
}

fn emit_clip_fan(
    out: &mut Vec<Instance>,
    poly: &[ClipVert],
    fill: [f32; 4],
    clip: [f32; 4],
    packed_fade: [u32; 4],
) {
    if poly.len() < 3 || fill[3] <= 0.0005 {
        return;
    }
    let last = poly.len() - 1;
    for j in 1..last {
        let aa = u32::from(j == 1 && poly[0].edge_aa)
            | (u32::from(poly[j].edge_aa) << 1)
            | (u32::from(j + 1 == last && poly[last].edge_aa) << 2);
        emit_solid_tri(out, poly[0].p, poly[j].p, poly[j + 1].p, aa, fill, clip, packed_fade);
    }
}

/// Exact legacy CPU-banded emission for one ear (`gradient.rs::push_linear` body).
pub fn emit_legacy_ear(
    out: &mut Vec<Instance>,
    a: [f32; 2],
    b: [f32; 2],
    c: [f32; 2],
    aa: u32,
    ta: f32,
    tb: f32,
    tc: f32,
    cuts: &[f32],
    stops: &[(f32, [f32; 4])],
    clip: [f32; 4],
    packed_fade: [u32; 4],
) {
    if !ta.is_finite() || !tb.is_finite() || !tc.is_finite() {
        return;
    }
    let t_first = cuts[0];
    let t_last = cuts[cuts.len() - 1];
    let first_fill = stops[0].1;
    let last_fill = stops[stops.len() - 1].1;
    let t_min = ta.min(tb).min(tc);
    let t_max = ta.max(tb).max(tc);
    if t_max <= t_first {
        emit_solid_tri(out, a, b, c, aa, first_fill, clip, packed_fade);
        return;
    }
    if t_min >= t_last {
        emit_solid_tri(out, a, b, c, aa, last_fill, clip, packed_fade);
        return;
    }
    let base = [
        ClipVert { p: a, t: ta, edge_aa: (aa & 1) != 0 },
        ClipVert { p: b, t: tb, edge_aa: (aa & 2) != 0 },
        ClipVert { p: c, t: tc, edge_aa: (aa & 4) != 0 },
    ];
    let base_clean = !coincident(a, b) && !coincident(b, c) && !coincident(c, a);
    let mut buf_a = Vec::with_capacity(8);
    let mut buf_b = Vec::with_capacity(8);
    if t_min < t_first && first_fill[3] > 0.0005 {
        clip_poly_t(&base, &mut buf_a, t_first, false);
        emit_clip_fan(out, &buf_a, first_fill, clip, packed_fade);
    }
    let band_count = cuts.len().saturating_sub(1);
    let start_seg = cuts.partition_point(|&v| v <= t_min).saturating_sub(1);
    for k in start_seg..band_count {
        let lo = cuts[k];
        let hi = cuts[k + 1];
        if lo >= t_max {
            break;
        }
        if hi <= t_min {
            continue;
        }
        let fill = sample_premul(stops, (lo + hi) * 0.5);
        if fill[3] <= 0.0005 {
            continue;
        }
        let within_hi = t_max <= hi && lo <= hi;
        if t_min >= lo && base_clean {
            if within_hi {
                emit_solid_tri(out, a, b, c, aa & 7, fill, clip, packed_fade);
                break;
            }
            clip_poly_t(&base, &mut buf_b, hi, false);
            emit_clip_fan(out, &buf_b, fill, clip, packed_fade);
        } else {
            let lo_clean = clip_poly_t(&base, &mut buf_a, lo, true);
            if buf_a.len() < 3 {
                if within_hi {
                    break;
                }
                continue;
            }
            if within_hi && lo_clean {
                emit_clip_fan(out, &buf_a, fill, clip, packed_fade);
                break;
            }
            clip_poly_t(&buf_a, &mut buf_b, hi, false);
            emit_clip_fan(out, &buf_b, fill, clip, packed_fade);
        }
    }
    if t_max > t_last && last_fill[3] > 0.0005 {
        clip_poly_t(&base, &mut buf_a, t_last, true);
        emit_clip_fan(out, &buf_a, last_fill, clip, packed_fade);
    }
}

/// Resolves the device-pixel linear gradient axis `(p0, p1)` matching `gradient.rs`.
pub fn resolve_linear_axis(
    verts: &[[f32; 2]],
    at: &impl Fn([f32; 2]) -> [f32; 2],
    gradient: &Gradient,
) -> Option<([f32; 2], [f32; 2])> {
    match gradient.kind() {
        GradientKind::Linear { start, end } => Some((at(start), at(end))),
        GradientKind::LinearAngle { angle } => {
            let (mut x0, mut y0, mut x1, mut y1) =
                (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
            for &v in verts {
                let p = at(v);
                if p[0].is_finite() && p[1].is_finite() {
                    x0 = x0.min(p[0]);
                    y0 = y0.min(p[1]);
                    x1 = x1.max(p[0]);
                    y1 = y1.max(p[1]);
                }
            }
            if !x0.is_finite() {
                return None;
            }
            let (bw, bh) = ((x1 - x0).max(0.0), (y1 - y0).max(0.0));
            let (cx, cy) = ((x0 + x1) * 0.5, (y0 + y1) * 0.5);
            let (sin, cos) = angle.sin_cos();
            let (dx, dy) = (sin, -cos);
            let half_span = (dx.abs() * bw + dy.abs() * bh) * 0.5;
            Some(([cx - dx * half_span, cy - dy * half_span], [cx + dx * half_span, cy + dy * half_span]))
        }
        GradientKind::Radial { .. } => None,
    }
}