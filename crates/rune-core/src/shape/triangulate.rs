//! Polygon triangulation for simple and compound [`Shape`](super::Shape) fills.
//!
//! Simple polygons are ear-clipped directly. Compound paths (multiple subpaths, holes, islands,
//! and self-intersecting or overlapping contours) are classified under [`FillRule`], resolved via
//! planar arrangement when edges cross or touch, stitched with mutually-visible Eberly bridges,
//! and ear-clipped with only true contour edges marked in the 3-bit antialiasing mask.

mod fallback;

use rustc_hash::FxHashSet;

use super::FillRule;
use super::planar::{
    self, cross2, extract_boundary_loops, has_intersections_or_touches, is_filled, loop_area2,
    scale_eps, signed_area2, winding_number, winding_number_indexed,
};

const MAX_FAST_COORD: f32 = 1e14;
const X_INDEX_MIN_N: usize = 20;
const STACK_CAP: usize = 256;
const REMOVED: u32 = u32::MAX;

/// Ear-clips a simple polygon. Each triangle is three vertex indices and a mask of which of its
/// edges (a→b, b→c, c→a as bits 0, 1, 2) lie on the polygon's boundary.
#[doc(hidden)]
pub fn triangulate(points: &[[f32; 2]]) -> Vec<([usize; 3], u32)> {
    let n = points.len();
    if n < 3 { return Vec::new(); }
    if n == 3 { return vec![([0, 1, 2], 0b111)]; }
    if matches!(u32::try_from(n), Err(_) | Ok(REMOVED)) {
        return fallback::triangulate_usize_fallback(points);
    }

    // Exact legacy f32 area accumulation + conditioning/bounds check in one pass.
    let (mut area, mut well_conditioned) = (0.0_f32, true);
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY);
    for i in 0..n {
        let (a, b) = (points[i], points[if i + 1 == n { 0 } else { i + 1 }]);
        area += a[0] * b[1] - b[0] * a[1];
        if !a[0].is_finite() || !a[1].is_finite() || a[0].abs() > MAX_FAST_COORD || a[1].abs() > MAX_FAST_COORD {
            well_conditioned = false;
        } else {
            (min_x, max_x) = (min_x.min(a[0]), max_x.max(a[0]));
            (min_y, max_y) = (min_y.min(a[1]), max_y.max(a[1]));
        }
    }
    let use_fast = well_conditioned && area.is_finite() && area != 0.0;
    let ccw = area > 0.0;
    let (dx, dy) = (f64::from(max_x) - f64::from(min_x), f64::from(max_y) - f64::from(min_y));
    if use_fast && let Some(tris) = try_triangulate_strictly_convex(points, ccw, dx, dy) { return tris; }
    let use_x = use_fast && n >= X_INDEX_MIN_N;
    if n <= STACK_CAP {
        let mut links = [[0_u32; 2]; STACK_CAP];
        let mut xs = [(0.0_f32, 0_u32); STACK_CAP];
        let xs_slice: &mut [(f32, u32)] = if use_x { &mut xs[..n] } else { &mut [] };
        ear_clip_simple(points, ccw, dx, dy, &mut links[..n], xs_slice)
    } else {
        let mut links = vec![[0_u32; 2]; n];
        let mut xs = if use_x { vec![(0.0_f32, 0_u32); n] } else { Vec::new() };
        ear_clip_simple(points, ccw, dx, dy, &mut links, &mut xs)
    }
}

