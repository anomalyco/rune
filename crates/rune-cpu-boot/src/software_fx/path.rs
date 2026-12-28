//! Zero-dependency analytic anti-aliased path coverage and hairline rasterizers for CPU fallback
//! fills, inverse fills, and [`super::LayerClipMaskDraw`] clip paths.

#![forbid(unsafe_code)]

/// Path fill rule matching Skia's `SkPathFillType` (including inverse variants).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PathFillRule {
    /// Non-zero winding rule.
    #[default]
    NonZero = 0,
    /// Even-odd (alternating) winding rule.
    EvenOdd = 1,
    /// Complement of [`Self::NonZero`].
    InverseNonZero = 2,
    /// Complement of [`Self::EvenOdd`].
    InverseEvenOdd = 3,
}

impl PathFillRule {
    /// Converts a signed accumulated winding coverage into `0.0..=1.0` alpha.
    #[inline]
    pub fn coverage(self, winding: f32) -> f32 {
        let base = match self {
            Self::NonZero | Self::InverseNonZero => winding.abs().min(1.0),
            Self::EvenOdd | Self::InverseEvenOdd => {
                let w = winding.abs().rem_euclid(2.0);
                if w <= 1.0 { w } else { 2.0 - w }
            }
        };
        match self {
            Self::NonZero | Self::EvenOdd => base,
            Self::InverseNonZero | Self::InverseEvenOdd => 1.0 - base,
        }
    }
}

/// One segment of a 2D vector path in device-pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathVerb {
    /// Starts a new contour at `p`.
    MoveTo([f32; 2]),
    /// Straight segment to `p`.
    LineTo([f32; 2]),
    /// Quadratic Bezier with control point `c` and endpoint `p`.
    QuadTo([f32; 2], [f32; 2]),
    /// Rational quadratic (conic) Bezier with control point `c`, endpoint `p`, and weight `w`.
    ConicTo([f32; 2], [f32; 2], f32),
    /// Cubic Bezier with control points `c1`, `c2` and endpoint `p`.
    CubicTo([f32; 2], [f32; 2], [f32; 2]),
    /// Closes the current contour back to its starting point.
    Close,
}

const FLATTEN_TOL: f32 = 0.25;
const MAX_FLATTEN_DEPTH: u32 = 10;

#[inline]
fn finite2(p: [f32; 2]) -> bool {
    p[0].is_finite() && p[1].is_finite()
}

#[inline]
fn mid(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5]
}

fn flatten_quad(p0: [f32; 2], p1: [f32; 2], p2: [f32; 2], depth: u32, emit: &mut impl FnMut([f32; 2], [f32; 2])) {
    let dx = p0[0] - 2.0 * p1[0] + p2[0];
    let dy = p0[1] - 2.0 * p1[1] + p2[1];
    // Maximum deviation of a quadratic from its chord is `0.25 * |p0 - 2*p1 + p2|`.
    if depth >= MAX_FLATTEN_DEPTH || dx * dx + dy * dy <= 16.0 * FLATTEN_TOL * FLATTEN_TOL {
        emit(p0, p2);
        return;
    }
    let p01 = mid(p0, p1);
    let p12 = mid(p1, p2);
    let p012 = mid(p01, p12);
    flatten_quad(p0, p01, p012, depth + 1, emit);
    flatten_quad(p012, p12, p2, depth + 1, emit);
}

fn flatten_conic(p0: [f32; 2], p1: [f32; 2], p2: [f32; 2], w: f32, depth: u32, emit: &mut impl FnMut([f32; 2], [f32; 2])) {
    if !w.is_finite() || w <= 0.0 {
        emit(p0, p2);
        return;
    }
    if (w - 1.0).abs() <= 1e-4 {
        flatten_quad(p0, p1, p2, depth, emit);
        return;
    }
    // Evaluate midpoint at t = 0.5 and compare to chord midpoint.
    let denom = 2.0 + 2.0 * w;
    let pm = [
        (p0[0] + 2.0 * w * p1[0] + p2[0]) / denom,
        (p0[1] + 2.0 * w * p1[1] + p2[1]) / denom,
    ];
    let cm = mid(p0, p2);
    let (dx, dy) = (pm[0] - cm[0], pm[1] - cm[1]);
    if depth >= MAX_FLATTEN_DEPTH || dx * dx + dy * dy <= FLATTEN_TOL * FLATTEN_TOL {
        emit(p0, p2);
        return;
    }
    // Rational de Casteljau split at t = 0.5 (new weight `sqrt((1 + w) / 2)`).
    let inv = 1.0 / (1.0 + w);
    let q0 = [(p0[0] + w * p1[0]) * inv, (p0[1] + w * p1[1]) * inv];
    let q1 = [(w * p1[0] + p2[0]) * inv, (w * p1[1] + p2[1]) * inv];
    let nw = ((1.0 + w) * 0.5).sqrt();
    flatten_conic(p0, q0, pm, nw, depth + 1, emit);
    flatten_conic(pm, q1, p2, nw, depth + 1, emit);
}

