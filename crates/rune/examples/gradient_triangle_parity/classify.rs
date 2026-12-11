//! Conservative per-ear eligibility classifier proving byte-identical parity between
//! single-instance banded GPU rendering and legacy CPU-banded triangle emission.

use crate::legacy::{ClipVert, clip_poly_t, lerp_t_edge, sample_premul, tri_area2};

/// Conservative safety margin for subtriangle sliver/tip area checks (100x `AREA_EPS`).
const SAFE_TIP_AREA2: f32 = 1e-2;
/// Conservative safety margin for subtriangle edge length checks (100x `coincident`).
const SAFE_EDGE_LEN: f32 = 1e-3;
/// Base proximity tolerance (device px) for cut lines or mixed hard edges near pixel centres.
const PIXEL_CENTER_TOL: f32 = 1e-3;
/// Step cap for segment pixel-centre scanning; longer segments conservatively reject.
const MAX_SEGMENT_SCAN_STEPS: i64 = 4096;
/// Pixel-centre cap for clipped sub-fan AA apron verification; larger regions conservatively reject.
const MAX_APRON_SCAN_PIXELS: i64 = 64;

/// Exact reason an ear (or gradient op) was routed to legacy CPU-banded fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectReason {
    NotLinear,
    StopLayout,
    DegenerateAxis,
    OutOfStopRange,
    TransparentBand,
    SliverOrTipCull,
    SoftEdgeCutOrApron,
    CutOnPixelCenter,
    MixedHardEdgeSeam,
}

/// Per-reason rejection counters across a fixture or batch.
#[derive(Clone, Copy, Debug, Default)]
pub struct RejectCounts {
    pub not_linear: usize,
    pub stop_layout: usize,
    pub degenerate_axis: usize,
    pub out_of_stop_range: usize,
    pub transparent_band: usize,
    pub sliver_or_tip_cull: usize,
    pub soft_edge_cut_or_apron: usize,
    pub cut_on_pixel_center: usize,
    pub mixed_hard_edge_seam: usize,
}

impl RejectCounts {
    pub fn bump(&mut self, reason: RejectReason) {
        match reason {
            RejectReason::NotLinear => self.not_linear += 1,
            RejectReason::StopLayout => self.stop_layout += 1,
            RejectReason::DegenerateAxis => self.degenerate_axis += 1,
            RejectReason::OutOfStopRange => self.out_of_stop_range += 1,
            RejectReason::TransparentBand => self.transparent_band += 1,
            RejectReason::SliverOrTipCull => self.sliver_or_tip_cull += 1,
            RejectReason::SoftEdgeCutOrApron => self.soft_edge_cut_or_apron += 1,
            RejectReason::CutOnPixelCenter => self.cut_on_pixel_center += 1,
            RejectReason::MixedHardEdgeSeam => self.mixed_hard_edge_seam += 1,
        }
    }

    pub fn add_assign(&mut self, other: &Self) {
        self.not_linear += other.not_linear;
        self.stop_layout += other.stop_layout;
        self.degenerate_axis += other.degenerate_axis;
        self.out_of_stop_range += other.out_of_stop_range;
        self.transparent_band += other.transparent_band;
        self.sliver_or_tip_cull += other.sliver_or_tip_cull;
        self.soft_edge_cut_or_apron += other.soft_edge_cut_or_apron;
        self.cut_on_pixel_center += other.cut_on_pixel_center;
        self.mixed_hard_edge_seam += other.mixed_hard_edge_seam;
    }

    pub fn format_nonzero(&self) -> String {
        let pairs = [
            ("not_linear", self.not_linear),
            ("stop_layout", self.stop_layout),
            ("degenerate_axis", self.degenerate_axis),
            ("out_of_stop_range", self.out_of_stop_range),
            ("transparent_band", self.transparent_band),
            ("sliver_or_tip_cull", self.sliver_or_tip_cull),
            ("soft_edge_cut_or_apron", self.soft_edge_cut_or_apron),
            ("cut_on_pixel_center", self.cut_on_pixel_center),
            ("mixed_hard_edge_seam", self.mixed_hard_edge_seam),
        ];
        let mut parts = Vec::new();
        for (name, count) in pairs {
            if count > 0 {
                parts.push(format!("{name}={count}"));
            }
        }
        if parts.is_empty() { "none".to_string() } else { parts.join(", ") }
    }
}

