//! Builds and triangulates stroke contours when a direct ribbon cannot be used.

use std::cell::{Cell, RefCell, RefMut};
use std::f64::consts::PI;

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

use crate::{FillRule, triangulate_compound};

use super::joins::{
    collapse_collinear_vertices, expand_dot_into, extract_snapped_boundary_loops_into, offset_pt,
    push_ccw_arc, push_inner_join, push_outer_join,
};
use super::ribbon::{
    ACTIVE_TRIM_PTS, ACTIVE_TRIM_TRIS, MAX_RETAINED_PTS, MAX_RETAINED_TRIS, trim_vec,
};
use super::{GEOM_EPS, LineCap, LineJoin, dist2_sq, tri_area2_f64};

/// Pooled `Vec<Vec<T>>` retaining cleared inner ring buffers across strokes up to a trim budget.
pub(super) struct ContourPool<T> {
    vecs: Vec<Vec<T>>,
    len: usize,
}

impl<T> ContourPool<T> {
    pub(super) const fn new() -> Self {
        Self { vecs: Vec::new(), len: 0 }
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        for v in &mut self.vecs[..self.len] {
            v.clear();
        }
        self.len = 0;
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[Vec<T>] {
        &self.vecs[..self.len]
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [Vec<T>] {
        &mut self.vecs[..self.len]
    }

    #[inline]
    pub(super) fn push_ring(&mut self) -> &mut Vec<T> {
        let idx = self.len;
        if idx == self.vecs.len() {
            self.vecs.push(Vec::new());
        }
        self.len = idx + 1;
        let ring = &mut self.vecs[idx];
        ring.clear();
        ring
    }

    #[inline]
    pub(super) fn pop_ring(&mut self) {
        if self.len > 0 {
            self.len -= 1;
            self.vecs[self.len].clear();
        }
    }

    pub(super) fn trim_to(&mut self, max_pts: usize) {
        self.len = 0;
        let max_loops = if max_pts == 0 { 0 } else { (max_pts / 64).clamp(8, 64) };
        if self.vecs.capacity() > max_loops {
            self.vecs = Vec::new();
            return;
        }
        let mut kept_pts = 0usize;
        for v in &mut self.vecs {
            v.clear();
            let cap = v.capacity();
            if kept_pts.saturating_add(cap) > max_pts {
                *v = Vec::new();
            } else {
                kept_pts += cap;
            }
        }
        self.vecs.retain(|v| v.capacity() > 0);
    }

    #[cfg(test)]
    pub(super) fn into_vecs(mut self) -> Vec<Vec<T>> {
        self.vecs.truncate(self.len);
        self.vecs
    }

    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.vecs.capacity()
    }

    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        let inner: usize = self.vecs.iter().map(|v| v.capacity() * size_of::<T>()).sum();
        self.vecs.capacity() * size_of::<Vec<T>>() + inner
    }
}

/// Reused scratch buffers for snapped contour triangulation and fallback piece contour assembly.
///
/// Kept in a sibling TLS `RefCell` rather than inside `RibbonScratch` so callers invoked while
/// `STROKE_SCRATCH` is mutably borrowed (`expand.rs`, `hybrid.rs`) still hit the pool without
/// triggering `BorrowMutError` fallback allocations.
struct PlanarContourScratch {
    loops: ContourPool<[f32; 2]>,
    boxes: Vec<([f64; 4], usize)>,
    clean: Vec<[f64; 2]>,
    starts: Vec<[f64; 2]>,
    dirs: Vec<[f64; 2]>,
    left_n: Vec<[f64; 2]>,
    right_n: Vec<[f64; 2]>,
    lens: Vec<f64>,
}