/// Fast path for proven simple strictly convex rings (CCW or CW): proves winding 1 via local
/// lexicographic minima (rejecting stars), strict `f64` convexity, and `f32` rounding safety,
/// emitting the exact legacy ear sequence and final `[n - 3, n - 2, n - 1]` vertex order.
fn try_triangulate_strictly_convex(points: &[[f32; 2]], ccw: bool, dx: f64, dy: f64) -> Option<Vec<([usize; 3], u32)>> {
    let (n, sign, mut lex_mins) = (points.len(), if ccw { 1.0_f64 } else { -1.0_f64 }, 0_u32);
    for i in 0..n {
        let (a, b, c) = (points[if i == 0 { n - 1 } else { i - 1 }], points[i], points[if i + 1 == n { 0 } else { i + 1 }]);
        let (e1x, e1y) = (f64::from(b[0]) - f64::from(a[0]), f64::from(b[1]) - f64::from(a[1]));
        let (e2x, e2y) = (f64::from(c[0]) - f64::from(a[0]), f64::from(c[1]) - f64::from(a[1]));
        let tol = 8.0 * f64::EPSILON * ((e1x * e2y).abs() + (e1y * e2x).abs()) + 1e-200;
        if sign * (e1x * e2y - e1y * e2x) <= tol { return None; }
        if lex_lt(b, a) && lex_lt(b, c) { lex_mins += 1; }
    }
    if lex_mins != 1 { return None; }

    // Verify f32 ear positivity and unimodal chord clearance at endpoints `k + 2` and `n - 2`.
    let (a, p_last) = (points[n - 1], points[n - 2]);
    let (ax, ay) = (f64::from(a[0]), f64::from(a[1]));
    for k in 0..n - 3 {
        let (b, c) = (points[k], points[k + 1]);
        if cross_f32(a, b, c, ccw) <= 0.0 { return None; }
        let err_k = 8.0 * f64::from(f32::EPSILON) * ((ax - f64::from(c[0])).abs() * dy + (ay - f64::from(c[1])).abs() * dx) + 1e-24;
        if -sign * cross_f64(c, a, points[k + 2]) <= err_k || (k + 2 != n - 2 && -sign * cross_f64(c, a, p_last) <= err_k) {
            return None;
        }
    }
    let mut out = Vec::with_capacity(n - 2);
    out.push(([n - 1, 0, 1], 0b011));
    out.extend((1..n - 3).map(|k| ([n - 1, k, k + 1], 0b010)));
    out.push(([n - 3, n - 2, n - 1], 0b011));
    Some(out)
}

/// Intrusive-ring ear clipper preserving the exact legacy candidate order and `f32` predicates.
/// Non-empty `x_sorted` bounds containment scans by a rounding-padded `[min_x, max_x]` range
/// with amortized O(1) dead-entry compaction; empty `x_sorted` runs the exact direct ring scan.
fn ear_clip_simple(
    points: &[[f32; 2]], ccw: bool, dx: f64, dy: f64, links: &mut [[u32; 2]], x_sorted: &mut [(f32, u32)],
) -> Vec<([usize; 3], u32)> {
    let n = points.len();
    for i in 0..n { links[i] = [(if i == 0 { n - 1 } else { i - 1 }) as u32, (if i + 1 == n { 0 } else { i + 1 }) as u32]; }
    let use_x_index = !x_sorted.is_empty();
    if use_x_index {
        for (i, slot) in x_sorted.iter_mut().enumerate() { *slot = (points[i][0], i as u32); }
        x_sorted.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    }
    let sign = if ccw { 1.0_f64 } else { -1.0_f64 };
    let (mut x_len, mut m, mut head, mut curr, mut misses) = (n, n, 0_usize, 0_usize, 0_usize);
    let mut out = Vec::with_capacity(n - 2);
    while m > 3 {
        let (ia, ib, ic) = (links[curr][0] as usize, curr, links[curr][1] as usize);
        let (a, b, c) = (points[ia], points[ib], points[ic]);
        let tri_cross = cross_f32(a, b, c, ccw);
        let mut empty = tri_cross > 0.0;
        if empty && !use_x_index {
            let mut k = links[ic][1] as usize;
            while k != ia { if in_ear(a, b, c, points[k], ccw) { empty = false; break; } k = links[k][1] as usize; }
        } else if empty {
            let (min_x64, max_x64) = (f64::from(a[0].min(b[0]).min(c[0])), f64::from(a[0].max(b[0]).max(c[0])));
            let (min_y64, max_y64) = (f64::from(a[1].min(b[1]).min(c[1])), f64::from(a[1].max(b[1]).max(c[1])));
            let (w, h) = (max_x64 - min_x64, max_y64 - min_y64);
            let a_lo = sign * cross_f64(a, b, c) - 8.0 * f64::EPSILON * (w * h) - 1e-300;
            let e_max = 8.0 * f64::from(f32::EPSILON) * (w * dy + h * dx) + 1e-24;
            let (mut lo, mut hi, mut lo_y, mut hi_y) = (0, x_len, f64::NEG_INFINITY, f64::INFINITY);
            if a_lo > 0.0 {
                let inv_a = (2.0 * e_max) / a_lo;
                let (pad_x, pad_y) = (inv_a * w, inv_a * h);
                if pad_x.is_finite() && pad_y.is_finite() {
                    (lo_y, hi_y) = (min_y64 - pad_y, max_y64 + pad_y);
                    if pad_x < dx {
                        let slice = &x_sorted[..x_len];
                        lo = slice.partition_point(|&(x, _)| f64::from(x) < min_x64 - pad_x);
                        hi = lo + slice[lo..].partition_point(|&(x, _)| f64::from(x) <= max_x64 + pad_x);
                    }
                }
            }
            empty = !x_sorted[lo..hi].iter().any(|&(_, k)| {
                let k = k as usize;
                links[k][1] != REMOVED && k != ia && k != ib && k != ic
                    && (lo_y..=hi_y).contains(&f64::from(points[k][1])) && in_ear(a, b, c, points[k], ccw)
            });
        }
        if empty || (misses >= m && tri_cross == 0.0) {
            if empty { out.push(([ia, ib, ic], simple_mask(n, ia, ib, ic))); }
            links[ia][1] = ic as u32; links[ic][0] = ia as u32; links[ib][1] = REMOVED;
            if head == ib { head = ic; }
            (curr, m, misses) = (ic, m - 1, 0);
            if use_x_index && x_len >= 2 * m && x_len >= 16 {
                let mut w = 0;
                for r in 0..x_len { if links[x_sorted[r].1 as usize][1] != REMOVED { x_sorted[w] = x_sorted[r]; w += 1; } }
                x_len = w;
            }
        } else {
            misses += 1;
            if misses > 2 * m {
                let (x, mut y) = (head, links[head][1] as usize);
                let mut z = links[y][1] as usize;
                while z != head { out.push(([x, y, z], simple_mask(n, x, y, z))); (y, z) = (z, links[z][1] as usize); }
                return out;
            }
            curr = ic;
        }
    }
    let (a, b) = (head, links[head][1] as usize);
    let c = links[b][1] as usize;
    out.push(([a, b, c], simple_mask(n, a, b, c)));
    out
}

