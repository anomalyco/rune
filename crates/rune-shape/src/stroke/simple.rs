//! Bounded 2D uniform spatial-grid boundary simplicity verifier for direct and hybrid stroke
//! ribbons ([`super::ribbon`], [`super::hybrid`]).
//!
//! Runs in `O(V)` expected time and `O(V)` memory on typical non-crossing strokes (smooth curves,
//! closed loops, and long parallel serpentines) with hard `O(V)` worst-case caps on cell-bucket
//! depth, total grid entries, and pair probes. If strongly skewed segment lengths exhaust the 2D
//! grid budget without finding a crossing, a bounded axis-adaptive 1D sweep (`O(V log V)`) runs
//! before failing closed (`false`) to the general planar fallback.

const EMPTY_LINK: u32 = u32::MAX;
/// Below this boundary-edge count a direct pair scan beats grid initialization.
const DIRECT_PAIR_MAX_V: usize = 24;
/// Strictly local distance tolerance for `f64` predicate rounding on emitted `f32` vertices;
/// never scaled by the polyline's global bounding span (which would exceed valid narrow bevel
/// edges on long polylines).
const TOUCH_EPS: f64 = 1e-9;
/// Minimum signed boundary area (`2 * area`) accepted on the direct ribbon path.
const MIN_AREA2: f64 = 1e-12;
/// Dimensionless `sin(angle)` threshold below which an acute (`dot > 0`) adjacent corner is
/// rejected as a collinear boundary foldback.
const FOLDBACK_SIN_EPS: f64 = 1e-6;
/// Hard per-cell bucket cap so dense crossing pileups fail closed in `O(1)` per cell.
const MAX_CELL_BUCKET: usize = 64;
/// Guard against `i32` overflow when mapping coordinates into grid cell indices.
const MAX_GRID_COORD: f64 = 1_000_000_000.0;

/// Flattened boundary segment stored contiguously for 2D grid intersection checking.
#[derive(Clone, Copy)]
struct BndSeg {
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    a: [f64; 2],
    b: [f64; 2],
    contour: u16,
    edge: u32,
    contour_len: u32,
}

/// Intrusive hash-chain node mapping a grid cell `(gx, gy)` to a boundary segment index.
#[derive(Clone, Copy)]
struct GridEntry {
    gx: i32,
    gy: i32,
    seg: u32,
    next: u32,
}

/// Outcome of inserting/checking one segment against the 2D spatial hash grid.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Visit {
    Ok,
    Crossed,
    BudgetExceeded,
}

/// Reused scratch buffers for [`boundary_is_simple`] and [`traced_aa_boundary_is_simple`], owned by
/// [`super::ribbon::RibbonScratch`].
pub(super) struct SimpleScratch {
    segs: Vec<BndSeg>,
    heads: Vec<u32>,
    entries: Vec<GridEntry>,
    order: Vec<u32>,
    next_v: Vec<usize>,
    in_seen: Vec<bool>,
    visited: Vec<bool>,
    rings: Vec<usize>,
    ring_ranges: Vec<(usize, usize)>,
}

impl SimpleScratch {
    pub(super) const fn new() -> Self {
        Self {
            segs: Vec::new(),
            heads: Vec::new(),
            entries: Vec::new(),
            order: Vec::new(),
            next_v: Vec::new(),
            in_seen: Vec::new(),
            visited: Vec::new(),
            rings: Vec::new(),
            ring_ranges: Vec::new(),
        }
    }

    pub(super) fn trim_retained(&mut self, max_verts: usize) {
        trim_vec(&mut self.segs, max_verts);
        trim_vec(&mut self.heads, max_verts.saturating_mul(4));
        trim_vec(&mut self.entries, max_verts.saturating_mul(4));
        trim_vec(&mut self.order, max_verts);
        trim_vec(&mut self.next_v, max_verts);
        trim_vec(&mut self.in_seen, max_verts);
        trim_vec(&mut self.visited, max_verts);
        trim_vec(&mut self.rings, max_verts);
        trim_vec(&mut self.ring_ranges, max_verts);
    }