impl PlanarContourScratch {
    const fn new() -> Self {
        Self {
            loops: ContourPool::new(),
            boxes: Vec::new(),
            clean: Vec::new(),
            starts: Vec::new(),
            dirs: Vec::new(),
            left_n: Vec::new(),
            right_n: Vec::new(),
            lens: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.loops.clear();
        self.boxes.clear();
        self.clean.clear();
        self.starts.clear();
        self.dirs.clear();
        self.left_n.clear();
        self.right_n.clear();
        self.lens.clear();
    }

    fn trim_to(&mut self, max_pts: usize, max_tris: usize) {
        self.loops.trim_to(max_pts);
        trim_vec(&mut self.boxes, max_tris);
        trim_vec(&mut self.clean, max_pts);
        trim_vec(&mut self.starts, max_pts);
        trim_vec(&mut self.dirs, max_pts);
        trim_vec(&mut self.left_n, max_pts);
        trim_vec(&mut self.right_n, max_pts);
        trim_vec(&mut self.lens, max_pts);
    }

    fn clear_all(&mut self) {
        *self = Self::new();
    }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.loops.heap_bytes()
            + self.boxes.capacity() * size_of::<([f64; 4], usize)>()
            + (self.clean.capacity()
                + self.starts.capacity()
                + self.dirs.capacity()
                + self.left_n.capacity()
                + self.right_n.capacity())
                * size_of::<[f64; 2]>()
            + self.lens.capacity() * size_of::<f64>()
    }
}

rune_core::tls::thread_local! {
    static CONTOUR_SCRATCH: RefCell<PlanarContourScratch> =
        const { RefCell::new(PlanarContourScratch::new()) };
    static CONTOUR_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

fn ensure_contour_hooks_registered() {
    if !CONTOUR_HOOKS_REGISTERED.try_with(|c| c.replace(true)).unwrap_or(true) {
        register_thread_rest_hook(clear_contour_scratch);
        register_thread_trim_hook(trim_contour_scratch_active);
    }
}

pub(super) fn clear_contour_scratch() {
    CONTOUR_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                scratch.clear_all();
            }
        })
        .ok();
}

pub(super) fn trim_contour_scratch_active() {
    CONTOUR_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                scratch.trim_to(ACTIVE_TRIM_PTS, ACTIVE_TRIM_TRIS);
            }
        })
        .ok();
}

#[cfg(test)]
pub(super) fn contour_scratch_bytes() -> usize {
    CONTOUR_SCRATCH
        .try_with(|cell| cell.try_borrow().map_or(0, |s| s.heap_bytes()))
        .unwrap_or(0)
}

fn with_contour_scratch<R>(f: impl FnOnce(&mut PlanarContourScratch) -> R) -> R {
    struct ScratchGuard<'a>(RefMut<'a, PlanarContourScratch>);
    impl Drop for ScratchGuard<'_> {
        fn drop(&mut self) {
            self.0.trim_to(MAX_RETAINED_PTS, MAX_RETAINED_TRIS);
        }
    }
    ensure_contour_hooks_registered();
    let mut f = Some(f);
    if let Ok(res) = CONTOUR_SCRATCH.try_with(|cell| {
        let run = f.take().expect("contour scratch closure consumed once");
        match cell.try_borrow_mut() {
            Ok(guard) => {
                let mut scoped = ScratchGuard(guard);
                scoped.0.clear();
                run(&mut scoped.0)
            }
            Err(_) => run(&mut PlanarContourScratch::new()),
        }
    }) {
        return res;
    }
    f.expect("contour scratch closure consumed once")(&mut PlanarContourScratch::new())
}

/// Snaps anchor-relative `f64` fallback contours directly to exact world `f32` coordinates
/// recentered around a lossless integer `snap_anchor`, deduplicates consecutive identical snapped
/// vertices, and triangulates under `FillRule::NonZero`.
///
/// Snapping before `triangulate_compound` ensures dashes or edges that touch or overlap after
/// final `f32` rounding at any coordinate scale are already overlapping in the arrangement input
/// and resolve cleanly in one pass. If any Steiner intersection vertex shifts when converted back
/// to world `f32` while every triangle keeps strictly positive area, accepts the pass immediately
/// when a bounded X-sweep SAT check proves the positive-area triangles are interior-disjoint;
/// otherwise (or if any triangle flips/collapses) runs up to two snapped-boundary re-triangulation
/// passes, failing closed (`false`) rather than silently emitting overlapping triangles.
///
/// Returns `false` (clearing both output buffers) if any coordinate overflows to non-finite or
/// the final snapped pass cannot be proven overlap-free.
pub(super) fn triangulate_snapped_contours(
    raw_contours: &[Vec<[f64; 2]>],
    anchor: [f64; 2],
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
) -> bool {
    if raw_contours.is_empty() {
        return true;
    }
    with_contour_scratch(|scratch| {
        triangulate_snapped_contours_with_scratch(raw_contours, anchor, out_verts, out_tris, scratch)
    })
}