#[inline] fn cross_f32(a: [f32; 2], b: [f32; 2], c: [f32; 2], ccw: bool) -> f32 {
    let v = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    if ccw { v } else { -v }
}
#[inline] fn cross_f64(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f64 {
    (f64::from(b[0]) - f64::from(a[0])) * (f64::from(c[1]) - f64::from(a[1]))
        - (f64::from(b[1]) - f64::from(a[1])) * (f64::from(c[0]) - f64::from(a[0]))
}
#[inline] fn in_ear(a: [f32; 2], b: [f32; 2], c: [f32; 2], p: [f32; 2], ccw: bool) -> bool {
    cross_f32(a, b, p, ccw) >= 0.0 && cross_f32(b, c, p, ccw) >= 0.0 && cross_f32(c, a, p, ccw) >= 0.0
}
#[inline] fn lex_lt(a: [f32; 2], b: [f32; 2]) -> bool { a[0] < b[0] || (a[0] == b[0] && a[1] < b[1]) }
#[inline] fn simple_mask(n: usize, a: usize, b: usize, c: usize) -> u32 {
    let bnd = |i: usize, j: usize| { let d = i.abs_diff(j); d == 1 || d == n - 1 };
    (bnd(a, b) as u32) | ((bnd(b, c) as u32) << 1) | ((bnd(c, a) as u32) << 2)
}

/// A compound fill's geometry: its points, then each triangle's indices into them and AA edge
/// mask.
type Triangles = (Vec<[f32; 2]>, Vec<([usize; 3], u32)>);

