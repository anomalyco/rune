//! Polygon triangulation for simple and compound [`Shape`](super::Shape) fills.
//!
//! Simple polygons are ear-clipped directly. Compound paths (multiple subpaths, holes, islands,
//! and self-intersecting or overlapping contours) are classified under [`FillRule`], resolved via
//! planar arrangement when edges cross or touch, stitched with mutually-visible Eberly bridges,
//! and ear-clipped with only true contour edges marked in the 3-bit antialiasing mask.

mod bvh;
mod fallback;
mod inverse;
mod ring;

use std::cell::{Cell, RefCell, RefMut};
use std::ops::Range;

use rune_core::fx::{FxBuildHasher, FxHashSet};
use rune_core::rest_hooks::{hash_usable_cap, register_thread_rest_hook, register_thread_trim_hook};

use super::FillRule;
use super::planar::{
    FlatLoops, cross2, extract_boundary_loops_into, has_intersections_or_touches, is_filled,
    loop_area2, scale_eps, signed_area2, winding_number, winding_number_indexed,
};
pub(crate) use bvh::{clear_ear_ring_scratch, trim_ear_ring_scratch_active};
#[cfg(test)]
pub(crate) use bvh::ear_ring_scratch_bytes;
use ring::{HoleKey, insert_loop_edges, stitch_holes};

const MAX_FAST_COORD: f32 = 1e14;
const X_INDEX_MIN_N: usize = 20;
const STACK_CAP: usize = 256;
const REMOVED: u32 = u32::MAX;
const NO_HOLE: u32 = u32::MAX;
const MAX_RETAINED_CAP: usize = 4_096;
const ACTIVE_TRIM_CAP: usize = 1_024;

#[inline]
fn trim_vec<T>(v: &mut Vec<T>, max_cap: usize) {
    v.clear();
    if v.capacity() > max_cap {
        *v = Vec::new();
    }
}

#[inline]
fn trim_set<T>(s: &mut FxHashSet<T>, max_cap: usize) {
    s.clear();
    if s.capacity() > hash_usable_cap(max_cap) {
        *s = FxHashSet::with_hasher(FxBuildHasher);
    }
}

/// Flat CSR contour buffer storing concatenated `f64` points and one `Range<usize>` per contour.
struct FlatContours {
    pts: Vec<[f64; 2]>,
    ranges: Vec<Range<usize>>,
}

impl FlatContours {
    const fn new() -> Self {
        Self { pts: Vec::new(), ranges: Vec::new() }
    }

    fn clear(&mut self) {
        self.pts.clear();
        self.ranges.clear();
    }

