//! Direct O(N)-expected non-overlapping ribbon triangulation and bounded TLS scratch buffers for
//! [`expand_stroke_into`](super::expand_stroke_into).
//!
//! For locally-clean polylines whose ribbon boundary is simple (no self-intersections or inner
//! corner foldbacks), every segment quad, outer corner join, and round end cap emits directly into
//! shared-vertex CCW triangles with exact interior/boundary AA masks—bypassing polygon assembly,
//! ear clipping, and planar arrangement completely. Any folding, hairpin, or self-crossing piece
//! falls back transparently to [`super::expand_piece_contours`] + planar arrangement.

use std::cell::{RefCell, RefMut};
use std::f64::consts::{PI, TAU};

use super::dash::DashScratch;
use super::hybrid::HybridScratch;
use super::joins::{arc_steps, collapse_collinear_vertices, offset_pt};
use super::simple::{SimpleScratch, boundary_is_simple};
use super::{GEOM_EPS, LineCap, LineJoin, dist2_sq};

pub(super) const MAX_RETAINED_PTS: usize = 4_096;
const MAX_RETAINED_VERTS: usize = 16_384;
pub(super) const MAX_RETAINED_TRIS: usize = 24_576;

pub(super) const ACTIVE_TRIM_PTS: usize = 1_024;
const ACTIVE_TRIM_VERTS: usize = 4_096;
pub(super) const ACTIVE_TRIM_TRIS: usize = 6_144;

/// Minimum segment count at which localized hybrid direct-ribbon + local-patch decomposition
/// beats full-polyline planar fallback.
pub(super) const MIN_HYBRID_SEGS: usize = 16;

/// Result of attempting pure direct ribbon expansion for one stroke piece.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum DirectOutcome {
    /// Emitted a globally verified direct ribbon mesh in `scratch.verts` / `scratch.tris`.
    Done,
    /// Pure direct ribbon rejected a polyline large enough for localized hybrid patching;
    /// `scratch.clean/starts/dirs/left_n/right_n/lens` remain populated for `hybrid`.
    NeedHybrid { failed_seg: Option<usize> },
    /// Small or non-finite piece; go straight to contour + planar fallback.
    Fallback,
}

/// Corner classification between adjacent non-degenerate segments `prev` and `cur`.
#[derive(Clone, Copy)]
pub(super) enum CornerKind {
    /// Collinear continuation (`dot > 0`, negligible turn).
    Collinear,
    /// Turn with `left_inner == true` (left turn: left inner, right outer) or `false` (right turn).
    Turn {
        left_inner: bool,
        t_in: f64,
        inner: [f64; 2],
        outer_miter: Option<[f64; 2]>,
        sweep: f64,
    },
}

/// Reused scratch buffers for direct and hybrid ribbon expansion and boundary verification.
pub(super) struct RibbonScratch {
    pub(super) clean: Vec<[f64; 2]>,
    pub(super) starts: Vec<[f64; 2]>,
    pub(super) dirs: Vec<[f64; 2]>,
    pub(super) left_n: Vec<[f64; 2]>,
    pub(super) right_n: Vec<[f64; 2]>,
    pub(super) lens: Vec<f64>,
    corners: Vec<CornerKind>,
    pub(super) r_start: Vec<usize>,
    pub(super) r_end: Vec<usize>,
    pub(super) l_start: Vec<usize>,
    pub(super) l_end: Vec<usize>,
    pub(super) arc_verts: Vec<usize>,
    arc_ranges: Vec<(u32, u32)>,
    bnd_a: Vec<usize>,
    bnd_b: Vec<usize>,
    pub(super) simple: SimpleScratch,
    pub(super) hybrid: HybridScratch,
    pub(super) verts: Vec<[f32; 2]>,
    pub(super) tris: Vec<([usize; 3], u32)>,
}

impl RibbonScratch {
    const fn new() -> Self {
        Self {
            clean: Vec::new(),
            starts: Vec::new(),
            dirs: Vec::new(),
            left_n: Vec::new(),
            right_n: Vec::new(),
            lens: Vec::new(),
            corners: Vec::new(),
            r_start: Vec::new(),
            r_end: Vec::new(),
            l_start: Vec::new(),
            l_end: Vec::new(),
            arc_verts: Vec::new(),
            arc_ranges: Vec::new(),
            bnd_a: Vec::new(),
            bnd_b: Vec::new(),
            simple: SimpleScratch::new(),
            hybrid: HybridScratch::new(),
            verts: Vec::new(),
            tris: Vec::new(),
        }
    }