/// Triangulates one or more closed contours together under `rule`, supporting transparent holes,
/// nested islands, and self-intersecting or overlapping subpaths.
///
/// Returns the vertex buffer and a list of `(triangle_indices, aa_edge_mask)` pairs. Only true
/// filled/unfilled contour edges are marked in the 3-bit `aa_edge_mask`; bridge edges and interior
/// diagonals are always unmarked (`0`) so adjacent triangles share hard edges without seams.
#[doc(hidden)]
pub fn triangulate_compound(
    contours: &[Vec<[f32; 2]>],
    rule: FillRule,
) -> Triangles {
    let clean = sanitize_contours(contours);
    if clean.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let eps = scale_eps(&clean);
    let eps2 = eps * eps;
    let loops = if !has_intersections_or_touches(&clean, eps) {
        // Fast path: single simple contour with no self-intersections.
        if clean.len() == 1 {
            if signed_area2(&clean[0]).abs() <= eps2 {
                return (Vec::new(), Vec::new());
            }
            let pts: Vec<[f32; 2]> = clean[0].iter().map(|&[x, y]| [x as f32, y as f32]).collect();
            let tris = triangulate(&pts);
            return (pts, tris);
        }
        classify_disjoint_contours(&clean, rule, eps2)
    } else {
        extract_boundary_loops(&clean, rule, eps)
    };

    if loops.outers.is_empty() {
        return (Vec::new(), Vec::new());
    }

    // Attach each hole to its immediate enclosing outer loop (smallest positive area).
    let outer_areas: Vec<f64> = loops
        .outers
        .iter()
        .map(|o| loop_area2(&loops.vertices, o))
        .collect();
    let outer_boxes: Vec<[f64; 4]> = loops
        .outers
        .iter()
        .map(|o| loop_bbox(&loops.vertices, o))
        .collect();
    let mut holes_of: Vec<Vec<Vec<usize>>> = vec![Vec::new(); loops.outers.len()];

    for hole in loops.holes {
        if hole.len() < 3 {
            continue;
        }
        let a = loops.vertices[hole[0]];
        let b = loops.vertices[hole[1]];
        let mid = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
        let mut parent: Option<(usize, f64)> = None;
        for (oi, outer) in loops.outers.iter().enumerate() {
            let bb = outer_boxes[oi];
            if mid[0] < bb[0] - eps || mid[0] > bb[2] + eps || mid[1] < bb[1] - eps || mid[1] > bb[3] + eps {
                continue;
            }
            if winding_number_indexed(&loops.vertices, outer, mid) != 0 {
                let area = outer_areas[oi];
                if parent.is_none_or(|(_, best)| area < best) {
                    parent = Some((oi, area));
                }
            }
        }
        if let Some((oi, _)) = parent {
            holes_of[oi].push(hole);
        }
    }

    let mut triangles = Vec::new();
    for (oi, outer) in loops.outers.into_iter().enumerate() {
        let mut boundary_edges = FxHashSet::default();
        insert_loop_edges(&mut boundary_edges, &outer);
        let holes = std::mem::take(&mut holes_of[oi]);
        for h in &holes {
            insert_loop_edges(&mut boundary_edges, h);
        }
        let has_holes = !holes.is_empty();
        let mut ring = outer;
        if has_holes {
            stitch_holes(&loops.vertices, &mut ring, holes, eps);
        }
        ear_clip_ring(&loops.vertices, ring, &mut boundary_edges, has_holes, eps, &mut triangles);
    }

    let verts: Vec<[f32; 2]> = loops
        .vertices
        .into_iter()
        .map(|[x, y]| [x as f32, y as f32])
        .collect();
    (verts, triangles)
}

/// Removes non-finite points, consecutive duplicates, closing duplicates, and geometrically
/// degenerate (collinear or collapsed) contours while keeping self-intersecting zero-net-area
/// contours such as bowties and figure-eights for planar splitting.
fn sanitize_contours(contours: &[Vec<[f32; 2]>]) -> Vec<Vec<[f64; 2]>> {
    let mut raw: Vec<Vec<[f64; 2]>> = Vec::with_capacity(contours.len());
    for c in contours {
        if c.len() < 3 || c.iter().any(|p| !p[0].is_finite() || !p[1].is_finite()) {
            continue;
        }
        let pts: Vec<[f64; 2]> = c.iter().map(|&[x, y]| [f64::from(x), f64::from(y)]).collect();
        raw.push(pts);
    }
    if raw.is_empty() {
        return Vec::new();
    }
    let eps = scale_eps(&raw);
    let eps2 = eps * eps;
    let mut out = Vec::with_capacity(raw.len());
    for pts in raw {
        let mut dedup: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
        for p in pts {
            if let Some(&prev) = dedup.last()
                && dist2(prev, p) <= eps2
            {
                continue;
            }
            dedup.push(p);
        }
        while dedup.len() >= 2 && dist2(dedup[0], *dedup.last().unwrap()) <= eps2 {
            dedup.pop();
        }
        if dedup.len() >= 3 && !is_collinear(&dedup, eps) {
            out.push(dedup);
        }
    }
    out
}