/// Computes a conservative, ULP-scaled device-pixel precision margin for `f32` shader evaluation of
/// `t = dot(screen - p0, axis) * (1.0 / dot(axis, axis))` across the ear's padded bounding box.
///
/// At normal coordinate magnitudes this floors at [`PIXEL_CENTER_TOL`] (`1e-3 px`); at large
/// `p0` or `axis` magnitudes it grows linearly with `f32` ULP spacing so cut boundaries whose
/// shader `t` rounding can flip a pixel across a band cut are conservatively rejected.
pub fn cut_precision_tol_px(
    a: [f32; 2],
    b: [f32; 2],
    c: [f32; 2],
    p0: [f32; 2],
    axis: [f32; 2],
    len_px: f32,
) -> f32 {
    let len_px64 = f64::from(len_px);
    if !len_px64.is_finite() || len_px64 <= 0.0 {
        return f32::INFINITY;
    }
    let max_x = f64::from(a[0].abs().max(b[0].abs()).max(c[0].abs())) + 1.0;
    let max_y = f64::from(a[1].abs().max(b[1].abs()).max(c[1].abs())) + 1.0;
    let max_rel_x = max_x + f64::from(p0[0].abs());
    let max_rel_y = max_y + f64::from(p0[1].abs());
    let dot_bound = max_rel_x * f64::from(axis[0].abs()) + max_rel_y * f64::from(axis[1].abs());
    let eps = f64::from(f32::EPSILON);
    // 4 ULP bound for `screen - p0` subtraction + `dot(rel, axis)` rounding, plus
    // 8 ULP bound for `len_sq`, GPU `1.0 / len_sq`, `dot * rcp`, and `t * bands` scaling.
    let err_px = (4.0 * eps * dot_bound / len_px64) + (8.0 * eps * len_px64);
    if !err_px.is_finite() {
        return f32::INFINITY;
    }
    f64::from(PIXEL_CENTER_TOL).max(err_px) as f32
}

/// Returns `true` if any integer+0.5 pixel centre along segment `p..q` lies within `tol` px
/// of the line through `p` and `q`.
pub fn segment_hits_pixel_center(p: [f32; 2], q: [f32; 2], tol: f32) -> bool {
    if !tol.is_finite() || tol >= 0.5 {
        return true;
    }
    let (px0, py0) = (f64::from(p[0]), f64::from(p[1]));
    let (qx0, qy0) = (f64::from(q[0]), f64::from(q[1]));
    let dx = qx0 - px0;
    let dy = qy0 - py0;
    let len = dx.hypot(dy);
    if !len.is_finite() {
        return true;
    }
    if len <= 1e-6 {
        return false;
    }
    let tol64 = f64::from(tol);
    if dy.abs() <= 1e-6 {
        let v = py0 - 0.5;
        return (v - v.round()).abs() < tol64;
    }
    if dx.abs() <= 1e-6 {
        let v = px0 - 0.5;
        return (v - v.round()).abs() < tol64;
    }
    let inv_len = 1.0 / len;
    let pad = 0.5 + tol64;
    if dx.abs() >= dy.abs() {
        let y_lo = py0.min(qy0) - pad;
        let y_hi = py0.max(qy0) + pad;
        let ix0 = (px0.min(qx0) - pad).floor() as i64;
        let ix1 = (px0.max(qx0) + pad).ceil() as i64;
        if ix1.saturating_sub(ix0) > MAX_SEGMENT_SCAN_STEPS {
            return true;
        }
        let slope = dy / dx;
        for ix in ix0..=ix1 {
            let px = ix as f64 + 0.5;
            let y_on_line = py0 + (px - px0) * slope;
            if y_on_line < y_lo || y_on_line > y_hi {
                continue;
            }
            let py = (y_on_line - 0.5).round() + 0.5;
            let dist = ((px - px0) * dy - (py - py0) * dx).abs() * inv_len;
            if dist < tol64 {
                return true;
            }
        }
    } else {
        let x_lo = px0.min(qx0) - pad;
        let x_hi = px0.max(qx0) + pad;
        let iy0 = (py0.min(qy0) - pad).floor() as i64;
        let iy1 = (py0.max(qy0) + pad).ceil() as i64;
        if iy1.saturating_sub(iy0) > MAX_SEGMENT_SCAN_STEPS {
            return true;
        }
        let inv_slope = dx / dy;
        for iy in iy0..=iy1 {
            let py = iy as f64 + 0.5;
            let x_on_line = px0 + (py - py0) * inv_slope;
            if x_on_line < x_lo || x_on_line > x_hi {
                continue;
            }
            let px = (x_on_line - 0.5).round() + 0.5;
            let dist = ((px - px0) * dy - (py - py0) * dx).abs() * inv_len;
            if dist < tol64 {
                return true;
            }
        }
    }
    false
}

