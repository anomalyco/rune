//! Prepared per-instance CPU rasterizers for `Kind::Segment` and `Kind::Triangle`.
//!
//! Both kinds appear tens to hundreds of thousands of times in dense vector canvases (for example,
//! architectural floor plans). Hoisting edge normals, lengths, and direction vectors out of the
//! per-pixel loop, narrowing each scanline to a conservative `f64` X band, and filling provably
//! constant interiors with `put_span` removes redundant `sqrt`/division work and empty AABB pixels
//! while keeping every shaded edge pixel bit-identical to `shade::boxes`.

use super::Painter;
use super::segments::row_segments;
use super::super::shade::Clip;
use rune_paint::{Instance, Kind, shader_consts};

#[inline]
fn empty_interval(lo: f64, hi: f64) -> bool {
    lo.is_nan() || hi.is_nan() || lo > hi
}

/// Narrows `[lo_x, hi_x]` to where `min_v <= coeff * x + offset <= max_v`.
/// Non-finite inputs leave the interval unchanged so degenerate cases fall through to exact shading.
#[inline]
fn clamp_band(lo_x: &mut f64, hi_x: &mut f64, coeff: f64, offset: f64, min_v: f64, max_v: f64) {
    if !coeff.is_finite() || !offset.is_finite() || !min_v.is_finite() || !max_v.is_finite() {
        return;
    }
    if coeff == 0.0 {
        if offset < min_v || offset > max_v {
            *lo_x = f64::INFINITY;
            *hi_x = f64::NEG_INFINITY;
        }
        return;
    }
    let a = (min_v - offset) / coeff;
    let b = (max_v - offset) / coeff;
    if !a.is_finite() || !b.is_finite() {
        return;
    }
    let (lo, hi) = if coeff > 0.0 { (a, b) } else { (b, a) };
    *lo_x = lo_x.max(lo);
    *hi_x = hi_x.min(hi);
}

/// Narrows `[lo_x, hi_x]` to the half-space `coeff * x + offset >= rhs`.
#[inline]
fn clamp_ge(lo_x: &mut f64, hi_x: &mut f64, coeff: f64, offset: f64, rhs: f64) {
    if !coeff.is_finite() || !offset.is_finite() || !rhs.is_finite() {
        return;
    }
    if coeff == 0.0 {
        if offset < rhs {
            *lo_x = f64::INFINITY;
            *hi_x = f64::NEG_INFINITY;
        }
        return;
    }
    let cut = (rhs - offset) / coeff;
    if !cut.is_finite() {
        return;
    }
    if coeff > 0.0 {
        *lo_x = lo_x.max(cut);
    } else {
        *hi_x = hi_x.min(cut);
    }
}

/// Converts a continuous pixel-centre interval `[lo, hi]` into integer pixel indices `[sx, ex)`
/// within `x0..x1`.
#[inline]
fn f64_centres(lo: f64, hi: f64, x0: u32, x1: u32) -> (u32, u32) {
    if empty_interval(lo, hi) {
        return (x1, x1);
    }
    let a = (lo - 0.5).ceil().clamp(f64::from(x0), f64::from(x1)) as u32;
    let b = ((hi - 0.5).floor() + 1.0).clamp(f64::from(a), f64::from(x1)) as u32;
    (a, b)
}

enum Prep<T> {
    Ready(T),
    Empty,
    Fallback,
}

struct PreparedSegment {
    a: [f32; 2],
    w: f32,
    weight: f32,
    len: f32,
    half_len: f32,
    dir: [f32; 2],
    round: bool,
    short: bool,
    horizontal: bool,
}