/// Returns true if every vertex lies within `eps` of a single line (including a collapsed point).
fn is_collinear(pts: &[[f64; 2]], eps: f64) -> bool {
    let a = pts[0];
    let Some(&b) = pts
        .iter()
        .skip(1)
        .max_by(|&&p, &&q| dist2(a, p).total_cmp(&dist2(a, q)))
    else {
        return true;
    };
    let Some(&c) = pts
        .iter()
        .max_by(|&&p, &&q| dist2(b, p).total_cmp(&dist2(b, q)))
    else {
        return true;
    };
    let len = (c[0] - b[0]).hypot(c[1] - b[1]);
    if len <= eps {
        return true;
    }
    let tol = eps * len;
    pts.iter().all(|&p| cross2(b, c, p).abs() <= tol)
}

/// Classifies non-intersecting contours into positive-area outers and negative-area holes under
/// `rule`, dropping contours that have filled (or unfilled) regions on both sides.
fn classify_disjoint_contours(contours: &[Vec<[f64; 2]>], rule: FillRule, eps2: f64) -> planar::Loops {
    let areas: Vec<f64> = contours.iter().map(|c| signed_area2(c)).collect();
    let mut vertices = Vec::new();
    let mut outers = Vec::new();
    let mut holes = Vec::new();

    for (i, c) in contours.iter().enumerate() {
        if areas[i].abs() <= eps2 {
            continue;
        }
        let probe = c[0];
        let w_out: i32 = contours
            .iter()
            .enumerate()
            .filter(|&(j, _)| j != i)
            .map(|(_, other)| winding_number(other, probe))
            .sum();
        let sign = if areas[i] > 0.0 { 1 } else { -1 };
        let f_out = is_filled(w_out, rule);
        let f_in = is_filled(w_out + sign, rule);
        if f_out == f_in {
            continue;
        }
        let base = vertices.len();
        vertices.extend_from_slice(c);
        let mut ring: Vec<usize> = (base..base + c.len()).collect();
        if !f_out && f_in {
            // Outer boundary: ensure positive signed area (interior on the left).
            if areas[i] < 0.0 {
                ring.reverse();
            }
            outers.push(ring);
        } else {
            // Hole boundary: ensure negative signed area (filled exterior on the left).
            if areas[i] > 0.0 {
                ring.reverse();
            }
            holes.push(ring);
        }
    }

    planar::Loops { vertices, outers, holes }
}

/// Splices every hole into `ring` via mutually-visible Eberly bridge edges, sorted rightmost first.
fn stitch_holes(verts: &[[f64; 2]], ring: &mut Vec<usize>, holes: Vec<Vec<usize>>, eps: f64) {
    let mut keyed: Vec<(f64, f64, usize, Vec<usize>)> = holes
        .into_iter()
        .map(|h| {
            let (mi, mp) = rightmost_vertex(verts, &h);
            (mp[0], mp[1], mi, h)
        })
        .collect();
    // Rightmost hole first (largest x; tie-break smallest y).
    keyed.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.total_cmp(&b.1)));

    for (_, _, m_idx, hole) in keyed {
        let m_vert = hole[m_idx];
        let h_len = hole.len();
        let h_next = verts[hole[(m_idx + 1) % h_len]];
        let Some(r_idx) = find_bridge_vertex(verts, ring, m_vert, h_next, eps) else {
            continue;
        };
        let p_vert = ring[r_idx];
        let mut splice = Vec::with_capacity(h_len + 2);
        if p_vert == m_vert || dist2(verts[p_vert], verts[m_vert]) <= eps * eps {
            // Touching hole: splice directly at the shared vertex without a zero-length bridge.
            for step in 1..=h_len {
                splice.push(hole[(m_idx + step) % h_len]);
            }
        } else {
            // Bridge P -> M, walk around hole back to M, bridge M -> P.
            for step in 0..=h_len {
                splice.push(hole[(m_idx + step) % h_len]);
            }
            splice.push(p_vert);
        }
        ring.splice(r_idx + 1..r_idx + 1, splice);
    }
}

/// Returns `(index_in_hole, coords)` of the vertex with maximum x (tie-break minimum y).
fn rightmost_vertex(verts: &[[f64; 2]], hole: &[usize]) -> (usize, [f64; 2]) {
    let mut best_i = 0;
    let mut best_p = verts[hole[0]];
    for (i, &vi) in hole.iter().enumerate().skip(1) {
        let p = verts[vi];
        if p[0] > best_p[0] || (p[0] == best_p[0] && p[1] < best_p[1]) {
            best_i = i;
            best_p = p;
        }
    }
    (best_i, best_p)
}

