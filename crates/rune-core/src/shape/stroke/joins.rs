//! Stroke cap dots, corner joins, circular arc tessellation, and AABB-clustered triangulation for
//! [`expand_stroke`](super::expand_stroke).

use std::f64::consts::{PI, TAU};

use crate::shape::{FillRule, LineCap, triangulate_compound};

use super::{ExpandedTriangles, GEOM_EPS, LineJoin, PieceContours};

/// Maximum chord sagitta error (in the caller's coordinate unit) when tessellating round arcs.
const ARC_TOLERANCE: f64 = 0.15;
/// Hard ceiling on polygonal steps for a full 2π round cap or zero-length dot.
const MAX_CIRCLE_STEPS: usize = 64;

#[inline]
pub(super) fn offset_pt(p: [f64; 2], n: [f64; 2], hw: f64) -> [f64; 2] {
    [p[0] + n[0] * hw, p[1] + n[1] * hw]
}

fn try_push_miter(out: &mut Vec<[f64; 2]>, p: [f64; 2], n1: [f64; 2], n2: [f64; 2], denom: f64, hw: f64) -> bool {
    let k = hw / denom;
    let (mx, my) = (p[0] + (n1[0] + n2[0]) * k, p[1] + (n1[1] + n2[1]) * k);
    if mx.is_finite() && my.is_finite() {
        out.push([mx, my]);
        true
    } else {
        false
    }
}

/// Expands a zero-length subpath or zero-length dash dot according to `cap`.
pub(super) fn expand_dot(center: [f64; 2], dir: [f64; 2], hw: f64, cap: LineCap) -> Vec<Vec<[f64; 2]>> {
    match cap {
        LineCap::Butt => Vec::new(),
        LineCap::Square => {
            let len = dir[0].hypot(dir[1]);
            let d = if len > GEOM_EPS { [dir[0] / len, dir[1] / len] } else { [1.0, 0.0] };
            let n = [-d[1], d[0]];
            vec![vec![
                offset_pt(center, [-d[0] - n[0], -d[1] - n[1]], hw),
                offset_pt(center, [d[0] - n[0], d[1] - n[1]], hw),
                offset_pt(center, [d[0] + n[0], d[1] + n[1]], hw),
                offset_pt(center, [-d[0] + n[0], -d[1] + n[1]], hw),
            ]]
        }
        LineCap::Round => {
            let steps = arc_steps(hw, TAU).max(8);
            let ring = (0..steps)
                .map(|i| {
                    let (s, c) = (TAU * (i as f64) / (steps as f64)).sin_cos();
                    offset_pt(center, [c, s], hw)
                })
                .collect();
            vec![ring]
        }
    }
}

/// Emits an outer corner join sweeping CCW from unit normal `o1` to `o2`.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_outer_join(
    out: &mut Vec<[f64; 2]>,
    p: [f64; 2],
    o1: [f64; 2],
    o2: [f64; 2],
    dot: f64,
    hw: f64,
    join: LineJoin,
    miter_limit: f64,
) {
    if join == LineJoin::Miter {
        let denom = 1.0 + dot;
        if denom > 1e-12 && denom * miter_limit * miter_limit >= 2.0 && try_push_miter(out, p, o1, o2, denom, hw) {
            return;
        }
    }
    out.push(offset_pt(p, o1, hw));
    if join == LineJoin::Round {
        let mut sweep = (o1[0] * o2[1] - o1[1] * o2[0]).atan2(o1[0] * o2[0] + o1[1] * o2[1]);
        if sweep < 0.0 {
            sweep += TAU;
        }
        if sweep > 1e-4 {
            push_ccw_arc(out, p, o1, sweep, hw);
        }
    }
    out.push(offset_pt(p, o2, hw));
}

/// Emits an inner corner join: uses the exact inner miter when it lies safely within both
/// neighbouring half-segments (`t_in < 0.49 * min(len1, len2)`), otherwise routes through the
/// centerline pivot `p` so the overlap loop retains strictly positive winding under `NonZero`.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_inner_join(
    out: &mut Vec<[f64; 2]>,
    p: [f64; 2],
    in_first: [f64; 2],
    in_second: [f64; 2],
    abs_cross: f64,
    dot: f64,
    len1: f64,
    len2: f64,
    hw: f64,
) {
    let denom = 1.0 + dot;
    if denom > 1e-12
        && (hw * abs_cross) / denom < 0.49 * len1.min(len2)
        && try_push_miter(out, p, in_first, in_second, denom, hw)
    {
        return;
    }
    out.push(offset_pt(p, in_first, hw));
    out.push(p);
    out.push(offset_pt(p, in_second, hw));
}