fn triangulate_snapped_contours_with_scratch(
    raw_contours: &[Vec<[f64; 2]>],
    anchor: [f64; 2],
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
    scratch: &mut PlanarContourScratch,
) -> bool {
    let (rx, ry) = (anchor[0].round(), anchor[1].round());
    let (mut can_snap_x, mut can_snap_y) = (rx.is_finite() && rx != 0.0, ry.is_finite() && ry != 0.0);

    for loop_pts in raw_contours {
        if loop_pts.len() < 3 {
            continue;
        }
        let world_loop = scratch.loops.push_ring();
        world_loop.reserve(loop_pts.len());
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
        if world_loop.len() < 3 {
            scratch.loops.pop_ring();
        }
    }

    if scratch.loops.is_empty() {
        return true;
    }

    let snap_anchor = [if can_snap_x { rx } else { 0.0 }, if can_snap_y { ry } else { 0.0 }];
    // Subtracting +0.0 is a bit-exact identity for every finite f32 (including -0.0) in IEEE-754.
    if snap_anchor != [0.0, 0.0] {
        for loop_pts in scratch.loops.as_mut_slice() {
            for p in loop_pts {
                p[0] = (f64::from(p[0]) - snap_anchor[0]) as f32;
                p[1] = (f64::from(p[1]) - snap_anchor[1]) as f32;
            }
        }
    }

    let base = out_verts.len();
    for pass in 0..3 {
        if scratch.loops.is_empty() {
            return true;
        }
        let (re_verts, re_tris) =
            triangulate_compound(scratch.loops.as_slice(), FillRule::NonZero);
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
        let mut any_non_positive = false;
        let mut any_flipped = false;
        for &([a, b, c], _) in &re_tris {
            let a2 = tri_area2_f64(re_world[a], re_world[b], re_world[c]);
            if !a2.is_finite() || a2 < 0.0 {
                any_flipped = true;
                any_non_positive = true;
            } else if a2 <= 0.0 {
                any_non_positive = true;
            }
        }
        if !any_non_positive {
            let tris_before = out_tris.len();
            out_tris.reserve(re_tris.len());
            for &([a, b, c], aa) in &re_tris {
                out_tris.push(([a + base, b + base, c + base], aa));
            }
            if !any_shifted
                || positive_tris_are_disjoint(out_verts, &out_tris[tris_before..], &mut scratch.boxes)
            {
                return true;
            }
            if pass == 2 {
                out_verts.clear();
                out_tris.clear();
                return false;
            }
            out_tris.truncate(tris_before);
        } else if pass == 2 {
            let tris_before = out_tris.len();
            out_tris.reserve(re_tris.len());
            for &([a, b, c], aa) in &re_tris {
                let a2 = tri_area2_f64(re_world[a], re_world[b], re_world[c]);
                if a2.is_finite() && a2 > 0.0 {
                    out_tris.push(([a + base, b + base, c + base], aa));
                }
            }
            if (any_shifted || any_flipped)
                && !positive_tris_are_disjoint(
                    out_verts,
                    &out_tris[tris_before..],
                    &mut scratch.boxes,
                )
            {
                out_verts.clear();
                out_tris.clear();
                return false;
            }
            if out_tris.len() == tris_before {
                out_verts.truncate(base);
            }
            return true;
        }
        extract_snapped_boundary_loops_into(re_world, &re_tris, snap_anchor, &mut scratch.loops);
        out_verts.truncate(base);
    }
    true
}