/// Checks whether an interior cut `cut` passes within `tol` px of a pixel centre inside ear
/// `(a, b, c)`'s cut chord.
fn cut_hits_pixel_center_in_ear(
    verts: [([f32; 2], f32); 3],
    p0: [f32; 2],
    axis: [f32; 2],
    cut: f32,
    tol: f32,
) -> bool {
    if !tol.is_finite() || tol >= 0.5 {
        return true;
    }
    if axis[0].abs() <= 1e-6 {
        let y_cut = f64::from(p0[1]) + f64::from(axis[1]) * f64::from(cut);
        let v = y_cut - 0.5;
        return (v - v.round()).abs() < f64::from(tol);
    }
    if axis[1].abs() <= 1e-6 {
        let x_cut = f64::from(p0[0]) + f64::from(axis[0]) * f64::from(cut);
        let v = x_cut - 0.5;
        return (v - v.round()).abs() < f64::from(tol);
    }
    let mut hits = [[0.0f32; 2]; 2];
    let mut n = 0usize;
    for i in 0..3 {
        let (p_i, t_i) = verts[i];
        let (p_j, t_j) = verts[(i + 1) % 3];
        if (t_i < cut && t_j > cut) || (t_i > cut && t_j < cut) {
            let va = ClipVert { p: p_i, t: t_i, edge_aa: false };
            let vb = ClipVert { p: p_j, t: t_j, edge_aa: false };
            if n < 2 {
                hits[n] = lerp_t_edge(va, vb, cut);
                n += 1;
            }
        }
    }
    n != 2 || segment_hits_pixel_center(hits[0], hits[1], tol)
}

/// Clips a convex polygon against the closed half-plane `nx * x + ny * y + d >= 0`.
fn clip_half_plane(poly: &[[f64; 2]], nx: f64, ny: f64, d: f64) -> Vec<[f64; 2]> {
    if poly.len() < 3 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(poly.len() + 1);
    let mut cur = poly[poly.len() - 1];
    let mut cur_v = nx * cur[0] + ny * cur[1] + d;
    for &nxt in poly {
        let nxt_v = nx * nxt[0] + ny * nxt[1] + d;
        if cur_v >= 0.0 {
            if nxt_v >= 0.0 {
                out.push(nxt);
            } else {
                let s = cur_v / (cur_v - nxt_v);
                out.push([cur[0] + (nxt[0] - cur[0]) * s, cur[1] + (nxt[1] - cur[1]) * s]);
            }
        } else if nxt_v >= 0.0 {
            let s = cur_v / (cur_v - nxt_v);
            out.push([cur[0] + (nxt[0] - cur[0]) * s, cur[1] + (nxt[1] - cur[1]) * s]);
            out.push(nxt);
        }
        cur = nxt;
        cur_v = nxt_v;
    }
    out
}

/// Returns `true` if any integer+0.5 pixel centre lies inside the convex polygon `reg`
/// defined by `planes` (`[nx, ny, d]` with `nx * x + ny * y + d >= 0`).
fn region_has_pixel_center(reg: &[[f64; 2]], planes: &[[f64; 3]]) -> bool {
    if reg.len() < 3 {
        return false;
    }
    let (mut x0, mut x1) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut y0, mut y1) = (f64::INFINITY, f64::NEG_INFINITY);
    for &pt in reg {
        if !pt[0].is_finite() || !pt[1].is_finite() {
            return true;
        }
        x0 = x0.min(pt[0]);
        x1 = x1.max(pt[0]);
        y0 = y0.min(pt[1]);
        y1 = y1.max(pt[1]);
    }
    let ix0 = (x0 - 0.5).ceil() as i64;
    let ix1 = (x1 - 0.5).floor() as i64;
    let iy0 = (y0 - 0.5).ceil() as i64;
    let iy1 = (y1 - 0.5).floor() as i64;
    if ix0 > ix1 || iy0 > iy1 {
        return false;
    }
    let w = ix1.saturating_sub(ix0).saturating_add(1);
    let h = iy1.saturating_sub(iy0).saturating_add(1);
    if w.saturating_mul(h) > MAX_APRON_SCAN_PIXELS {
        return true;
    }
    for iy in iy0..=iy1 {
        let py = iy as f64 + 0.5;
        for ix in ix0..=ix1 {
            let px = ix as f64 + 0.5;
            if planes.iter().all(|p| p[0] * px + p[1] * py + p[2] >= 0.0) {
                return true;
            }
        }
    }
    false
}