    fn trim_to(&mut self, max_pts: usize, max_verts: usize, max_tris: usize) {
        trim_vec(&mut self.clean, max_pts);
        trim_vec(&mut self.starts, max_pts);
        trim_vec(&mut self.dirs, max_pts);
        trim_vec(&mut self.left_n, max_pts);
        trim_vec(&mut self.right_n, max_pts);
        trim_vec(&mut self.lens, max_pts);
        trim_vec(&mut self.corners, max_pts);
        trim_vec(&mut self.r_start, max_pts);
        trim_vec(&mut self.r_end, max_pts);
        trim_vec(&mut self.l_start, max_pts);
        trim_vec(&mut self.l_end, max_pts);
        trim_vec(&mut self.arc_verts, max_verts);
        trim_vec(&mut self.arc_ranges, max_pts);
        trim_vec(&mut self.bnd_a, max_verts);
        trim_vec(&mut self.bnd_b, max_verts);
        self.simple.trim_retained(max_verts);
        self.hybrid.trim_to(max_pts, max_verts, max_tris);
        trim_vec(&mut self.verts, max_verts);
        trim_vec(&mut self.tris, max_tris);
    }

    fn clear_all(&mut self) {
        *self = Self::new();
        self.simple.clear_all();
        self.hybrid.clear_all();
    }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        let f2 = std::mem::size_of::<[f64; 2]>();
        let us = std::mem::size_of::<usize>();
        (self.clean.capacity() + self.starts.capacity() + self.dirs.capacity()
            + self.left_n.capacity() + self.right_n.capacity()) * f2
            + self.lens.capacity() * std::mem::size_of::<f64>()
            + self.corners.capacity() * std::mem::size_of::<CornerKind>()
            + (self.r_start.capacity() + self.r_end.capacity() + self.l_start.capacity()
                + self.l_end.capacity() + self.arc_verts.capacity()
                + self.bnd_a.capacity() + self.bnd_b.capacity()) * us
            + self.arc_ranges.capacity() * std::mem::size_of::<(u32, u32)>()
            + self.verts.capacity() * std::mem::size_of::<[f32; 2]>()
            + self.tris.capacity() * std::mem::size_of::<([usize; 3], u32)>()
            + self.simple.heap_bytes()
            + self.hybrid.heap_bytes()
    }
}

/// Top-level TLS scratch owned by [`super::expand_stroke_into`], split so `local`, `dash`, and
/// `ribbon` borrow disjointly.
pub(super) struct StrokeScratch {
    pub(super) local: Vec<[f64; 2]>,
    pub(super) dash: DashScratch,
    pub(super) ribbon: RibbonScratch,
}

impl StrokeScratch {
    const fn new() -> Self {
        Self { local: Vec::new(), dash: DashScratch::new(), ribbon: RibbonScratch::new() }
    }

    fn trim_retained(&mut self) {
        trim_vec(&mut self.local, MAX_RETAINED_PTS);
        self.dash.trim_retained(MAX_RETAINED_PTS);
        self.ribbon.trim_to(MAX_RETAINED_PTS, MAX_RETAINED_VERTS, MAX_RETAINED_TRIS);
    }

    fn trim_active(&mut self) {
        trim_vec(&mut self.local, ACTIVE_TRIM_PTS);
        self.dash.trim_retained(ACTIVE_TRIM_PTS);
        self.ribbon.trim_to(ACTIVE_TRIM_PTS, ACTIVE_TRIM_VERTS, ACTIVE_TRIM_TRIS);
    }

    fn clear_all(&mut self) {
        self.local = Vec::new();
        self.dash.clear_all();
        self.ribbon.clear_all();
    }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        self.local.capacity() * std::mem::size_of::<[f64; 2]>()
            + self.dash.heap_bytes()
            + self.ribbon.heap_bytes()
    }
}

#[inline]
pub(super) fn trim_vec<T>(v: &mut Vec<T>, max_cap: usize) {
    v.clear();
    if v.capacity() > max_cap {
        *v = Vec::new();
    }
}

rune_core::tls::thread_local! {
    static STROKE_SCRATCH: RefCell<StrokeScratch> = const { RefCell::new(StrokeScratch::new()) };
}

pub(super) fn clear_stroke_scratch() {
    STROKE_SCRATCH.with(|cell| {
        if let Ok(mut scratch) = cell.try_borrow_mut() {
            scratch.clear_all();
        }
    });
    super::contours::clear_contour_scratch();
    super::joins::clear_joins_scratch();
    crate::planar::clear_planar_scratch();
    crate::triangulate::clear_triangulate_scratch();
    crate::triangulate::clear_ear_ring_scratch();
}

