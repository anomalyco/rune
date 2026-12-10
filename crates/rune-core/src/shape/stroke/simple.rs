//! Axis-adaptive O(V log V) boundary simplicity verifier for direct stroke ribbons
//! ([`super::ribbon`]).

/// Flattened boundary segment for contiguous sweep-line intersection checking.
#[derive(Clone, Copy)]
pub(super) struct BndSeg {
    min_p: f64,
    max_p: f64,
    min_s: f64,
    max_s: f64,
    a: [f64; 2],
    b: [f64; 2],
    contour: u8,
    edge: u32,
    contour_len: u32,
}

fn indexed_area2(verts: &[[f32; 2]], ring: &[usize]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0f64;
    for i in 0..n {
        let a = verts[ring[i]];
        let b = verts[ring[if i + 1 == n { 0 } else { i + 1 }]];
        sum += f64::from(a[0]) * f64::from(b[1]) - f64::from(b[0]) * f64::from(a[1]);
    }
    sum
}

/// Checks that the ribbon boundary loop(s) have strictly positive net orientation and zero
/// crossings, touches, or collinear foldbacks via an axis-adaptive O(V log V) sweep.
pub(super) fn boundary_is_simple(
    verts: &[[f32; 2]],
    bnd_a: &[usize],
    bnd_b: &[usize],
    sweep: &mut Vec<BndSeg>,
) -> bool {
    if bnd_a.len() < 3 || (!bnd_b.is_empty() && bnd_b.len() < 3) {
        return false;
    }
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &[x, y] in verts {
        let (fx, fy) = (f64::from(x), f64::from(y));
        min_x = min_x.min(fx);
        max_x = max_x.max(fx);
        min_y = min_y.min(fy);
        max_y = max_y.max(fy);
    }
    let span = (max_x - min_x).max(max_y - min_y).max(1.0);
    let eps = span * 1e-6;
    let eps2 = eps * eps;

    let area_a = indexed_area2(verts, bnd_a);
    if bnd_b.is_empty() {
        if area_a <= eps2 {
            return false;
        }
    } else {
        let area_b = indexed_area2(verts, bnd_b);
        if area_a * area_b >= 0.0
            || area_a.abs() <= eps2
            || area_b.abs() <= eps2
            || area_a + area_b <= eps2
        {
            return false;
        }
    }

    let sweep_x = (max_x - min_x) >= (max_y - min_y);
    sweep.clear();
    sweep.reserve(bnd_a.len() + bnd_b.len());
    push_ring_segs(verts, bnd_a, 0, sweep_x, sweep);
    if !bnd_b.is_empty() {
        push_ring_segs(verts, bnd_b, 1, sweep_x, sweep);
    }
    sweep.sort_unstable_by(|a, b| a.min_p.total_cmp(&b.min_p));

    for i in 0..sweep.len() {
        let si = sweep[i];
        for sj in &sweep[i + 1..] {
            if sj.min_p > si.max_p + eps {
                break;
            }
            if sj.min_s > si.max_s + eps || si.min_s > sj.max_s + eps {
                continue;
            }
            if si.contour == sj.contour {
                let n = si.contour_len;
                let adj = (si.edge + 1) % n == sj.edge || (sj.edge + 1) % n == si.edge;
                if adj {
                    if adjacent_fold_back(si, *sj, eps) {
                        return false;
                    }
                    continue;
                }
            }
            if segments_touch_or_cross(si.a, si.b, sj.a, sj.b, eps, eps2) {
                return false;
            }
        }
    }
    true
}

fn push_ring_segs(
    verts: &[[f32; 2]],
    ring: &[usize],
    contour: u8,
    sweep_x: bool,
    out: &mut Vec<BndSeg>,
) {
    let n = ring.len();
    for ei in 0..n {
        let va = verts[ring[ei]];
        let vb = verts[ring[if ei + 1 == n { 0 } else { ei + 1 }]];
        let a = [f64::from(va[0]), f64::from(va[1])];
        let b = [f64::from(vb[0]), f64::from(vb[1])];
        let (min_x, max_x) = (a[0].min(b[0]), a[0].max(b[0]));
        let (min_y, max_y) = (a[1].min(b[1]), a[1].max(b[1]));
        let (min_p, max_p, min_s, max_s) = if sweep_x {
            (min_x, max_x, min_y, max_y)
        } else {
            (min_y, max_y, min_x, max_x)
        };
        out.push(BndSeg {
            min_p,
            max_p,
            min_s,
            max_s,
            a,
            b,
            contour,
            edge: ei as u32,
            contour_len: n as u32,
        });
    }
}

fn adjacent_fold_back(s1: BndSeg, s2: BndSeg, eps: f64) -> bool {
    let (shared, other1, other2) = if (s1.edge + 1) % s1.contour_len == s2.edge {
        (s1.b, s1.a, s2.b)
    } else {
        (s2.b, s2.a, s1.b)
    };
    let v1 = [other1[0] - shared[0], other1[1] - shared[1]];
    let v2 = [other2[0] - shared[0], other2[1] - shared[1]];
    let l1 = v1[0].hypot(v1[1]);
    let l2 = v2[0].hypot(v2[1]);
    if l1 <= 1e-12 || l2 <= 1e-12 {
        return true;
    }
    let dot = v1[0] * v2[0] + v1[1] * v2[1];
    let cross = (v1[0] * v2[1] - v1[1] * v2[0]).abs();
    dot > 0.0 && cross <= eps * l1.max(l2)
}

fn segments_touch_or_cross(
    a1: [f64; 2],
    b1: [f64; 2],
    a2: [f64; 2],
    b2: [f64; 2],
    eps: f64,
    eps2: f64,
) -> bool {
    let d1 = [b1[0] - a1[0], b1[1] - a1[1]];
    let d2 = [b2[0] - a2[0], b2[1] - a2[1]];
    let l1 = d1[0].hypot(d1[1]);
    let l2 = d2[0].hypot(d2[1]);
    if l1 > 1e-12 && l2 > 1e-12 {
        let denom = d1[0] * d2[1] - d1[1] * d2[0];
        if denom.abs() > 1e-12 * l1 * l2 {
            let diff = [a2[0] - a1[0], a2[1] - a1[1]];
            let t1 = (diff[0] * d2[1] - diff[1] * d2[0]) / denom;
            let t2 = (diff[0] * d1[1] - diff[1] * d1[0]) / denom;
            let dt1 = eps / l1;
            let dt2 = eps / l2;
            if t1 >= -dt1 && t1 <= 1.0 + dt1 && t2 >= -dt2 && t2 <= 1.0 + dt2 {
                return true;
            }
        }
    }
    point_seg_dist2(a2, a1, b1) <= eps2
        || point_seg_dist2(b2, a1, b1) <= eps2
        || point_seg_dist2(a1, a2, b2) <= eps2
        || point_seg_dist2(b1, a2, b2) <= eps2
}

#[inline]
fn point_seg_dist2(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let ap = [p[0] - a[0], p[1] - a[1]];
    let len2 = ab[0] * ab[0] + ab[1] * ab[1];
    if len2 == 0.0 {
        return ap[0] * ap[0] + ap[1] * ap[1];
    }
    let t = ((ap[0] * ab[0] + ap[1] * ab[1]) / len2).clamp(0.0, 1.0);
    let proj = [a[0] + ab[0] * t, a[1] + ab[1] * t];
    let (dx, dy) = (p[0] - proj[0], p[1] - proj[1]);
    dx * dx + dy * dy
}