/// Verifies via a bounded X-sweep and conservative Separating Axis Theorem (SAT) test that no two
/// emitted positive-area CCW triangles overlap in positive area. Fails closed (`false`) on any
/// overlap, uncertain separation, non-finite coordinate, or probe-budget overflow.
fn positive_tris_are_disjoint(
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    boxes: &mut Vec<([f64; 4], usize)>,
) -> bool {
    boxes.clear();
    if tris.len() <= 1 {
        return true;
    }
    let to64 = |idx: usize| {
        let p = verts[idx];
        [f64::from(p[0]), f64::from(p[1])]
    };
    boxes.reserve(tris.len());
    for (ti, &([a, b, c], _)) in tris.iter().enumerate() {
        let (pa, pb, pc) = (to64(a), to64(b), to64(c));
        let min_x = pa[0].min(pb[0]).min(pc[0]);
        let max_x = pa[0].max(pb[0]).max(pc[0]);
        let min_y = pa[1].min(pb[1]).min(pc[1]);
        let max_y = pa[1].max(pb[1]).max(pc[1]);
        if !min_x.is_finite() || !max_x.is_finite() || !min_y.is_finite() || !max_y.is_finite() {
            return false;
        }
        boxes.push(([min_x, max_x, min_y, max_y], ti));
    }
    rune_core::sort::small_sort_unstable_by(boxes, |a, b| {
        a.0[0].total_cmp(&b.0[0]).then(a.1.cmp(&b.1)).is_lt()
    });

    let max_checks = tris.len().saturating_mul(128).saturating_add(1024);
    let mut checks = 0usize;
    for i in 0..boxes.len() {
        let (bi, ti) = boxes[i];
        let [a1, b1, c1] = tris[ti].0;
        let t1 = [to64(a1), to64(b1), to64(c1)];
        for &(bj, tj) in &boxes[i + 1..] {
            if bj[0] >= bi[1] {
                break;
            }
            checks += 1;
            if checks > max_checks {
                return false;
            }
            if bj[2] >= bi[3] || bi[2] >= bj[3] {
                continue;
            }
            let [a2, b2, c2] = tris[tj].0;
            let t2 = [to64(a2), to64(b2), to64(c2)];
            if !tris_provably_disjoint(t1, t2) {
                return false;
            }
        }
    }
    true
}

#[inline]
fn tris_provably_disjoint(t1: [[f64; 2]; 3], t2: [[f64; 2]; 3]) -> bool {
    edge_separates_tri(t1[0], t1[1], t2)
        || edge_separates_tri(t1[1], t1[2], t2)
        || edge_separates_tri(t1[2], t1[0], t2)
        || edge_separates_tri(t2[0], t2[1], t1)
        || edge_separates_tri(t2[1], t2[2], t1)
        || edge_separates_tri(t2[2], t2[0], t1)
}

#[inline]
fn edge_separates_tri(u: [f64; 2], v: [f64; 2], other: [[f64; 2]; 3]) -> bool {
    let ax = v[0] - u[0];
    let ay = v[1] - u[1];
    other.into_iter().all(|p| {
        if p == u || p == v {
            return true;
        }
        let dl = ax * (p[1] - u[1]);
        let dr = ay * (p[0] - u[0]);
        let det = dl - dr;
        let err = 16.0 * f64::EPSILON * (dl.abs() + dr.abs());
        det.is_finite() && err.is_finite() && det <= -err
    })
}

/// Appends positive-winding CCW/CW homological ribbon contours for one dash piece into `out`.
pub(super) fn expand_piece_contours(
    points: &[[f64; 2]],
    closed: bool,
    dot_dir: [f64; 2],
    hw: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
    out: &mut ContourPool<[f64; 2]>,
) {
    expand_piece_contours_capped_into(
        points, closed, dot_dir, hw, cap, cap, None, None, join, miter_limit, out,
    );
}