impl PreparedSegment {
    fn new(i: &Instance) -> Prep<Self> {
        let a = [i.radii[0], i.radii[1]];
        let b = [i.radii[2], i.radii[3]];
        let hw = i.params[0];
        if !a[0].is_finite()
            || !a[1].is_finite()
            || !b[0].is_finite()
            || !b[1].is_finite()
            || !hw.is_finite()
            || !i.fill.iter().all(|v| v.is_finite())
        {
            return Prep::Fallback;
        }
        let round = i.params[2] > shader_consts::FLAG_ON_THRESHOLD;
        let w = hw.max(0.5);
        let weight = (hw * 2.0).min(1.0);
        if weight == 0.0 {
            return Prep::Empty;
        }
        let ab = [b[0] - a[0], b[1] - a[1]];
        let len = (ab[0] * ab[0] + ab[1] * ab[1]).sqrt();
        if !len.is_finite() {
            return Prep::Empty;
        }
        if len < shader_consts::SEGMENT_MIN_LEN {
            if !round {
                return Prep::Empty;
            }
            return Prep::Ready(Self {
                a,
                w,
                weight,
                len,
                half_len: 0.0,
                dir: [0.0, 0.0],
                round: true,
                short: true,
                horizontal: false,
            });
        }
        let dir = [ab[0] / len, ab[1] / len];
        let horizontal = dir[1] == 0.0 && dir[0].abs() == 1.0;
        Prep::Ready(Self {
            a,
            w,
            weight,
            len,
            half_len: len * 0.5,
            dir,
            round,
            short: false,
            horizontal,
        })
    }

    #[inline]
    fn eval(&self, px: f32, apy: f32) -> f32 {
        let apx = px - self.a[0];
        let d = if self.short {
            (apx * apx + apy * apy).sqrt() - self.w
        } else {
            let along = apx * self.dir[0] + apy * self.dir[1];
            if self.round {
                let t = along.clamp(0.0, self.len);
                let (dx, dy) = (apx - self.dir[0] * t, apy - self.dir[1] * t);
                (dx * dx + dy * dy).sqrt() - self.w
            } else {
                let across = (self.dir[0] * apy - self.dir[1] * apx).abs();
                let q0 = (along - self.half_len).abs() - self.half_len;
                let q1 = across - self.w;
                let (mx, my) = (q0.max(0.0), q1.max(0.0));
                q0.max(q1).min(0.0) + (mx * mx + my * my).sqrt()
            }
        };
        (0.5 - d).clamp(0.0, 1.0) * self.weight
    }

