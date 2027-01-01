//! Stroke cap dots, corner joins, circular arc tessellation, and AABB-clustered triangulation for
//! [`expand_stroke`](super::expand_stroke).

use std::cell::{Cell, RefCell, RefMut};
use std::f64::consts::{PI, TAU};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

use crate::LineCap;

use super::contours::ContourPool;
use super::dash::DashScratch;
use super::ribbon::{ACTIVE_TRIM_PTS, MAX_RETAINED_PTS, trim_vec};
use super::{GEOM_EPS, LineJoin};

/// Maximum chord sagitta error (in the caller's coordinate unit) when tessellating round arcs.
const ARC_TOLERANCE: f64 = 0.15;
/// Hard ceiling on polygonal steps for a full 2π round cap or zero-length dot.
const MAX_CIRCLE_STEPS: usize = 64;
const NO_EDGE: u32 = u32::MAX;

/// Flat intrusive LIFO adjacency-list scratch for [`extract_snapped_boundary_loops_into`].
///
/// Kept in a sibling TLS `RefCell` rather than inside `STROKE_SCRATCH` or `CONTOUR_SCRATCH` so
/// callers holding either scratch mutably still hit the pool without fallback allocations.
struct BoundaryLoopScratch {
    head: Vec<u32>,
    edges: Vec<(u32, u32)>,
}

impl BoundaryLoopScratch {
    const fn new() -> Self {
        Self { head: Vec::new(), edges: Vec::new() }
    }

    fn clear(&mut self) {
        self.head.clear();
        self.edges.clear();
    }

    fn init(&mut self, vert_count: usize) {
        assert!(
            u32::try_from(vert_count).is_ok(),
            "boundary vertex count exceeds u32 index capacity"
        );
        self.head.clear();
        self.head.resize(vert_count, NO_EDGE);
        self.edges.clear();
    }

    #[inline]
    fn push_edge(&mut self, from: usize, to: usize) {
        let idx = u32::try_from(self.edges.len())
            .expect("boundary edge count exceeds u32 index capacity");
        assert_ne!(idx, NO_EDGE, "boundary edge count exceeds u32 index capacity");
        let to = u32::try_from(to).expect("boundary vertex index exceeds u32 index capacity");
        self.edges.push((to, self.head[from]));
        self.head[from] = idx;
    }

    #[inline]
    fn pop_edge(&mut self, from: usize) -> Option<usize> {
        let idx = self.head[from];
        if idx == NO_EDGE {
            return None;
        }
        let (to, next) = self.edges[idx as usize];
        self.head[from] = next;
        Some(to as usize)
    }

    fn trim_to(&mut self, max_cap: usize) {
        trim_vec(&mut self.head, max_cap);
        trim_vec(&mut self.edges, max_cap);
    }

    fn clear_all(&mut self) {
        *self = Self::new();
    }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.head.capacity() * size_of::<u32>()
            + self.edges.capacity() * size_of::<(u32, u32)>()
    }
}

rune_core::tls::thread_local! {
    static JOINS_SCRATCH: RefCell<BoundaryLoopScratch> =
        const { RefCell::new(BoundaryLoopScratch::new()) };
    static JOINS_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn clear_joins_scratch() {
    JOINS_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                scratch.clear_all();
            }
        })
        .ok();
}

pub(super) fn trim_joins_scratch_active() {
    JOINS_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                scratch.trim_to(ACTIVE_TRIM_PTS);
            }
        })
        .ok();
}

#[cfg(test)]
pub(super) fn joins_scratch_bytes() -> usize {
    JOINS_SCRATCH
        .try_with(|cell| cell.try_borrow().map_or(0, |s| s.heap_bytes()))
        .unwrap_or(0)
}

fn with_joins_scratch<R>(f: impl FnOnce(&mut BoundaryLoopScratch) -> R) -> R {
    struct ScratchGuard<'a>(RefMut<'a, BoundaryLoopScratch>);
    impl Drop for ScratchGuard<'_> {
        fn drop(&mut self) {
            self.0.trim_to(MAX_RETAINED_PTS);
        }
    }
    if !JOINS_HOOKS_REGISTERED.try_with(|c| c.replace(true)).unwrap_or(true) {
        register_thread_rest_hook(clear_joins_scratch);
        register_thread_trim_hook(trim_joins_scratch_active);
    }
    let mut f = Some(f);
    if let Ok(res) = JOINS_SCRATCH.try_with(|cell| {
        let run = f.take().expect("joins scratch closure consumed once");
        match cell.try_borrow_mut() {
            Ok(guard) => {
                let mut scoped = ScratchGuard(guard);
                scoped.0.clear();
                run(&mut scoped.0)
            }
            Err(_) => run(&mut BoundaryLoopScratch::new()),
        }
    }) {
        return res;
    }
    f.expect("joins scratch closure consumed once")(&mut BoundaryLoopScratch::new())
}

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