/// Appends ribbon contours for one polyline piece into `out` with independent start/end caps and
/// optional exact `(right, left)` butt-cut vertices for hybrid local patches so cut edges match
/// adjacent direct runs bit-for-bit.
pub(super) fn expand_piece_contours_capped_into(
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
    out: &mut ContourPool<[f64; 2]>,
) {
    if points.is_empty() {
        return;
    }
    with_contour_scratch(|scratch| {
        let clean = &mut scratch.clean;
        clean.clear();
        clean.reserve(points.len());
        for &p in points {
            if clean.last().is_none_or(|&prev| dist2_sq(prev, p) > GEOM_EPS * GEOM_EPS) {
                clean.push(p);
            }
        }
        if closed {
            while clean.len() > 1
                && dist2_sq(clean[0], clean[clean.len() - 1]) <= GEOM_EPS * GEOM_EPS
            {
                clean.pop();
            }
        }
        collapse_collinear_vertices(clean, closed);
        if clean.is_empty() {
            return;
        }
        if clean.len() == 1 {
            expand_dot_into(clean[0], dot_dir, hw, start_cap, out);
            return;
        }

        let clean = scratch.clean.as_slice();
        let n_pts = clean.len();
        let m = if closed { n_pts } else { n_pts - 1 };
        let (starts, dirs, left_n, right_n, lens) = (
            &mut scratch.starts,
            &mut scratch.dirs,
            &mut scratch.left_n,
            &mut scratch.right_n,
            &mut scratch.lens,
        );
        starts.clear();
        dirs.clear();
        left_n.clear();
        right_n.clear();
        lens.clear();
        starts.reserve(m);
        dirs.reserve(m);
        left_n.reserve(m);
        right_n.reserve(m);
        lens.reserve(m);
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
        let (starts, dirs, left_n, right_n, lens) = (
            scratch.starts.as_slice(),
            scratch.dirs.as_slice(),
            scratch.left_n.as_slice(),
            scratch.right_n.as_slice(),
            scratch.lens.as_slice(),
        );
        let m = dirs.len();
        if m == 0 {
            expand_dot_into(clean[0], dot_dir, hw, start_cap, out);
            return;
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
            let right = out.push_ring();
            right.reserve(m * 2);
            for (i, &start) in starts.iter().enumerate() {
                push_right(right, (i + m - 1) % m, i, start);
            }
            let left = out.push_ring();
            left.reserve(m * 2);
            for i in (0..m).rev() {
                push_left(left, (i + m - 1) % m, i, starts[i]);
            }
        } else {
            let poly = out.push_ring();
            poly.reserve(m * 4 + 8);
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
                push_right(poly, i - 1, i, start);
            }
            poly.push(r1);
            if end_cap == LineCap::Round && end_cut_rl.is_none() {
                push_ccw_arc(poly, pm, right_n[last], PI, hw);
            }
            poly.push(l1);
            for i in (1..m).rev() {
                push_left(poly, i - 1, i, starts[i]);
            }
            poly.push(l0);
            if start_cap == LineCap::Round && start_cut_rl.is_none() {
                push_ccw_arc(poly, p0, left_n[0], PI, hw);
            }
        }
    });
}

#[cfg(test)]
mod pool_tests {
    use super::super::joins::extract_snapped_boundary_loops_into;
    use super::{ContourPool, LineCap, LineJoin, PlanarContourScratch, expand_piece_contours};