    /// Returns `(outer_x, inner_solid_x, span_color)` for scanline centre `py` within `x0..x1`.
    /// Pixels outside `outer_x` have guaranteed zero coverage; pixels inside `inner_solid_x`
    /// (already intersected with `whole`) have constant coverage giving `span_color`.
    #[inline]
    fn row_bounds(
        &self,
        py: f32,
        apy: f32,
        x0: u32,
        x1: u32,
        whole: (f32, f32),
        fill: [f32; 4],
    ) -> ((u32, u32), (u32, u32), [f32; 4]) {
        if x0 >= x1 {
            return ((x1, x1), (x1, x1), fill);
        }
        let ax = f64::from(self.a[0]);
        let apy64 = f64::from(py) - f64::from(self.a[1]);
        let max_apx = (f64::from(x0) + 0.5 - ax).abs().max((f64::from(x1) - 0.5 - ax).abs());
        let w64 = f64::from(self.w);
        let len64 = f64::from(self.len);
        let pad = 1e-3 + 8e-6 * (max_apx + apy64.abs() + len64 + w64);
        if !pad.is_finite() {
            return ((x0, x1), (x1, x1), fill);
        }

        if self.short {
            let reach = w64 + 0.5 + pad;
            let outer_rem = reach * reach - apy64 * apy64;
            if outer_rem < 0.0 {
                return ((x1, x1), (x1, x1), fill);
            }
            let outer = if outer_rem.is_finite() {
                let dx = outer_rem.sqrt();
                f64_centres(ax - dx - 1e-3, ax + dx + 1e-3, x0, x1)
            } else {
                (x0, x1)
            };
            let inner = if self.weight == 1.0 && whole.0 <= whole.1 {
                let ir = w64 - 0.5 - pad;
                let inner_rem = ir * ir - apy64 * apy64;
                if ir > 0.0 && inner_rem > 0.0 && inner_rem.is_finite() {
                    let dx = inner_rem.sqrt();
                    let lo = (ax - dx + 1e-3).max(f64::from(whole.0));
                    let hi = (ax + dx - 1e-3).min(f64::from(whole.1));
                    f64_centres(lo, hi, outer.0, outer.1)
                } else {
                    (outer.1, outer.1)
                }
            } else {
                (outer.1, outer.1)
            };
            return (outer, inner, fill);
        }

        if self.horizontal {
            let across = (self.dir[0] * apy).abs();
            let reach = w64 + 0.5 + pad;
            if f64::from(across) > reach {
                return ((x1, x1), (x1, x1), fill);
            }
            let (min_x, max_x) = if self.dir[0] > 0.0 {
                (ax, ax + len64)
            } else {
                (ax - len64, ax)
            };
            let cap_out = if self.round { reach } else { 0.5 + pad };
            let outer = f64_centres(min_x - cap_out - 1e-3, max_x + cap_out + 1e-3, x0, x1);
            if outer.0 >= outer.1 {
                return (outer, (outer.1, outer.1), fill);
            }
            if self.weight > 0.0 {
                let d_row = if self.round {
                    (apy * apy).sqrt() - self.w
                } else {
                    let q1 = across - self.w;
                    let my = q1.max(0.0);
                    q1.min(0.0) + (my * my).sqrt()
                };
                let row_cov = (0.5 - d_row).clamp(0.0, 1.0) * self.weight;
                if row_cov > 0.0 {
                    let cap_in = if self.round {
                        pad
                    } else {
                        (w64 - f64::from(across)).max(0.0) + pad
                    };
                    let span_lo = min_x + cap_in;
                    let span_hi = max_x - cap_in;
                    if span_lo <= span_hi && whole.0 <= whole.1 {
                        let lo = span_lo.max(f64::from(whole.0));
                        let hi = span_hi.min(f64::from(whole.1));
                        let inner = f64_centres(lo, hi, outer.0, outer.1);
                        if inner.1 > inner.0 {
                            return (outer, inner, fill.map(|v| v * row_cov));
                        }
                    }
                }
            }
            return (outer, (outer.1, outer.1), fill);
        }

        let dx = f64::from(self.dir[0]);
        let dy = f64::from(self.dir[1]);
        let r_pad = w64 + 0.5 + pad;
        let (along_lo, along_hi) = if self.round {
            (-r_pad, len64 + r_pad)
        } else {
            (-0.5 - pad, len64 + 0.5 + pad)
        };
        let mut lo_x = f64::from(x0) + 0.5 - ax;
        let mut hi_x = f64::from(x1 - 1) + 0.5 - ax;
        clamp_band(&mut lo_x, &mut hi_x, -dy, dx * apy64, -r_pad, r_pad);
        clamp_band(&mut lo_x, &mut hi_x, dx, dy * apy64, along_lo, along_hi);
        let outer = f64_centres(ax + lo_x - 1e-3, ax + hi_x + 1e-3, x0, x1);
        if outer.0 >= outer.1 {
            return (outer, (outer.1, outer.1), fill);
        }
        let inner = if self.weight == 1.0 && whole.0 <= whole.1 {
            let ir = w64 - 0.5 - pad;
            let (in_lo, in_hi) = if self.round {
                (pad, len64 - pad)
            } else {
                (0.5 + pad, len64 - 0.5 - pad)
            };
            if ir > 0.0 && in_lo <= in_hi {
                let mut ilo = (f64::from(outer.0) + 0.5).max(f64::from(whole.0)) - ax;
                let mut ihi = (f64::from(outer.1 - 1) + 0.5).min(f64::from(whole.1)) - ax;
                clamp_band(&mut ilo, &mut ihi, -dy, dx * apy64, -ir, ir);
                clamp_band(&mut ilo, &mut ihi, dx, dy * apy64, in_lo, in_hi);
                f64_centres(ax + ilo + 1e-3, ax + ihi - 1e-3, outer.0, outer.1)
            } else {
                (outer.1, outer.1)
            }
        } else {
            (outer.1, outer.1)
        };
        (outer, inner, fill)
    }
}

