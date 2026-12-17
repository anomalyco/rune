//! `usize`-indexed legacy ear-clipping fallback for polygons whose vertex count reaches or
//! exceeds `u32::MAX` on 64-bit targets.

use super::{cross_f32, in_ear, simple_mask};

/// Exact legacy `usize`-indexed ear clipper, preserving identical triangle order and 3-bit
/// boundary antialiasing masks without the `u32` intrusive-ring index ceiling.
#[cold]
pub(super) fn triangulate_usize_fallback(points: &[[f32; 2]]) -> Vec<([usize; 3], u32)> {
    let n = points.len();
    if n < 3 {
        return Vec::new();
    }
    let area: f32 = (0..n)
        .map(|i| {
            let (a, b) = (points[i], points[if i + 1 == n { 0 } else { i + 1 }]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum();
    let ccw = area > 0.0;
    let mut ring: Vec<usize> = (0..n).collect();
    let mut out = Vec::with_capacity(n - 2);
    let mut misses = 0_usize;
    let mut i = 0_usize;
    while ring.len() > 3 {
        let m = ring.len();
        let prev = if i == 0 { m - 1 } else { i - 1 };
        let next = if i + 1 == m { 0 } else { i + 1 };
        let (ia, ib, ic) = (ring[prev], ring[i], ring[next]);
        let (a, b, c) = (points[ia], points[ib], points[ic]);
        let tri_cross = cross_f32(a, b, c, ccw);
        let empty = tri_cross > 0.0
            && ring
                .iter()
                .all(|&k| k == ia || k == ib || k == ic || !in_ear(a, b, c, points[k], ccw));
        if empty || (misses >= m && tri_cross == 0.0) {
            if empty {
                out.push(([ia, ib, ic], simple_mask(n, ia, ib, ic)));
            }
            ring.remove(i);
            misses = 0;
            i %= ring.len();
        } else {
            misses += 1;
            if misses > 2 * m {
                for k in 1..ring.len() - 1 {
                    let (x, y, z) = (ring[0], ring[k], ring[k + 1]);
                    out.push(([x, y, z], simple_mask(n, x, y, z)));
                }
                return out;
            }
            i = next;
        }
    }
    let (a, b, c) = (ring[0], ring[1], ring[2]);
    out.push(([a, b, c], simple_mask(n, a, b, c)));
    out
}