    #[test]
    fn contour_pool_reuses_inner_capacity_and_trims_to_zero() {
        let mut pool = ContourPool::new();
        assert_eq!(pool.heap_bytes(), 0);
        assert!(pool.is_empty());

        let pts = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]];
        expand_piece_contours(
            &pts, true, [1.0, 0.0], 2.0, LineCap::Butt, LineJoin::Miter, 4.0, &mut pool,
        );
        assert_eq!(pool.as_slice().len(), 2);
        let (p0, c0) = (pool.as_slice()[0].as_ptr(), pool.as_slice()[0].capacity());
        let (p1, c1) = (pool.as_slice()[1].as_ptr(), pool.as_slice()[1].capacity());
        let bytes_loaded = pool.heap_bytes();
        assert!(bytes_loaded >= (c0 + c1) * std::mem::size_of::<[f64; 2]>());

        // Clearing hides active rings while retaining and accounting for both inner buffers.
        pool.clear();
        assert!(pool.is_empty());
        assert_eq!(pool.heap_bytes(), bytes_loaded);

        // Trimming within budget preserves warm slots across reuse.
        pool.trim_to(c0 + c1);
        assert_eq!(pool.heap_bytes(), bytes_loaded);
        expand_piece_contours(
            &pts, true, [1.0, 0.0], 2.0, LineCap::Butt, LineJoin::Miter, 4.0, &mut pool,
        );
        assert!(std::ptr::eq(pool.as_slice()[0].as_ptr(), p0));
        assert!(std::ptr::eq(pool.as_slice()[1].as_ptr(), p1));

        // Butt dot emits nothing; square dot reuses slot 0 while inactive slot 1 stays accounted.
        pool.clear();
        expand_piece_contours(
            &[[0.0, 0.0]], false, [1.0, 0.0], 1.0, LineCap::Butt, LineJoin::Miter, 4.0, &mut pool,
        );
        assert!(pool.is_empty());
        expand_piece_contours(
            &[[0.0, 0.0]], false, [1.0, 0.0], 1.0, LineCap::Square, LineJoin::Miter, 4.0, &mut pool,
        );
        assert_eq!(pool.as_slice().len(), 1);
        assert!(std::ptr::eq(pool.as_slice()[0].as_ptr(), p0));
        assert_eq!(pool.heap_bytes(), bytes_loaded);

        // Round dot reuses its ring across repeated calls.
        pool.clear();
        expand_piece_contours(
            &[[0.0, 0.0]], false, [1.0, 0.0], 1.0, LineCap::Round, LineJoin::Miter, 4.0, &mut pool,
        );
        let round_ptr = pool.as_slice()[0].as_ptr();
        assert!(pool.as_slice()[0].len() >= 8);
        pool.clear();
        expand_piece_contours(
            &[[0.0, 0.0]], false, [1.0, 0.0], 1.0, LineCap::Round, LineJoin::Miter, 4.0, &mut pool,
        );
        assert!(std::ptr::eq(pool.as_slice()[0].as_ptr(), round_ptr));

        // Trimming to `c1` drops an oversized slot 0 and shifts warm slot 1 to index 0.
        pool.clear();
        pool.push_ring().resize(c1 + 4, [0.0, 0.0]);
        pool.trim_to(c1);
        assert!(std::ptr::eq(pool.push_ring().as_ptr(), p1));

        pool.trim_to(0);
        assert!(pool.is_empty());
        assert_eq!(pool.capacity(), 0);
        assert_eq!(pool.heap_bytes(), 0);
    }

    #[test]
    fn extract_snapped_boundary_loops_into_reuses_and_drops_incomplete_rings() {
        let mut scratch = PlanarContourScratch::new();
        let verts = [[0.0, 0.0], [10.0, 0.0], [0.0, 10.0], [20.0, 0.0], [30.0, 0.0]];
        let tris = [([0, 1, 2], 0b111), ([3, 4, 4], 0b001)];
        extract_snapped_boundary_loops_into(&verts, &tris, [0.0, 0.0], &mut scratch.loops);
        assert_eq!(scratch.loops.as_slice().len(), 1);
        assert_eq!(scratch.loops.as_slice()[0].as_slice(), &verts[..3]);
        let (ptr, cap) =
            (scratch.loops.as_slice()[0].as_ptr(), scratch.loops.as_slice()[0].capacity());
        assert!(cap >= 3);

        extract_snapped_boundary_loops_into(&verts, &tris, [0.0, 0.0], &mut scratch.loops);
        assert_eq!(scratch.loops.as_slice().len(), 1);
        assert!(std::ptr::eq(scratch.loops.as_slice()[0].as_ptr(), ptr));

        extract_snapped_boundary_loops_into(&verts, &[], [0.0, 0.0], &mut scratch.loops);
        assert!(scratch.loops.is_empty());
        assert!(scratch.heap_bytes() >= cap * std::mem::size_of::<[f32; 2]>());

        scratch.trim_to(0, 0);
        assert_eq!(scratch.heap_bytes(), 0);
    }
}
