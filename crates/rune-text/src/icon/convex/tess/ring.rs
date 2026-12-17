//! The rings of the convex tessellator: `createOuterRing` pushes the polygon out, and
//! `createInsetRings` pulls it in, each ring a device pixel apart, ramping the coverage.

use rune_svg::Join;

use super::super::geom::{V, nearly_equal, nearly_zero};
use super::{Curve, Ring, RingPt, Tess, duplicate};

/// Dot product below which a curve's corner gets an extra rounding point.
const ROUND_CAP_THRESHOLD: f32 = 0.8;

#[derive(Clone, Copy)]
pub(super) struct Candidate {
    pt: V,
    originating: Option<usize>,
    orig_edge: usize,
    needs_new: bool,
}

fn intersect(p0: V, n0: V, p1: V, n1: V) -> Option<f32> {
    let v = p1 - p0;
    let perp_dot = n0.x * n1.y - n0.y * n1.x;
    if nearly_zero(perp_dot) {
        return None;
    }
    let t = (v.x * n1.y - v.y * n1.x) / perp_dot;
    t.is_finite().then_some(t)
}

fn perp_intersect(p0: V, n0: V, p1: V, perp: V) -> Option<f32> {
    let v = p1 - p0;
    let perp_dot = n0.dot(perp);
    if nearly_zero(perp_dot) {
        return None;
    }
    let t = v.dot(perp) / perp_dot;
    t.is_finite().then_some(t)
}

fn coverage_at(depth: f32, initial_depth: f32, initial_coverage: f32, target_depth: f32, target_coverage: f32) -> f32 {
    if nearly_equal(initial_depth, target_depth) {
        return target_coverage;
    }
    ((depth - initial_depth) / (target_depth - initial_depth) * (target_coverage - initial_coverage) + initial_coverage).clamp(0.0, 1.0)
}

impl Tess {
    fn depth_from_edge(&self, edge: usize, p: V) -> f32 {
        -self.norms[edge].dot(p - self.pts[edge])
    }

    fn pt_along_bisector(&self, start: usize, bisector: V, edge: usize, depth: f32) -> Option<V> {
        let norm = self.norms[edge];
        let t = perp_intersect(self.pts[start], bisector, self.pts[edge], norm)?;
        let p = if nearly_equal(t, 0.0) {
            self.pts[start]
        } else if t < 0.0 {
            bisector * t + self.pts[start]
        } else {
            return None;
        };
        let t = -depth / bisector.dot(norm);
        Some(bisector * t + p)
    }

