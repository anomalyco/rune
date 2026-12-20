//! Hole bridging and ear clipping for the boundary rings of compound fills.

#[cfg(test)]
use std::cell::Cell;

use rune_core::fx::FxHashSet;

use super::bvh::{EarRingScratch, FULL_AABB, with_ear_ring_scratch};
use super::{FlatLoops, cross2, dist2};

const BVH_MIN_RING: usize = 32;
const MAX_BVH_RING: usize = 1 << 30;
const NO_WATCHER: u32 = u32::MAX;

#[cfg(test)]
thread_local! {
    static RING_EAR_TESTS: Cell<usize> = const { Cell::new(0) };
    static RING_BVH_PROBES: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(super) fn reset_ring_stats() {
    RING_EAR_TESTS.with(|c| c.set(0));
    RING_BVH_PROBES.with(|c| c.set(0));
}

#[cfg(test)]
pub(super) fn ring_stats() -> (usize, usize) {
    (RING_EAR_TESTS.with(Cell::get), RING_BVH_PROBES.with(Cell::get))
}

/// Sort key `(max_x, min_y, original_order, rightmost_idx, hole_range_idx)` pooled in
/// `TriangulateScratch` for [`stitch_holes`].
pub(super) type HoleKey = (f64, f64, usize, usize, u32);

/// Splices every hole listed in `hole_indices` (indexing `loops.hole_ranges`) into `ring` in place
/// via mutually-visible Eberly bridge edges, sorted rightmost first, reusing `keyed` as scratch.
pub(super) fn stitch_holes(
    loops: &FlatLoops,
    ring: &mut Vec<usize>,
    hole_indices: &[u32],
    keyed: &mut Vec<HoleKey>,
    eps: f64,
) {
    let verts = &loops.vertices;
    keyed.clear();
    keyed.extend(hole_indices.iter().enumerate().map(|(orig_idx, &hi)| {
        let hole = &loops.indices[loops.hole_ranges[hi as usize].clone()];
        let (mi, mp) = rightmost_vertex(verts, hole);
        (mp[0], mp[1], orig_idx, mi, hi)
    }));
    // Rightmost hole first (largest x; tie-break smallest y, then original hole order).
    rune_core::sort::small_sort_unstable_by(keyed, |a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.1.total_cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .is_lt()
    });

    for &(_, _, _, m_idx, hi) in keyed.iter() {
        let hole = &loops.indices[loops.hole_ranges[hi as usize].clone()];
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
        let (pos, old_len) = (r_idx + 1, ring.len());
        let start = m_idx + usize::from(touching);
        let tail = h_len - start;
        let insert_len = if touching { h_len } else { h_len + 2 };
        ring.resize(old_len + insert_len, 0);
        ring.copy_within(pos..old_len, pos + insert_len);
        ring[pos..pos + tail].copy_from_slice(&hole[start..]);
        ring[pos + tail..pos + h_len].copy_from_slice(&hole[..start]);
        if !touching {
            ring[pos + h_len] = m_vert;
            ring[pos + h_len + 1] = p_vert;
        }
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
///
/// Small rings (`m < 32`) or rings with non-finite coordinates/bounds run the direct linear scan;
/// larger rings use an intrusive doubly-linked ring (indexed by ring position so repeated bridge
/// vertex IDs stay distinct), Morton-ordered [`FlatBvh`](super::bvh::FlatBvh) vertex/edge indices with sound IEEE-754
/// `f64` query padding, and epoch-stamped blocker watch lists.
pub(super) fn ear_clip_ring(
    verts: &[[f64; 2]],
    ring: &mut Vec<usize>,
    boundary_edges: &mut FxHashSet<(usize, usize)>,
    has_bridges: bool,
    eps: f64,
    out: &mut Vec<([usize; 3], u32)>,
) {
    let m = ring.len();
    let eps2 = eps * eps;
    if m < BVH_MIN_RING || m > MAX_BVH_RING || !eps.is_finite() || !eps2.is_finite() {
        ear_clip_ring_direct(verts, ring, boundary_edges, has_bridges, eps, out);
        return;
    }

    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &vi in ring.iter() {
        let p = verts[vi];
        if !p[0].is_finite() || !p[1].is_finite() {
            ear_clip_ring_direct(verts, ring, boundary_edges, has_bridges, eps, out);
            return;
        }
        min_x = min_x.min(p[0]);
        max_x = max_x.max(p[0]);
        min_y = min_y.min(p[1]);
        max_y = max_y.max(p[1]);
    }
    let (dx, dy) = (max_x - min_x, max_y - min_y);
    if !dx.is_finite() || !dy.is_finite() {
        ear_clip_ring_direct(verts, ring, boundary_edges, has_bridges, eps, out);
        return;
    }

    out.reserve(m.saturating_sub(2));
    with_ear_ring_scratch(|scratch| {
        let mut state =
            EarRingState::new(verts, ring.as_slice(), scratch, has_bridges, [dx, dy], eps);
        while state.remaining > 3 {
            while state.remaining > 3 {
                let Some(pos_u32) = state.scratch.ear_queue.pop_front() else {
                    break;
                };
                let pos = pos_u32 as usize;
                state.scratch.in_queue[pos] = false;
                if !state.scratch.alive[pos] {
                    continue;
                }
                match state.check_ear(pos, true) {
                    EarCheck::Collapsed => state.unlink(pos),
                    EarCheck::Ear => state.emit_and_unlink(pos, boundary_edges, out),
                    EarCheck::NonConvex => {}
                    EarCheck::Blocked1(blocker) => state.watch(pos, blocker),
                    EarCheck::Blocked2(u_pos, v_pos) => {
                        state.watch(pos, u_pos);
                        state.watch(pos, v_pos);
                    }
                }
            }
            if state.remaining <= 3 {
                break;
            }

            // Stage 1: drop a collinear vertex, preserving boundary AA across both adjacent edges.
            if let Some(pos) = state.find_collinear() {
                let ia = state.vert_of[state.scratch.prev[pos] as usize];
                let ib = state.vert_of[pos];
                let ic = state.vert_of[state.scratch.next[pos] as usize];
                if boundary_edges.contains(&canon(ia, ib)) && boundary_edges.contains(&canon(ib, ic)) {
                    boundary_edges.insert(canon(ia, ic));
                }
                state.head = pos;
                state.unlink(pos);
                continue;
            }
            // Stage 2: clip a relaxed ear (`strict_inside = false`, `cross2 > eps2`).
            if let Some(pos) = state.find_relaxed_ear() {
                state.head = pos;
                state.emit_and_unlink(pos, boundary_edges, out);
                continue;
            }
            // Stage 3: emit remaining non-degenerate fan from `head`.
            let x = state.vert_of[state.head];
            let mut y_pos = state.scratch.next[state.head] as usize;
            let mut z_pos = state.scratch.next[y_pos] as usize;
            while z_pos != state.head {
                let (y, z) = (state.vert_of[y_pos], state.vert_of[z_pos]);
                if x != y && y != z && x != z && cross2(verts[x], verts[y], verts[z]).abs() > eps2 {
                    out.push(([x, y, z], edge_mask(boundary_edges, x, y, z)));
                }
                (y_pos, z_pos) = (z_pos, state.scratch.next[z_pos] as usize);
            }
            return;
        }

        if state.remaining == 3 {
            let p0 = state.head;
            let p1 = state.scratch.next[p0] as usize;
            let p2 = state.scratch.next[p1] as usize;
            let (a, b, c) = (state.vert_of[p0], state.vert_of[p1], state.vert_of[p2]);
            if a != b && b != c && a != c && cross2(verts[a], verts[b], verts[c]).abs() > eps2 {
                out.push(([a, b, c], edge_mask(boundary_edges, a, b, c)));
            }
        }
    });
}

enum EarCheck {
    Collapsed,
    Ear,
    NonConvex,
    Blocked1(usize),
    Blocked2(usize, usize),
}

struct EarRingState<'a> {
    verts: &'a [[f64; 2]],
    vert_of: &'a [usize],
    scratch: &'a mut EarRingScratch,
    has_bridges: bool,
    head: usize,
    remaining: usize,
    dx: f64,
    dy: f64,
    eps: f64,
    eps2: f64,
}

impl<'a> EarRingState<'a> {
    fn new(
        verts: &'a [[f64; 2]],
        vert_of: &'a [usize],
        scratch: &'a mut EarRingScratch,
        has_bridges: bool,
        span: [f64; 2],
        eps: f64,
    ) -> Self {
        let m = vert_of.len();
        scratch.clear();
        scratch.prev.extend((0..m).map(|i| (if i == 0 { m - 1 } else { i - 1 }) as u32));
        scratch.next.extend((0..m).map(|i| (if i + 1 == m { 0 } else { i + 1 }) as u32));
        scratch.vert_boxes.extend(vert_of.iter().map(|&vi| point_aabb(verts[vi])));
        scratch.vert_bvh.rebuild_into(&scratch.vert_boxes);
        if has_bridges {
            scratch.edge_boxes.extend((0..m).map(|i| {
                seg_aabb(verts[vert_of[i]], verts[vert_of[if i + 1 == m { 0 } else { i + 1 }]])
            }));
            scratch.edge_bvh.rebuild_into(&scratch.edge_boxes);
        }
        scratch.alive.resize(m, true);
        scratch.in_queue.resize(m, true);
        scratch.watch_epoch.resize(m, 0);
        scratch.watcher_head.resize(m, NO_WATCHER);
        scratch.watcher_tail.resize(m, NO_WATCHER);
        scratch.ear_queue.extend(0..m as u32);
        Self {
            verts,
            vert_of,
            scratch,
            has_bridges,
            head: 0,
            remaining: m,
            dx: span[0],
            dy: span[1],
            eps,
            eps2: eps * eps,
        }
    }

    #[inline]
    fn wake(&mut self, pos: usize) {
        if self.scratch.alive[pos] {
            self.scratch.watch_epoch[pos] = self.scratch.watch_epoch[pos].wrapping_add(1);
            if !self.scratch.in_queue[pos] {
                self.scratch.in_queue[pos] = true;
                self.scratch.ear_queue.push_back(pos as u32);
            }
        }
    }

    #[inline]
    fn watch(&mut self, pos: usize, blocker: usize) {
        let epoch = self.scratch.watch_epoch[pos];
        let node = u32::try_from(self.scratch.watcher_nodes.len())
            .expect("watcher node count exceeds u32 index capacity");
        assert_ne!(node, NO_WATCHER, "watcher node count exceeds u32 index capacity");
        self.scratch.watcher_nodes.push((pos as u32, epoch, NO_WATCHER));
        let tail = self.scratch.watcher_tail[blocker];
        if tail == NO_WATCHER {
            self.scratch.watcher_head[blocker] = node;
        } else {
            self.scratch.watcher_nodes[tail as usize].2 = node;
        }
        self.scratch.watcher_tail[blocker] = node;
    }

    #[inline]
    fn emit_and_unlink(
        &mut self,
        pos: usize,
        boundary_edges: &FxHashSet<(usize, usize)>,
        out: &mut Vec<([usize; 3], u32)>,
    ) {
        let ia = self.vert_of[self.scratch.prev[pos] as usize];
        let ib = self.vert_of[pos];
        let ic = self.vert_of[self.scratch.next[pos] as usize];
        out.push(([ia, ib, ic], edge_mask(boundary_edges, ia, ib, ic)));
        self.unlink(pos);
    }

    fn unlink(&mut self, b_pos: usize) {
        let a_pos = self.scratch.prev[b_pos] as usize;
        let c_pos = self.scratch.next[b_pos] as usize;
        self.scratch.alive[b_pos] = false;
        self.scratch.next[a_pos] = c_pos as u32;
        self.scratch.prev[c_pos] = a_pos as u32;
        if self.head == b_pos {
            self.head = c_pos;
        }
        self.remaining -= 1;
        self.scratch.vert_bvh.remove(b_pos);
        if self.has_bridges {
            self.scratch.edge_bvh.remove(b_pos);
            let (pa, pc) = (self.verts[self.vert_of[a_pos]], self.verts[self.vert_of[c_pos]]);
            self.scratch.edge_bvh.set_box(a_pos, seg_aabb(pa, pc));
        }
        self.wake(a_pos);
        self.wake(c_pos);
        let mut node = std::mem::replace(&mut self.scratch.watcher_head[b_pos], NO_WATCHER);
        self.scratch.watcher_tail[b_pos] = NO_WATCHER;
        while node != NO_WATCHER {
            let (w_pos, w_epoch, next) = self.scratch.watcher_nodes[node as usize];
            let wp = w_pos as usize;
            if self.scratch.alive[wp] && self.scratch.watch_epoch[wp] == w_epoch {
                self.wake(wp);
            }
            node = next;
        }
    }

    fn check_ear(&self, pos: usize, strict_inside: bool) -> EarCheck {
        #[cfg(test)]
        RING_EAR_TESTS.with(|c| c.set(c.get() + 1));

        let a_pos = self.scratch.prev[pos] as usize;
        let c_pos = self.scratch.next[pos] as usize;
        let (ia, ib, ic) = (self.vert_of[a_pos], self.vert_of[pos], self.vert_of[c_pos]);
        if ia == ib || ib == ic || ia == ic {
            return EarCheck::Collapsed;
        }
        let (a, b, c) = (self.verts[ia], self.verts[ib], self.verts[ic]);
        let area2 = cross2(a, b, c);
        if area2 <= 0.0 || area2.is_nan() {
            return EarCheck::NonConvex;
        }

        if self.has_bridges {
            let a_prev_pos = self.scratch.prev[a_pos] as usize;
            if !in_cone(self.verts[self.vert_of[a_prev_pos]], a, b, c) {
                return EarCheck::Blocked1(a_prev_pos);
            }
            let c_next_pos = self.scratch.next[c_pos] as usize;
            if !in_cone(b, c, self.verts[self.vert_of[c_next_pos]], a) {
                return EarCheck::Blocked1(c_next_pos);
            }
        }

        let eps2 = self.eps2;
        let tri_bb = tri_query_box(a, b, c, area2, self.dx, self.dy);
        if let Some(blocker) = self.scratch.vert_bvh.find_first(tri_bb, |k_pos| {
            #[cfg(test)]
            RING_BVH_PROBES.with(|cnt| cnt.set(cnt.get() + 1));
            if k_pos == a_pos || k_pos == pos || k_pos == c_pos {
                return false;
            }
            let kv = self.vert_of[k_pos];
            if kv == ia || kv == ib || kv == ic {
                return false;
            }
            let p = self.verts[kv];
            if dist2(p, a) <= eps2 || dist2(p, b) <= eps2 || dist2(p, c) <= eps2 {
                return false;
            }
            if strict_inside {
                cross2(a, b, p) >= 0.0 && cross2(b, c, p) >= 0.0 && cross2(c, a, p) >= 0.0
            } else {
                cross2(a, b, p) > eps2 && cross2(b, c, p) > eps2 && cross2(c, a, p) > eps2
            }
        }) {
            return EarCheck::Blocked1(blocker);
        }

        if self.has_bridges {
            let chord_bb = chord_query_box(a, c, self.dx, self.dy, self.eps, eps2);
            if let Some(u_pos) = self.scratch.edge_bvh.find_first(chord_bb, |u_pos| {
                #[cfg(test)]
                RING_BVH_PROBES.with(|cnt| cnt.set(cnt.get() + 1));
                let v_pos = self.scratch.next[u_pos] as usize;
                let (u, v) = (self.vert_of[u_pos], self.vert_of[v_pos]);
                if u == ia || u == ic || v == ia || v == ic {
                    return false;
                }
                let (pu, pv) = (self.verts[u], self.verts[v]);
                if dist2(pu, a) <= eps2
                    || dist2(pu, c) <= eps2
                    || dist2(pv, a) <= eps2
                    || dist2(pv, c) <= eps2
                {
                    return false;
                }
                let (d1, d2) = (cross2(a, c, pu), cross2(a, c, pv));
                let (d3, d4) = (cross2(pu, pv, a), cross2(pu, pv, c));
                ((d1 > eps2 && d2 < -eps2) || (d1 < -eps2 && d2 > eps2))
                    && ((d3 > eps2 && d4 < -eps2) || (d3 < -eps2 && d4 > eps2))
            }) {
                return EarCheck::Blocked2(u_pos, self.scratch.next[u_pos] as usize);
            }
        }

        EarCheck::Ear
    }

    fn find_collinear(&self) -> Option<usize> {
        let mut cur = self.head;
        for _ in 0..self.remaining {
            let a = self.verts[self.vert_of[self.scratch.prev[cur] as usize]];
            let b = self.verts[self.vert_of[cur]];
            let c = self.verts[self.vert_of[self.scratch.next[cur] as usize]];
            if cross2(a, b, c).abs() <= self.eps2 {
                return Some(cur);
            }
            cur = self.scratch.next[cur] as usize;
        }
        None
    }

    fn find_relaxed_ear(&self) -> Option<usize> {
        let mut cur = self.head;
        for _ in 0..self.remaining {
            if matches!(self.check_ear(cur, false), EarCheck::Ear) {
                return Some(cur);
            }
            cur = self.scratch.next[cur] as usize;
        }
        None
    }
}

#[inline]
fn point_aabb(p: [f64; 2]) -> [f64; 4] {
    [p[0], p[0], p[1], p[1]]
}

#[inline]
fn seg_aabb(a: [f64; 2], b: [f64; 2]) -> [f64; 4] {
    [a[0].min(b[0]), a[0].max(b[0]), a[1].min(b[1]), a[1].max(b[1])]
}

#[inline]
fn tri_query_box(a: [f64; 2], b: [f64; 2], c: [f64; 2], area2: f64, dx: f64, dy: f64) -> [f64; 4] {
    let min_x = a[0].min(b[0]).min(c[0]);
    let max_x = a[0].max(b[0]).max(c[0]);
    let min_y = a[1].min(b[1]).min(c[1]);
    let max_y = a[1].max(b[1]).max(c[1]);
    let (w, h) = (max_x - min_x, max_y - min_y);
    let a_lo = area2 - 16.0 * f64::EPSILON * (w * h) - 1e-300;
    let e_max = 16.0 * f64::EPSILON * (w * dy + h * dx) + 1e-300;
    if a_lo > 0.0 && a_lo.is_finite() && e_max.is_finite() {
        let inv_a = (4.0 * e_max) / a_lo;
        let (pad_x, pad_y) = (inv_a * w, inv_a * h);
        let bb = [
            (min_x - pad_x).next_down(),
            (max_x + pad_x).next_up(),
            (min_y - pad_y).next_down(),
            (max_y + pad_y).next_up(),
        ];
        if bb.iter().all(|v| v.is_finite()) {
            return bb;
        }
    }
    FULL_AABB
}

#[inline]
fn chord_query_box(a: [f64; 2], c: [f64; 2], dx: f64, dy: f64, eps: f64, eps2: f64) -> [f64; 4] {
    let err = 16.0 * f64::EPSILON * dx * dy + 1e-300;
    if err.is_finite() && eps2 > err {
        let pad = eps.max(0.0);
        let bb = [
            (a[0].min(c[0]) - pad).next_down(),
            (a[0].max(c[0]) + pad).next_up(),
            (a[1].min(c[1]) - pad).next_down(),
            (a[1].max(c[1]) + pad).next_up(),
        ];
        if bb.iter().all(|v| v.is_finite()) {
            return bb;
        }
    }
    FULL_AABB
}

/// Direct linear-scan ear clipper used for small rings (`m < 32`) or non-finite coordinates.
fn ear_clip_ring_direct(
    verts: &[[f64; 2]],
    ring: &mut Vec<usize>,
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
            no_point_inside && (!has_bridges || !diagonal_crosses_ring(verts, ring, idx_prev, idx_next, eps2))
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