struct TriEdge {
    a: [f32; 2],
    e: [f32; 2],
    aa: bool,
    n: [f32; 2],
    s: f32,
    len2: f32,
    lo: [f32; 2],
    oe: [f32; 2],
    side_pos: bool,
}

impl TriEdge {
    fn new(a: [f32; 2], b: [f32; 2], c: [f32; 2], aa: bool) -> Option<Self> {
        let e = [b[0] - a[0], b[1] - a[1]];
        let l2 = e[0] * e[0] + e[1] * e[1];
        let l = l2.sqrt().max(shader_consts::EDGE_EPSILON);
        let n = [-e[1] / l, e[0] / l];
        let s = if (c[0] - a[0]) * n[0] + (c[1] - a[1]) * n[1] >= 0.0 { 1.0 } else { -1.0 };
        let len2 = l2.max(shader_consts::EDGE_EPSILON);
        let swap = a[0] > b[0] || (a[0] == b[0] && a[1] > b[1]);
        let (lo, hi) = if swap { (b, a) } else { (a, b) };
        let oe = [hi[0] - lo[0], hi[1] - lo[1]];
        let side = oe[0] * (c[1] - lo[1]) - oe[1] * (c[0] - lo[0]);
        if !n[0].is_finite()
            || !n[1].is_finite()
            || !len2.is_finite()
            || !oe[0].is_finite()
            || !oe[1].is_finite()
            || !side.is_finite()
        {
            return None;
        }
        Some(Self { a, e, aa, n, s, len2, lo, oe, side_pos: side > 0.0 })
    }
}

struct PreparedTriangle {
    edges: [TriEdge; 3],
}

impl PreparedTriangle {
    fn new(i: &Instance) -> Prep<Self> {
        let a = [i.radii[0], i.radii[1]];
        let b = [i.radii[2], i.radii[3]];
        let c = [i.uv[0], i.uv[1]];
        if !a[0].is_finite()
            || !a[1].is_finite()
            || !b[0].is_finite()
            || !b[1].is_finite()
            || !c[0].is_finite()
            || !c[1].is_finite()
            || !i.fill.iter().all(|v| v.is_finite())
        {
            return Prep::Fallback;
        }
        let aa = (i.params[0] + 0.5) as u32;
        let (Some(e0), Some(e1), Some(e2)) = (
            TriEdge::new(a, b, c, aa & shader_consts::TRIANGLE_AA_AB != 0),
            TriEdge::new(b, c, a, aa & shader_consts::TRIANGLE_AA_BC != 0),
            TriEdge::new(c, a, b, aa & shader_consts::TRIANGLE_AA_CA != 0),
        ) else {
            return Prep::Fallback;
        };
        let edges = [e0, e1, e2];
        for e in &edges {
            if !e.aa && e.oe == [0.0, 0.0] && !e.side_pos {
                return Prep::Empty;
            }
        }
        Prep::Ready(Self { edges })
    }

    #[inline]
    fn eval(&self, px: f32, py: f32) -> f32 {
        let mut cov = 1.0f32;
        for edge in &self.edges {
            if edge.aa {
                let dx = px - edge.a[0];
                let dy = py - edge.a[1];
                let d = (dx * edge.n[0] + dy * edge.n[1]) * edge.s;
                if d <= -0.5 {
                    return 0.0;
                }
                if d >= 0.5 {
                    continue;
                }
                let t = (dx * edge.e[0] + dy * edge.e[1]) / edge.len2;
                if !(0.0..=1.0).contains(&t) {
                    if d < 0.0 {
                        return 0.0;
                    }
                    continue;
                }
                cov *= (d + 0.5).clamp(0.0, 1.0);
            } else {
                let v = edge.oe[0] * (py - edge.lo[1]) - edge.oe[1] * (px - edge.lo[0]);
                let inside = if edge.side_pos { v >= 0.0 } else { v < 0.0 };
                if !inside {
                    return 0.0;
                }
            }
        }
        cov
    }