    pub(super) fn clear_all(&mut self) {
        *self = Self::new();
    }

    #[inline]
    fn clear_trace(&mut self) {
        self.next_v.clear();
        self.in_seen.clear();
        self.visited.clear();
        self.rings.clear();
        self.ring_ranges.clear();
    }

    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.segs.capacity() * size_of::<BndSeg>()
            + (self.heads.capacity() + self.order.capacity()) * size_of::<u32>()
            + self.entries.capacity() * size_of::<GridEntry>()
            + (self.next_v.capacity() + self.rings.capacity()) * size_of::<usize>()
            + (self.in_seen.capacity() + self.visited.capacity()) * size_of::<bool>()
            + self.ring_ranges.capacity() * size_of::<(usize, usize)>()
    }
}

#[inline]
fn trim_vec<T>(v: &mut Vec<T>, max_cap: usize) {
    v.clear();
    if v.capacity() > max_cap {
        *v = Vec::new();
    }
}

/// Shoelace `2 * signed_area` shifted by `ring[0]` so world-space coordinates near `MAX_STROKE_COORD`
/// suffer zero catastrophic cancellation in `f64`.
fn indexed_area2(verts: &[[f32; 2]], ring: &[usize]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    let p0 = verts[ring[0]];
    let (ox, oy) = (f64::from(p0[0]), f64::from(p0[1]));
    let mut sum = 0.0f64;
    for i in 1..n - 1 {
        let a = verts[ring[i]];
        let b = verts[ring[i + 1]];
        sum += (f64::from(a[0]) - ox) * (f64::from(b[1]) - oy)
            - (f64::from(b[0]) - ox) * (f64::from(a[1]) - oy);
    }
    sum
}

/// Rejects zero-length boundary edges and adjacent acute collinear foldbacks in `O(V)`.
fn ring_has_fold_back(verts: &[[f32; 2]], ring: &[usize]) -> bool {
    let n = ring.len();
    for i in 0..n {
        let va = verts[ring[i]];
        let vb = verts[ring[if i + 1 == n { 0 } else { i + 1 }]];
        let vc = verts[ring[(i + 2) % n]];
        let v1 = [f64::from(va[0]) - f64::from(vb[0]), f64::from(va[1]) - f64::from(vb[1])];
        let v2 = [f64::from(vc[0]) - f64::from(vb[0]), f64::from(vc[1]) - f64::from(vb[1])];
        let (l1, l2) = (v1[0].hypot(v1[1]), v2[0].hypot(v2[1]));
        if l1 <= 1e-12 || l2 <= 1e-12 {
            return true;
        }
        let dot = v1[0] * v2[0] + v1[1] * v2[1];
        let cross = (v1[0] * v2[1] - v1[1] * v2[0]).abs();
        if dot > 0.0 && cross <= FOLDBACK_SIN_EPS * l1 * l2 {
            return true;
        }
    }
    false
}

/// Checks that the emitted world-space ribbon boundary loop(s) have strictly positive net
/// orientation and zero crossings, touches, or collinear foldbacks.
pub(super) fn boundary_is_simple(
    verts: &[[f32; 2]],
    bnd_a: &[usize],
    bnd_b: &[usize],
    scratch: &mut SimpleScratch,
) -> bool {
    let total = bnd_a.len().saturating_add(bnd_b.len());
    if bnd_a.len() < 3 || (!bnd_b.is_empty() && bnd_b.len() < 3) || total >= u32::MAX as usize {
        return false;
    }

    // Areas are finite when compared, so each `>` / `<` exactly negates the rejecting `<=` / `>=`.
    let area_a = indexed_area2(verts, bnd_a);
    let areas_ok = match bnd_b {
        [] => area_a > MIN_AREA2,
        _ => {
            let area_b = indexed_area2(verts, bnd_b);
            area_b.is_finite()
                && area_a * area_b < 0.0
                && area_a.abs() > MIN_AREA2
                && area_b.abs() > MIN_AREA2
                && area_a + area_b > MIN_AREA2
        }
    };
    let folds = |ring: &[usize]| !ring.is_empty() && ring_has_fold_back(verts, ring);
    if !area_a.is_finite() || !areas_ok || folds(bnd_a) || folds(bnd_b) {
        return false;
    }

    scratch.segs.clear();
    scratch.segs.reserve(total);
    let mut bounds = [f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY];
    let mut sums = [0.0f64; 2];
    push_ring_segs(verts, bnd_a, 0, &mut scratch.segs, &mut bounds, &mut sums);
    if !bnd_b.is_empty() {
        push_ring_segs(verts, bnd_b, 1, &mut scratch.segs, &mut bounds, &mut sums);
    }
    segs_are_simple(
        total,
        bounds,
        sums,
        &scratch.segs,
        &mut scratch.heads,
        &mut scratch.entries,
        &mut scratch.order,
    )
}