    /// `createOuterRing`.
    pub(super) fn outer_ring(&mut self, prev_ring: &Ring, outset: f32, coverage: f32, next: &mut Ring) {
        let n = prev_ring.0.len();
        if n == 0 {
            return;
        }
        let mut prev = n - 1;
        let (mut last_perp, mut first_perp) = (usize::MAX, usize::MAX);
        let outset_sq = outset * outset;
        let miter_sq = (outset * self.miter_limit) * (outset * self.miter_limit);
        for cur in 0..n {
            let original = prev_ring.0[cur].index;
            let normal1 = prev_ring.0[prev].norm;
            let perp1 = normal1 * outset + self.pts[original];
            let normal2 = prev_ring.0[cur].norm;
            let perp2 = normal2 * outset + self.pts[original];
            let curve = self.curve[original];
            let perp1_idx = self.add_pt(perp1, coverage, false, curve);
            next.0.push(RingPt { index: perp1_idx, orig_edge: original, ..RingPt::default() });
            let perp2_idx = if duplicate(perp2, self.pts[perp1_idx]) { perp1_idx } else { self.add_pt(perp2, coverage, false, curve) };
            if perp2_idx != perp1_idx {
                if curve == Curve::Smooth {
                    if normal1.dot(normal2) < ROUND_CAP_THRESHOLD {
                        let mut miter = prev_ring.0[cur].bisector;
                        miter.set_length(-outset);
                        let miter = miter + self.pts[original];
                        if !duplicate(miter, self.pts[perp1_idx]) {
                            let m = self.add_pt(miter, coverage, false, Curve::Sharp);
                            next.0.push(RingPt { index: m, orig_edge: original, ..RingPt::default() });
                            self.add_tri(original, perp1_idx, m);
                            self.add_tri(original, m, perp2_idx);
                        }
                    } else {
                        self.add_tri(original, perp1_idx, perp2_idx);
                    }
                } else if self.join == Join::Miter {
                    let mut miter = prev_ring.0[cur].bisector;
                    let sin_half_sq = ((1.0 + normal1.dot(normal2)) / 2.0).max(0.0);
                    let length_sq = outset_sq / sin_half_sq;
                    if length_sq > miter_sq {
                        self.add_tri(original, perp1_idx, perp2_idx);
                    } else {
                        miter.set_length(-length_sq.sqrt());
                        let miter = miter + self.pts[original];
                        if !duplicate(miter, self.pts[perp1_idx]) {
                            let m = self.add_pt(miter, coverage, false, Curve::Sharp);
                            next.0.push(RingPt { index: m, orig_edge: original, ..RingPt::default() });
                            self.add_tri(original, perp1_idx, m);
                            self.add_tri(original, m, perp2_idx);
                        } else {
                            self.add_tri(original, perp1_idx, perp2_idx);
                        }
                    }
                } else {
                    self.add_tri(original, perp1_idx, perp2_idx);
                }
                next.0.push(RingPt { index: perp2_idx, orig_edge: original, ..RingPt::default() });
            }
            if cur == 0 {
                first_perp = perp1_idx;
            } else {
                let prev_idx = prev_ring.0[prev].index;
                self.add_tri(prev_idx, perp1_idx, original);
                self.add_tri(prev_idx, last_perp, perp1_idx);
            }
            last_perp = perp2_idx;
            prev = cur;
        }
        let last = prev_ring.0[n - 1].index;
        self.add_tri(last, first_perp, prev_ring.0[0].index);
        self.add_tri(last, last_perp, first_perp);
    }

    /// `createInsetRings`: rings inward until `target_depth`, at most eight, leaving the final ring
    /// in `current` while reusing `next`, `cands`, and `dst`. Returns `true` when a ring of 3+ pts
    /// remains before the iteration cap.
    pub(super) fn inset_rings(
        &mut self,
        current: &mut Ring,
        next: &mut Ring,
        cands: &mut Vec<Candidate>,
        dst: &mut Vec<usize>,
        initial_depth: f32,
        initial_coverage: f32,
        target_depth: f32,
        target_coverage: f32,
    ) -> bool {
        if current.0.len() < 3 {
            return false;
        }
        let mut i = 0;
        while i < 8 {
            next.0.clear();
            let done = self.inset_ring(current, next, cands, dst, initial_depth, initial_coverage, target_depth, target_coverage, i == 0);
            std::mem::swap(current, next);
            if done {
                break;
            }
            self.init_ring(current);
            i += 1;
        }
        // Bailing after eight (a fill would fan the last ring; a stroke leaves it).
        if i == 8 || current.0.len() < 3 {
            return false;
        }
        self.init_ring(current);
        true
    }