/// Checks whether the legacy clipped band quad's internal fan diagonal (`poly[0] -> poly[2]`)
/// can alter pixel-centre AA coverage relative to the unclipped ear.
///
/// Even when a soft contour edge does not cross any interior cut, clipping the ear against an
/// adjacent cut produces a 4-vertex quad split by an internal hard fan diagonal. A pixel centre
/// in the soft edge's `±0.5 px` AA apron can then either:
/// 1. fall into the fan sub-triangle lacking that soft edge (getting coverage `1.0` instead of
///    `d + 0.5`, e.g. `(9.5, 2.5)` on the `(2.0, 2.125)` 8x8 square), or
/// 2. fall into the outward AA apron on the fan sub-triangle's side outside a replaced hard edge
///    (getting non-zero legacy coverage where the whole ear clips it to `0.0`).
fn fan_diagonal_touches_soft_apron(
    a: [f32; 2],
    b: [f32; 2],
    c: [f32; 2],
    aa: u32,
    ta: f32,
    tb: f32,
    tc: f32,
    cut: f32,
    keep_ge: bool,
    tol: f32,
) -> bool {
    let base = [
        ClipVert { p: a, t: ta, edge_aa: (aa & 1) != 0 },
        ClipVert { p: b, t: tb, edge_aa: (aa & 2) != 0 },
        ClipVert { p: c, t: tc, edge_aa: (aa & 4) != 0 },
    ];
    let mut poly = Vec::with_capacity(8);
    let clean = clip_poly_t(&base, &mut poly, cut, keep_ge);
    if !clean || poly.len() > 4 {
        return true;
    }
    if poly.len() < 4 {
        return false;
    }
    let (q0, q1, q2, q3) = (poly[0], poly[1], poly[2], poly[3]);
    let (q0x, q0y) = (f64::from(q0.p[0]), f64::from(q0.p[1]));
    let (q1x, q1y) = (f64::from(q1.p[0]), f64::from(q1.p[1]));
    let (q2x, q2y) = (f64::from(q2.p[0]), f64::from(q2.p[1]));
    let (q3x, q3y) = (f64::from(q3.p[0]), f64::from(q3.p[1]));
    let (dx, dy) = (q2x - q0x, q2y - q0y);
    let dl = dx.hypot(dy);
    if !dl.is_finite() || dl <= 1e-6 {
        return true;
    }
    let (dnx, dny) = (-dy / dl, dx / dl);
    let sign_q1 = (q1x - q0x) * dnx + (q1y - q0y) * dny;
    let sign_q3 = (q3x - q0x) * dnx + (q3y - q0y) * dny;
    if sign_q1 * sign_q3 >= 0.0 {
        return true;
    }

    let raw_tri_edges = [
        (a, b, c, (aa & 1) != 0),
        (b, c, a, (aa & 2) != 0),
        (c, a, b, (aa & 4) != 0),
    ];
    let mut tri_edges = [([0.0f64; 2], 0.0f64, 0.0f64, false); 3];
    for (idx, (u, v, opp, is_soft)) in raw_tri_edges.into_iter().enumerate() {
        let (ux, uy) = (f64::from(u[0]), f64::from(u[1]));
        let (tex, tey) = (f64::from(v[0]) - ux, f64::from(v[1]) - uy);
        let tel = tex.hypot(tey);
        if !tel.is_finite() || tel <= 1e-6 {
            return true;
        }
        let mut tnx = -tey / tel;
        let mut tny = tex / tel;
        if (f64::from(opp[0]) - ux) * tnx + (f64::from(opp[1]) - uy) * tny < 0.0 {
            tnx = -tnx;
            tny = -tny;
        }
        tri_edges[idx] = ([ux, uy], tnx, tny, is_soft);
    }

    let cx = (q0x + q1x + q2x + q3x) * 0.25;
    let cy = (q0y + q1y + q2y + q3y) * 0.25;
    let tol64 = f64::from(tol);
    let quad_edges = [
        ([q0x, q0y], [q1x, q1y], q0.edge_aa, sign_q1, sign_q3),
        ([q1x, q1y], [q2x, q2y], q1.edge_aa, sign_q1, sign_q3),
        ([q2x, q2y], [q3x, q3y], q2.edge_aa, sign_q3, sign_q1),
        ([q3x, q3y], [q0x, q0y], q3.edge_aa, sign_q3, sign_q1),
    ];

    for (u, v, is_soft, own_sign, opp_sign) in quad_edges {
        if !is_soft {
            continue;
        }
        let (ex, ey) = (v[0] - u[0], v[1] - u[1]);
        let el = ex.hypot(ey);
        if !el.is_finite() || el <= 1e-6 {
            return true;
        }
        let (ux, uy) = (ex / el, ey / el);
        let mut nx = -uy;
        let mut ny = ux;
        if (cx - u[0]) * nx + (cy - u[1]) * ny < 0.0 {
            nx = -nx;
            ny = -ny;
        }
        let h = 0.5 + tol64;
        let (s0, s1) = (-tol64, el + tol64);
        let rect = [
            [u[0] + s0 * ux - h * nx, u[1] + s0 * uy - h * ny],
            [u[0] + s1 * ux - h * nx, u[1] + s1 * uy - h * ny],
            [u[0] + s1 * ux + h * nx, u[1] + s1 * uy + h * ny],
            [u[0] + s0 * ux + h * nx, u[1] + s0 * uy + h * ny],
        ];
        let u_dot_n = nx * u[0] + ny * u[1];
        let u_dot_u = ux * u[0] + uy * u[1];
        let rect_planes = [
            [nx, ny, -u_dot_n + h],
            [-nx, -ny, u_dot_n + h],
            [ux, uy, -u_dot_u - s0],
            [-ux, -uy, u_dot_u + s1],
        ];

        // 1. Inward/outward mismatch on the missing sub-triangle's side of diagonal `q0 -> q2`.
        {
            let sgn = if opp_sign >= 0.0 { 1.0 } else { -1.0 };
            let (fnx, fny) = (dnx * sgn, dny * sgn);
            let fd = -(fnx * q0x + fny * q0y) + tol64;
            let mut reg = clip_half_plane(&rect, fnx, fny, fd);
            let mut planes = Vec::with_capacity(8);
            planes.extend_from_slice(&rect_planes);
            planes.push([fnx, fny, fd]);
            for &(tu, tnx, tny, te_soft) in &tri_edges {
                let pad = (if te_soft { 0.5 } else { 0.0 }) + tol64;
                let td = -(tnx * tu[0] + tny * tu[1]) + pad;
                reg = clip_half_plane(&reg, tnx, tny, td);
                planes.push([tnx, tny, td]);
                if reg.len() < 3 {
                    break;
                }
            }
            if region_has_pixel_center(&reg, &planes) {
                return true;
            }
        }

        // 2. Outward-apron leak on `T_with_E`'s side of diagonal `q0 -> q2` outside a replaced hard edge.
        {
            let sgn = if own_sign >= 0.0 { 1.0 } else { -1.0 };
            let (fnx, fny) = (dnx * sgn, dny * sgn);
            let fd = -(fnx * q0x + fny * q0y) + tol64;
            let out_plane = [-nx, -ny, u_dot_n + tol64];
            for (ei, &(tu, tnx, tny, te_soft)) in tri_edges.iter().enumerate() {
                if te_soft {
                    continue;
                }
                let outside_te = [-tnx, -tny, (tnx * tu[0] + tny * tu[1]) + tol64];
                let mut reg = clip_half_plane(&rect, fnx, fny, fd);
                reg = clip_half_plane(&reg, out_plane[0], out_plane[1], out_plane[2]);
                reg = clip_half_plane(&reg, outside_te[0], outside_te[1], outside_te[2]);
                let mut planes = Vec::with_capacity(9);
                planes.extend_from_slice(&rect_planes);
                planes.push([fnx, fny, fd]);
                planes.push(out_plane);
                planes.push(outside_te);
                for (ej, &(ou, onx, ony, oe_soft)) in tri_edges.iter().enumerate() {
                    if ej == ei {
                        continue;
                    }
                    let pad = (if oe_soft { 0.5 } else { 0.0 }) + tol64;
                    let td = -(onx * ou[0] + ony * ou[1]) + pad;
                    reg = clip_half_plane(&reg, onx, ony, td);
                    planes.push([onx, ony, td]);
                    if reg.len() < 3 {
                        break;
                    }
                }
                if region_has_pixel_center(&reg, &planes) {
                    return true;
                }
            }
        }
    }
    false
}