/// Checks an arbitrary set of traced AA boundary loops (encoded as `ring_ranges` slicing `rings`):
/// requires exactly one CCW outer loop (`area2 > MIN_AREA2`), all remaining loops CW holes
/// (`area2 < -MIN_AREA2`), strictly positive total net area, zero foldbacks, and zero crossings or
/// touches across all loops. Combined with strictly positive CCW triangle areas and matched
/// interior edges, discrete Stokes' theorem guarantees covering multiplicity in `{0, 1}` everywhere.
/// Traces all AA-flagged directed boundary edges across `tris` into vertex-disjoint closed loops
/// (rejecting any vertex with out-degree or in-degree != 1) and proves global simplicity via
/// [`boundary_loops_are_simple`].
pub(super) fn traced_aa_boundary_is_simple(
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    scratch: &mut SimpleScratch,
) -> bool {
    let ok = trace_aa_boundary_is_simple(verts, tris, scratch);
    scratch.clear_trace();
    ok
}

fn trace_aa_boundary_is_simple(
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    scratch: &mut SimpleScratch,
) -> bool {
    let v_count = verts.len();
    let SimpleScratch { next_v, in_seen, visited, rings, ring_ranges, .. } = scratch;
    next_v.clear();
    next_v.resize(v_count, usize::MAX);
    in_seen.clear();
    in_seen.resize(v_count, false);
    let mut aa_edge_count = 0usize;

    for &([a, b, c], mask) in tris {
        if mask == 0 {
            continue;
        }
        for (u, v, bit) in [(a, b, 0b001u32), (b, c, 0b010), (c, a, 0b100)] {
            if (mask & bit) != 0 {
                if u == v || next_v[u] != usize::MAX || in_seen[v] {
                    return false;
                }
                next_v[u] = v;
                in_seen[v] = true;
                aa_edge_count += 1;
            }
        }
    }
    if aa_edge_count < 3 {
        return false;
    }

    visited.clear();
    visited.resize(v_count, false);
    rings.clear();
    rings.reserve(aa_edge_count);
    ring_ranges.clear();
    ring_ranges.reserve(4);
    let mut consumed = 0usize;

    for start in 0..v_count {
        if next_v[start] == usize::MAX || visited[start] {
            continue;
        }
        let r_start = rings.len();
        let mut cur = start;
        loop {
            if visited[cur] {
                return false;
            }
            visited[cur] = true;
            rings.push(cur);
            consumed += 1;
            let nxt = next_v[cur];
            if nxt == usize::MAX {
                return false;
            }
            if nxt == start {
                break;
            }
            cur = nxt;
        }
        let r_len = rings.len() - r_start;
        if r_len < 3 {
            return false;
        }
        ring_ranges.push((r_start, r_len));
    }

    if consumed != aa_edge_count || ring_ranges.is_empty() {
        return false;
    }
    boundary_loops_are_simple(verts, scratch)
}

