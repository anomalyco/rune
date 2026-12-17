//! Hole bridging and ear clipping for the boundary rings of compound fills.

use rune_core::fx::FxHashSet;

use super::{cross2, dist2};

/// Splices every hole into `ring` via mutually-visible Eberly bridge edges, sorted rightmost first.
pub(super) fn stitch_holes(verts: &[[f64; 2]], ring: &mut Vec<usize>, holes: Vec<Vec<usize>>, eps: f64) {
    let mut keyed: Vec<(f64, f64, usize, usize, Vec<usize>)> = holes
        .into_iter()
        .enumerate()
        .map(|(orig_idx, h)| {
            let (mi, mp) = rightmost_vertex(verts, &h);
            (mp[0], mp[1], orig_idx, mi, h)
        })
        .collect();
    // Rightmost hole first (largest x; tie-break smallest y, then original hole order).
    rune_core::sort::small_sort_unstable_by(&mut keyed, |a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.1.total_cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .is_lt()
    });

    for (_, _, _, m_idx, hole) in keyed {
        let m_vert = hole[m_idx];
        let h_len = hole.len();
        let h_next = verts[hole[(m_idx + 1) % h_len]];
        let Some(r_idx) = find_bridge_vertex(verts, ring, m_vert, h_next, eps) else {
            continue;
        };
        let p_vert = ring[r_idx];
        // A touching hole splices directly at the shared vertex without a zero-length bridge;
        // otherwise bridge P -> M, walk around the hole back to M, and bridge M -> P.
        let touching = p_vert == m_vert || dist2(verts[p_vert], verts[m_vert]) <= eps * eps;
        let mut splice = Vec::with_capacity(h_len + 2);
        splice.extend((usize::from(touching)..=h_len).map(|step| hole[(m_idx + step) % h_len]));
        if !touching {
            splice.push(p_vert);
        }
        ring.splice(r_idx + 1..r_idx + 1, splice);
    }
}

/// Returns `(index_in_hole, coords)` of the vertex with maximum x (tie-break minimum y).
fn rightmost_vertex(verts: &[[f64; 2]], hole: &[usize]) -> (usize, [f64; 2]) {
    let (mut best_i, mut best_p) = (0, verts[hole[0]]);
    for (i, &vi) in hole.iter().enumerate().skip(1) {
        let p = verts[vi];
        if p[0] > best_p[0] || (p[0] == best_p[0] && p[1] < best_p[1]) {
            (best_i, best_p) = (i, p);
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
    let (m, n, eps2) = (verts[m_vert], ring.len(), eps * eps);

    // Case 1: M already coincides with a vertex of ring.
    let mut touch_fallback = None;
    for i in 0..n {
        if ring[i] == m_vert || dist2(verts[ring[i]], m) <= eps2 {
            let (prev, curr, next) = ring_corner(verts, ring, i);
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
        let (a, b) = (verts[ring[i]], verts[ring[j]]);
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
    let (a, b) = (verts[ring[ei]], verts[ring[ej]]);
    let hit = [best_x, m[1]];

    // Direct hit on an endpoint of the closest edge.
    for (idx, end) in [(ei, a), (ej, b)] {
        if dist2(hit, end) <= eps2 {
            return Some(pick_cone_occurrence(verts, ring, idx, m, eps2));
        }
    }

    // Otherwise, candidate P is the endpoint of the hit edge with larger x.
    let p_idx = if a[0] >= b[0] { ei } else { ej };
    let p = verts[ring[p_idx]];

    // Check if any reflex (or flat) vertex of ring lies inside or on triangle (M, hit, P).
    let mut best_reflex: Option<(usize, f64, f64)> = None;
    for k in 0..n {
        let (prev, q, next) = ring_corner(verts, ring, k);
        if ring[k] == ring[p_idx] || dist2(q, p) <= eps2 || dist2(q, m) <= eps2 {
            continue;
        }
        // A strictly convex vertex cannot block visibility inside (M, hit, P).
        if cross2(prev, q, next) > eps2
            || !point_in_triangle_any_winding(q, m, hit, p, eps)
            || !in_cone(prev, q, next, m)
        {
            continue;
        }
        let (dx, dy) = ((q[0] - m[0]).max(0.0), (q[1] - m[1]).abs());
        let tan = if dx > 1e-12 { dy / dx } else { f64::INFINITY };
        let d2 = dist2(m, q);
        let better = best_reflex.is_none_or(|(_, b_tan, b_d2)| {
            tan < b_tan - 1e-12 || ((tan - b_tan).abs() <= 1e-12 && d2 < b_d2)
        });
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
    let v = ring[fallback];
    let pv = verts[v];
    for i in 0..ring.len() {
        if ring[i] == v || dist2(verts[ring[i]], pv) <= eps2 {
            let (prev, curr, next) = ring_corner(verts, ring, i);
            if in_cone(prev, curr, next, target) {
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
pub(super) fn ear_clip_ring(
    verts: &[[f64; 2]],
    mut ring: Vec<usize>,
    boundary_edges: &mut FxHashSet<(usize, usize)>,
    has_bridges: bool,
    eps: f64,
    out: &mut Vec<([usize; 3], u32)>,
) {
    let eps2 = eps * eps;
    let (mut misses, mut i) = (0usize, 0usize);
    while ring.len() > 3 {
        let m = ring.len();
        let (idx_prev, idx_curr, idx_next) = ((i + m - 1) % m, i % m, (i + 1) % m);
        let (ia, ib, ic) = (ring[idx_prev], ring[idx_curr], ring[idx_next]);

        // Drop consecutive duplicate vertices or zero-area collapsed bridge flaps (A -> B -> A).
        if ia == ib || ib == ic || ia == ic {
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
        } else if misses >= m && area2.abs() <= eps2 {
            // Drop collinear vertex; preserve boundary AA if both adjacent edges were boundaries.
            if boundary_edges.contains(&canon(ia, ib)) && boundary_edges.contains(&canon(ib, ic)) {
                boundary_edges.insert(canon(ia, ic));
            }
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
            continue;
        }
        ring.remove(idx_curr);
        misses = 0;
        i %= ring.len();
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
    let (m, ia, ic) = (ring.len(), ring[ia_pos], ring[ic_pos]);
    let (a_prev, a, a_next) = ring_corner(verts, ring, ia_pos);
    let (c_prev, c, c_next) = ring_corner(verts, ring, ic_pos);
    if !in_cone(a_prev, a, a_next, c) || !in_cone(c_prev, c, c_next, a) {
        return true;
    }
    for k in 0..m {
        let (u, v) = (ring[k], ring[(k + 1) % m]);
        if u == ia || u == ic || v == ia || v == ic {
            continue;
        }
        let (pu, pv) = (verts[u], verts[v]);
        if dist2(pu, a) <= eps2 || dist2(pu, c) <= eps2 || dist2(pv, a) <= eps2 || dist2(pv, c) <= eps2 {
            continue;
        }
        let (d1, d2) = (cross2(a, c, pu), cross2(a, c, pv));
        let (d3, d4) = (cross2(pu, pv, a), cross2(pu, pv, c));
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

pub(super) fn insert_loop_edges(set: &mut FxHashSet<(usize, usize)>, ring: &[usize]) {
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

/// The corner at `ring[i]`: its previous vertex, itself and its next vertex.
#[inline]
fn ring_corner(verts: &[[f64; 2]], ring: &[usize], i: usize) -> ([f64; 2], [f64; 2], [f64; 2]) {
    let n = ring.len();
    let at = |k: usize| verts[ring[k % n]];
    (at(i + n - 1), at(i), at(i + 1))
}