pub(super) fn trim_stroke_scratch() {
    STROKE_SCRATCH.with(|cell| {
        if let Ok(mut scratch) = cell.try_borrow_mut() {
            scratch.trim_active();
        }
    });
    super::contours::trim_contour_scratch_active();
    super::joins::trim_joins_scratch_active();
    crate::planar::trim_planar_scratch(ACTIVE_TRIM_PTS);
    crate::triangulate::trim_triangulate_scratch_active();
    crate::triangulate::trim_ear_ring_scratch_active();
}

#[cfg(test)]
pub(crate) fn stroke_scratch_bytes() -> usize {
    STROKE_SCRATCH.with(|cell| cell.borrow().heap_bytes())
        + super::contours::contour_scratch_bytes()
        + super::joins::joins_scratch_bytes()
        + crate::planar::planar_scratch_bytes()
        + crate::triangulate::triangulate_scratch_bytes()
        + crate::triangulate::ear_ring_scratch_bytes()
}

pub(super) fn with_stroke_scratch<R>(f: impl FnOnce(&mut StrokeScratch) -> R) -> R {
    struct ScratchGuard<'a>(RefMut<'a, StrokeScratch>);
    impl Drop for ScratchGuard<'_> {
        fn drop(&mut self) {
            self.0.trim_retained();
        }
    }
    STROKE_SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(guard) => {
            let mut scoped = ScratchGuard(guard);
            f(&mut scoped.0)
        }
        Err(_) => f(&mut StrokeScratch::new()),
    })
}

