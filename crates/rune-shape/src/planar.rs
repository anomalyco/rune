//! Planar arrangement for self-intersecting and overlapping compound shape contours.
//!
//! Splits intersecting segments at every crossing or collinear overlap, merges coincident vertices
//! and cancelling opposite edges, evaluates exact left/right winding numbers without epsilon
//! perturbation, and extracts non-crossing outer (positive area) and hole (negative area) boundary
//! loops whose left side is filled under the requested [`FillRule`].

use std::cell::{Cell, RefCell, RefMut};
use std::ops::Range;

use rune_core::fx::{FxBuildHasher, FxHashMap};
use rune_core::rest_hooks::{hash_usable_cap, register_thread_rest_hook, register_thread_trim_hook};

use super::FillRule;

const MAX_RETAINED_CAP: usize = 4_096;
const ACTIVE_TRIM_CAP: usize = 1_024;

/// Result of extracting filled boundary loops from one or more contours in flat CSR storage.
pub(super) struct FlatLoops {
    pub(super) vertices: Vec<[f64; 2]>,
    /// Concatenated vertex indices referenced by `outer_ranges` and `hole_ranges`.
    pub(super) indices: Vec<usize>,
    /// Outer boundary loop ranges into `indices` (positive signed area; interior on the left).
    pub(super) outer_ranges: Vec<Range<usize>>,
    /// Hole boundary loop ranges into `indices` (negative signed area; filled exterior on the left).
    pub(super) hole_ranges: Vec<Range<usize>>,
}
impl FlatLoops {
    pub(super) const fn new() -> Self {
        Self { vertices: Vec::new(), indices: Vec::new(), outer_ranges: Vec::new(), hole_ranges: Vec::new() }
    }
    pub(super) fn clear(&mut self) {
        self.vertices.clear(); self.indices.clear(); self.outer_ranges.clear(); self.hole_ranges.clear();
    }
}