/// Finds the index in `ring` of a vertex mutually visible from `verts[m_vert]` using David
/// Eberly's horizontal rightward ray algorithm.
fn find_bridge_vertex(
    verts: &[[f64; 2]],
    ring: &[usize],
    m_vert: usize,
    hole_next: [f64; 2],
    eps: f64,
) -> Option<usize> {
    let m = verts[m_vert];
    let n = ring.len();
    let eps2 = eps * eps;

    // Case 1: M already coincides with a vertex of ring.
    let mut touch_fallback = None;
    for i in 0..n {
        if ring[i] == m_vert || dist2(verts[ring[i]], m) <= eps2 {
            let prev = verts[ring[(i + n - 1) % n]];
            let curr = verts[ring[i]];
            let next = verts[ring[(i + 1) % n]];
            if in_cone(prev, curr, next, hole_next) {
                return Some(i);
            }
            touch_fallback = Some(i);
        }
    }
    if touch_fallback.is_some() {
        return touch_fallback;
    }

    // Case 2: Cast a +x ray from M and find the closest intersection with a right-facing edge.
    let mut best_x = f64::INFINITY;
    let mut best_edge: Option<(usize, usize)> = None;

    for i in 0..n {
        let j = (i + 1) % n;
        let a = verts[ring[i]];
        let b = verts[ring[j]];
        if a[1] == m[1] && b[1] == m[1] {
            // Horizontal edge lying on the ray line.
            let hi_x = a[0].max(b[0]);
            if hi_x >= m[0] - eps {
                let x_hit = a[0].min(b[0]).max(m[0]);
                if x_hit < best_x - eps {
                    best_x = x_hit;
                    best_edge = Some((i, j));
                }
            }
            continue;
        }
        // For a positive-area ring, right-facing edges cross y = m.y upward (a.y <= m.y <= b.y).
        if a[1] <= m[1] && b[1] >= m[1] && a[1] < b[1] {
            let t = (m[1] - a[1]) / (b[1] - a[1]);
            let x_hit = a[0] + t * (b[0] - a[0]);
            if x_hit >= m[0] - eps && x_hit < best_x - eps {
                best_x = x_hit;
                best_edge = Some((i, j));
            }
        }
    }

    let (ei, ej) = best_edge?;
    let a = verts[ring[ei]];
    let b = verts[ring[ej]];
    let hit = [best_x, m[1]];

    // Direct hit on an endpoint of the closest edge.
    if dist2(hit, a) <= eps2 {
        return Some(pick_cone_occurrence(verts, ring, ei, m, eps2));
    }
    if dist2(hit, b) <= eps2 {
        return Some(pick_cone_occurrence(verts, ring, ej, m, eps2));
    }

    // Otherwise, candidate P is the endpoint of the hit edge with larger x.
    let p_idx = if a[0] >= b[0] { ei } else { ej };
    let p = verts[ring[p_idx]];

    // Check if any reflex (or flat) vertex of ring lies inside or on triangle (M, hit, P).
    let mut best_reflex: Option<(usize, f64, f64)> = None;
    for k in 0..n {
        let q = verts[ring[k]];
        if ring[k] == ring[p_idx] || dist2(q, p) <= eps2 || dist2(q, m) <= eps2 {
            continue;
        }
        let prev = verts[ring[(k + n - 1) % n]];
        let next = verts[ring[(k + 1) % n]];
        if cross2(prev, q, next) > eps2 {
            // Strictly convex vertex cannot block visibility inside (M, hit, P).
            continue;
        }
        if !point_in_triangle_any_winding(q, m, hit, p, eps) {
            continue;
        }
        if !in_cone(prev, q, next, m) {
            continue;
        }
        let dx = (q[0] - m[0]).max(0.0);
        let dy = (q[1] - m[1]).abs();
        let tan = if dx > 1e-12 { dy / dx } else { f64::INFINITY };
        let d2 = dist2(m, q);
        let better = match best_reflex {
            None => true,
            Some((_, b_tan, b_d2)) => tan < b_tan - 1e-12 || ((tan - b_tan).abs() <= 1e-12 && d2 < b_d2),
        };
        if better {
            best_reflex = Some((k, tan, d2));
        }
    }

    let chosen = best_reflex.map_or(p_idx, |(k, _, _)| k);
    Some(pick_cone_occurrence(verts, ring, chosen, m, eps2))
}