/// Emits interior points (excluding start and end) of a CCW circular arc from unit direction `u`.
pub(super) fn push_ccw_arc(out: &mut Vec<[f64; 2]>, center: [f64; 2], u: [f64; 2], sweep: f64, hw: f64) {
    let steps = arc_steps(hw, sweep);
    if steps <= 1 {
        return;
    }
    let a0 = u[1].atan2(u[0]);
    for i in 1..steps {
        let (s, c) = (a0 + sweep * (i as f64) / (steps as f64)).sin_cos();
        out.push(offset_pt(center, [c, s], hw));
    }
}

/// Polygonal step count for an arc of radius `r` and angle `sweep` within [`ARC_TOLERANCE`].
fn arc_steps(r: f64, sweep: f64) -> usize {
    if !r.is_finite() || r <= 0.0 || !sweep.is_finite() || sweep <= 1e-4 {
        return 1;
    }
    let min_steps = (sweep / (PI * 0.25)).ceil().max(1.0) as usize;
    let max_steps = ((sweep / TAU) * (MAX_CIRCLE_STEPS as f64)).ceil().max(1.0) as usize;
    let dtheta = 2.0 * (1.0 - ARC_TOLERANCE / r).clamp(-1.0, 1.0).acos();
    let tol_steps = if dtheta > 1e-4 { (sweep / dtheta).ceil() as usize } else { max_steps };
    tol_steps.clamp(min_steps, max_steps.max(min_steps).min(MAX_CIRCLE_STEPS))
}

/// Clusters dash pieces whose AABBs overlap and triangulates each cluster independently under
/// [`FillRule::NonZero`] so disjoint dashes avoid cross-piece intersection sweeps while touching
/// or overlapping dashes union with zero double-blending.
pub(super) fn triangulate_clustered(pieces: Vec<PieceContours>) -> ExpandedTriangles {
    let count = pieces.len();
    if count == 1 {
        return triangulate_compound(&pieces[0].0, FillRule::NonZero);
    }

    let mut parent: Vec<usize> = (0..count).collect();
    let mut order: Vec<usize> = (0..count).collect();
    // Unique indices break equal-`min_x` ties exactly as the stable sort did.
    order.sort_unstable_by(|&a, &b| pieces[a].1[0].total_cmp(&pieces[b].1[0]).then(a.cmp(&b)));
    let pad_of = |b: [f64; 4]| (b[2] - b[0]).max(b[3] - b[1]).max(1.0) * 1e-5;

    for idx_a in 0..count {
        let i = order[idx_a];
        let bi = pieces[i].1;
        let pad_i = pad_of(bi);
        for &j in &order[idx_a + 1..] {
            let bj = pieces[j].1;
            let pad = pad_i.max(pad_of(bj));
            if bj[0] > bi[2] + pad {
                break;
            }
            if bj[1] <= bi[3] + pad && bi[1] <= bj[3] + pad {
                uf_union(&mut parent, i, j);
            }
        }
    }

    let mut groups: Vec<Vec<Vec<[f32; 2]>>> = vec![Vec::new(); count];
    for (i, (contours, _)) in pieces.into_iter().enumerate() {
        let root = uf_find(&mut parent, i);
        groups[root].extend(contours);
    }

    let mut all_verts = Vec::new();
    let mut all_tris = Vec::new();
    for group in groups {
        if group.is_empty() {
            continue;
        }
        let (verts, tris) = triangulate_compound(&group, FillRule::NonZero);
        if tris.is_empty() {
            continue;
        }
        let base = all_verts.len();
        all_verts.extend(verts);
        all_tris.extend(tris.into_iter().map(|([a, b, c], aa)| ([a + base, b + base, c + base], aa)));
    }
    (all_verts, all_tris)
}

fn uf_find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn uf_union(parent: &mut [usize], a: usize, b: usize) {
    let (ra, rb) = (uf_find(parent, a), uf_find(parent, b));
    if ra != rb {
        parent[rb] = ra;
    }
}
