//! Builds and triangulates stroke contours when a direct ribbon cannot be used.

use std::f64::consts::PI;

use crate::shape::{FillRule, triangulate_compound};

use super::joins::{
    collapse_collinear_vertices, expand_dot, extract_snapped_boundary_loops, offset_pt,
    push_ccw_arc, push_inner_join, push_outer_join,
};
use super::{GEOM_EPS, LineCap, LineJoin, dist2_sq, tri_area2_f64};

/// Snaps anchor-relative `f64` fallback contours directly to exact world `f32` coordinates
/// recentered around a lossless integer `snap_anchor`, deduplicates consecutive identical snapped
/// vertices, and triangulates under `FillRule::NonZero`.
///
/// Snapping before `triangulate_compound` ensures dashes or edges that touch or overlap after
/// final `f32` rounding at any coordinate scale are already overlapping in the arrangement input
/// and resolve cleanly in one pass. If any Steiner intersection vertex shifts when converted back
/// to world `f32` or any triangle flips/collapses, runs up to two snapped-boundary re-triangulation
/// passes and filters to strictly positive-area triangles.
///
/// Returns `false` (clearing both output buffers) if any coordinate overflows to non-finite.
pub(super) fn triangulate_snapped_contours(
    raw_contours: &[Vec<[f64; 2]>],
    anchor: [f64; 2],
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
) -> bool {
    if raw_contours.is_empty() {
        return true;
    }

    let mut world_loops: Vec<Vec<[f32; 2]>> = Vec::with_capacity(raw_contours.len());
    let (rx, ry) = (anchor[0].round(), anchor[1].round());
    let (mut can_snap_x, mut can_snap_y) = (rx.is_finite() && rx != 0.0, ry.is_finite() && ry != 0.0);

    for loop_pts in raw_contours {
        if loop_pts.len() < 3 {
            continue;
        }
        let mut world_loop = Vec::with_capacity(loop_pts.len());
        for &[lx, ly] in loop_pts {
            if !lx.is_finite() || !ly.is_finite() {
                out_verts.clear();
                out_tris.clear();
                return false;
            }
            let (wx, wy) = ((lx + anchor[0]) as f32, (ly + anchor[1]) as f32);
            if !wx.is_finite() || !wy.is_finite() {
                out_verts.clear();
                out_tris.clear();
                return false;
            }
            if world_loop.last() == Some(&[wx, wy]) {
                continue;
            }
            if can_snap_x {
                let vx = (f64::from(wx) - rx) as f32;
                if !vx.is_finite()
                    || (f64::from(wx) - rx).abs() > f64::from(wx).abs()
                    || f64::from(vx) + rx != f64::from(wx)
                {
                    can_snap_x = false;
                }
            }
            if can_snap_y {
                let vy = (f64::from(wy) - ry) as f32;
                if !vy.is_finite()
                    || (f64::from(wy) - ry).abs() > f64::from(wy).abs()
                    || f64::from(vy) + ry != f64::from(wy)
                {
                    can_snap_y = false;
                }
            }
            world_loop.push([wx, wy]);
        }
        while world_loop.len() > 1 && world_loop.first() == world_loop.last() {
            world_loop.pop();
        }
        if world_loop.len() >= 3 {
            world_loops.push(world_loop);
        }
    }

    if world_loops.is_empty() {
        return true;
    }

    let snap_anchor = [if can_snap_x { rx } else { 0.0 }, if can_snap_y { ry } else { 0.0 }];
    let mut cur_loops: Vec<Vec<[f32; 2]>> = world_loops
        .into_iter()
        .map(|loop_pts| {
            loop_pts
                .into_iter()
                .map(|[wx, wy]| [
                    (f64::from(wx) - snap_anchor[0]) as f32,
                    (f64::from(wy) - snap_anchor[1]) as f32,
                ])
                .collect()
        })
        .collect();

    let base = out_verts.len();
    for pass in 0..3 {
        if cur_loops.is_empty() {
            return true;
        }
        let (re_verts, re_tris) = triangulate_compound(&cur_loops, FillRule::NonZero);
        if re_tris.is_empty() {
            return true;
        }
        out_verts.reserve(re_verts.len());
        let mut any_shifted = false;
        for &[vx, vy] in &re_verts {
            let (wx, wy) = (
                (f64::from(vx) + snap_anchor[0]) as f32,
                (f64::from(vy) + snap_anchor[1]) as f32,
            );
            if !wx.is_finite() || !wy.is_finite() {
                out_verts.clear();
                out_tris.clear();
                return false;
            }
            if (f64::from(wx) - snap_anchor[0]) as f32 != vx
                || (f64::from(wy) - snap_anchor[1]) as f32 != vy
            {
                any_shifted = true;
            }
            out_verts.push([wx, wy]);
        }
        let re_world = &out_verts[base..];
        let re_all_positive = re_tris.iter().all(|&([a, b, c], _)| {
            let a2 = tri_area2_f64(re_world[a], re_world[b], re_world[c]);
            a2.is_finite() && a2 > 0.0
        });
        if (!any_shifted && re_all_positive) || pass == 2 {
            let tris_before = out_tris.len();
            out_tris.reserve(re_tris.len());
            for &([a, b, c], aa) in &re_tris {
                let a2 = tri_area2_f64(re_world[a], re_world[b], re_world[c]);
                if a2.is_finite() && a2 > 0.0 {
                    out_tris.push(([a + base, b + base, c + base], aa));
                }
            }
            if out_tris.len() == tris_before {
                out_verts.truncate(base);
            }
            return true;
        }
        cur_loops = extract_snapped_boundary_loops(re_world, &re_tris, snap_anchor);
        out_verts.truncate(base);
    }
    true
}