/// Signed 2D cross product `(b - a) × (c - a)`.
#[inline]
pub(super) fn cross2(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

/// Twice the signed area of a closed polygon (positive when interior lies on the left of edges).
pub(super) fn signed_area2(pts: &[[f64; 2]]) -> f64 {
    let n = pts.len();
    if n < 3 {
        return 0.0;
    }
    (0..n)
        .map(|i| {
            let (a, b) = (pts[i], pts[(i + 1) % n]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum()
}

/// Twice the signed area of an indexed closed loop.
pub(super) fn loop_area2(verts: &[[f64; 2]], ring: &[usize]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    (0..n)
        .map(|i| {
            let (a, b) = (verts[ring[i]], verts[ring[(i + 1) % n]]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum()
}

/// Whether a winding number is considered filled under `rule`.
#[inline]
pub(super) fn is_filled(wn: i32, rule: FillRule) -> bool {
    match rule {
        FillRule::NonZero => wn != 0,
        FillRule::EvenOdd => (wn & 1) != 0,
        FillRule::InverseNonZero => wn == 0,
        FillRule::InverseEvenOdd => (wn & 1) == 0,
    }
}

/// Winding number of `q` with respect to a single closed polygon using Dan Sunday's half-open
/// horizontal ray rule (`a.y <= q.y < b.y`).
pub(super) fn winding_number(poly: &[[f64; 2]], q: [f64; 2]) -> i32 {
    let n = poly.len();
    let mut wn = 0i32;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if a[1] <= q[1] {
            if b[1] > q[1] && cross2(a, b, q) > 0.0 {
                wn += 1;
            }
        } else if b[1] <= q[1] && cross2(a, b, q) < 0.0 {
            wn -= 1;
        }
    }
    wn
}

/// Winding number of `q` with respect to an indexed closed loop.
pub(super) fn winding_number_indexed(verts: &[[f64; 2]], ring: &[usize], q: [f64; 2]) -> i32 {
    let n = ring.len();
    let mut wn = 0i32;
    for i in 0..n {
        let a = verts[ring[i]];
        let b = verts[ring[(i + 1) % n]];
        if a[1] <= q[1] {
            if b[1] > q[1] && cross2(a, b, q) > 0.0 {
                wn += 1;
            }
        } else if b[1] <= q[1] && cross2(a, b, q) < 0.0 {
            wn -= 1;
        }
    }
    wn
}

struct Seg {
    a: [f64; 2],
    b: [f64; 2],
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    contour: usize,
    edge: usize,
    contour_len: usize,
}

fn build_segs_sorted(pts: &[[f64; 2]], ranges: &[Range<usize>], scratch: &mut PlanarScratch) {
    let total: usize = ranges.iter().map(ExactSizeIterator::len).sum();
    let segs = &mut scratch.segs;
    segs.clear();
    segs.reserve(total);
    for (ci, range) in ranges.iter().enumerate() {
        let c = &pts[range.clone()];
        let n = c.len();
        for ei in 0..n {
            let (a, b) = (c[ei], c[(ei + 1) % n]);
            segs.push(Seg {
                a, b,
                min_x: a[0].min(b[0]), max_x: a[0].max(b[0]),
                min_y: a[1].min(b[1]), max_y: a[1].max(b[1]),
                contour: ci, edge: ei, contour_len: n,
            });
        }
    }
    scratch.order.clear();
    scratch.order.extend(0..scratch.segs.len());
    let (segs, order) = (scratch.segs.as_slice(), &mut scratch.order);
    rune_core::sort::small_sort_unstable_by(order, |&i, &j| {
        segs[i].min_x.total_cmp(&segs[j].min_x).then_with(|| i.cmp(&j)).is_lt()
    });
}

/// Scale-relative positional tolerance for `pts`.
pub(super) fn scale_eps(pts: &[[f64; 2]]) -> f64 {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for &[x, y] in pts {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    (x1 - x0).max(y1 - y0).max(1.0) * 1e-6
}

/// Returns true if any non-adjacent edges intersect, touch within `eps`, or any adjacent edges fold
/// back collinearly over each other.
pub(super) fn has_intersections_or_touches(
    pts: &[[f64; 2]], ranges: &[Range<usize>], eps: f64,
) -> bool {
    !ranges.is_empty()
        && with_planar_scratch(|s| has_intersections_or_touches_with_scratch(pts, ranges, eps, s))
}

pub(crate) fn has_intersections_or_touches_with_scratch(
    pts: &[[f64; 2]], ranges: &[Range<usize>], eps: f64, scratch: &mut PlanarScratch,
) -> bool {
    scratch.clear();
    build_segs_sorted(pts, ranges, scratch);
    let (segs, order) = (scratch.segs.as_slice(), scratch.order.as_slice());

    for idx_a in 0..order.len() {
        let i = order[idx_a];
        let si = &segs[i];
        for &j in &order[idx_a + 1..] {
            let sj = &segs[j];
            if sj.min_x > si.max_x + eps {
                break;
            }
            if sj.min_y > si.max_y + eps || si.min_y > sj.max_y + eps {
                continue;
            }
            if si.contour == sj.contour {
                let n = si.contour_len;
                let adj = (si.edge + 1) % n == sj.edge || (sj.edge + 1) % n == si.edge;
                if adj {
                    if adjacent_fold_back(si, sj, eps) {
                        return true;
                    }
                    continue;
                }
            }
            if segments_touch_or_cross(si.a, si.b, sj.a, sj.b, eps) {
                return true;
            }
        }
    }
    false
}

/// Whether two adjacent edges in the same contour fold back collinearly over each other.
fn adjacent_fold_back(s1: &Seg, s2: &Seg, eps: f64) -> bool {
    let (shared, other1, other2) = if (s1.edge + 1) % s1.contour_len == s2.edge {
        (s1.b, s1.a, s2.b)
    } else {
        (s2.b, s2.a, s1.b)
    };
    let v1 = [other1[0] - shared[0], other1[1] - shared[1]];
    let v2 = [other2[0] - shared[0], other2[1] - shared[1]];
    let l1 = v1[0].hypot(v1[1]);
    let l2 = v2[0].hypot(v2[1]);
    if l1 <= eps || l2 <= eps {
        return true;
    }
    let dot = v1[0] * v2[0] + v1[1] * v2[1];
    let cross = (v1[0] * v2[1] - v1[1] * v2[0]).abs();
    dot > 0.0 && cross <= eps * l1.max(l2)
}

/// Whether segments `(a1, b1)` and `(a2, b2)` intersect or come within `eps` of each other.
fn segments_touch_or_cross(
    a1: [f64; 2],
    b1: [f64; 2],
    a2: [f64; 2],
    b2: [f64; 2],
    eps: f64,
) -> bool {
    let d1 = [b1[0] - a1[0], b1[1] - a1[1]];
    let d2 = [b2[0] - a2[0], b2[1] - a2[1]];
    let l1 = d1[0].hypot(d1[1]);
    let l2 = d2[0].hypot(d2[1]);
    if l1 <= eps || l2 <= eps {
        return true;
    }
    let denom = d1[0] * d2[1] - d1[1] * d2[0];
    if denom.abs() > 1e-12 * l1 * l2 {
        let diff = [a2[0] - a1[0], a2[1] - a1[1]];
        let t1 = (diff[0] * d2[1] - diff[1] * d2[0]) / denom;
        let t2 = (diff[0] * d1[1] - diff[1] * d1[0]) / denom;
        let dt1 = eps / l1;
        let dt2 = eps / l2;
        if t1 >= -dt1 && t1 <= 1.0 + dt1 && t2 >= -dt2 && t2 <= 1.0 + dt2 {
            return true;
        }
    }
    point_seg_dist2(a2, a1, b1) <= eps * eps
        || point_seg_dist2(b2, a1, b1) <= eps * eps
        || point_seg_dist2(a1, a2, b2) <= eps * eps
        || point_seg_dist2(b1, a2, b2) <= eps * eps
}

fn point_seg_dist2(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let ap = [p[0] - a[0], p[1] - a[1]];
    let len2 = ab[0] * ab[0] + ab[1] * ab[1];
    if len2 == 0.0 {
        return ap[0] * ap[0] + ap[1] * ap[1];
    }
    let t = ((ap[0] * ab[0] + ap[1] * ab[1]) / len2).clamp(0.0, 1.0);
    let proj = [a[0] + ab[0] * t, a[1] + ab[1] * t];
    let (dx, dy) = (p[0] - proj[0], p[1] - proj[1]);
    dx * dx + dy * dy
}

/// Sentinel index for empty intrusive hash chains in [`VertexPool`].
const EMPTY_LINK: u32 = u32::MAX;

/// Spatial hash table that merges vertices within `eps` using an intrusive linked list to avoid
/// per-bucket `Vec` heap allocations.
struct VertexPool {
    verts: Vec<[f64; 2]>,
    next: Vec<u32>,
    grid: FxHashMap<(i64, i64), u32>,
    cell: f64,
    eps2: f64,
}

impl VertexPool {
    const fn new() -> Self {
        Self {
            verts: Vec::new(), next: Vec::new(),
            grid: FxHashMap::with_hasher(FxBuildHasher), cell: 1e-12, eps2: 0.0,
        }
    }
    fn reset(&mut self, eps: f64, est: usize) {
        self.clear();
        self.verts.reserve(est); self.next.reserve(est); self.grid.reserve(est);
        self.cell = (eps * 2.0).max(1e-12); self.eps2 = eps * eps;
    }
    fn clear(&mut self) {
        self.verts.clear(); self.next.clear(); self.grid.clear();
        self.cell = 1e-12; self.eps2 = 0.0;
    }
    fn trim_to(&mut self, max_cap: usize) {
        trim_vec(&mut self.verts, max_cap); trim_vec(&mut self.next, max_cap);
        trim_map(&mut self.grid, max_cap); self.cell = 1e-12; self.eps2 = 0.0;
    }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        self.verts.capacity() * std::mem::size_of::<[f64; 2]>()
            + self.next.capacity() * std::mem::size_of::<u32>()
            + map_bytes(&self.grid)
    }

    fn intern(&mut self, p: [f64; 2]) -> usize {
        let gx = (p[0] / self.cell).floor() as i64;
        let gy = (p[1] / self.cell).floor() as i64;
        let mut best: Option<(usize, f64)> = None;
        for dx in -1..=1 {
            for dy in -1..=1 {
                let mut cur = self.grid.get(&(gx + dx, gy + dy)).copied().unwrap_or(EMPTY_LINK);
                while cur != EMPTY_LINK {
                    let idx = cur as usize;
                    let q = self.verts[idx];
                    let (rx, ry) = (p[0] - q[0], p[1] - q[1]);
                    let d2 = rx * rx + ry * ry;
                    if d2 <= self.eps2 && best.is_none_or(|(_, bd)| d2 < bd) {
                        best = Some((idx, d2));
                    }
                    cur = self.next[idx];
                }
            }
        }
        if let Some((idx, _)) = best {
            return idx;
        }
        let idx = self.verts.len();
        self.verts.push(p);
        let prev = self.grid.insert((gx, gy), idx as u32).unwrap_or(EMPTY_LINK);
        self.next.push(prev);
        idx
    }
}

/// Non-horizontal arrangement edge cached for the Y-sweep winding pass (`O(E log E + E·A)` where
/// `A` is the active Y-band depth; `O(E²)` worst-case).
#[derive(Clone, Copy)]
struct SweepEdge {
    idx: usize,
    y_lo: f64,
    y_hi: f64,
    x_max: f64,
    ea: [f64; 2],
    eb: [f64; 2],
    ek: i32,
}

/// Reused scratch buffers for planar intersection checks, boundary extraction, and cycle tracing.
pub(crate) struct PlanarScratch {
    segs: Vec<Seg>, order: Vec<usize>, splits: Vec<(usize, f64)>, pool: VertexPool,
    edge_mult: FxHashMap<(usize, usize), i32>, edges: Vec<(usize, usize, i32)>,
    sweep_edges: Vec<SweepEdge>, queries: Vec<(f64, usize)>, active: Vec<SweepEdge>,
    dir_edges: Vec<(usize, usize)>, deg: Vec<u32>, offs: Vec<u32>, cursor: Vec<u32>,
    entries: Vec<(bool, usize, f64)>, next_edge: Vec<Option<usize>>, taken_out: Vec<bool>,
    visited: Vec<bool>, cycle: Vec<usize>,
}

impl PlanarScratch {
    const fn new() -> Self {
        Self {
            segs: Vec::new(), order: Vec::new(), splits: Vec::new(), pool: VertexPool::new(),
            edge_mult: FxHashMap::with_hasher(FxBuildHasher), edges: Vec::new(),
            sweep_edges: Vec::new(), queries: Vec::new(), active: Vec::new(),
            dir_edges: Vec::new(), deg: Vec::new(), offs: Vec::new(), cursor: Vec::new(),
            entries: Vec::new(), next_edge: Vec::new(), taken_out: Vec::new(),
            visited: Vec::new(), cycle: Vec::new(),
        }
    }

    pub(crate) fn clear(&mut self) {
        self.segs.clear(); self.order.clear(); self.splits.clear(); self.pool.clear();
        self.edge_mult.clear(); self.edges.clear(); self.sweep_edges.clear();
        self.queries.clear(); self.active.clear(); self.dir_edges.clear();
        self.deg.clear(); self.offs.clear(); self.cursor.clear(); self.entries.clear();
        self.next_edge.clear(); self.taken_out.clear(); self.visited.clear(); self.cycle.clear();
    }

    pub(crate) fn trim_to(&mut self, max_cap: usize) {
        let max_offs = if max_cap == 0 { 0 } else { max_cap.saturating_add(1) };
        let max_entries = max_cap.saturating_mul(2);
        trim_vec(&mut self.segs, max_cap); trim_vec(&mut self.order, max_cap);
        trim_vec(&mut self.splits, max_cap); self.pool.trim_to(max_cap);
        trim_map(&mut self.edge_mult, max_cap); trim_vec(&mut self.edges, max_cap);
        trim_vec(&mut self.sweep_edges, max_cap); trim_vec(&mut self.queries, max_cap);
        trim_vec(&mut self.active, max_cap); trim_vec(&mut self.dir_edges, max_cap);
        trim_vec(&mut self.deg, max_cap); trim_vec(&mut self.offs, max_offs);
        trim_vec(&mut self.cursor, max_cap); trim_vec(&mut self.entries, max_entries);
        trim_vec(&mut self.next_edge, max_cap); trim_vec(&mut self.taken_out, max_cap);
        trim_vec(&mut self.visited, max_cap); trim_vec(&mut self.cycle, max_cap);
    }

    pub(crate) fn clear_all(&mut self) { *self = Self::new(); }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.segs.capacity() * size_of::<Seg>()
            + (self.order.capacity() + self.cycle.capacity()) * size_of::<usize>()
            + self.splits.capacity() * size_of::<(usize, f64)>()
            + self.pool.heap_bytes()
            + map_bytes(&self.edge_mult)
            + self.edges.capacity() * size_of::<(usize, usize, i32)>()
            + (self.sweep_edges.capacity() + self.active.capacity()) * size_of::<SweepEdge>()
            + self.queries.capacity() * size_of::<(f64, usize)>()
            + self.dir_edges.capacity() * size_of::<(usize, usize)>()
            + (self.deg.capacity() + self.offs.capacity() + self.cursor.capacity()) * size_of::<u32>()
            + self.entries.capacity() * size_of::<(bool, usize, f64)>()
            + self.next_edge.capacity() * size_of::<Option<usize>>()
            + (self.taken_out.capacity() + self.visited.capacity()) * size_of::<bool>()
    }
}

#[inline] fn trim_vec<T>(v: &mut Vec<T>, max: usize) { v.clear(); if v.capacity() > max { *v = Vec::new(); } }
#[inline] fn trim_map<K, V>(m: &mut FxHashMap<K, V>, max: usize) {
    m.clear(); if m.capacity() > hash_usable_cap(max) { *m = FxHashMap::with_hasher(FxBuildHasher); }
}

#[cfg(test)]
fn map_bytes<K, V>(m: &FxHashMap<K, V>) -> usize { m.capacity() * (std::mem::size_of::<(K, V)>() + 1) }

rune_core::tls::thread_local! {
    static PLANAR_SCRATCH: RefCell<PlanarScratch> = const { RefCell::new(PlanarScratch::new()) };
    static PLANAR_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn clear_planar_scratch() {
    PLANAR_SCRATCH.try_with(|c| { if let Ok(mut s) = c.try_borrow_mut() { s.clear_all(); } }).ok();
}
pub(crate) fn trim_planar_scratch(max_cap: usize) {
    PLANAR_SCRATCH.try_with(|c| { if let Ok(mut s) = c.try_borrow_mut() { s.trim_to(max_cap); } }).ok();
}
fn trim_planar_scratch_active() { trim_planar_scratch(ACTIVE_TRIM_CAP); }

#[cfg(test)]
pub(crate) fn planar_scratch_bytes() -> usize {
    PLANAR_SCRATCH.try_with(|c| c.try_borrow().map_or(0, |s| s.heap_bytes())).unwrap_or(0)
}

fn with_planar_scratch<R>(f: impl FnOnce(&mut PlanarScratch) -> R) -> R {
    struct Guard<'a>(RefMut<'a, PlanarScratch>);
    impl Drop for Guard<'_> { fn drop(&mut self) { self.0.trim_to(MAX_RETAINED_CAP); } }
    if !PLANAR_HOOKS_REGISTERED.try_with(|c| c.replace(true)).unwrap_or(true) {
        register_thread_rest_hook(clear_planar_scratch);
        register_thread_trim_hook(trim_planar_scratch_active);
    }
    let mut f = Some(f);
    if let Ok(r) = PLANAR_SCRATCH.try_with(|c| {
        let run = f.take().expect("planar scratch closure consumed once");
        match c.try_borrow_mut() {
            Ok(g) => { let mut s = Guard(g); s.0.clear(); run(&mut s.0) }
            Err(_) => run(&mut PlanarScratch::new()),
        }
    }) { return r; }
    f.expect("planar scratch closure consumed once")(&mut PlanarScratch::new())
}

/// Extracts non-crossing filled outer and hole boundary loops into `out` via planar arrangement.
pub(super) fn extract_boundary_loops_into(
    pts: &[[f64; 2]], ranges: &[Range<usize>], rule: FillRule, eps: f64, out: &mut FlatLoops,
) {
    out.clear();
    if ranges.is_empty() { return; }
    with_planar_scratch(|s| extract_boundary_loops_with_scratch(pts, ranges, rule, eps, s, out));
}

pub(crate) fn extract_boundary_loops_with_scratch(
    pts: &[[f64; 2]], ranges: &[Range<usize>], rule: FillRule, eps: f64,
    scratch: &mut PlanarScratch, out: &mut FlatLoops,
) {
    out.clear();
    scratch.clear();
    // Step 1: X-sweep AABB intersection and collinear-overlap splitting.
    build_segs_sorted(pts, ranges, scratch);
    let (segs, order, splits) = (scratch.segs.as_slice(), scratch.order.as_slice(), &mut scratch.splits);

    for idx_a in 0..order.len() {
        let i = order[idx_a];
        let si = &segs[i];
        let d1 = [si.b[0] - si.a[0], si.b[1] - si.a[1]];
        let l1 = d1[0].hypot(d1[1]);
        if l1 <= eps {
            continue;
        }
        let dt1 = (eps / l1).min(0.49);

        for &j in &order[idx_a + 1..] {
            let sj = &segs[j];
            if sj.min_x > si.max_x + eps {
                break;
            }
            if sj.min_y > si.max_y + eps || si.min_y > sj.max_y + eps {
                continue;
            }
            let d2 = [sj.b[0] - sj.a[0], sj.b[1] - sj.a[1]];
            let l2 = d2[0].hypot(d2[1]);
            if l2 <= eps {
                continue;
            }
            let dt2 = (eps / l2).min(0.49);

            let denom = d1[0] * d2[1] - d1[1] * d2[0];
            if denom.abs() > 1e-12 * l1 * l2 {
                let diff = [sj.a[0] - si.a[0], sj.a[1] - si.a[1]];
                let t1 = (diff[0] * d2[1] - diff[1] * d2[0]) / denom;
                let t2 = (diff[0] * d1[1] - diff[1] * d1[0]) / denom;
                if t1 >= -dt1 && t1 <= 1.0 + dt1 && t2 >= -dt2 && t2 <= 1.0 + dt2 {
                    if t1 > dt1 && t1 < 1.0 - dt1 {
                        splits.push((i, t1));
                    }
                    if t2 > dt2 && t2 < 1.0 - dt2 {
                        splits.push((j, t2));
                    }
                }
            } else {
                for p in [sj.a, sj.b] {
                    if point_seg_dist2(p, si.a, si.b) <= eps * eps {
                        let t = ((p[0] - si.a[0]) * d1[0] + (p[1] - si.a[1]) * d1[1]) / (l1 * l1);
                        if t > dt1 && t < 1.0 - dt1 {
                            splits.push((i, t));
                        }
                    }
                }
                for p in [si.a, si.b] {
                    if point_seg_dist2(p, sj.a, sj.b) <= eps * eps {
                        let t = ((p[0] - sj.a[0]) * d2[0] + (p[1] - sj.a[1]) * d2[1]) / (l2 * l2);
                        if t > dt2 && t < 1.0 - dt2 {
                            splits.push((j, t));
                        }
                    }
                }
            }
        }
    }

    rune_core::sort::small_sort_unstable_by(splits, |a, b| {
        a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)).is_lt()
    });

    // Step 2: Subdivide segments, snap vertices, and aggregate net winding multiplicity per edge.
    let (splits, pool, edge_mult) =
        (scratch.splits.as_slice(), &mut scratch.pool, &mut scratch.edge_mult);
    pool.reset(eps, segs.len().saturating_add(splits.len() / 2));
    edge_mult.reserve(segs.len().saturating_add(splits.len()));
    let mut split_cursor = 0usize;

    for (i, seg) in segs.iter().enumerate() {
        while split_cursor < splits.len() && splits[split_cursor].0 < i {
            split_cursor += 1;
        }
        let split_start = split_cursor;
        while split_cursor < splits.len() && splits[split_cursor].0 == i {
            split_cursor += 1;
        }
        let len = (seg.b[0] - seg.a[0]).hypot(seg.b[1] - seg.a[1]);
        if len <= eps {
            continue;
        }

        let dt = (eps / len).min(0.49);

        let mut prev_t = 0.0;
        let mut prev_v = pool.intern(seg.a);
        for &(_, t) in &splits[split_start..split_cursor] {
            if t <= prev_t + dt || t >= 1.0 - dt {
                continue;
            }
            let p = [
                seg.a[0] + (seg.b[0] - seg.a[0]) * t,
                seg.a[1] + (seg.b[1] - seg.a[1]) * t,
            ];
            let v = pool.intern(p);
            if v != prev_v {
                add_directed_edge(edge_mult, prev_v, v);
                prev_v = v;
                prev_t = t;
            }
        }
        let end_v = pool.intern(seg.b);
        if end_v != prev_v {
            add_directed_edge(edge_mult, prev_v, end_v);
        }
    }

    let edges = &mut scratch.edges;
    edges.extend(edge_mult.iter().filter_map(|(&(u, v), &m)| (m != 0).then_some((u, v, m))));
    rune_core::sort::small_sort_unstable_by(edges, |a, b| (a.0, a.1) < (b.0, b.1));

    if edges.is_empty() { return; }

    // Step 3: Exact midpoint winding numbers via Y-sweep over non-horizontal edges.
    let (verts, edges, sweep_edges, queries) = (
        scratch.pool.verts.as_slice(), scratch.edges.as_slice(),
        &mut scratch.sweep_edges, &mut scratch.queries,
    );
    sweep_edges.reserve(edges.len());
    queries.reserve(edges.len());
    for (idx, &(u, v, k)) in edges.iter().enumerate() {
        let a = verts[u];
        let b = verts[v];
        queries.push(((a[1] + b[1]) * 0.5, idx));
        if a[1] != b[1] {
            sweep_edges.push(SweepEdge {
                idx,
                y_lo: a[1].min(b[1]),
                y_hi: a[1].max(b[1]),
                x_max: a[0].max(b[0]),
                ea: a,
                eb: b,
                ek: k,
            });
        }
    }
    rune_core::sort::small_sort_unstable_by(sweep_edges, |a, b| a.y_lo.total_cmp(&b.y_lo).is_lt());
    rune_core::sort::small_sort_unstable_by(queries, |a, b| a.0.total_cmp(&b.0).is_lt());

    let (sweep_edges, queries, active, dir_edges) =
        (scratch.sweep_edges.as_slice(), scratch.queries.as_slice(), &mut scratch.active, &mut scratch.dir_edges);
    dir_edges.reserve(edges.len());
    let mut next_add = 0usize;
    for &(my, idx) in queries {
        while next_add < sweep_edges.len() && sweep_edges[next_add].y_lo <= my {
            let se = sweep_edges[next_add];
            next_add += 1;
            if se.y_hi > my {
                active.push(se);
            }
        }
        active.retain(|se| se.y_hi > my);

        let (u, v, k) = edges[idx];
        let a = verts[u];
        let b = verts[v];
        let m = [(a[0] + b[0]) * 0.5, my];

        let mut w_other = 0i32;
        for se in active.iter() {
            if se.idx == idx || se.x_max < m[0] {
                continue;
            }
            if se.ea[1] <= my {
                if cross2(se.ea, se.eb, m) > 0.0 {
                    w_other += se.ek;
                }
            } else if cross2(se.ea, se.eb, m) < 0.0 {
                w_other -= se.ek;
            }
        }

        let (w_left, w_right) = if a[1] == b[1] {
            if a[0] < b[0] { (w_other, w_other - k) } else { (w_other + k, w_other) }
        } else if a[1] < b[1] {
            (w_other + k, w_other)
        } else {
            (w_other, w_other - k)
        };

        let fl = is_filled(w_left, rule);
        let fr = is_filled(w_right, rule);
        if fl && !fr {
            dir_edges.push((u, v));
        } else if !fl && fr {
            dir_edges.push((v, u));
        }
    }

    if dir_edges.is_empty() { return; }

    // Step 4: Trace minimal non-crossing cycles with filled region on the left.
    out.vertices.extend_from_slice(&scratch.pool.verts);
    trace_cycles(eps * eps, scratch, out);
}

fn add_directed_edge(map: &mut FxHashMap<(usize, usize), i32>, u: usize, v: usize) {
    if u < v {
        *map.entry((u, v)).or_default() += 1;
    } else {
        *map.entry((v, u)).or_default() -= 1;
    }
}

/// Pairs incoming and outgoing directed boundary edges at each vertex by turning as sharp-left as
/// possible (smallest sweep across the filled interior wedge), then appends every cycle to `out`.
fn trace_cycles(min_area2: f64, scratch: &mut PlanarScratch, out: &mut FlatLoops) {
    let verts = out.vertices.as_slice();
    let (dir_edges, deg, offs) = (scratch.dir_edges.as_slice(), &mut scratch.deg, &mut scratch.offs);
    let (e_count, v_count) = (dir_edges.len(), verts.len());
    deg.clear(); deg.resize(v_count, 0);
    for &(u, v) in dir_edges { deg[u] += 1; deg[v] += 1; }
    offs.clear(); offs.reserve(v_count + 1);
    let mut total = 0u32;
    for &d in deg.iter() { offs.push(total); total += d; }
    offs.push(total);

    let (offs, cursor, entries) = (scratch.offs.as_slice(), &mut scratch.cursor, &mut scratch.entries);
    cursor.clear(); cursor.extend_from_slice(&offs[..v_count]);
    entries.clear(); entries.resize(total as usize, (false, 0, 0.0));
    for (ei, &(u, v)) in dir_edges.iter().enumerate() {
        let pu = verts[u];
        let pv = verts[v];
        // Incoming at v: ray points back toward u.
        let ang_in = (pu[1] - pv[1]).atan2(pu[0] - pv[0]);
        let iv = cursor[v] as usize;
        entries[iv] = (false, ei, ang_in);
        cursor[v] += 1;
        // Outgoing at u: ray points forward toward v.
        let ang_out = (pv[1] - pu[1]).atan2(pv[0] - pu[0]);
        let iu = cursor[u] as usize;
        entries[iu] = (true, ei, ang_out);
        cursor[u] += 1;
    }

    let (next_edge, taken_out) = (&mut scratch.next_edge, &mut scratch.taken_out);
    next_edge.clear(); next_edge.resize(e_count, None);
    for v in 0..v_count {
        let start = offs[v] as usize;
        let end = offs[v + 1] as usize;
        let list = &mut entries[start..end];
        if list.is_empty() {
            continue;
        }
        if list.len() == 2 {
            let (in_e, out_e) = if !list[0].0 && list[1].0 {
                (Some(list[0].1), Some(list[1].1))
            } else if list[0].0 && !list[1].0 {
                (Some(list[1].1), Some(list[0].1))
            } else {
                (None, None)
            };
            if let (Some(i), Some(o)) = (in_e, out_e) {
                next_edge[i] = Some(o);
            }
            continue;
        }
        // Sort in descending angle order so the filled wedge on the left of an incoming edge is
        // swept by advancing forward in the sorted ring to the next outgoing edge.
        rune_core::sort::small_sort_unstable_by(list, |a, b| {
            b.2.total_cmp(&a.2)
                .then_with(|| a.0.cmp(&b.0))
                .then_with(|| a.1.cmp(&b.1))
                .is_lt()
        });
        let m = list.len();
        taken_out.clear();
        taken_out.resize(m, false);
        for idx in 0..m {
            if list[idx].0 {
                continue;
            }
            let in_e = list[idx].1;
            for step in 1..m {
                let pos = (idx + step) % m;
                let cand = list[pos];
                if cand.0 && !taken_out[pos] {
                    taken_out[pos] = true;
                    next_edge[in_e] = Some(cand.1);
                    break;
                }
            }
        }
    }

    let (next_edge, visited, cycle) = (scratch.next_edge.as_slice(), &mut scratch.visited, &mut scratch.cycle);
    visited.clear(); visited.resize(e_count, false);
    for start in 0..e_count {
        if visited[start] {
            continue;
        }
        cycle.clear();
        let mut cur = start;
        let mut closed = false;
        while !visited[cur] {
            visited[cur] = true;
            cycle.push(dir_edges[cur].0);
            let Some(nxt) = next_edge[cur] else { break };
            if nxt == start {
                closed = true;
                break;
            }
            cur = nxt;
        }
        if closed && cycle.len() >= 3 {
            let area2 = loop_area2(verts, cycle);
            let dst = if area2 > min_area2 {
                &mut out.outer_ranges
            } else if area2 < -min_area2 {
                &mut out.hole_ranges
            } else {
                continue;
            };
            let lo = out.indices.len();
            out.indices.extend_from_slice(cycle);
            dst.push(lo..out.indices.len());
        }
    }
    cycle.clear();
}