fn boundary_loops_are_simple(verts: &[[f32; 2]], scratch: &mut SimpleScratch) -> bool {
    let SimpleScratch { segs, heads, entries, order, rings, ring_ranges, .. } = scratch;
    let (rings, ring_ranges) = (rings.as_slice(), ring_ranges.as_slice());
    if ring_ranges.is_empty() || ring_ranges.len() > u16::MAX as usize {
        return false;
    }
    let mut total = 0usize;
    let mut outer_count = 0usize;
    let mut total_area = 0.0f64;
    for &(start, len) in ring_ranges {
        if len < 3 {
            return false;
        }
        total = total.saturating_add(len);
        if total >= u32::MAX as usize {
            return false;
        }
        let ring = &rings[start..start + len];
        let area = indexed_area2(verts, ring);
        if !area.is_finite() || area.abs() <= MIN_AREA2 || ring_has_fold_back(verts, ring) {
            return false;
        }
        if area > 0.0 {
            outer_count += 1;
        }
        total_area += area;
    }
    if outer_count != 1 || !total_area.is_finite() || total_area <= MIN_AREA2 {
        return false;
    }

    segs.clear();
    segs.reserve(total);
    let mut bounds = [f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY];
    let mut sums = [0.0f64; 2];
    for (ci, &(start, len)) in ring_ranges.iter().enumerate() {
        push_ring_segs(verts, &rings[start..start + len], ci as u16, segs, &mut bounds, &mut sums);
    }
    segs_are_simple(total, bounds, sums, segs, heads, entries, order)
}

fn segs_are_simple(
    total: usize,
    bounds: [f64; 4],
    sums: [f64; 2],
    segs: &[BndSeg],
    heads: &mut Vec<u32>,
    entries: &mut Vec<GridEntry>,
    order: &mut Vec<u32>,
) -> bool {
    if total <= DIRECT_PAIR_MAX_V {
        let crosses =
            |(i, &si): (usize, &BndSeg)| segs[i + 1..].iter().any(|&sj| pair_touches(si, sj));
        return !segs.iter().enumerate().any(crosses);
    }

    let [min_x, max_x, min_y, max_y] = bounds;
    let v_f64 = total as f64;
    let cell_x = ((sums[0] / v_f64) * 1.5).max((max_x - min_x).max(1e-6) / v_f64).max(1e-6);
    let cell_y = ((sums[1] / v_f64) * 1.5).max((max_y - min_y).max(1e-6) / v_f64).max(1e-6);
    let (origin, size, inv) = ([min_x, min_y], [cell_x, cell_y], [1.0 / cell_x, 1.0 / cell_y]);
    let cell = |v: f64, axis: usize, eps: f64| ((v - origin[axis] + eps) * inv[axis]).floor();

    let table_len = total.saturating_mul(4).clamp(64, 1 << 22).next_power_of_two();
    heads.clear();
    heads.resize(table_len, EMPTY_LINK);
    entries.clear();
    let max_entries = total.saturating_mul(12).saturating_add(256).min((u32::MAX - 1) as usize);
    let max_checks = total.saturating_mul(64).saturating_add(512);
    let mask = table_len - 1;

    let grid_status = {
        let mut grid = Grid { segs, heads, entries, mask, max_entries, max_checks, checks: 0 };
        let mut status = Visit::Ok;
        'outer: for (i, &si) in segs.iter().enumerate() {
            let (x, y, e) = ((si.min_x, si.max_x), (si.min_y, si.max_y), TOUCH_EPS);
            let cells = [cell(x.0, 0, -e), cell(x.1, 0, e), cell(y.0, 1, -e), cell(y.1, 1, e)];
            if cells.iter().any(|c| !c.is_finite() || c.abs() > MAX_GRID_COORD) {
                status = Visit::BudgetExceeded;
                break;
            }
            let [x0, x1, y0, y1] = cells.map(|c| c as i32);
            let nx = i64::from(x1) - i64::from(x0) + 1;
            let ny = i64::from(y1) - i64::from(y0) + 1;
            let d = [si.b[0] - si.a[0], si.b[1] - si.a[1]];
            let rows = ny <= nx && d[1].abs() > 1e-18;
            let point = d[0].abs() <= 1e-18 && d[1].abs() <= 1e-18;
            let rect = nx <= 1 || ny <= 1 || nx.saturating_mul(ny) <= 16 || point;
            if rect || !(rows || d[0].abs() > 1e-18) {
                status = grid.visit_rect(i, si, [x0, x1, y0, y1], nx.saturating_mul(ny));
                if status != Visit::Ok {
                    break;
                }
                continue;
            }
            let (k, j) = if rows { (1, 0) } else { (0, 1) };
            let (lo, hi) = ([x0, y0], [x1, y1]);
            let a_rel = si.a[k] - origin[k];
            for s in lo[k]..=hi[k] {
                let slab_lo = f64::from(s) * size[k] - TOUCH_EPS;
                let slab_hi = f64::from(s + 1) * size[k] + TOUCH_EPS;
                let t0 = ((slab_lo - a_rel) / d[k]).clamp(0.0, 1.0);
                let t1 = ((slab_hi - a_rel) / d[k]).clamp(0.0, 1.0);
                let (pa, pb) = (si.a[j] + d[j] * t0, si.a[j] + d[j] * t1);
                let p0 = (cell(pa.min(pb), j, -TOUCH_EPS) as i32).max(lo[j]);
                let p1 = (cell(pa.max(pb), j, TOUCH_EPS) as i32).min(hi[j]);
                for p in p0..=p1 {
                    let (gx, gy) = if rows { (p, s) } else { (s, p) };
                    status = grid.visit(i, si, gx, gy);
                    if status != Visit::Ok {
                        break 'outer;
                    }
                }
            }
        }
        status
    };

    match grid_status {
        Visit::Ok => true,
        Visit::Crossed => false,
        Visit::BudgetExceeded => {
            let use_y =
                sums[1] * (max_x - min_x).max(1e-6) < sums[0] * (max_y - min_y).max(1e-6);
            let sweep_checks = total.saturating_mul(128).saturating_add(1024);
            sweep_1d_is_simple(segs, order, use_y, sweep_checks)
        }
    }
}