/// Attempts direct O(N)-expected non-overlapping ribbon triangulation for one anchor-centered
/// `f64` polyline piece, emitting final world-space `f32` vertices (`(local + anchor) as f32`)
/// before triangle-area and boundary-simplicity verification so post-anchor `f32` rounding can
/// never flip or overlap a triangle. On [`DirectOutcome::Done`], `scratch.verts` and
/// `scratch.tris` hold the verified world-space mesh; on [`DirectOutcome::NeedHybrid`], the
/// cleaned segment arrays remain populated for localized hybrid patching.
pub(super) fn try_expand_direct_ribbon(
    points: &[[f64; 2]],
    closed: bool,
    anchor: [f64; 2],
    hw: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
    scratch: &mut RibbonScratch,
) -> DirectOutcome {
    scratch.verts.clear();
    scratch.tris.clear();
    scratch.clean.clear();
    for &p in points {
        if scratch.clean.last().is_none_or(|&prev| dist2_sq(prev, p) > GEOM_EPS * GEOM_EPS) {
            scratch.clean.push(p);
        }
    }
    if closed {
        while scratch.clean.len() > 1
            && dist2_sq(scratch.clean[0], scratch.clean[scratch.clean.len() - 1]) <= GEOM_EPS * GEOM_EPS
        {
            scratch.clean.pop();
        }
    }
    collapse_collinear_vertices(&mut scratch.clean, closed);
    if scratch.clean.is_empty() {
        return DirectOutcome::Done;
    }
    if scratch.clean.len() == 1 {
        return DirectOutcome::Fallback;
    }

    let n_pts = scratch.clean.len();
    let raw_m = if closed { n_pts } else { n_pts - 1 };
    scratch.starts.clear();
    scratch.dirs.clear();
    scratch.left_n.clear();
    scratch.right_n.clear();
    scratch.lens.clear();
    scratch.starts.reserve(raw_m);
    scratch.dirs.reserve(raw_m);
    scratch.left_n.reserve(raw_m);
    scratch.right_n.reserve(raw_m);
    scratch.lens.reserve(raw_m);

    for i in 0..raw_m {
        let (a, b) = (scratch.clean[i], scratch.clean[(i + 1) % n_pts]);
        let l = (b[0] - a[0]).hypot(b[1] - a[1]);
        if l <= GEOM_EPS {
            continue;
        }
        let d = [(b[0] - a[0]) / l, (b[1] - a[1]) / l];
        scratch.starts.push(a);
        scratch.dirs.push(d);
        scratch.left_n.push([-d[1], d[0]]);
        scratch.right_n.push([d[1], -d[0]]);
        scratch.lens.push(l);
    }

    let m = scratch.dirs.len();
    if m == 0 || (closed && m < 3) {
        return DirectOutcome::Fallback;
    }
    let reject = |failed_seg: Option<usize>| {
        if m >= MIN_HYBRID_SEGS {
            DirectOutcome::NeedHybrid { failed_seg }
        } else {
            DirectOutcome::Fallback
        }
    };

    // Step 1: Classify interior corners and validate local inner-miter feasibility.
    scratch.corners.clear();
    scratch.corners.resize(m, CornerKind::Collinear);
    let corner_start = if closed { 0 } else { 1 };
    for i in corner_start..m {
        let prev = if i == 0 { m - 1 } else { i - 1 };
        let Some(kind) = classify_corner(
            scratch.starts[i],
            scratch.dirs[prev],
            scratch.dirs[i],
            scratch.left_n[prev],
            scratch.left_n[i],
            scratch.right_n[prev],
            scratch.right_n[i],
            scratch.lens[prev].min(scratch.lens[i]),
            hw,
            join,
            miter_limit,
        ) else {
            return reject(Some(i));
        };
        scratch.corners[i] = kind;
    }

    // Step 2: Verify every segment quad has strictly positive clearance on both offset edges.
    for s in 0..m {
        let len = scratch.lens[s];
        let (u_r0, u_l0) = if !closed && s == 0 {
            let ext = if cap == LineCap::Square { -hw } else { 0.0 };
            (ext, ext)
        } else {
            corner_start_u(scratch.corners[s])
        };
        let (u_r1, u_l1) = if !closed && s + 1 == m {
            let ext = if cap == LineCap::Square { len + hw } else { len };
            (ext, ext)
        } else {
            let next = if s + 1 == m { 0 } else { s + 1 };
            corner_end_u(scratch.corners[next], len)
        };
        let min_gap = (len * 1e-3).max(GEOM_EPS);
        if u_r1 - u_r0 <= min_gap || u_l1 - u_l0 <= min_gap {
            return reject(Some(s));
        }
    }

    // Step 3: Allocate shared seam vertices for all segments and corners.
    scratch.r_start.clear();
    scratch.r_end.clear();
    scratch.l_start.clear();
    scratch.l_end.clear();
    scratch.r_start.resize(m, 0);
    scratch.r_end.resize(m, 0);
    scratch.l_start.resize(m, 0);
    scratch.l_end.resize(m, 0);
    scratch.verts.reserve(m * 3 + 16);
    scratch.tris.reserve(m * 3 + 16);

    let ext_n = |n: [f64; 2], d: [f64; 2], s: f64| {
        if cap == LineCap::Square { [n[0] + d[0] * s, n[1] + d[1] * s] } else { n }
    };
    if !closed {
        let (p0, pm, last) = (scratch.clean[0], scratch.clean[n_pts - 1], m - 1);
        let Some(rs0) = push_vert(&mut scratch.verts, offset_pt(p0, ext_n(scratch.right_n[0], scratch.dirs[0], -1.0), hw), anchor) else { return DirectOutcome::Fallback; };
        let Some(ls0) = push_vert(&mut scratch.verts, offset_pt(p0, ext_n(scratch.left_n[0], scratch.dirs[0], -1.0), hw), anchor) else { return DirectOutcome::Fallback; };
        let Some(re1) = push_vert(&mut scratch.verts, offset_pt(pm, ext_n(scratch.right_n[last], scratch.dirs[last], 1.0), hw), anchor) else { return DirectOutcome::Fallback; };
        let Some(le1) = push_vert(&mut scratch.verts, offset_pt(pm, ext_n(scratch.left_n[last], scratch.dirs[last], 1.0), hw), anchor) else { return DirectOutcome::Fallback; };
        scratch.r_start[0] = rs0;
        scratch.l_start[0] = ls0;
        scratch.r_end[last] = re1;
        scratch.l_end[last] = le1;
    }

    for i in corner_start..m {
        let prev = if i == 0 { m - 1 } else { i - 1 };
        let p = scratch.starts[i];
        match scratch.corners[i] {
            CornerKind::Collinear => {
                let Some(rv) = push_vert(&mut scratch.verts, offset_pt(p, scratch.right_n[i], hw), anchor) else { return DirectOutcome::Fallback; };
                let Some(lv) = push_vert(&mut scratch.verts, offset_pt(p, scratch.left_n[i], hw), anchor) else { return DirectOutcome::Fallback; };
                (scratch.r_end[prev], scratch.r_start[i]) = (rv, rv);
                (scratch.l_end[prev], scratch.l_start[i]) = (lv, lv);
            }
            CornerKind::Turn { left_inner, inner, outer_miter, sweep, .. } => {
                let Some(iv) = push_vert(&mut scratch.verts, inner, anchor) else { return DirectOutcome::Fallback; };
                let (o_prev, o_cur) = if let Some(mpt) = outer_miter {
                    let Some(ov) = push_vert(&mut scratch.verts, mpt, anchor) else { return DirectOutcome::Fallback; };
                    (ov, ov)
                } else {
                    let (n_a, n_b) = if left_inner {
                        (scratch.right_n[prev], scratch.right_n[i])
                    } else {
                        (scratch.left_n[prev], scratch.left_n[i])
                    };
                    let Some((va, vb)) = push_outer_pair(&mut scratch.verts, p, n_a, n_b, hw, join, sweep, anchor) else {
                        return DirectOutcome::Fallback;
                    };
                    (va, vb)
                };
                if left_inner {
                    (scratch.l_end[prev], scratch.l_start[i]) = (iv, iv);
                    (scratch.r_end[prev], scratch.r_start[i]) = (o_prev, o_cur);
                } else {
                    (scratch.r_end[prev], scratch.r_start[i]) = (iv, iv);
                    (scratch.l_end[prev], scratch.l_start[i]) = (o_prev, o_cur);
                }
            }
        }
    }

    // Step 4: Emit segment quads (2 CCW triangles each) along the `l0 <-> r1` diagonal, matching
    // `triangulate::try_triangulate_strictly_convex` (`[l0, r0, r1]` and `[r1, l1, l0]`) so
    // axis-aligned and square-cap corners keep identical AA edge ownership and pixel coverage.
    let flat_cap = cap != LineCap::Round;
    for s in 0..m {
        let (r0, r1, l1, l0) = (scratch.r_start[s], scratch.r_end[s], scratch.l_end[s], scratch.l_start[s]);
        let start_cap = !closed && s == 0 && flat_cap;
        let end_cap = !closed && s + 1 == m && flat_cap;
        let m1 = 0b010 | if start_cap { 0b001 } else { 0 };
        let m2 = 0b010 | if end_cap { 0b001 } else { 0 };
        if !push_tri_checked(&scratch.verts, &mut scratch.tris, l0, r0, r1, m1)
            || !push_tri_checked(&scratch.verts, &mut scratch.tris, r1, l1, l0, m2)
        {
            return reject(Some(s));
        }
    }

    // Step 5: Emit outer bevel / round join wedges and record interior arc vertices.
    scratch.arc_verts.clear();
    scratch.arc_ranges.clear();
    scratch.arc_ranges.resize(m, (0, 0));
    for i in corner_start..m {
        let prev = if i == 0 { m - 1 } else { i - 1 };
        if let CornerKind::Turn { left_inner, outer_miter: None, sweep, .. } = scratch.corners[i] {
            let (u_start, m_in, first_v, last_v) = if left_inner {
                (scratch.right_n[prev], scratch.l_end[prev], scratch.r_end[prev], scratch.r_start[i])
            } else {
                (scratch.left_n[i], scratch.r_end[prev], scratch.l_start[i], scratch.l_end[prev])
            };
            let Some(range) = emit_join_arc(
                scratch.starts[i], u_start, sweep, hw, join, m_in, first_v, last_v, anchor,
                &mut scratch.verts, &mut scratch.tris, &mut scratch.arc_verts,
            ) else {
                return reject(Some(i));
            };
            scratch.arc_ranges[i] = range;
        }
    }

    // Step 6: Build exact algebraic boundary loop(s) and emit open round caps.
    scratch.bnd_a.clear();
    scratch.bnd_b.clear();
    if !closed {
        scratch.bnd_a.push(scratch.r_start[0]);
        for s in 0..m {
            if s > 0 && matches!(scratch.corners[s], CornerKind::Turn { left_inner: true, outer_miter: None, .. }) {
                let (st, len) = scratch.arc_ranges[s];
                scratch.bnd_a.extend_from_slice(&scratch.arc_verts[st as usize..(st + len) as usize]);
                if scratch.r_start[s] != scratch.r_end[s - 1] {
                    scratch.bnd_a.push(scratch.r_start[s]);
                }
            }
            scratch.bnd_a.push(scratch.r_end[s]);
        }
        let last = m - 1;
        if cap == LineCap::Round && !emit_cap_arc(
            scratch.clean[n_pts - 1], scratch.right_n[last], hw, scratch.r_end[last], scratch.l_end[last],
            anchor, &mut scratch.verts, &mut scratch.tris, &mut scratch.bnd_a,
        ) {
            return reject(Some(last));
        }
        scratch.bnd_a.push(scratch.l_end[last]);
        for s in (0..m).rev() {
            if s + 1 < m && matches!(scratch.corners[s + 1], CornerKind::Turn { left_inner: false, outer_miter: None, .. }) {
                let (st, len) = scratch.arc_ranges[s + 1];
                scratch.bnd_a.extend_from_slice(&scratch.arc_verts[st as usize..(st + len) as usize]);
                if scratch.l_end[s] != scratch.l_start[s + 1] {
                    scratch.bnd_a.push(scratch.l_end[s]);
                }
            }
            scratch.bnd_a.push(scratch.l_start[s]);
        }
        if cap == LineCap::Round && !emit_cap_arc(
            scratch.clean[0], scratch.left_n[0], hw, scratch.l_start[0], scratch.r_start[0],
            anchor, &mut scratch.verts, &mut scratch.tris, &mut scratch.bnd_a,
        ) {
            return reject(Some(0));
        }
    } else {
        for s in 0..m {
            scratch.bnd_a.push(scratch.r_start[s]);
            let next = if s + 1 == m { 0 } else { s + 1 };
            if matches!(scratch.corners[next], CornerKind::Turn { left_inner: true, outer_miter: None, .. }) {
                if scratch.r_end[s] != scratch.r_start[next] {
                    scratch.bnd_a.push(scratch.r_end[s]);
                }
                let (st, len) = scratch.arc_ranges[next];
                scratch.bnd_a.extend_from_slice(&scratch.arc_verts[st as usize..(st + len) as usize]);
            }
        }
        for s in (0..m).rev() {
            scratch.bnd_b.push(scratch.l_end[s]);
            let prev = if s == 0 { m - 1 } else { s - 1 };
            if matches!(scratch.corners[s], CornerKind::Turn { left_inner: false, outer_miter: None, .. }) {
                if scratch.l_start[s] != scratch.l_end[prev] {
                    scratch.bnd_b.push(scratch.l_start[s]);
                }
                let (st, len) = scratch.arc_ranges[s];
                scratch.bnd_b.extend_from_slice(&scratch.arc_verts[st as usize..(st + len) as usize]);
            }
        }
    }

    // Step 7: Topological simplicity proof on the final emitted world-space `f32` vertices —
    // zero boundary intersections/touches plus positive winding guarantees every point in the
    // plane is covered by at most one triangle.
    if boundary_is_simple(&scratch.verts, &scratch.bnd_a, &scratch.bnd_b, &mut scratch.simple) {
        DirectOutcome::Done
    } else {
        reject(None)
    }
}