    #[inline]
    fn len(&self) -> usize {
        self.ranges.len()
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    #[inline]
    fn get(&self, idx: usize) -> &[[f64; 2]] {
        &self.pts[self.ranges[idx].clone()]
    }
}

/// Pooled flat scratch for contour sanitization, disjoint classification, and CSR boundary loops.
/// Stored inside [`TriangulateScratch`] so it shares the existing TLS slot, re-entrancy fallback,
/// rest/trim hooks, and stroke scratch cleanup.
struct CompoundScratch {
    clean: FlatContours,
    loops: FlatLoops,
    areas: Vec<f64>,
    aabbs: Vec<[f64; 4]>,
}

impl CompoundScratch {
    const fn new() -> Self {
        Self {
            clean: FlatContours::new(),
            loops: FlatLoops::new(),
            areas: Vec::new(),
            aabbs: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.clean.clear();
        self.loops.clear();
        self.areas.clear();
        self.aabbs.clear();
    }

    fn trim_to(&mut self, max_cap: usize) {
        trim_vec(&mut self.clean.pts, max_cap);
        trim_vec(&mut self.clean.ranges, max_cap);
        trim_vec(&mut self.loops.vertices, max_cap);
        trim_vec(&mut self.loops.indices, max_cap);
        trim_vec(&mut self.loops.outer_ranges, max_cap);
        trim_vec(&mut self.loops.hole_ranges, max_cap);
        trim_vec(&mut self.areas, max_cap);
        trim_vec(&mut self.aabbs, max_cap);
    }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.clean.pts.capacity() * size_of::<[f64; 2]>()
            + self.clean.ranges.capacity() * size_of::<Range<usize>>()
            + self.loops.vertices.capacity() * size_of::<[f64; 2]>()
            + self.loops.indices.capacity() * size_of::<usize>()
            + (self.loops.outer_ranges.capacity() + self.loops.hole_ranges.capacity())
                * size_of::<Range<usize>>()
            + self.areas.capacity() * size_of::<f64>()
            + self.aabbs.capacity() * size_of::<[f64; 4]>()
    }
}

/// Reused scratch for compound contour sanitization, CSR boundary loops, hole-to-outer assignment,
/// hole stitching, working rings, and per-outer boundary-edge masks in [`triangulate_compound`].
/// Kept in its own TLS `RefCell` disjoint from `PLANAR_SCRATCH` and `EAR_RING_SCRATCH` so nested
/// calls never trigger fallback allocations.
struct TriangulateScratch {
    compound: CompoundScratch,
    outer_meta: Vec<(f64, [f64; 4])>,
    hole_head: Vec<u32>,
    hole_tail: Vec<u32>,
    hole_next: Vec<u32>,
    hole_indices: Vec<u32>,
    hole_keyed: Vec<HoleKey>,
    ring: Vec<usize>,
    boundary_edges: FxHashSet<(usize, usize)>,
}

impl TriangulateScratch {
    const fn new() -> Self {
        Self {
            compound: CompoundScratch::new(),
            outer_meta: Vec::new(),
            hole_head: Vec::new(),
            hole_tail: Vec::new(),
            hole_next: Vec::new(),
            hole_indices: Vec::new(),
            hole_keyed: Vec::new(),
            ring: Vec::new(),
            boundary_edges: FxHashSet::with_hasher(FxBuildHasher),
        }
    }

    fn clear(&mut self) {
        self.compound.clear();
        self.outer_meta.clear();
        self.hole_head.clear();
        self.hole_tail.clear();
        self.hole_next.clear();
        self.hole_indices.clear();
        self.hole_keyed.clear();
        self.ring.clear();
        self.boundary_edges.clear();
    }

    fn trim_to(&mut self, max_cap: usize) {
        self.compound.trim_to(max_cap);
        trim_vec(&mut self.outer_meta, max_cap);
        trim_vec(&mut self.hole_head, max_cap);
        trim_vec(&mut self.hole_tail, max_cap);
        trim_vec(&mut self.hole_next, max_cap);
        trim_vec(&mut self.hole_indices, max_cap);
        trim_vec(&mut self.hole_keyed, max_cap);
        trim_vec(&mut self.ring, max_cap);
        trim_set(&mut self.boundary_edges, max_cap);
    }

    fn clear_all(&mut self) {
        *self = Self::new();
    }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.compound.heap_bytes()
            + self.outer_meta.capacity() * size_of::<(f64, [f64; 4])>()
            + (self.hole_head.capacity()
                + self.hole_tail.capacity()
                + self.hole_next.capacity()
                + self.hole_indices.capacity())
                * size_of::<u32>()
            + self.hole_keyed.capacity() * size_of::<HoleKey>()
            + self.ring.capacity() * size_of::<usize>()
            + self.boundary_edges.capacity() * (size_of::<(usize, usize)>() + 1)
    }
}

rune_core::tls::thread_local! {
    static TRIANGULATE_SCRATCH: RefCell<TriangulateScratch> =
        const { RefCell::new(TriangulateScratch::new()) };
    static TRIANGULATE_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn clear_triangulate_scratch() {
    TRIANGULATE_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                scratch.clear_all();
            }
        })
        .ok();
}

pub(crate) fn trim_triangulate_scratch_active() {
    TRIANGULATE_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                scratch.trim_to(ACTIVE_TRIM_CAP);
            }
        })
        .ok();
}

#[cfg(test)]
pub(crate) fn triangulate_scratch_bytes() -> usize {
    TRIANGULATE_SCRATCH
        .try_with(|cell| cell.try_borrow().map_or(0, |s| s.heap_bytes()))
        .unwrap_or(0)
}

