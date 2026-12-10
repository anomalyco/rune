//! Bounded 2D uniform spatial-grid boundary simplicity verifier for direct stroke ribbons
//! ([`super::ribbon`]).
//!
//! Runs in `O(V)` expected time and `O(V)` memory on typical non-crossing strokes (smooth curves,
//! closed loops, and long parallel serpentines) with hard `O(V)` worst-case caps on cell-bucket
//! depth, total grid entries, and pair probes that fail closed (`false`) to the general planar
//! fallback rather than degrading to `Θ(V²)`.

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
const MAX_CELL_BUCKET: usize = 48;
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
    contour: u8,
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

/// Reused scratch buffers for [`boundary_is_simple`], owned by [`super::ribbon::RibbonScratch`].
pub(super) struct SimpleScratch {
    segs: Vec<BndSeg>,
    heads: Vec<u32>,
    entries: Vec<GridEntry>,
}

impl SimpleScratch {
    pub(super) const fn new() -> Self {
        Self { segs: Vec::new(), heads: Vec::new(), entries: Vec::new() }
    }

    pub(super) fn trim_retained(&mut self, max_verts: usize) {
        trim_vec(&mut self.segs, max_verts);
        trim_vec(&mut self.heads, max_verts.saturating_mul(4));
        trim_vec(&mut self.entries, max_verts.saturating_mul(4));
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
        let l1 = v1[0].hypot(v1[1]);
        let l2 = v2[0].hypot(v2[1]);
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
/// orientation and zero crossings, touches, or collinear foldbacks via a bounded 2D uniform
/// spatial grid hash (`O(V)` expected time, `O(V)` worst-case work cap with fail-closed fallback).
pub(super) fn boundary_is_simple(
    verts: &[[f32; 2]],
    bnd_a: &[usize],
    bnd_b: &[usize],
    scratch: &mut SimpleScratch,
) -> bool {
    if bnd_a.len() < 3 || (!bnd_b.is_empty() && bnd_b.len() < 3) {
        return false;
    }
    let total = bnd_a.len().saturating_add(bnd_b.len());
    if total >= u32::MAX as usize {
        return false;
    }

    let area_a = indexed_area2(verts, bnd_a);
    if !area_a.is_finite() {
        return false;
    }
    if bnd_b.is_empty() {
        if area_a <= MIN_AREA2 {
            return false;
        }
    } else {
        let area_b = indexed_area2(verts, bnd_b);
        if !area_b.is_finite()
            || area_a * area_b >= 0.0
            || area_a.abs() <= MIN_AREA2
            || area_b.abs() <= MIN_AREA2
            || area_a + area_b <= MIN_AREA2
        {
            return false;
        }
    }

    if ring_has_fold_back(verts, bnd_a) || (!bnd_b.is_empty() && ring_has_fold_back(verts, bnd_b)) {
        return false;
    }

    let SimpleScratch { segs, heads, entries } = scratch;
    segs.clear();
    segs.reserve(total);
    let mut bounds = [f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY];
    let mut sums = [0.0f64; 2];
    push_ring_segs(verts, bnd_a, 0, segs, &mut bounds, &mut sums);
    if !bnd_b.is_empty() {
        push_ring_segs(verts, bnd_b, 1, segs, &mut bounds, &mut sums);
    }

    if total <= DIRECT_PAIR_MAX_V {
        for i in 0..segs.len() {
            let si = segs[i];
            for sj in &segs[i + 1..] {
                if sj.max_x + TOUCH_EPS < si.min_x
                    || si.max_x + TOUCH_EPS < sj.min_x
                    || sj.max_y + TOUCH_EPS < si.min_y
                    || si.max_y + TOUCH_EPS < sj.min_y
                    || are_adjacent(si, *sj)
                {
                    continue;
                }
                if segments_touch_or_cross(si.a, si.b, sj.a, sj.b) {
                    return false;
                }
            }
        }
        return true;
    }

    let [min_x, max_x, min_y, max_y] = bounds;
    let v_f64 = total as f64;
    let bbox_w = (max_x - min_x).max(1e-6);
    let bbox_h = (max_y - min_y).max(1e-6);
    let cell_x = ((sums[0] / v_f64) * 1.5).max(bbox_w / v_f64).max(1e-6);
    let cell_y = ((sums[1] / v_f64) * 1.5).max(bbox_h / v_f64).max(1e-6);
    let (inv_cx, inv_cy) = (1.0 / cell_x, 1.0 / cell_y);

    let table_len = total.saturating_mul(4).clamp(64, 1 << 22).next_power_of_two();
    let mask = table_len - 1;
    heads.clear();
    heads.resize(table_len, EMPTY_LINK);
    entries.clear();
    let max_entries = total.saturating_mul(12).saturating_add(256).min((u32::MAX - 1) as usize);
    let max_checks = total.saturating_mul(64).saturating_add(512);
    let mut checks = 0usize;
    let segs: &[BndSeg] = segs;

    for (i, &si) in segs.iter().enumerate() {
        let fx0 = ((si.min_x - min_x - TOUCH_EPS) * inv_cx).floor();
        let fx1 = ((si.max_x - min_x + TOUCH_EPS) * inv_cx).floor();
        let fy0 = ((si.min_y - min_y - TOUCH_EPS) * inv_cy).floor();
        let fy1 = ((si.max_y - min_y + TOUCH_EPS) * inv_cy).floor();
        if !fx0.is_finite()
            || !fx1.is_finite()
            || !fy0.is_finite()
            || !fy1.is_finite()
            || fx0.abs() > MAX_GRID_COORD
            || fx1.abs() > MAX_GRID_COORD
            || fy0.abs() > MAX_GRID_COORD
            || fy1.abs() > MAX_GRID_COORD
        {
            return false;
        }
        let (x0, x1, y0, y1) = (fx0 as i32, fx1 as i32, fy0 as i32, fy1 as i32);
        let nx = i64::from(x1) - i64::from(x0) + 1;
        let ny = i64::from(y1) - i64::from(y0) + 1;
        let dx = si.b[0] - si.a[0];
        let dy = si.b[1] - si.a[1];

        if nx <= 1 || ny <= 1 || nx.saturating_mul(ny) <= 16 || (dx.abs() <= 1e-18 && dy.abs() <= 1e-18) {
            let remaining = (max_entries - entries.len()) as i64;
            if nx.saturating_mul(ny) > remaining {
                return false;
            }
            for gy in y0..=y1 {
                for gx in x0..=x1 {
                    if !visit_cell(segs, heads, entries, mask, max_entries, max_checks, &mut checks, i, si, gx, gy) {
                        return false;
                    }
                }
            }
        } else if ny <= nx && dy.abs() > 1e-18 {
            for gy in y0..=y1 {
                let slab_lo = min_y + f64::from(gy) * cell_y - TOUCH_EPS;
                let slab_hi = min_y + f64::from(gy + 1) * cell_y + TOUCH_EPS;
                let t0 = ((slab_lo - si.a[1]) / dy).clamp(0.0, 1.0);
                let t1 = ((slab_hi - si.a[1]) / dy).clamp(0.0, 1.0);
                let (xa, xb) = (si.a[0] + dx * t0, si.a[0] + dx * t1);
                let gx0 = (((xa.min(xb) - min_x - TOUCH_EPS) * inv_cx).floor() as i32).max(x0);
                let gx1 = (((xa.max(xb) - min_x + TOUCH_EPS) * inv_cx).floor() as i32).min(x1);
                for gx in gx0..=gx1 {
                    if !visit_cell(segs, heads, entries, mask, max_entries, max_checks, &mut checks, i, si, gx, gy) {
                        return false;
                    }
                }
            }
        } else if dx.abs() > 1e-18 {
            for gx in x0..=x1 {
                let slab_lo = min_x + f64::from(gx) * cell_x - TOUCH_EPS;
                let slab_hi = min_x + f64::from(gx + 1) * cell_x + TOUCH_EPS;
                let t0 = ((slab_lo - si.a[0]) / dx).clamp(0.0, 1.0);
                let t1 = ((slab_hi - si.a[0]) / dx).clamp(0.0, 1.0);
                let (ya, yb) = (si.a[1] + dy * t0, si.a[1] + dy * t1);
                let gy0 = (((ya.min(yb) - min_y - TOUCH_EPS) * inv_cy).floor() as i32).max(y0);
                let gy1 = (((ya.max(yb) - min_y + TOUCH_EPS) * inv_cy).floor() as i32).min(y1);
                for gy in gy0..=gy1 {
                    if !visit_cell(segs, heads, entries, mask, max_entries, max_checks, &mut checks, i, si, gx, gy) {
                        return false;
                    }
                }
            }
        } else {
            let remaining = (max_entries - entries.len()) as i64;
            if nx.saturating_mul(ny) > remaining {
                return false;
            }
            for gy in y0..=y1 {
                for gx in x0..=x1 {
                    if !visit_cell(segs, heads, entries, mask, max_entries, max_checks, &mut checks, i, si, gx, gy) {
                        return false;
                    }
                }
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

fn visit_cell(
    segs: &[BndSeg],
    heads: &mut [u32],
    entries: &mut Vec<GridEntry>,
    mask: usize,
    max_entries: usize,
    max_checks: usize,
    checks: &mut usize,
    i: usize,
    si: BndSeg,
    gx: i32,
    gy: i32,
) -> bool {
    if entries.len() >= max_entries {
        return false;
    }
    let slot = cell_hash(gx, gy, mask);
    let mut cur = heads[slot];
    let mut bucket_len = 0usize;
    while cur != EMPTY_LINK {
        *checks += 1;
        if *checks > max_checks {
            return false;
        }
        let e = entries[cur as usize];
        if e.gx == gx && e.gy == gy {
            bucket_len += 1;
            if bucket_len >= MAX_CELL_BUCKET {
                return false;
            }
            let sj = segs[e.seg as usize];
            if !(sj.max_x + TOUCH_EPS < si.min_x
                || si.max_x + TOUCH_EPS < sj.min_x
                || sj.max_y + TOUCH_EPS < si.min_y
                || si.max_y + TOUCH_EPS < sj.min_y
                || are_adjacent(si, sj))
                && segments_touch_or_cross(si.a, si.b, sj.a, sj.b)
            {
                return false;
            }
        }
        cur = e.next;
    }
    let new_idx = entries.len() as u32;
    entries.push(GridEntry { gx, gy, seg: i as u32, next: heads[slot] });
    heads[slot] = new_idx;
    true
}

fn push_ring_segs(
    verts: &[[f32; 2]],
    ring: &[usize],
    contour: u8,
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
        out.push(BndSeg {
            min_x,
            max_x,
            min_y,
            max_y,
            a,
            b,
            contour,
            edge: ei as u32,
            contour_len: n as u32,
        });
    }
}

fn segments_touch_or_cross(a1: [f64; 2], b1: [f64; 2], a2: [f64; 2], b2: [f64; 2]) -> bool {
    let d1 = [b1[0] - a1[0], b1[1] - a1[1]];
    let d2 = [b2[0] - a2[0], b2[1] - a2[1]];
    let l1 = d1[0].hypot(d1[1]);
    let l2 = d2[0].hypot(d2[1]);
    let local_eps = (l1.min(l2) * 1e-4).clamp(1e-12, TOUCH_EPS);
    let local_eps2 = local_eps * local_eps;
    if l1 > 1e-12 && l2 > 1e-12 {
        let denom = d1[0] * d2[1] - d1[1] * d2[0];
        if denom.abs() > 1e-12 * l1 * l2 {
            let diff = [a2[0] - a1[0], a2[1] - a1[1]];
            let t1 = (diff[0] * d2[1] - diff[1] * d2[0]) / denom;
            let t2 = (diff[0] * d1[1] - diff[1] * d1[0]) / denom;
            let dt1 = local_eps / l1;
            let dt2 = local_eps / l2;
            if t1 >= -dt1 && t1 <= 1.0 + dt1 && t2 >= -dt2 && t2 <= 1.0 + dt2 {
                return true;
            }
        }
    }
    point_seg_dist2(a2, a1, b1) <= local_eps2
        || point_seg_dist2(b2, a1, b1) <= local_eps2
        || point_seg_dist2(a1, a2, b2) <= local_eps2
        || point_seg_dist2(b1, a2, b2) <= local_eps2
}

#[inline]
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