/// When a vertex appears more than once in `ring` (from an earlier bridge), selects the occurrence
/// whose local interior cone contains `target`.
fn pick_cone_occurrence(
    verts: &[[f64; 2]],
    ring: &[usize],
    fallback: usize,
    target: [f64; 2],
    eps2: f64,
) -> usize {
    let n = ring.len();
    let v = ring[fallback];
    let pv = verts[v];
    for i in 0..n {
        if ring[i] == v || dist2(verts[ring[i]], pv) <= eps2 {
            let prev = verts[ring[(i + n - 1) % n]];
            let next = verts[ring[(i + 1) % n]];
            if in_cone(prev, verts[ring[i]], next, target) {
                return i;
            }
        }
    }
    fallback
}

/// Whether `target` lies inside the local interior cone of vertex `p` in a positive-area ring.
fn in_cone(prev: [f64; 2], p: [f64; 2], next: [f64; 2], target: [f64; 2]) -> bool {
    if cross2(prev, p, next) >= 0.0 {
        cross2(prev, p, target) >= 0.0 && cross2(p, next, target) >= 0.0
    } else {
        !(cross2(next, p, target) > 0.0 && cross2(p, prev, target) > 0.0)
    }
}

/// Inclusive point-in-triangle test independent of `(a, b, c)` orientation.
fn point_in_triangle_any_winding(
    q: [f64; 2],
    a: [f64; 2],
    b: [f64; 2],
    c: [f64; 2],
    eps: f64,
) -> bool {
    let area2 = cross2(a, b, c);
    let tol = eps * eps;
    if area2.abs() <= tol {
        // Degenerate triangle (e.g. horizontal M -> hit -> P): check bounding box + collinearity.
        let min_x = a[0].min(b[0]).min(c[0]) - eps;
        let max_x = a[0].max(b[0]).max(c[0]) + eps;
        let min_y = a[1].min(b[1]).min(c[1]) - eps;
        let max_y = a[1].max(b[1]).max(c[1]) + eps;
        return q[0] >= min_x && q[0] <= max_x && q[1] >= min_y && q[1] <= max_y;
    }
    let sign = if area2 > 0.0 { 1.0 } else { -1.0 };
    cross2(a, b, q) * sign >= -tol
        && cross2(b, c, q) * sign >= -tol
        && cross2(c, a, q) * sign >= -tol
}

/// Ear-clips a positive-area ring (possibly containing duplicate bridge vertices) while marking
/// only edges present in `boundary_edges` in the 3-bit antialiasing mask.
fn ear_clip_ring(
    verts: &[[f64; 2]],
    mut ring: Vec<usize>,
    boundary_edges: &mut FxHashSet<(usize, usize)>,
    has_bridges: bool,
    eps: f64,
    out: &mut Vec<([usize; 3], u32)>,
) {
    let eps2 = eps * eps;
    let mut misses = 0usize;
    let mut i = 0usize;

    while ring.len() > 3 {
        let m = ring.len();
        let idx_prev = (i + m - 1) % m;
        let idx_curr = i % m;
        let idx_next = (i + 1) % m;
        let (ia, ib, ic) = (ring[idx_prev], ring[idx_curr], ring[idx_next]);

        // Drop consecutive duplicate vertices or zero-area collapsed bridge flaps (A -> B -> A).
        if ia == ib || ib == ic {
            ring.remove(idx_curr);
            misses = 0;
            i %= ring.len();
            continue;
        }
        if ia == ic {
            ring.remove(idx_curr);
            misses = 0;
            i %= ring.len();
            continue;
        }

        let (a, b, c) = (verts[ia], verts[ib], verts[ic]);
        let area2 = cross2(a, b, c);
        let strict_inside = misses < 2 * m;

        let is_ear = area2 > 0.0 && {
            let no_point_inside = ring.iter().all(|&k| {
                if k == ia || k == ib || k == ic {
                    return true;
                }
                let p = verts[k];
                if dist2(p, a) <= eps2 || dist2(p, b) <= eps2 || dist2(p, c) <= eps2 {
                    return true;
                }
                if strict_inside {
                    !(cross2(a, b, p) >= 0.0 && cross2(b, c, p) >= 0.0 && cross2(c, a, p) >= 0.0)
                } else {
                    !(cross2(a, b, p) > eps2 && cross2(b, c, p) > eps2 && cross2(c, a, p) > eps2)
                }
            });
            no_point_inside && (!has_bridges || !diagonal_crosses_ring(verts, &ring, idx_prev, idx_next, eps2))
        };

        if is_ear {
            out.push(([ia, ib, ic], edge_mask(boundary_edges, ia, ib, ic)));
            ring.remove(idx_curr);
            misses = 0;
            i %= ring.len();
        } else if misses >= m && area2.abs() <= eps2 {
            // Drop collinear vertex; preserve boundary AA if both adjacent edges were boundaries.
            if boundary_edges.contains(&canon(ia, ib)) && boundary_edges.contains(&canon(ib, ic)) {
                boundary_edges.insert(canon(ia, ic));
            }
            ring.remove(idx_curr);
            misses = 0;
            i %= ring.len();
        } else {
            misses += 1;
            if misses > 3 * m {
                for k in 1..ring.len() - 1 {
                    let (x, y, z) = (ring[0], ring[k], ring[k + 1]);
                    if x != y && y != z && x != z && cross2(verts[x], verts[y], verts[z]).abs() > eps2 {
                        out.push(([x, y, z], edge_mask(boundary_edges, x, y, z)));
                    }
                }
                return;
            }
            i = (i + 1) % m;
        }
    }

    if ring.len() == 3 {
        let (a, b, c) = (ring[0], ring[1], ring[2]);
        if a != b && b != c && a != c && cross2(verts[a], verts[b], verts[c]).abs() > eps2 {
            out.push(([a, b, c], edge_mask(boundary_edges, a, b, c)));
        }
    }
}