fn with_triangulate_scratch<R>(f: impl FnOnce(&mut TriangulateScratch) -> R) -> R {
    struct ScratchGuard<'a>(RefMut<'a, TriangulateScratch>);
    impl Drop for ScratchGuard<'_> {
        fn drop(&mut self) {
            self.0.trim_to(MAX_RETAINED_CAP);
        }
    }
    if !TRIANGULATE_HOOKS_REGISTERED.try_with(|c| c.replace(true)).unwrap_or(true) {
        register_thread_rest_hook(clear_triangulate_scratch);
        register_thread_trim_hook(trim_triangulate_scratch_active);
    }
    let mut f = Some(f);
    if let Ok(res) = TRIANGULATE_SCRATCH.try_with(|cell| {
        let run = f.take().expect("triangulate scratch closure consumed once");
        match cell.try_borrow_mut() {
            Ok(guard) => {
                let mut scoped = ScratchGuard(guard);
                scoped.0.clear();
                run(&mut scoped.0)
            }
            Err(_) => run(&mut TriangulateScratch::new()),
        }
    }) {
        return res;
    }
    f.expect("triangulate scratch closure consumed once")(&mut TriangulateScratch::new())
}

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
        rune_core::sort::small_sort_unstable_by(x_sorted, |a, b| a.0.total_cmp(&b.0).is_lt());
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
pub fn triangulate_compound(contours: &[Vec<[f32; 2]>], rule: FillRule) -> Triangles {
    triangulate_compound_impl(contours, rule.non_inverse(), None)
}

/// Like [`triangulate_compound`], bounding inverse fill rules (`InverseNonZero`, `InverseEvenOdd`)
/// to a rectangle strictly enclosing `bounds = [x0, y0, x1, y1]` and all contours (callers clip
/// the emitted triangles to `bounds`).
#[doc(hidden)]
pub fn triangulate_compound_in_bounds(
    contours: &[Vec<[f32; 2]>],
    rule: FillRule,
    bounds: [f32; 4],
) -> Triangles {
    let inv = rule.is_inverse().then_some(bounds);
    triangulate_compound_impl(contours, rule.non_inverse(), inv)
}