fn flatten_cubic(
    p0: [f32; 2],
    p1: [f32; 2],
    p2: [f32; 2],
    p3: [f32; 2],
    depth: u32,
    emit: &mut impl FnMut([f32; 2], [f32; 2]),
) {
    let ux = 3.0 * p1[0] - 2.0 * p0[0] - p3[0];
    let uy = 3.0 * p1[1] - 2.0 * p0[1] - p3[1];
    let vx = 3.0 * p2[0] - 2.0 * p3[0] - p0[0];
    let vy = 3.0 * p2[1] - 2.0 * p3[1] - p0[1];
    let err2 = (ux * ux).max(vx * vx) + (uy * uy).max(vy * vy);
    if depth >= MAX_FLATTEN_DEPTH || err2 <= 16.0 * FLATTEN_TOL * FLATTEN_TOL {
        emit(p0, p3);
        return;
    }
    let p01 = mid(p0, p1);
    let p12 = mid(p1, p2);
    let p23 = mid(p2, p3);
    let p012 = mid(p01, p12);
    let p123 = mid(p12, p23);
    let p0123 = mid(p012, p123);
    flatten_cubic(p0, p01, p012, p0123, depth + 1, emit);
    flatten_cubic(p0123, p123, p23, p3, depth + 1, emit);
}

fn for_each_segment(
    verbs: &[PathVerb],
    origin: [f32; 2],
    close_open: bool,
    mut emit: impl FnMut([f32; 2], [f32; 2]),
) {
    let shift = |p: [f32; 2]| [p[0] - origin[0], p[1] - origin[1]];
    let mut start = None;
    let mut cur = None;
    for &v in verbs {
        match v {
            PathVerb::MoveTo(p) if finite2(p) => {
                if close_open
                    && let (Some(c), Some(s)) = (cur, start)
                    && c != s
                {
                    emit(c, s);
                }
                let sp = shift(p);
                start = Some(sp);
                cur = Some(sp);
            }
            PathVerb::LineTo(p) if finite2(p) => {
                let sp = shift(p);
                if let Some(c) = cur {
                    emit(c, sp);
                } else {
                    start = Some(sp);
                }
                cur = Some(sp);
            }
            PathVerb::QuadTo(c1, p) if finite2(c1) && finite2(p) => {
                let sp = shift(p);
                if let Some(c) = cur {
                    flatten_quad(c, shift(c1), sp, 0, &mut emit);
                } else {
                    start = Some(sp);
                }
                cur = Some(sp);
            }
            PathVerb::ConicTo(c1, p, w) if finite2(c1) && finite2(p) => {
                let sp = shift(p);
                if let Some(c) = cur {
                    flatten_conic(c, shift(c1), sp, w, 0, &mut emit);
                } else {
                    start = Some(sp);
                }
                cur = Some(sp);
            }
            PathVerb::CubicTo(c1, c2, p) if finite2(c1) && finite2(c2) && finite2(p) => {
                let sp = shift(p);
                if let Some(c) = cur {
                    flatten_cubic(c, shift(c1), shift(c2), sp, 0, &mut emit);
                } else {
                    start = Some(sp);
                }
                cur = Some(sp);
            }
            PathVerb::Close => {
                if let (Some(c), Some(s)) = (cur, start)
                    && c != s
                {
                    emit(c, s);
                }
                cur = start;
            }
            _ => {}
        }
    }
    if close_open
        && let (Some(c), Some(s)) = (cur, start)
        && c != s
    {
        emit(c, s);
    }
}