pub(super) fn classify_corner(
    p: [f64; 2],
    d0: [f64; 2],
    d1: [f64; 2],
    l0: [f64; 2],
    l1: [f64; 2],
    r0: [f64; 2],
    r1: [f64; 2],
    min_len: f64,
    hw: f64,
    join: LineJoin,
    miter_limit: f64,
) -> Option<CornerKind> {
    let cross = d0[0] * d1[1] - d0[1] * d1[0];
    let dot = d0[0] * d1[0] + d0[1] * d1[1];
    if cross.abs() <= GEOM_EPS || (dot > 0.0 && hw * cross.abs() <= 1e-5) {
        return (dot >= 0.0).then_some(CornerKind::Collinear);
    }
    let denom = 1.0 + dot;
    if denom <= 1e-12 {
        return None;
    }
    let t_in = (hw * cross.abs()) / denom;
    if !t_in.is_finite() || t_in >= 0.99 * min_len {
        return None;
    }
    let left_inner = cross > 0.0;
    let (in0, in1, out0, out1) = if left_inner { (l0, l1, r0, r1) } else { (r0, r1, l0, l1) };
    let k = hw / denom;
    let inner = [p[0] + (in0[0] + in1[0]) * k, p[1] + (in0[1] + in1[1]) * k];
    if !inner[0].is_finite() || !inner[1].is_finite() {
        return None;
    }
    let outer_miter = if join == LineJoin::Miter && denom * miter_limit * miter_limit >= 2.0 {
        let mpt = [p[0] + (out0[0] + out1[0]) * k, p[1] + (out0[1] + out1[1]) * k];
        if mpt[0].is_finite() && mpt[1].is_finite() { Some(mpt) } else { return None; }
    } else {
        None
    };
    let sweep = if join == LineJoin::Round && outer_miter.is_none() {
        let (a, b) = if left_inner { (out0, out1) } else { (out1, out0) };
        let mut sw = (a[0] * b[1] - a[1] * b[0]).atan2(a[0] * b[0] + a[1] * b[1]);
        if sw < 0.0 {
            sw += TAU;
        }
        sw
    } else {
        0.0
    };
    Some(CornerKind::Turn { left_inner, t_in, inner, outer_miter, sweep })
}