    /// `createInsetRing`: true when done.
    #[allow(clippy::too_many_arguments)]
    fn inset_ring(
        &mut self,
        last: &Ring,
        next: &mut Ring,
        cands: &mut Vec<Candidate>,
        dst: &mut Vec<usize>,
        initial_depth: f32,
        initial_coverage: f32,
        target_depth: f32,
        target_coverage: f32,
        force_new: bool,
    ) -> bool {
        let n = last.0.len();
        let (mut min_dist, mut min_t, mut min_edge) = (f32::MAX, 0.0f32, usize::MAX);
        for cur in 0..n {
            let nx = (cur + 1) % n;
            let Some(t) = intersect(self.pts[last.0[cur].index], last.0[cur].bisector, self.pts[last.0[nx].index], last.0[nx].bisector) else { continue };
            if t <= 0.0 {
                continue;
            }
            let dist = -t * last.0[cur].norm.dot(last.0[cur].bisector);
            if min_dist > dist {
                (min_dist, min_t, min_edge) = (dist, t, cur);
            }
        }
        if min_edge == usize::MAX {
            return false;
        }
        let new_pt = last.0[min_edge].bisector * min_t + self.pts[last.0[min_edge].index];
        let mut depth = self.depth_from_edge(last.0[min_edge].orig_edge, new_pt);
        let mut done = false;
        if depth >= target_depth {
            depth = target_depth;
            done = true;
        }
        cands.clear();
        cands.reserve(n);
        dst.clear();
        dst.resize(n, 0);
        let along = |t: &Tess, i: usize| t.pt_along_bisector(last.0[i].index, last.0[i].bisector, last.0[i].orig_edge, depth);
        let fresh = |t: &Tess, i: usize, pt: V| Candidate { pt, originating: Some(last.0[i].index), orig_edge: last.0[i].orig_edge, needs_new: !t.movable[last.0[i].index] };
        // Where a point can't be placed Ganesh gives up on the ring (and fans a fill's).
        let Some(p0) = along(self, 0) else { return true };
        cands.push(fresh(self, 0, p0));
        dst[0] = 0;
        for (cur, slot) in dst.iter_mut().enumerate().take(n - 1).skip(1) {
            let Some(p) = along(self, cur) else { return true };
            if !duplicate(p, cands[cands.len() - 1].pt) {
                cands.push(fresh(self, cur, p));
            } else {
                fuse_prior(cands, last.0[cur].orig_edge);
            }
            *slot = cands.len() - 1;
        }
        let cur = n - 1;
        let Some(p) = along(self, cur) else { return true };
        let dup_prev = duplicate(p, cands[cands.len() - 1].pt);
        let dup_next = duplicate(p, cands[0].pt);
        dst[cur] = match (dup_prev, dup_next) {
            (false, false) => {
                cands.push(fresh(self, cur, p));
                cands.len() - 1
            }
            (true, false) => {
                fuse_prior(cands, last.0[cur].orig_edge);
                cands.len() - 1
            }
            (false, true) => {
                cands[0].originating = None;
                cands[0].needs_new = true;
                0
            }
            (true, true) => {
                if !duplicate(cands[0].pt, cands[cands.len() - 1].pt) {
                    fuse_prior(cands, last.0[cur].orig_edge);
                    cands.len() - 1
                } else {
                    if cands.len() > 1 {
                        cands.pop();
                    }
                    cands[0].originating = None;
                    cands[0].needs_new = true;
                    let target = dst[cur - 1];
                    let mut i = cur - 1;
                    loop {
                        if dst[i] != target {
                            break;
                        }
                        dst[i] = 0;
                        if i == 0 {
                            break;
                        }
                        i -= 1;
                    }
                    0
                }
            }
        };
        for c in cands.iter() {
            let idx = match c.originating {
                Some(o) if !(c.needs_new || force_new) => {
                    self.pts[o] = c.pt;
                    self.coverage[o] = target_coverage;
                    o
                }
                _ => {
                    let cov = coverage_at(depth, initial_depth, initial_coverage, target_depth, target_coverage);
                    self.add_pt(c.pt, cov, c.originating.is_some(), Curve::Sharp)
                }
            };
            next.0.push(RingPt { index: idx, orig_edge: c.orig_edge, ..RingPt::default() });
        }
        for d in dst.iter_mut() {
            *d = next.0[*d].index;
        }
        for i in 0..n {
            let nx = (i + 1) % n;
            self.add_tri(last.0[i].index, last.0[nx].index, dst[nx]);
            self.add_tri(last.0[i].index, dst[nx], dst[i]);
        }
        if next.0.len() < 3 {
            done = true;
        }
        done
    }
}

fn fuse_prior(cands: &mut [Candidate], orig_edge: usize) {
    let last = cands.len() - 1;
    cands[last].orig_edge = orig_edge;
    cands[last].originating = None;
    cands[last].needs_new = true;
}