/// Expands one dash piece into positive-winding CCW/CW homological ribbon contours.
pub(super) fn expand_piece_contours(
    points: &[[f64; 2]],
    closed: bool,
    dot_dir: [f64; 2],
    hw: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
) -> Vec<Vec<[f64; 2]>> {
    expand_piece_contours_capped(points, closed, dot_dir, hw, cap, cap, None, None, join, miter_limit)
}

/// Expands one polyline piece with independent start/end caps and optional exact `(right, left)`
/// butt-cut vertices for hybrid local patches so cut edges match adjacent direct runs bit-for-bit.
pub(super) fn expand_piece_contours_capped(
    points: &[[f64; 2]],
    closed: bool,
    dot_dir: [f64; 2],
    hw: f64,
    start_cap: LineCap,
    end_cap: LineCap,
    start_cut_rl: Option<([f64; 2], [f64; 2])>,
    end_cut_rl: Option<([f64; 2], [f64; 2])>,
    join: LineJoin,
    miter_limit: f64,
) -> Vec<Vec<[f64; 2]>> {
    let mut clean: Vec<[f64; 2]> = Vec::with_capacity(points.len());
    for &p in points {
        if clean.last().is_none_or(|&prev| dist2_sq(prev, p) > GEOM_EPS * GEOM_EPS) {
            clean.push(p);
        }
    }
    if closed {
        while clean.len() > 1 && dist2_sq(clean[0], clean[clean.len() - 1]) <= GEOM_EPS * GEOM_EPS {
            clean.pop();
        }
    }
    collapse_collinear_vertices(&mut clean, closed);
    if clean.is_empty() {
        return Vec::new();
    }
    if clean.len() == 1 {
        return expand_dot(clean[0], dot_dir, hw, start_cap);
    }

    let n_pts = clean.len();
    let m = if closed { n_pts } else { n_pts - 1 };
    let (mut starts, mut dirs, mut left_n, mut right_n, mut lens) = (
        Vec::with_capacity(m),
        Vec::with_capacity(m),
        Vec::with_capacity(m),
        Vec::with_capacity(m),
        Vec::with_capacity(m),
    );
    for i in 0..m {
        let (a, b) = (clean[i], clean[(i + 1) % n_pts]);
        let l = (b[0] - a[0]).hypot(b[1] - a[1]);
        if l <= GEOM_EPS {
            continue;
        }
        let d = [(b[0] - a[0]) / l, (b[1] - a[1]) / l];
        starts.push(a);
        dirs.push(d);
        left_n.push([-d[1], d[0]]);
        right_n.push([d[1], -d[0]]);
        lens.push(l);
    }
    let m = dirs.len();
    if m == 0 {
        return expand_dot(clean[0], dot_dir, hw, start_cap);
    }

    let push_right = |out: &mut Vec<[f64; 2]>, prev: usize, cur: usize, p: [f64; 2]| {
        let cross = dirs[prev][0] * dirs[cur][1] - dirs[prev][1] * dirs[cur][0];
        let dot = dirs[prev][0] * dirs[cur][0] + dirs[prev][1] * dirs[cur][1];
        if cross > GEOM_EPS {
            push_outer_join(out, p, right_n[prev], right_n[cur], dot, hw, join, miter_limit);
        } else if cross < -GEOM_EPS {
            push_inner_join(out, p, right_n[prev], right_n[cur], -cross, dot, lens[prev], lens[cur], hw);
        } else if dot < 0.0 {
            out.push(offset_pt(p, right_n[prev], hw));
            if join == LineJoin::Round {
                push_ccw_arc(out, p, right_n[prev], PI, hw);
            }
            out.push(offset_pt(p, right_n[cur], hw));
        }
    };
    let push_left = |out: &mut Vec<[f64; 2]>, prev: usize, cur: usize, p: [f64; 2]| {
        let cross = dirs[prev][0] * dirs[cur][1] - dirs[prev][1] * dirs[cur][0];
        let dot = dirs[prev][0] * dirs[cur][0] + dirs[prev][1] * dirs[cur][1];
        if cross < -GEOM_EPS {
            push_outer_join(out, p, left_n[cur], left_n[prev], dot, hw, join, miter_limit);
        } else if cross > GEOM_EPS {
            push_inner_join(out, p, left_n[cur], left_n[prev], cross, dot, lens[prev], lens[cur], hw);
        } else if dot < 0.0 {
            out.push(offset_pt(p, left_n[cur], hw));
            out.push(p);
            out.push(offset_pt(p, left_n[prev], hw));
        }
    };

    if closed {
        let (mut right, mut left) = (Vec::with_capacity(m * 2), Vec::with_capacity(m * 2));
        for (i, &start) in starts.iter().enumerate() {
            push_right(&mut right, (i + m - 1) % m, i, start);
        }
        for i in (0..m).rev() {
            push_left(&mut left, (i + m - 1) % m, i, starts[i]);
        }
        vec![right, left]
    } else {
        let mut poly = Vec::with_capacity(m * 4 + 8);
        let (p0, pm, last) = (clean[0], clean[n_pts - 1], m - 1);
        let ext = |n: [f64; 2], d: [f64; 2], s: f64, c: LineCap| {
            if c == LineCap::Square { [n[0] + d[0] * s, n[1] + d[1] * s] } else { n }
        };
        let (r0, l0) = start_cut_rl.unwrap_or_else(|| {
            (
                offset_pt(p0, ext(right_n[0], dirs[0], -1.0, start_cap), hw),
                offset_pt(p0, ext(left_n[0], dirs[0], -1.0, start_cap), hw),
            )
        });
        let (r1, l1) = end_cut_rl.unwrap_or_else(|| {
            (
                offset_pt(pm, ext(right_n[last], dirs[last], 1.0, end_cap), hw),
                offset_pt(pm, ext(left_n[last], dirs[last], 1.0, end_cap), hw),
            )
        });
        poly.push(r0);
        for (i, &start) in starts.iter().enumerate().skip(1) {
            push_right(&mut poly, i - 1, i, start);
        }
        poly.push(r1);
        if end_cap == LineCap::Round && end_cut_rl.is_none() {
            push_ccw_arc(&mut poly, pm, right_n[last], PI, hw);
        }
        poly.push(l1);
        for i in (1..m).rev() {
            push_left(&mut poly, i - 1, i, starts[i]);
        }
        poly.push(l0);
        if start_cap == LineCap::Round && start_cut_rl.is_none() {
            push_ccw_arc(&mut poly, p0, left_n[0], PI, hw);
        }
        vec![poly]
    }
}