/// Accumulates exact signed-area coverage of one monotonic line segment into `area` (`w * h`) and
/// `cover` (`w * h`, prefix-summed across each row). Edges to the left of `x = 0` fold into column
/// `0`'s `cover` so clipped and inverse-filled paths preserve exact winding.
fn accum_edge(p0: [f32; 2], p1: [f32; 2], w: usize, h: usize, area: &mut [f32], cover: &mut [f32]) {
    let (y0, y1) = (p0[1], p1[1]);
    if (y1 - y0).abs() <= 1e-7 {
        return;
    }
    let (dir, xa, ya, xb, yb) = if y0 < y1 {
        (1.0f32, p0[0], y0, p1[0], y1)
    } else {
        (-1.0f32, p1[0], y1, p0[0], y0)
    };
    let hf = h as f32;
    let wf = w as f32;
    if yb <= 0.0 || ya >= hf {
        return;
    }
    let dxdy = (xb - xa) / (yb - ya);
    let cy0 = ya.max(0.0);
    let cy1 = yb.min(hf);
    let r0 = cy0.floor() as usize;
    let r1 = (cy1.ceil() as usize).min(h);
    for row in r0..r1 {
        let sy0 = cy0.max(row as f32);
        let sy1 = cy1.min((row + 1) as f32);
        let dy = sy1 - sy0;
        if dy <= 0.0 {
            continue;
        }
        let sx0 = xa + (sy0 - ya) * dxdy;
        let sx1 = xa + (sy1 - ya) * dxdy;
        let (x_lo, x_hi) = if sx0 <= sx1 { (sx0, sx1) } else { (sx1, sx0) };
        let base = row * w;
        if x_lo >= wf {
            continue;
        }
        if x_hi <= 0.0 {
            cover[base] += dir * dy;
            continue;
        }
        let span = x_hi - x_lo;
        if span <= 1e-6 {
            let xm = 0.5 * (x_lo + x_hi);
            let ix = xm.floor() as isize;
            if ix < 0 {
                cover[base] += dir * dy;
            } else if (ix as usize) < w {
                let fx = xm - ix as f32;
                let u = ix as usize;
                area[base + u] += dir * dy * (1.0 - fx);
                if u + 1 < w {
                    cover[base + u + 1] += dir * dy;
                }
            }
            continue;
        }
        let inv_span = dy / span;
        let c0 = x_lo.floor().max(0.0) as usize;
        let c1 = (x_hi.ceil() as usize).min(w);
        if x_lo < 0.0 {
            cover[base] += dir * (-x_lo) * inv_span;
        }
        for col in c0..c1 {
            let a = x_lo.max(col as f32);
            let b = x_hi.min((col + 1) as f32);
            let seg_dy = (b - a) * inv_span;
            let xm = 0.5 * (a + b) - col as f32;
            area[base + col] += dir * seg_dy * (1.0 - xm);
            if col + 1 < w {
                cover[base + col + 1] += dir * seg_dy;
            }
        }
    }
}

/// Rasterizes `verbs` into a tightly packed 8-bit analytic anti-aliased coverage mask
/// (`width * height` bytes) using `rule` (including inverse fill rules).
pub fn rasterize_path_mask(
    verbs: &[PathVerb],
    rule: PathFillRule,
    width: u32,
    height: u32,
    origin: [f32; 2],
    out: &mut [u8],
) {
    let Some(count) = (width as usize).checked_mul(height as usize) else { return };
    if count == 0 || out.len() < count {
        return;
    }
    let (w, h) = (width as usize, height as usize);
    let mut area = vec![0.0f32; count];
    let mut cover = vec![0.0f32; count];
    for_each_segment(verbs, origin, true, |a, b| accum_edge(a, b, w, h, &mut area, &mut cover));
    for y in 0..h {
        let base = y * w;
        let mut acc = 0.0f32;
        for x in 0..w {
            acc += cover[base + x];
            let cov = rule.coverage(acc + area[base + x]);
            out[base + x] = (cov.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
}

/// Rasterizes an anti-aliased 1-device-pixel hairline stroke (Skia stroke width `0`) of `verbs`
/// into a tightly packed 8-bit coverage mask (`width * height` bytes).
pub fn rasterize_hairline_mask(
    verbs: &[PathVerb],
    width: u32,
    height: u32,
    origin: [f32; 2],
    out: &mut [u8],
) {
    let Some(count) = (width as usize).checked_mul(height as usize) else { return };
    if count == 0 || out.len() < count {
        return;
    }
    out[..count].fill(0);
    let (wf, hf) = (width as f32, height as f32);
    let stride = width as usize;
    for_each_segment(verbs, origin, false, |a, b| {
        let x0 = (a[0].min(b[0]) - 1.0).floor().clamp(0.0, wf) as u32;
        let y0 = (a[1].min(b[1]) - 1.0).floor().clamp(0.0, hf) as u32;
        let x1 = (a[0].max(b[0]) + 1.0).ceil().clamp(0.0, wf) as u32;
        let y1 = (a[1].max(b[1]) + 1.0).ceil().clamp(0.0, hf) as u32;
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len2 = dx * dx + dy * dy;
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            let row = y as usize * stride;
            for x in x0..x1 {
                let px = x as f32 + 0.5;
                let t = if len2 > 1e-12 {
                    (((px - a[0]) * dx + (py - a[1]) * dy) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let dist = (px - (a[0] + t * dx)).hypot(py - (a[1] + t * dy));
                let cov = (1.0 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    let byte = (cov * 255.0).round() as u8;
                    let slot = &mut out[row + x as usize];
                    if byte > *slot {
                        *slot = byte;
                    }
                }
            }
        }
    });
}