/// Returns true if the chord `(ring[ia_pos], ring[ic_pos])` properly crosses any ring edge or
/// leaves the local interior cone at either endpoint.
fn diagonal_crosses_ring(
    verts: &[[f64; 2]],
    ring: &[usize],
    ia_pos: usize,
    ic_pos: usize,
    eps2: f64,
) -> bool {
    let m = ring.len();
    let ia = ring[ia_pos];
    let ic = ring[ic_pos];
    let a = verts[ia];
    let c = verts[ic];
    let a_prev = verts[ring[(ia_pos + m - 1) % m]];
    let a_next = verts[ring[(ia_pos + 1) % m]];
    let c_prev = verts[ring[(ic_pos + m - 1) % m]];
    let c_next = verts[ring[(ic_pos + 1) % m]];
    if !in_cone(a_prev, a, a_next, c) || !in_cone(c_prev, c, c_next, a) {
        return true;
    }
    for k in 0..m {
        let k2 = (k + 1) % m;
        let u = ring[k];
        let v = ring[k2];
        if u == ia || u == ic || v == ia || v == ic {
            continue;
        }
        let pu = verts[u];
        let pv = verts[v];
        if dist2(pu, a) <= eps2 || dist2(pu, c) <= eps2 || dist2(pv, a) <= eps2 || dist2(pv, c) <= eps2 {
            continue;
        }
        let d1 = cross2(a, c, pu);
        let d2 = cross2(a, c, pv);
        let d3 = cross2(pu, pv, a);
        let d4 = cross2(pu, pv, c);
        if ((d1 > eps2 && d2 < -eps2) || (d1 < -eps2 && d2 > eps2))
            && ((d3 > eps2 && d4 < -eps2) || (d3 < -eps2 && d4 > eps2))
        {
            return true;
        }
    }
    false
}

#[inline]
fn canon(a: usize, b: usize) -> (usize, usize) {
    if a < b { (a, b) } else { (b, a) }
}

fn insert_loop_edges(set: &mut FxHashSet<(usize, usize)>, ring: &[usize]) {
    let n = ring.len();
    for i in 0..n {
        set.insert(canon(ring[i], ring[(i + 1) % n]));
    }
}

fn edge_mask(boundary_edges: &FxHashSet<(usize, usize)>, a: usize, b: usize, c: usize) -> u32 {
    (boundary_edges.contains(&canon(a, b)) as u32)
        | ((boundary_edges.contains(&canon(b, c)) as u32) << 1)
        | ((boundary_edges.contains(&canon(c, a)) as u32) << 2)
}

fn loop_bbox(verts: &[[f64; 2]], ring: &[usize]) -> [f64; 4] {
    let mut bb = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for &vi in ring {
        let p = verts[vi];
        bb[0] = bb[0].min(p[0]);
        bb[1] = bb[1].min(p[1]);
        bb[2] = bb[2].max(p[0]);
        bb[3] = bb[3].max(p[1]);
    }
    bb
}

#[inline]
fn dist2(a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (a[0] - b[0], a[1] - b[1]);
    dx * dx + dy * dy
}

#[cfg(test)]
#[path = "triangulate_tests.rs"]
mod tests;