/// Appends the contour of a zero-length subpath or dash dot into `out` according to `cap`.
pub(super) fn expand_dot_into(
    center: [f64; 2],
    dir: [f64; 2],
    hw: f64,
    cap: LineCap,
    out: &mut ContourPool<[f64; 2]>,
) {
    match cap {
        LineCap::Butt => {}
        LineCap::Square => {
            let len = dir[0].hypot(dir[1]);
            let d = if len > GEOM_EPS { [dir[0] / len, dir[1] / len] } else { [1.0, 0.0] };
            let n = [-d[1], d[0]];
            out.push_ring().extend_from_slice(&[
                offset_pt(center, [-d[0] - n[0], -d[1] - n[1]], hw),
                offset_pt(center, [d[0] - n[0], d[1] - n[1]], hw),
                offset_pt(center, [d[0] + n[0], d[1] + n[1]], hw),
                offset_pt(center, [-d[0] + n[0], -d[1] + n[1]], hw),
            ]);
        }
        LineCap::Round => {
            let steps = arc_steps(hw, TAU).max(8);
            let ring = out.push_ring();
            ring.reserve(steps);
            for i in 0..steps {
                let (s, c) = (TAU * (i as f64) / (steps as f64)).sin_cos();
                ring.push(offset_pt(center, [c, s], hw));
            }
        }
    }
}

/// Exact analytical `(pos_local, in_unit_dir, out_unit_dir)` corner tangents active only during
/// `expand_stroke_contours_with_tangents` (zero overhead on normal strokes).
type CornerTangent = ([f64; 2], [f64; 2], [f64; 2]);

rune_core::tls::thread_local! {
    static HAS_CORNER_TANGENTS: Cell<bool> = const { Cell::new(false) };
    static CORNER_TANGENTS: RefCell<Vec<CornerTangent>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn with_corner_tangents<R>(
    tangents: &[([f32; 2], [f32; 2], [f32; 2])],
    anchor: [f64; 2],
    f: impl FnOnce() -> R,
) -> R {
    if tangents.is_empty() {
        return f();
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            HAS_CORNER_TANGENTS.with(|c| c.set(false));
            CORNER_TANGENTS.with(|c| {
                if let Ok(mut v) = c.try_borrow_mut() {
                    *v = Vec::new();
                }
            });
        }
    }
    let norm = |v: [f32; 2]| -> Option<[f64; 2]> {
        let (x, y) = (f64::from(v[0]), f64::from(v[1]));
        let l = x.hypot(y);
        (l.is_finite() && l > 1e-12).then_some([x / l, y / l])
    };
    let mut list = Vec::with_capacity(tangents.len());
    for &(p, iv, ov) in tangents {
        if let (Some(di), Some(do_)) = (norm(iv), norm(ov)) {
            list.push(([f64::from(p[0]) - anchor[0], f64::from(p[1]) - anchor[1]], di, do_));
        }
    }
    if list.is_empty() {
        return f();
    }
    CORNER_TANGENTS.with(|c| {
        if let Ok(mut v) = c.try_borrow_mut() {
            *v = list;
        }
    });
    HAS_CORNER_TANGENTS.with(|c| c.set(true));
    let _guard = Guard;
    f()
}