/// Bounded axis-adaptive 1D sweep fallback when strongly non-uniform segment lengths overflow the
/// uniform 2D grid cell budget without encountering an actual intersection.
fn sweep_1d_is_simple(
    segs: &[BndSeg],
    order: &mut Vec<u32>,
    use_y: bool,
    max_checks: usize,
) -> bool {
    order.clear();
    order.extend(0..segs.len() as u32);
    if use_y {
        rune_core::sort::small_sort_unstable_by(order, |&a, &b| {
            segs[a as usize]
                .min_y
                .total_cmp(&segs[b as usize].min_y)
                .then(a.cmp(&b))
                .is_lt()
        });
    } else {
        rune_core::sort::small_sort_unstable_by(order, |&a, &b| {
            segs[a as usize]
                .min_x
                .total_cmp(&segs[b as usize].min_x)
                .then(a.cmp(&b))
                .is_lt()
        });
    }
    let mut checks = 0usize;
    for idx_a in 0..order.len() {
        let si = segs[order[idx_a] as usize];
        let hi_a = if use_y { si.max_y } else { si.max_x };
        for &jb in &order[idx_a + 1..] {
            let sj = segs[jb as usize];
            let lo_b = if use_y { sj.min_y } else { sj.min_x };
            if lo_b - hi_a > TOUCH_EPS {
                break;
            }
            checks += 1;
            if checks > max_checks || pair_touches(si, sj) {
                return false;
            }
        }
    }
    true
}

#[inline]
fn cell_hash(gx: i32, gy: i32, mask: usize) -> usize {
    let h = (gx as u32).wrapping_mul(0x9E37_79B1) ^ (gy as u32).wrapping_mul(0x85EB_CA77);
    ((h ^ (h >> 16)) as usize) & mask
}