    #[inline]
    fn row_bounds(&self, py: f32, x0: u32, x1: u32, whole: (f32, f32)) -> ((u32, u32), (u32, u32)) {
        if x0 >= x1 {
            return ((x1, x1), (x1, x1));
        }
        let py64 = f64::from(py);
        let mut olo = f64::from(x0) + 0.5;
        let mut ohi = f64::from(x1 - 1) + 0.5;
        let mut ilo = if whole.0 <= whole.1 { olo.max(f64::from(whole.0)) } else { f64::INFINITY };
        let mut ihi = if whole.0 <= whole.1 { ohi.min(f64::from(whole.1)) } else { f64::NEG_INFINITY };
        for edge in &self.edges {
            if edge.aa {
                let ax = f64::from(edge.a[0]);
                let ay = f64::from(edge.a[1]);
                let nx = f64::from(edge.n[0]) * f64::from(edge.s);
                let ny = f64::from(edge.n[1]) * f64::from(edge.s);
                let dy = py64 - ay;
                let max_dx = (olo - ax).abs().max((ohi - ax).abs());
                let pad = 1e-3 + 8e-6 * (max_dx * nx.abs() + dy.abs() * ny.abs() + 1.0);
                let (mut r_olo, mut r_ohi) = (olo - ax, ohi - ax);
                clamp_ge(&mut r_olo, &mut r_ohi, nx, dy * ny, -0.5 - pad);
                olo = ax + r_olo;
                ohi = ax + r_ohi;
                if empty_interval(olo, ohi) {
                    return ((x1, x1), (x1, x1));
                }
                if ilo <= ihi {
                    let (mut r_ilo, mut r_ihi) = (ilo - ax, ihi - ax);
                    clamp_ge(&mut r_ilo, &mut r_ihi, nx, dy * ny, 0.5 + pad);
                    ilo = ax + r_ilo;
                    ihi = ax + r_ihi;
                }
            } else {
                let lx = f64::from(edge.lo[0]);
                let ly = f64::from(edge.lo[1]);
                let ex = f64::from(edge.oe[0]);
                let ey = f64::from(edge.oe[1]);
                let dy = py64 - ly;
                let max_dx = (olo - lx).abs().max((ohi - lx).abs());
                let pad = 1e-4 + 8e-6 * (ex.abs() * dy.abs() + ey.abs() * max_dx + 1.0);
                let sign = if edge.side_pos { 1.0 } else { -1.0 };
                let coeff = -ey * sign;
                let offset = ex * dy * sign;
                let (mut r_olo, mut r_ohi) = (olo - lx, ohi - lx);
                clamp_ge(&mut r_olo, &mut r_ohi, coeff, offset, -pad);
                olo = lx + r_olo;
                ohi = lx + r_ohi;
                if empty_interval(olo, ohi) {
                    return ((x1, x1), (x1, x1));
                }
                if ilo <= ihi {
                    let (mut r_ilo, mut r_ihi) = (ilo - lx, ihi - lx);
                    clamp_ge(&mut r_ilo, &mut r_ihi, coeff, offset, pad);
                    ilo = lx + r_ilo;
                    ihi = lx + r_ihi;
                }
            }
        }
        let outer = f64_centres(olo - 1e-3, ohi + 1e-3, x0, x1);
        let inner = f64_centres(ilo + 1e-3, ihi - 1e-3, outer.0, outer.1);
        (outer, inner)
    }
}