#[inline]
pub(super) fn corner_start_u(kind: CornerKind) -> (f64, f64) {
    match kind {
        CornerKind::Collinear => (0.0, 0.0),
        CornerKind::Turn { left_inner: true, t_in, outer_miter, .. } => {
            (if outer_miter.is_some() { -t_in } else { 0.0 }, t_in)
        }
        CornerKind::Turn { left_inner: false, t_in, outer_miter, .. } => {
            (t_in, if outer_miter.is_some() { -t_in } else { 0.0 })
        }
    }
}

#[inline]
pub(super) fn corner_end_u(kind: CornerKind, len: f64) -> (f64, f64) {
    match kind {
        CornerKind::Collinear => (len, len),
        CornerKind::Turn { left_inner: true, t_in, outer_miter, .. } => {
            (if outer_miter.is_some() { len + t_in } else { len }, len - t_in)
        }
        CornerKind::Turn { left_inner: false, t_in, outer_miter, .. } => {
            (len - t_in, if outer_miter.is_some() { len + t_in } else { len })
        }
    }
}

#[inline]
pub(super) fn to_world_f32(p: [f64; 2], anchor: [f64; 2]) -> Option<[f32; 2]> {
    let (wx, wy) = (p[0] + anchor[0], p[1] + anchor[1]);
    let (fx, fy) = (wx as f32, wy as f32);
    (wx.is_finite() && wy.is_finite() && fx.is_finite() && fy.is_finite()).then_some([fx, fy])
}

