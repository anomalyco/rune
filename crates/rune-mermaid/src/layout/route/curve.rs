//! Cubic and monotone Hermite curve sampling, plus point/segment/rect geometry helpers, for
//! edge routes in layout axes.

use crate::canvas::{bezier, dist, lerp};

/// Controls and sample count for the cubic from `a` to `b` with endpoint slopes `m0`, `m1`;
/// `None` when aligned straight along the rank axis.
fn controls(a: [f32; 2], b: [f32; 2], m0: f32, m1: f32) -> Option<([f32; 2], [f32; 2], usize)> {
    let dy = b[1] - a[1];
    let (c1, c2) = if m0 == 0.0 && m1 == 0.0 {
        if (b[0] - a[0]).abs() < 0.25 {
            return None;
        }
        ([a[0], a[1] + dy * 0.5], [b[0], b[1] - dy * 0.5])
    } else {
        ([a[0] + m0 * dy / 3.0, a[1] + dy / 3.0], [b[0] - m1 * dy / 3.0, b[1] - dy / 3.0])
    };
    let len = dist(a, c1) + dist(c1, c2) + dist(c2, b);
    Some((c1, c2, (len / 3.0).ceil().clamp(8.0, 96.0) as usize))
}

/// Tests every 3-point sample along a cubic/Hermite segment from `a` to `b` (ending at `b`).
pub(super) fn samples_ok(a: [f32; 2], b: [f32; 2], m0: f32, m1: f32, mut ok: impl FnMut([f32; 2]) -> bool) -> bool {
    let seg_ok = |w0: [f32; 2], w1: [f32; 2], ok: &mut dyn FnMut([f32; 2]) -> bool| -> bool {
        let steps = (dist(w0, w1) / 3.0).ceil().max(1.0) as usize;
        (0..steps).all(|k| ok(lerp(w0, w1, k as f32 / steps as f32)))
    };
    let Some((c1, c2, steps)) = controls(a, b, m0, m1) else {
        return seg_ok(a, b, &mut ok) && ok(b);
    };
    let mut prev = a;
    for s in 1..=steps {
        let cur = bezier(a, c1, c2, b, s as f32 / steps as f32);
        if !seg_ok(prev, cur, &mut ok) {
            return false;
        }
        prev = cur;
    }
    ok(b)
}

/// Monotone cubic Hermite (Fritsch–Carlson) slopes `dx/dy` at each anchor: zero at both ends
/// (leaving and arriving square along the rank axis) and at extrema/flats, and weighted harmonic
/// mean at monotonic pass-through bends so multi-segment curves sweep cleanly without shelves.
pub(super) fn anchor_slopes(anchors: &[[f32; 2]]) -> Vec<f32> {
    let n = anchors.len();
    let mut slopes = vec![0.0; n];
    let seg = |w: &[[f32; 2]]| {
        let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
        (dy, if dx.abs() < 0.25 || dy.abs() < 1e-4 { 0.0 } else { dx / dy })
    };
    for k in 1..n.saturating_sub(1) {
        let ((dy0, d0), (dy1, d1)) = (seg(&anchors[k - 1..=k]), seg(&anchors[k..=k + 1]));
        if dy0 * dy1 > 0.0 && d0 * d1 > 0.0 {
            let (h0, h1) = (dy0.abs(), dy1.abs());
            let (w1, w2) = (2.0 * h1 + h0, h1 + 2.0 * h0);
            slopes[k] = (w1 + w2) / (w1 / d0 + w2 / d1);
        }
    }
    slopes
}

pub(super) fn curve_with_slopes(anchors: &[[f32; 2]], slopes: &[f32]) -> Vec<[f32; 2]> {
    let mut out = vec![anchors[0]];
    for k in 0..anchors.len().saturating_sub(1) {
        let (a, b) = (anchors[k], anchors[k + 1]);
        match controls(a, b, slopes[k], slopes[k + 1]) {
            None => out.push(b),
            Some((c1, c2, steps)) => out.extend((1..=steps).map(|s| bezier(a, c1, c2, b, s as f32 / steps as f32))),
        }
    }
    out
}

/// Where `pts` crosses the rank coordinate `y`.
pub(super) fn along(pts: &[[f32; 2]], y: f32) -> Option<f32> {
    pts.windows(2).find_map(|w| {
        let (a, b) = (w[0], w[1]);
        if (a[1] - y) * (b[1] - y) > 0.0 || (a[1] - b[1]).abs() < 1e-5 {
            return None;
        }
        Some(a[0] + (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]))
    })
}

/// Whether rect `r` lies partly inside and partly outside rect `c` (both `[x0, y0, x1, y1]`).
pub(super) fn straddles(r: [f32; 4], c: [f32; 4]) -> bool {
    let overlaps = r[0] < c[2] && r[2] > c[0] && r[1] < c[3] && r[3] > c[1];
    let within = r[0] >= c[0] && r[2] <= c[2] && r[1] >= c[1] && r[3] <= c[3];
    overlaps && !within
}

pub(super) fn seg_dist(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l = dx * dx + dy * dy;
    let t = if l < 1e-6 { 0.0 } else { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l).clamp(0.0, 1.0) };
    dist(p, [a[0] + dx * t, a[1] + dy * t])
}