fn lookup_corner_tangent(p: [f64; 2]) -> Option<([f64; 2], [f64; 2])> {
    if !HAS_CORNER_TANGENTS.with(Cell::get) {
        return None;
    }
    CORNER_TANGENTS.with(|c| {
        let v = c.try_borrow().ok()?;
        v.iter()
            .find(|(cp, _, _)| {
                let (dx, dy) = (cp[0] - p[0], cp[1] - p[1]);
                dx * dx + dy * dy <= 1e-4
            })
            .map(|&(_, di, do_)| (di, do_))
    })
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
        if let Some((di, do_)) = lookup_corner_tangent(p) {
            let t_denom = 1.0 + di[0] * do_[0] + di[1] * do_[1];
            if t_denom > 1e-12 && t_denom * miter_limit * miter_limit >= 2.0 {
                let side = if di[0] * do_[1] - di[1] * do_[0] >= 0.0 { 1.0 } else { -1.0 };
                let n_in = [side * di[1], -side * di[0]];
                let n_out = [side * do_[1], -side * do_[0]];
                out.push(offset_pt(p, o1, hw));
                let _ = try_push_miter(out, p, n_in, n_out, t_denom, hw);
                out.push(offset_pt(p, o2, hw));
                return;
            }
            // Exact analytical handle angle exceeds miter_limit: fall through to bevel.
        } else {
            let denom = 1.0 + dot;
            if denom > 1e-12 && denom * miter_limit * miter_limit >= 2.0 && try_push_miter(out, p, o1, o2, denom, hw) {
                return;
            }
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
pub(super) fn arc_steps(r: f64, sweep: f64) -> usize {
    if !r.is_finite() || r <= 0.0 || !sweep.is_finite() || sweep <= 1e-4 {
        return 1;
    }
    let min_steps = (sweep / (PI * 0.25)).ceil().max(1.0) as usize;
    let max_steps = ((sweep / TAU) * (MAX_CIRCLE_STEPS as f64)).ceil().max(1.0) as usize;
    let dtheta = 2.0 * (1.0 - ARC_TOLERANCE / r).clamp(-1.0, 1.0).acos();
    let tol_steps = if dtheta > 1e-4 { (sweep / dtheta).ceil() as usize } else { max_steps };
    tol_steps.clamp(min_steps, max_steps.max(min_steps).min(MAX_CIRCLE_STEPS))
}

/// Returns the `f32` unit-in-the-last-place (ULP) spacing at `max_abs`, used to pad dash
/// clustering so pieces separated by less than `2 * coord_ulp` union together before snapped-world
/// triangulation.
#[inline]
pub(super) fn f32_ulp_at(max_abs: f64) -> f64 {
    if !max_abs.is_finite() || max_abs <= 0.0 {
        return 0.0;
    }
    let m = (max_abs as f32).abs();
    if !m.is_finite() {
        return f64::INFINITY;
    }
    let next = m.next_up();
    if next.is_finite() { f64::from(next) - f64::from(m) } else { f64::INFINITY }
}

/// Collapses strictly collinear forward interior vertices in-place while preserving open
/// endpoints, genuine corners, and 180° reversals.
///
/// An interior vertex `b` between `a` and `c` is dropped only when `u0 = unit(b - a)` and
/// `u1 = unit(c - b)` satisfy `|cross(u0, u1)| <= GEOM_EPS`, `dot(u0, u1) > 0.0`, and `b`'s
/// perpendicular distance from the merged segment `a -> c` is `<= 1e-6` px.
pub(super) fn collapse_collinear_vertices(clean: &mut Vec<[f64; 2]>, closed: bool) {
    if clean.len() < 3 {
        return;
    }
    let mut write = 0usize;
    for read in 0..clean.len() {
        let c = clean[read];
        if write >= 2 && is_collinear_forward_interior(clean[write - 2], clean[write - 1], c) {
            clean[write - 1] = c;
            continue;
        }
        clean[write] = c;
        write += 1;
    }
    clean.truncate(write);

    if closed {
        // Advance a head index instead of `remove(0)`, which shifts the whole tail per drop.
        let mut head = 0usize;
        while clean.len() - head >= 3 {
            let n = clean.len();
            if is_collinear_forward_interior(clean[n - 2], clean[n - 1], clean[head]) {
                clean.pop();
            } else if is_collinear_forward_interior(clean[n - 1], clean[head], clean[head + 1]) {
                head += 1;
            } else {
                break;
            }
        }
        if head > 0 {
            clean.drain(..head);
        }
    }
}

#[inline]
fn is_collinear_forward_interior(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    let d0 = [b[0] - a[0], b[1] - a[1]];
    let d1 = [c[0] - b[0], c[1] - b[1]];
    let l0 = d0[0].hypot(d0[1]);
    let l1 = d1[0].hypot(d1[1]);
    if l0 <= GEOM_EPS || l1 <= GEOM_EPS {
        return false;
    }
    let u0 = [d0[0] / l0, d0[1] / l0];
    let u1 = [d1[0] / l1, d1[1] / l1];
    let cross = (u0[0] * u1[1] - u0[1] * u1[0]).abs();
    let dot = u0[0] * u1[0] + u0[1] * u1[1];
    if cross > GEOM_EPS || dot <= 0.0 {
        return false;
    }
    let ac = [c[0] - a[0], c[1] - a[1]];
    let ac_len = ac[0].hypot(ac[1]);
    if ac_len <= GEOM_EPS {
        return false;
    }
    let perp = ((b[0] - a[0]) * ac[1] - (b[1] - a[1]) * ac[0]).abs() / ac_len;
    perp <= 1e-6
}

/// Traces closed oriented boundary loops from `tris`'s AA-flagged outer/hole edges into `out`
/// using quantized world vertices recentered around `snap_anchor`, reusing `out`'s inner buffers.
pub(super) fn extract_snapped_boundary_loops_into(
    world_verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    snap_anchor: [f64; 2],
    out: &mut ContourPool<[f32; 2]>,
) {
    out.clear();
    if tris.is_empty() {
        return;
    }
    with_joins_scratch(|scratch| {
        scratch.init(world_verts.len());
        for &([a, b, c], mask) in tris {
            if (mask & 0b001) != 0 {
                scratch.push_edge(a, b);
            }
            if (mask & 0b010) != 0 {
                scratch.push_edge(b, c);
            }
            if (mask & 0b100) != 0 {
                scratch.push_edge(c, a);
            }
        }
        let edge_count = scratch.edges.len();
        if edge_count < 3 {
            return;
        }
        let push_pt = |ring: &mut Vec<[f32; 2]>, idx: usize| {
            let p = world_verts[idx];
            let pt = [
                (f64::from(p[0]) - snap_anchor[0]) as f32,
                (f64::from(p[1]) - snap_anchor[1]) as f32,
            ];
            if pt[0].is_finite() && pt[1].is_finite() {
                ring.push(pt);
            }
        };
        let mut step_guard = edge_count;
        for start in 0..world_verts.len() {
            while let Some(mut cur) = scratch.pop_edge(start) {
                let ring = out.push_ring();
                let mut prev = start;
                push_pt(ring, prev);
                while cur != start && step_guard > 0 {
                    step_guard -= 1;
                    push_pt(ring, cur);
                    prev = cur;
                    let Some(next) = scratch.pop_edge(prev) else {
                        break;
                    };
                    cur = next;
                }
                if cur != start || ring.len() < 3 {
                    out.pop_ring();
                }
            }
        }
    });
}

#[cfg(test)]
/// Owned-vector wrapper retained for `ribbon::scratch_tests`.
pub(super) fn extract_snapped_boundary_loops(
    world_verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    snap_anchor: [f64; 2],
) -> Vec<Vec<[f32; 2]>> {
    let mut out = ContourPool::new();
    extract_snapped_boundary_loops_into(world_verts, tris, snap_anchor, &mut out);
    out.into_vecs()
}

/// Clusters piece indices whose conservative AABBs overlap (within `extra_pad`, including
/// `2.0 * coord_ulp` for world-space `f32` vertex rounding) via X-sweep + union-find into CSR
/// ranges (`dash.group_ranges` slicing `dash.group_members`), reusing TLS scratch with zero
/// per-group `Vec` allocations so disjoint dash pieces expand directly while touching or
/// potentially post-snap-overlapping dashes union together under `FillRule::NonZero`.
pub(super) fn cluster_aabbs_into(dash: &mut DashScratch, extra_pad: f64) {
    let boxes = &dash.boxes;
    let count = boxes.len();
    dash.parent.clear();
    dash.parent.extend(0..count);
    dash.order.clear();
    dash.order.extend(0..count);
    // Unique indices break equal-`min_x` ties deterministically.
    rune_core::sort::small_sort_unstable_by(&mut dash.order, |&a, &b| {
        boxes[a][0].total_cmp(&boxes[b][0]).then(a.cmp(&b)).is_lt()
    });
    let pad_of = |b: [f64; 4]| (b[2] - b[0]).max(b[3] - b[1]).max(1.0) * 1e-5 + extra_pad;
    let max_pad = boxes.iter().fold(extra_pad, |acc, &b| acc.max(pad_of(b)));

    for idx_a in 0..count {
        let i = dash.order[idx_a];
        let bi = boxes[i];
        let pad_i = pad_of(bi);
        for &j in &dash.order[idx_a + 1..] {
            let bj = boxes[j];
            if bj[0] > bi[2] + max_pad {
                break;
            }
            let pad = pad_i.max(pad_of(bj));
            if bj[0] <= bi[2] + pad && bj[1] <= bi[3] + pad && bi[1] <= bj[3] + pad {
                uf_union(&mut dash.parent, i, j);
            }
        }
    }

    dash.group_counts.clear();
    dash.group_counts.resize(count, 0);
    for i in 0..count {
        let root = uf_find(&mut dash.parent, i);
        dash.parent[i] = root;
        dash.group_counts[root] += 1;
    }

    dash.group_ranges.clear();
    let mut offset = 0u32;
    for c in &mut dash.group_counts {
        let len = *c;
        *c = offset;
        if len > 0 {
            dash.group_ranges.push((offset, len));
            offset += len;
        }
    }

    dash.group_members.clear();
    dash.group_members.resize(count, 0);
    for i in 0..count {
        let root = dash.parent[i];
        let pos = dash.group_counts[root] as usize;
        dash.group_members[pos] = i;
        dash.group_counts[root] += 1;
    }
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