fn triangulate_compound_impl(
    contours: &[Vec<[f32; 2]>],
    rule: FillRule,
    inverse_bounds: Option<[f32; 4]>,
) -> Triangles {
    if contours.is_empty() {
        return inverse_bounds.map_or_else(|| (Vec::new(), Vec::new()), inverse::rect_triangles);
    }
    with_triangulate_scratch(|scratch| {
        let TriangulateScratch {
            compound,
            outer_meta,
            hole_head,
            hole_tail,
            hole_next,
            hole_indices,
            hole_keyed,
            ring,
            boundary_edges,
        } = scratch;
        sanitize_contours(contours, &mut compound.clean);
        if compound.clean.is_empty() {
            return inverse_bounds.map_or_else(|| (Vec::new(), Vec::new()), inverse::rect_triangles);
        }
        let eps = scale_eps(&compound.clean.pts);
        let eps2 = eps * eps;
        if !has_intersections_or_touches(&compound.clean.pts, &compound.clean.ranges, eps) {
            // Fast path: single simple contour with no self-intersections.
            if inverse_bounds.is_none() && compound.clean.len() == 1 {
                let c = compound.clean.get(0);
                if signed_area2(c).abs() <= eps2 {
                    return (Vec::new(), Vec::new());
                }
                let pts: Vec<[f32; 2]> = c.iter().map(|&[x, y]| [x as f32, y as f32]).collect();
                let tris = triangulate(&pts);
                return (pts, tris);
            }
            classify_disjoint_contours(compound, rule, eps2);
        } else {
            extract_boundary_loops_into(
                &compound.clean.pts,
                &compound.clean.ranges,
                rule,
                eps,
                &mut compound.loops,
            );
        }
        if let Some(bounds) = inverse_bounds
            && !inverse::invert_loops_in_bounds(&mut compound.loops, bounds)
        {
            return (Vec::new(), Vec::new());
        }

        let loops = &compound.loops;
        if loops.outer_ranges.is_empty() {
            return (Vec::new(), Vec::new());
        }

        let has_any_holes = !loops.hole_ranges.is_empty();
        if has_any_holes {
            assert!(
                u32::try_from(loops.hole_ranges.len()).is_ok(),
                "hole count exceeds u32 index capacity"
            );
            // Attach each hole to its immediate enclosing outer loop (smallest positive area)
            // using a FIFO intrusive list so tie-break order matches `loops.hole_ranges`.
            outer_meta.extend(loops.outer_ranges.iter().map(|r| {
                let o = &loops.indices[r.clone()];
                (loop_area2(&loops.vertices, o), loop_bbox(&loops.vertices, o))
            }));
            hole_head.resize(loops.outer_ranges.len(), NO_HOLE);
            hole_tail.resize(loops.outer_ranges.len(), NO_HOLE);
            hole_next.resize(loops.hole_ranges.len(), NO_HOLE);

            for (hi, hr) in loops.hole_ranges.iter().enumerate() {
                let hole = &loops.indices[hr.clone()];
                if hole.len() < 3 {
                    continue;
                }
                let (a, b) = (loops.vertices[hole[0]], loops.vertices[hole[1]]);
                let mid = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
                let mut parent: Option<(usize, f64)> = None;
                for (oi, or) in loops.outer_ranges.iter().enumerate() {
                    let (area, bb) = outer_meta[oi];
                    if mid[0] < bb[0] - eps
                        || mid[0] > bb[2] + eps
                        || mid[1] < bb[1] - eps
                        || mid[1] > bb[3] + eps
                    {
                        continue;
                    }
                    if winding_number_indexed(&loops.vertices, &loops.indices[or.clone()], mid) != 0
                        && parent.is_none_or(|(_, best)| area < best)
                    {
                        parent = Some((oi, area));
                    }
                }
                if let Some((oi, _)) = parent {
                    let hi_u32 = hi as u32;
                    let tail = hole_tail[oi];
                    if tail == NO_HOLE {
                        hole_head[oi] = hi_u32;
                    } else {
                        hole_next[tail as usize] = hi_u32;
                    }
                    hole_tail[oi] = hi_u32;
                }
            }
        }

        let mut triangles = Vec::new();
        for (oi, or) in loops.outer_ranges.iter().enumerate() {
            let outer = &loops.indices[or.clone()];
            boundary_edges.clear();
            insert_loop_edges(boundary_edges, outer);
            hole_indices.clear();
            let mut hole_extra = 0usize;
            if has_any_holes {
                let mut cur = hole_head[oi];
                while cur != NO_HOLE {
                    let hole = &loops.indices[loops.hole_ranges[cur as usize].clone()];
                    insert_loop_edges(boundary_edges, hole);
                    hole_indices.push(cur);
                    hole_extra = hole_extra.saturating_add(hole.len()).saturating_add(2);
                    cur = hole_next[cur as usize];
                }
            }
            let has_holes = !hole_indices.is_empty();
            ring.clear();
            ring.reserve(outer.len().saturating_add(hole_extra));
            ring.extend_from_slice(outer);
            if has_holes {
                stitch_holes(loops, ring, hole_indices, hole_keyed, eps);
            }
            ring::ear_clip_ring(
                &loops.vertices,
                ring,
                boundary_edges,
                has_holes,
                eps,
                &mut triangles,
            );
        }

        let verts: Vec<[f32; 2]> =
            loops.vertices.iter().map(|&[x, y]| [x as f32, y as f32]).collect();
        (verts, triangles)
    })
}