impl Painter<'_, '_> {
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn put_cov(
        &mut self,
        x: u32,
        y: u32,
        px: f32,
        py: f32,
        cov: f32,
        fill: [f32; 4],
        whole: (f32, f32),
        row_alpha: f32,
        clip: &Clip,
    ) {
        if cov == 0.0 {
            return;
        }
        let c = fill.map(|v| v * cov);
        if c == [0.0; 4] {
            return;
        }
        let a = if px >= whole.0 && px <= whole.1 { row_alpha } else { clip.alpha([px, py]) };
        self.stats.shaded_px += 1;
        if a > 0.0 {
            self.put(x, y, c.map(|v| v * a));
        }
    }

    /// Rasterizes `Kind::Segment` with hoisted direction/length, conservative per-row X bounds,
    /// and constant-colour interior spans (`put_span`).
    #[inline(never)]
    pub(super) fn segment(&mut self, i: &Instance, r: [u32; 4], clip: &Clip) {
        let prep = match PreparedSegment::new(i) {
            Prep::Ready(p) => p,
            Prep::Empty => return,
            Prep::Fallback => return self.shaded(i, Kind::Segment, r, clip, None),
        };
        let fill = i.fill;
        let segs = self.segments(r, None, clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            if seg.vis.is_empty() {
                continue;
            }
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if row_alpha <= 0.0 {
                continue;
            }
            let apy = py - prep.a[1];
            let whole = seg.whole;
            let ((sx, ex), (ia, ib), span_col) = prep.row_bounds(py, apy, r[0], r[2], whole, fill);
            if sx >= ex {
                continue;
            }
            let span_col = if row_alpha == 1.0 { span_col } else { span_col.map(|v| v * row_alpha) };
            for (va, vb) in seg.vis.iter() {
                let (va, vb) = (va.max(sx), vb.min(ex));
                if vb <= va {
                    continue;
                }
                for x in va..ia.clamp(va, vb) {
                    let px = x as f32 + 0.5;
                    self.put_cov(x, y, px, py, prep.eval(px, apy), fill, whole, row_alpha, clip);
                }
                self.put_span(ia.max(va), ib.min(vb), y, span_col);
                for x in ib.clamp(va, vb)..vb {
                    let px = x as f32 + 0.5;
                    self.put_cov(x, y, px, py, prep.eval(px, apy), fill, whole, row_alpha, clip);
                }
            }
        }
        self.segs = segs;
    }

    /// Rasterizes `Kind::Triangle` with hoisted edge normals/orientations, conservative per-row X
    /// bounds, and constant-colour interior spans (`put_span`).
    #[inline(never)]
    pub(super) fn triangle(&mut self, i: &Instance, r: [u32; 4], clip: &Clip) {
        let prep = match PreparedTriangle::new(i) {
            Prep::Ready(p) => p,
            Prep::Empty => return,
            Prep::Fallback => return self.shaded(i, Kind::Triangle, r, clip, None),
        };
        let fill = i.fill;
        let segs = self.segments(r, None, clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            if seg.vis.is_empty() {
                continue;
            }
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if row_alpha <= 0.0 {
                continue;
            }
            let whole = seg.whole;
            let ((sx, ex), (ia, ib)) = prep.row_bounds(py, r[0], r[2], whole);
            if sx >= ex {
                continue;
            }
            let span_col = if row_alpha == 1.0 { fill } else { fill.map(|v| v * row_alpha) };
            for (va, vb) in seg.vis.iter() {
                let (va, vb) = (va.max(sx), vb.min(ex));
                if vb <= va {
                    continue;
                }
                for x in va..ia.clamp(va, vb) {
                    let px = x as f32 + 0.5;
                    self.put_cov(x, y, px, py, prep.eval(px, py), fill, whole, row_alpha, clip);
                }
                self.put_span(ia.max(va), ib.min(vb), y, span_col);
                for x in ib.clamp(va, vb)..vb {
                    let px = x as f32 + 0.5;
                    self.put_cov(x, y, px, py, prep.eval(px, py), fill, whole, row_alpha, clip);
                }
            }
        }
        self.segs = segs;
    }
}

#[cfg(test)]
#[path = "shapes_tests.rs"]
mod tests;