pub(super) fn push_outer_pair(
    verts: &mut Vec<[f32; 2]>,
    p: [f64; 2],
    n_prev: [f64; 2],
    n_cur: [f64; 2],
    hw: f64,
    join: LineJoin,
    sweep: f64,
    anchor: [f64; 2],
) -> Option<(usize, usize)> {
    let va = push_vert(verts, offset_pt(p, n_prev, hw), anchor)?;
    let vb_pt = to_world_f32(offset_pt(p, n_cur, hw), anchor)?;
    let steps = if join == LineJoin::Round && sweep > 1e-4 { arc_steps(hw, sweep) } else { 1 };
    let vb = if steps <= 1 && vb_pt == verts[va] {
        va
    } else {
        let idx = verts.len();
        verts.push(vb_pt);
        idx
    };
    Some((va, vb))
}

#[inline]
pub(super) fn push_vert(verts: &mut Vec<[f32; 2]>, p: [f64; 2], anchor: [f64; 2]) -> Option<usize> {
    let v = to_world_f32(p, anchor)?;
    let idx = verts.len();
    verts.push(v);
    Some(idx)
}

#[inline]
pub(super) fn push_tri_checked(
    verts: &[[f32; 2]],
    tris: &mut Vec<([usize; 3], u32)>,
    a: usize,
    b: usize,
    c: usize,
    mask: u32,
) -> bool {
    let (pa, pb, pc) = (verts[a], verts[b], verts[c]);
    let area2 = (f64::from(pb[0]) - f64::from(pa[0])) * (f64::from(pc[1]) - f64::from(pa[1]))
        - (f64::from(pb[1]) - f64::from(pa[1])) * (f64::from(pc[0]) - f64::from(pa[0]));
    if area2 <= 0.0 || !area2.is_finite() {
        return false;
    }
    tris.push(([a, b, c], mask));
    true
}

pub(super) fn emit_join_arc(
    center: [f64; 2],
    u_start: [f64; 2],
    sweep: f64,
    hw: f64,
    join: LineJoin,
    m_in: usize,
    first_v: usize,
    last_v: usize,
    anchor: [f64; 2],
    verts: &mut Vec<[f32; 2]>,
    tris: &mut Vec<([usize; 3], u32)>,
    arc_verts: &mut Vec<usize>,
) -> Option<(u32, u32)> {
    let arc_start = arc_verts.len() as u32;
    let mut prev_v = first_v;
    if join == LineJoin::Round && sweep > 1e-4 {
        let steps = arc_steps(hw, sweep);
        if steps > 1 {
            let a0 = u_start[1].atan2(u_start[0]);
            for i in 1..steps {
                let (s, c) = (a0 + sweep * (i as f64) / (steps as f64)).sin_cos();
                let v = to_world_f32(offset_pt(center, [c, s], hw), anchor)?;
                if v == verts[prev_v] || v == verts[last_v] {
                    continue;
                }
                let cur_v = verts.len();
                verts.push(v);
                arc_verts.push(cur_v);
                if !push_tri_checked(verts, tris, m_in, prev_v, cur_v, 0b010) {
                    return None;
                }
                prev_v = cur_v;
            }
        }
    }
    if prev_v != last_v && !push_tri_checked(verts, tris, m_in, prev_v, last_v, 0b010) {
        return None;
    }
    let arc_len = (arc_verts.len() as u32) - arc_start;
    Some((arc_start, arc_len))
}

pub(super) fn emit_cap_arc(
    center: [f64; 2],
    u_start: [f64; 2],
    hw: f64,
    start_v: usize,
    end_v: usize,
    anchor: [f64; 2],
    verts: &mut Vec<[f32; 2]>,
    tris: &mut Vec<([usize; 3], u32)>,
    bnd: &mut Vec<usize>,
) -> bool {
    let steps = arc_steps(hw, PI);
    if steps <= 1 {
        return false;
    }
    let a0 = u_start[1].atan2(u_start[0]);
    let mut prev_v = start_v;
    let mut first_arc = true;
    for i in 1..steps {
        let (s, c) = (a0 + PI * (i as f64) / (steps as f64)).sin_cos();
        let Some(v) = to_world_f32(offset_pt(center, [c, s], hw), anchor) else {
            return false;
        };
        if v == verts[prev_v] || v == verts[end_v] {
            continue;
        }
        let cur_v = verts.len();
        verts.push(v);
        bnd.push(cur_v);
        if prev_v != start_v {
            let mask = if first_arc { 0b011 } else { 0b010 };
            first_arc = false;
            if !push_tri_checked(verts, tris, start_v, prev_v, cur_v, mask) {
                return false;
            }
        }
        prev_v = cur_v;
    }
    if prev_v == start_v {
        return false;
    }
    let mask = if first_arc { 0b011 } else { 0b010 };
    push_tri_checked(verts, tris, start_v, prev_v, end_v, mask)
}