#[inline]
fn are_adjacent(a: BndSeg, b: BndSeg) -> bool {
    a.contour == b.contour
        && ((a.edge + 1) % a.contour_len == b.edge || (b.edge + 1) % b.contour_len == a.edge)
}

/// Whether `a` and `b` touch or cross, skipping the test when their boxes are more than
/// `TOUCH_EPS` apart or they are consecutive edges of one contour.
#[inline]
fn pair_touches(a: BndSeg, b: BndSeg) -> bool {
    let apart = a.min_x - b.max_x > TOUCH_EPS
        || b.min_x - a.max_x > TOUCH_EPS
        || a.min_y - b.max_y > TOUCH_EPS
        || b.min_y - a.max_y > TOUCH_EPS;
    !(apart || are_adjacent(a, b)) && segments_touch_or_cross(a.a, a.b, b.a, b.b)
}

/// The spatial hash of segments by grid cell, with its fail-closed entry and probe budgets.
struct Grid<'a> {
    segs: &'a [BndSeg],
    heads: &'a mut [u32],
    entries: &'a mut Vec<GridEntry>,
    mask: usize,
    max_entries: usize,
    max_checks: usize,
    checks: usize,
}

impl Grid<'_> {
    /// Visits every cell of `[x0, x1, y0, y1]` row by row, unless its `cells` overrun the budget.
    fn visit_rect(&mut self, i: usize, si: BndSeg, [x0, x1, y0, y1]: [i32; 4], cells: i64) -> Visit {
        let remaining = (self.max_entries - self.entries.len()) as i64;
        if cells > remaining {
            return Visit::BudgetExceeded;
        }
        for gy in y0..=y1 {
            for gx in x0..=x1 {
                let st = self.visit(i, si, gx, gy);
                if st != Visit::Ok {
                    return st;
                }
            }
        }
        Visit::Ok
    }

    /// Tests segment `i` against cell `(gx, gy)`'s segments and files it there.
    fn visit(&mut self, i: usize, si: BndSeg, gx: i32, gy: i32) -> Visit {
        if self.entries.len() >= self.max_entries {
            return Visit::BudgetExceeded;
        }
        let slot = cell_hash(gx, gy, self.mask);
        let mut cur = self.heads[slot];
        let mut bucket_len = 0usize;
        while cur != EMPTY_LINK {
            self.checks += 1;
            if self.checks > self.max_checks {
                return Visit::BudgetExceeded;
            }
            let e = self.entries[cur as usize];
            if e.gx == gx && e.gy == gy {
                bucket_len += 1;
                if bucket_len >= MAX_CELL_BUCKET {
                    return Visit::BudgetExceeded;
                }
                let sj = self.segs[e.seg as usize];
                if pair_touches(si, sj) {
                    return Visit::Crossed;
                }
            }
            cur = e.next;
        }
        let new_idx = self.entries.len() as u32;
        self.entries.push(GridEntry { gx, gy, seg: i as u32, next: self.heads[slot] });
        self.heads[slot] = new_idx;
        Visit::Ok
    }
}

fn push_ring_segs(
    verts: &[[f32; 2]],
    ring: &[usize],
    contour: u16,
    out: &mut Vec<BndSeg>,
    bounds: &mut [f64; 4],
    sums: &mut [f64; 2],
) {
    let n = ring.len();
    for ei in 0..n {
        let va = verts[ring[ei]];
        let vb = verts[ring[if ei + 1 == n { 0 } else { ei + 1 }]];
        let a = [f64::from(va[0]), f64::from(va[1])];
        let b = [f64::from(vb[0]), f64::from(vb[1])];
        let (min_x, max_x) = (a[0].min(b[0]), a[0].max(b[0]));
        let (min_y, max_y) = (a[1].min(b[1]), a[1].max(b[1]));
        bounds[0] = bounds[0].min(min_x);
        bounds[1] = bounds[1].max(max_x);
        bounds[2] = bounds[2].min(min_y);
        bounds[3] = bounds[3].max(max_y);
        sums[0] += max_x - min_x;
        sums[1] += max_y - min_y;
        let (edge, contour_len) = (ei as u32, n as u32);
        out.push(BndSeg { min_x, max_x, min_y, max_y, a, b, contour, edge, contour_len });
    }
}