/// Conservative per-ear eligibility check guarding single-instance banded GPU rendering against
/// out-of-range stops, transparent bands, sliver/tip culls, `f32` ULP cut-line drift, soft-edge
/// cut intersections, and clipped sub-fan AA apron mismatches.
pub fn classify_ear(
    a: [f32; 2],
    b: [f32; 2],
    c: [f32; 2],
    aa: u32,
    ta: f32,
    tb: f32,
    tc: f32,
    p0: [f32; 2],
    axis: [f32; 2],
    len_sq: f32,
    len_px: f32,
    cuts: &[f32],
    stops: &[(f32, [f32; 4])],
) -> Result<(), RejectReason> {
    let t_min = ta.min(tb).min(tc);
    let t_max = ta.max(tb).max(tc);
    if t_min < 0.0 || t_max > 1.0 {
        return Err(RejectReason::OutOfStopRange);
    }

    let inv_len_sq = 1.0 / len_sq;
    if !len_sq.is_finite() || !inv_len_sq.is_finite() || inv_len_sq == 0.0 {
        return Err(RejectReason::DegenerateAxis);
    }

    let area2 = tri_area2(a, b, c).abs();
    let e_ab = (b[0] - a[0]).hypot(b[1] - a[1]);
    let e_bc = (c[0] - b[0]).hypot(c[1] - b[1]);
    let e_ca = (a[0] - c[0]).hypot(a[1] - c[1]);
    if area2 < SAFE_TIP_AREA2 || e_ab < SAFE_EDGE_LEN || e_bc < SAFE_EDGE_LEN || e_ca < SAFE_EDGE_LEN {
        return Err(RejectReason::SliverOrTipCull);
    }

    let bands = cuts.len().saturating_sub(1);
    let start_seg = cuts.partition_point(|&v| v <= t_min).saturating_sub(1);
    for k in start_seg..bands {
        let lo = cuts[k];
        let hi = cuts[k + 1];
        if lo >= t_max {
            break;
        }
        if hi <= t_min {
            continue;
        }
        if sample_premul(stops, (lo + hi) * 0.5)[3] <= 0.0005 {
            return Err(RejectReason::TransparentBand);
        }
    }

    let cut_tol_px = cut_precision_tol_px(a, b, c, p0, axis, len_px);
    if !cut_tol_px.is_finite() {
        return Err(RejectReason::CutOnPixelCenter);
    }
    let dt_tol = cut_tol_px / len_px;

    // Sort vertices by t for closed-form tip-triangle area and edge-length checks.
    let mut ordered = [(a, ta), (b, tb), (c, tc)];
    ordered.sort_unstable_by(|u, v| u.1.total_cmp(&v.1));
    let (p_lo, t0) = ordered[0];
    let (p_mid, t1) = ordered[1];
    let (p_hi, t2) = ordered[2];
    let min_e_lo = (p_mid[0] - p_lo[0])
        .hypot(p_mid[1] - p_lo[1])
        .min((p_hi[0] - p_lo[0]).hypot(p_hi[1] - p_lo[1]));
    let min_e_hi = (p_mid[0] - p_hi[0])
        .hypot(p_mid[1] - p_hi[1])
        .min((p_lo[0] - p_hi[0]).hypot(p_lo[1] - p_hi[1]));

    let interior_cuts = if cuts.len() > 2 { &cuts[1..cuts.len() - 1] } else { &[] };
    let mut first_cut_in: Option<f32> = None;
    let mut last_cut_in: Option<f32> = None;
    let mid_tol_px = 1e-2_f32.max(cut_tol_px);

    for &cut in interior_cuts {
        if cut < t0 - dt_tol || cut > t2 + dt_tol {
            continue;
        }
        // Reject when an interior cut sits within the ULP precision margin outside [t0, t2],
        // since shader `t` rounding can flip an edge pixel across that cut.
        if cut <= t0 || cut >= t2 {
            return Err(RejectReason::CutOnPixelCenter);
        }
        if first_cut_in.is_none() {
            first_cut_in = Some(cut);
        }
        last_cut_in = Some(cut);
        if cut_tol_px >= 0.5 {
            return Err(RejectReason::CutOnPixelCenter);
        }
        if (cut - t1).abs() * len_px < mid_tol_px {
            return Err(RejectReason::SliverOrTipCull);
        }
        if cut < t1 {
            let d0 = cut - t0;
            let dt01 = t1 - t0;
            let dt02 = t2 - t0;
            if dt01 <= 1e-6 || dt02 <= 1e-6 {
                return Err(RejectReason::SliverOrTipCull);
            }
            let frac = d0 / dt01;
            let tip_area2 = area2 * frac * (d0 / dt02);
            if tip_area2 < SAFE_TIP_AREA2 || frac * min_e_lo < SAFE_EDGE_LEN {
                return Err(RejectReason::SliverOrTipCull);
            }
        } else {
            let d2 = t2 - cut;
            let dt12 = t2 - t1;
            let dt02 = t2 - t0;
            if dt12 <= 1e-6 || dt02 <= 1e-6 {
                return Err(RejectReason::SliverOrTipCull);
            }
            let frac = d2 / dt12;
            let tip_area2 = area2 * frac * (d2 / dt02);
            if tip_area2 < SAFE_TIP_AREA2 || frac * min_e_hi < SAFE_EDGE_LEN {
                return Err(RejectReason::SliverOrTipCull);
            }
        }
        if cut_hits_pixel_center_in_ear([(a, ta), (b, tb), (c, tc)], p0, axis, cut, cut_tol_px) {
            return Err(RejectReason::CutOnPixelCenter);
        }
    }

    // Soft AA boundary edge check: no soft contour edge (including edges parallel to the
    // gradient axis) may cross an interior cut or let its `±0.5 px` AA apron cross an interior cut.
    let edges = [(a, b, c, ta, tb, 1u32), (b, c, a, tb, tc, 2u32), (c, a, b, tc, ta, 4u32)];
    for (u, v, opp, tu, tv, bit) in edges {
        if (aa & bit) == 0 {
            continue;
        }
        let ex = v[0] - u[0];
        let ey = v[1] - u[1];
        let el = ex.hypot(ey);
        if el <= 1e-5 {
            return Err(RejectReason::SliverOrTipCull);
        }
        let mut nx = -ey / el;
        let mut ny = ex / el;
        if (opp[0] - u[0]) * nx + (opp[1] - u[1]) * ny < 0.0 {
            nx = -nx;
            ny = -ny;
        }
        let out_dot = (nx * axis[0] + ny * axis[1]).abs();
        let dt_apron = ((0.5 + cut_tol_px) * out_dot / len_sq) + dt_tol;
        let lo_t = tu.min(tv) - dt_apron;
        let hi_t = tu.max(tv) + dt_apron;
        if interior_cuts.iter().any(|&cut| lo_t <= cut && cut <= hi_t) {
            return Err(RejectReason::SoftEdgeCutOrApron);
        }
    }

    // Clipped sub-fan AA apron check: when an ear has a soft contour edge and crosses an interior
    // cut, the band containing that soft edge clips to a 4-vertex quad whose internal hard fan
    // diagonal can alter pixel-centre AA coverage inside the soft edge's `±0.5 px` apron.
    if (aa & 7) != 0 {
        if let (Some(first_cut), Some(last_cut)) = (first_cut_in, last_cut_in) {
            let touches = if first_cut > t1 {
                fan_diagonal_touches_soft_apron(a, b, c, aa, ta, tb, tc, first_cut, false, cut_tol_px)
            } else if last_cut < t1 {
                fan_diagonal_touches_soft_apron(a, b, c, aa, ta, tb, tc, last_cut, true, cut_tol_px)
            } else {
                true
            };
            if touches {
                return Err(RejectReason::SoftEdgeCutOrApron);
            }
        }
    }

    Ok(())
}