/// Removes non-finite contours, consecutive duplicates, closing duplicates, and geometrically
/// degenerate (collinear or collapsed) contours into `out` while keeping self-intersecting
/// zero-net-area contours such as bowties and figure-eights for planar splitting.
fn sanitize_contours(contours: &[Vec<[f32; 2]>], out: &mut FlatContours) {
    out.clear();
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    let (mut valid_count, mut total_pts) = (0usize, 0usize);
    for c in contours {
        if c.len() >= 3 && c.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
            valid_count += 1;
            total_pts = total_pts.saturating_add(c.len());
            for &[x, y] in c {
                let (x, y) = (f64::from(x), f64::from(y));
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    if valid_count == 0 {
        return;
    }
    let eps = (x1 - x0).max(y1 - y0).max(1.0) * 1e-6;
    let eps2 = eps * eps;
    out.pts.reserve(total_pts);
    out.ranges.reserve(valid_count);
    let all_valid = valid_count == contours.len();
    for c in contours {
        if !all_valid && (c.len() < 3 || c.iter().any(|p| !p[0].is_finite() || !p[1].is_finite())) {
            continue;
        }
        let start = out.pts.len();
        for &[x, y] in c {
            let p = [f64::from(x), f64::from(y)];
            // Each point is compared with the last one kept. All inputs are finite `f32` widened
            // to `f64`, so `dist2` and `eps2` are always finite (`>` matches `!(<=)`).
            if out.pts[start..].last().is_none_or(|&prev| dist2(prev, p) > eps2) {
                out.pts.push(p);
            }
        }
        while out.pts.len() - start >= 2 && dist2(out.pts[start], *out.pts.last().unwrap()) <= eps2
        {
            out.pts.pop();
        }
        if out.pts.len() - start >= 3 && !is_collinear(&out.pts[start..], eps) {
            out.ranges.push(start..out.pts.len());
        } else {
            out.pts.truncate(start);
        }
    }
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

/// Classifies non-intersecting contours into positive-area outers and negative-area holes in
/// `compound.loops` under `rule`, dropping contours with filled (or unfilled) regions on both sides.
fn classify_disjoint_contours(compound: &mut CompoundScratch, rule: FillRule, eps2: f64) {
    let CompoundScratch { clean, loops, areas, aabbs } = compound;
    loops.clear();
    areas.clear();
    aabbs.clear();
    let count = clean.ranges.len();
    areas.reserve(count);
    aabbs.reserve(count);
    for range in &clean.ranges {
        let c = &clean.pts[range.clone()];
        areas.push(signed_area2(c));
        aabbs.push(contour_bbox(c));
    }
    for (i, ri) in clean.ranges.iter().enumerate() {
        if areas[i].abs() <= eps2 {
            continue;
        }
        let c = &clean.pts[ri.clone()];
        let probe = c[0];
        let mut w_out = 0i32;
        for (j, rj) in clean.ranges.iter().enumerate() {
            if j == i {
                continue;
            }
            let bb = aabbs[j];
            // Strict `<` / `>` keeps exact boundary points (`== min`/`max`) and any `NaN` on the
            // exact `winding_number` path.
            if probe[0] < bb[0] || probe[0] > bb[2] || probe[1] < bb[1] || probe[1] > bb[3] {
                continue;
            }
            w_out += winding_number(&clean.pts[rj.clone()], probe);
        }
        let sign = if areas[i] > 0.0 { 1 } else { -1 };
        let f_out = is_filled(w_out, rule);
        let f_in = is_filled(w_out + sign, rule);
        if f_out == f_in {
            continue;
        }
        let base = loops.vertices.len();
        loops.vertices.extend_from_slice(c);
        let lo = loops.indices.len();
        loops.indices.extend(base..base + c.len());
        // An outer boundary (`f_in`) gets positive signed area (interior on the left), a hole
        // negative signed area (filled exterior on the left).
        if (areas[i] > 0.0) != f_in {
            loops.indices[lo..].reverse();
        }
        let dst = if f_in { &mut loops.outer_ranges } else { &mut loops.hole_ranges };
        dst.push(lo..loops.indices.len());
    }
}

fn contour_bbox(pts: &[[f64; 2]]) -> [f64; 4] {
    let mut bb = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for &p in pts {
        bb[0] = bb[0].min(p[0]);
        bb[1] = bb[1].min(p[1]);
        bb[2] = bb[2].max(p[0]);
        bb[3] = bb[3].max(p[1]);
    }
    bb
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
/// Owned-`Vec` shim for existing unit tests in `triangulate_tests.rs`.
fn ear_clip_ring(
    verts: &[[f64; 2]],
    mut ring: Vec<usize>,
    boundary_edges: &mut FxHashSet<(usize, usize)>,
    has_bridges: bool,
    eps: f64,
    out: &mut Vec<([usize; 3], u32)>,
) {
    ring::ear_clip_ring(verts, &mut ring, boundary_edges, has_bridges, eps, out);
}

#[cfg(test)]
#[path = "triangulate_tests.rs"]
mod tests;