/// Robust `f64` orientation sign of `(p, q, r)` relative to directed segment `p -> q` of length
/// `seg_len`: returns `+1` or `-1` only when `(q - p) × (r - p)` strictly exceeds both a
/// conservative `f64` rounding bound (> 5x Shewchuk's `ccwerrboundA`) and the local distance band
/// `seg_len * local_eps`. Non-finite, collinear, grazing, or numerically uncertain triples return
/// `0` so callers fail closed.
#[inline]
fn orient2d_sign(p: [f64; 2], q: [f64; 2], r: [f64; 2], seg_len: f64, local_eps: f64) -> i8 {
    let ax = q[0] - p[0];
    let ay = q[1] - p[1];
    let bx = r[0] - p[0];
    let by = r[1] - p[1];
    let det_left = ax * by;
    let det_right = ay * bx;
    let det = det_left - det_right;
    let err = 16.0 * f64::EPSILON * (det_left.abs() + det_right.abs());
    let tol = err + seg_len * local_eps;
    if !det.is_finite() || !tol.is_finite() || det.abs() <= tol {
        0
    } else if det > 0.0 {
        1
    } else {
        -1
    }
}

/// Fail-closed segment intersection / near-touch predicate.
///
/// Returns `false` only when the two segments are provably disjoint by more than `local_eps`
/// (either by AABB separation or because one segment's endpoints both lie strictly on the same
/// side of the other segment's line beyond both `f64` rounding error and `local_eps`). Any
/// crossing, touch, collinear overlap, or grazing/uncertain pair returns `true`.
pub(super) fn segments_touch_or_cross(
    a1: [f64; 2],
    b1: [f64; 2],
    a2: [f64; 2],
    b2: [f64; 2],
) -> bool {
    let d1 = [b1[0] - a1[0], b1[1] - a1[1]];
    let d2 = [b2[0] - a2[0], b2[1] - a2[1]];
    let (l1, l2) = (d1[0].hypot(d1[1]), d2[0].hypot(d2[1]));
    if !l1.is_finite() || !l2.is_finite() {
        return true;
    }
    let local_eps = (l1.min(l2) * 1e-4).clamp(1e-12, TOUCH_EPS);
    if a2[0].min(b2[0]) - a1[0].max(b1[0]) > local_eps
        || a1[0].min(b1[0]) - a2[0].max(b2[0]) > local_eps
        || a2[1].min(b2[1]) - a1[1].max(b1[1]) > local_eps
        || a1[1].min(b1[1]) - a2[1].max(b2[1]) > local_eps
    {
        return false;
    }
    if l1 <= 1e-12 || l2 <= 1e-12 {
        let local_eps2 = local_eps * local_eps;
        let near = |p, a, b| {
            let d2 = point_seg_dist2(p, a, b);
            !d2.is_finite() || d2 <= local_eps2
        };
        return near(a2, a1, b1) || near(b2, a1, b1) || near(a1, a2, b2) || near(b1, a2, b2);
    }

    let s1 = orient2d_sign(a1, b1, a2, l1, local_eps);
    let s2 = orient2d_sign(a1, b1, b2, l1, local_eps);
    if (s1 > 0 && s2 > 0) || (s1 < 0 && s2 < 0) {
        return false;
    }
    let s3 = orient2d_sign(a2, b2, a1, l2, local_eps);
    let s4 = orient2d_sign(a2, b2, b1, l2, local_eps);
    if (s3 > 0 && s4 > 0) || (s3 < 0 && s4 < 0) {
        return false;
    }
    true
}

#[inline]
pub(super) fn point_seg_dist2(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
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

#[cfg(test)]
#[path = "simple_fast_tests.rs"]
mod fast_tests;