#[cfg(test)]
mod scratch_tests {
    use std::f64::consts::TAU;

    use crate::triangulate::{
        ear_ring_scratch_bytes, triangulate_compound, triangulate_scratch_bytes,
    };
    use crate::{FillRule, clear_stroke_scratch, trim_stroke_scratch};

    use super::stroke_scratch_bytes;
    use super::super::joins::{extract_snapped_boundary_loops, joins_scratch_bytes};

    fn wavy_ring(n: usize, base_r: f64) -> Vec<[f32; 2]> {
        (0..n)
            .map(|i| {
                let a = TAU * (i as f64) / (n as f64);
                let r = base_r + 15.0 * (6.0 * a).sin();
                [(250.0 + r * a.cos()) as f32, (250.0 + r * a.sin()) as f32]
            })
            .collect()
    }

    fn populate_all(tri_count: usize, ring_n: usize) {
        let verts: Vec<[f32; 2]> =
            (0..tri_count * 3).map(|i| [i as f32, (i % 3) as f32]).collect();
        let tris: Vec<([usize; 3], u32)> =
            (0..tri_count).map(|i| ([i * 3, i * 3 + 1, i * 3 + 2], 0b111)).collect();
        let loops = extract_snapped_boundary_loops(&verts, &tris, [0.0, 0.0]);
        assert_eq!(loops.len(), tri_count);

        let outer = wavy_ring(ring_n, 200.0);
        let hole = wavy_ring(ring_n, 100.0);
        let (out_verts, out_tris) = triangulate_compound(&[outer, hole], FillRule::EvenOdd);
        assert!(!out_verts.is_empty() && !out_tris.is_empty());
    }

    #[test]
    fn explicit_stroke_scratch_trim_and_clear_cover_joins_triangulate_and_ear_ring_pools() {
        clear_stroke_scratch();
        assert_eq!(stroke_scratch_bytes(), 0);

        // Above ACTIVE_TRIM_* (1_024) yet within MAX_RETAINED_* (4_096) so the Drop guard retains
        // each pool's allocation until explicit trim/clear runs.
        populate_all(500, 1_100);
        let (j_peak, t_peak, e_peak) =
            (joins_scratch_bytes(), triangulate_scratch_bytes(), ear_ring_scratch_bytes());
        let peak = stroke_scratch_bytes();
        assert!(j_peak > 0 && t_peak > 0 && e_peak > 0);
        assert!(peak >= j_peak + t_peak + e_peak);

        trim_stroke_scratch();
        let (j_trim, t_trim, e_trim) =
            (joins_scratch_bytes(), triangulate_scratch_bytes(), ear_ring_scratch_bytes());
        let trimmed = stroke_scratch_bytes();
        assert!(j_trim < j_peak, "joins scratch must shrink on trim ({j_peak} -> {j_trim})");
        assert!(t_trim < t_peak, "triangulate scratch must shrink on trim ({t_peak} -> {t_trim})");
        assert!(e_trim < e_peak, "ear-ring scratch must shrink on trim ({e_peak} -> {e_trim})");
        assert!(trimmed < peak, "total stroke scratch must shrink on trim ({peak} -> {trimmed})");

        // Re-populate with warm counts (<= 1_024, ring >= BVH_MIN_RING = 32) so all three pools
        // hold retained bytes right before hidden-window clear_stroke_scratch().
        populate_all(40, 40);
        assert!(joins_scratch_bytes() > 0);
        assert!(triangulate_scratch_bytes() > 0);
        assert!(ear_ring_scratch_bytes() > 0);
        assert!(
            stroke_scratch_bytes()
                >= joins_scratch_bytes() + triangulate_scratch_bytes() + ear_ring_scratch_bytes()
        );

        clear_stroke_scratch();
        assert_eq!(joins_scratch_bytes(), 0);
        assert_eq!(triangulate_scratch_bytes(), 0);
        assert_eq!(ear_ring_scratch_bytes(), 0);
        assert_eq!(stroke_scratch_bytes(), 0);
    }
}
