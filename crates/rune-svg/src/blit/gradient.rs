//! Linear and elliptical radial SVG gradients with 1024-entry premultiplied LUTs and
//! `Pad` / `Reflect` / `Repeat` spread modes.

use crate::geom::Transform;

use crate::blit::pixmap::{mul255, premul_rgba, scale_premul, src_over_pixel};
use crate::compile::defs::{GradientDef, GradientStop, SpreadMethod, Units, bbox_to_user_tf};
use crate::compile::shapes::{concat_tf, invert_tf, map_pt, viewport_diag};

const LUT_LEN: usize = 1024;
const MAX_CACHED_STOPS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
struct CachedStop {
    offset_bits: u32,
    color: [u8; 4],
}

impl CachedStop {
    const EMPTY: Self = Self {
        offset_bits: 0,
        color: [0; 4],
    };
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GradientLutKey {
    len: u8,
    stops: [CachedStop; MAX_CACHED_STOPS],
}

/// Reusable 1024-entry premultiplied RGBA8 gradient lookup table cached by resolved stop content.
pub(crate) struct GradientLut {
    key: Option<GradientLutKey>,
    last_premul: [u8; 4],
    all_opaque: bool,
    table: [[u8; 4]; LUT_LEN],
}

impl GradientLut {
    const fn new() -> Self {
        Self {
            key: None,
            last_premul: [0; 4],
            all_opaque: false,
            table: [[0; 4]; LUT_LEN],
        }
    }
}

/// Pre-baked gradient sampler evaluated directly in device pixel coordinates.
pub(crate) struct GradientSampler<'a> {
    kind: GradientKind,
    spread: SpreadMethod,
    all_opaque: bool,
    inv_tf: Transform,
    lut: &'a [[u8; 4]; LUT_LEN],
    fallback_last: [u8; 4],
}

enum GradientKind {
    Linear {
        x1: f64,
        y1: f64,
        dx: f64,
        dy: f64,
        inv_len_sq: f64,
    },
    RadialCentered {
        cx: f64,
        cy: f64,
        r_sq: f64,
    },
    Radial {
        fx: f64,
        fy: f64,
        fr: f64,
        dx: f64,
        dy: f64,
        dr: f64,
        a: f64,
    },
    Degenerate,
}

impl<'a> GradientSampler<'a> {
    /// Prepares a gradient sampler for a shape with `object_bbox` rendered under `device_ctm`,
    /// reusing the LUT allocation stored in `lut_slot` across shapes.
    pub(crate) fn new(
        def: &GradientDef,
        object_bbox: [f32; 4],
        device_ctm: Transform,
        opacity: f32,
        current_color: [u8; 4],
        vp: [f32; 2],
        lut_slot: &'a mut Option<Box<GradientLut>>,
    ) -> Option<Self> {
        let opacity_u8 = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        if opacity_u8 == 0 {
            return None;
        }
        match def {
            GradientDef::Linear(g) => {
                let grad_to_user = match g.units {
                    Units::ObjectBoundingBox => {
                        let bw = object_bbox[2] - object_bbox[0];
                        let bh = object_bbox[3] - object_bbox[1];
                        if !bw.is_finite() || !bh.is_finite() || bw <= 0.0 || bh <= 0.0 {
                            return None;
                        }
                        bbox_to_user_tf(object_bbox, g.transform)
                    }
                    Units::UserSpaceOnUse => g.transform,
                };
                let (lut, last, all_opaque) =
                    build_lut(&g.stops, opacity_u8, current_color, lut_slot)?;
                let (rw, rh) = match g.units {
                    Units::ObjectBoundingBox => (1.0, 1.0),
                    Units::UserSpaceOnUse => (vp[0], vp[1]),
                };
                let x1 = g.x1.resolve(rw, 12.0);
                let y1 = g.y1.resolve(rh, 12.0);
                let x2 = g.x2.resolve(rw, 12.0);
                let y2 = g.y2.resolve(rh, 12.0);
                let full_tf = concat_tf(device_ctm, grad_to_user);
                let Some(inv_tf) = invert_tf(full_tf) else {
                    return Some(Self {
                        kind: GradientKind::Degenerate,
                        spread: g.spread,
                        all_opaque,
                        inv_tf: Transform::IDENTITY,
                        lut,
                        fallback_last: last,
                    });
                };
                let kind = if !(x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite()) {
                    GradientKind::Degenerate
                } else {
                    let dx = f64::from(x2) - f64::from(x1);
                    let dy = f64::from(y2) - f64::from(y1);
                    let len_sq = dx * dx + dy * dy;
                    let inv_len_sq = 1.0 / len_sq;
                    if len_sq <= 1e-12 || !len_sq.is_finite() || !inv_len_sq.is_finite() {
                        GradientKind::Degenerate
                    } else {
                        GradientKind::Linear {
                            x1: f64::from(x1),
                            y1: f64::from(y1),
                            dx,
                            dy,
                            inv_len_sq,
                        }
                    }
                };
                Some(Self {
                    kind,
                    spread: g.spread,
                    all_opaque,
                    inv_tf,
                    lut,
                    fallback_last: last,
                })
            }
            GradientDef::Radial(g) => {
                let grad_to_user = match g.units {
                    Units::ObjectBoundingBox => {
                        let bw = object_bbox[2] - object_bbox[0];
                        let bh = object_bbox[3] - object_bbox[1];
                        if !bw.is_finite() || !bh.is_finite() || bw <= 0.0 || bh <= 0.0 {
                            return None;
                        }
                        bbox_to_user_tf(object_bbox, g.transform)
                    }
                    Units::UserSpaceOnUse => g.transform,
                };
                let (lut, last, all_opaque) =
                    build_lut(&g.stops, opacity_u8, current_color, lut_slot)?;
                let (rw, rh, rdiag) = match g.units {
                    Units::ObjectBoundingBox => (1.0, 1.0, 1.0),
                    Units::UserSpaceOnUse => (vp[0], vp[1], viewport_diag(vp)),
                };
                let cx = g.cx.resolve(rw, 12.0);
                let cy = g.cy.resolve(rh, 12.0);
                let r = g.r.resolve(rdiag, 12.0);
                let fx = g.fx.map_or(cx, |l| l.resolve(rw, 12.0));
                let fy = g.fy.map_or(cy, |l| l.resolve(rh, 12.0));
                let fr_raw = g.fr.resolve(rdiag, 12.0);

                let full_tf = concat_tf(device_ctm, grad_to_user);
                let Some(inv_tf) = invert_tf(full_tf) else {
                    return Some(Self {
                        kind: GradientKind::Degenerate,
                        spread: g.spread,
                        all_opaque,
                        inv_tf: Transform::IDENTITY,
                        lut,
                        fallback_last: last,
                    });
                };
                if !(cx.is_finite()
                    && cy.is_finite()
                    && fx.is_finite()
                    && fy.is_finite()
                    && r.is_finite()
                    && fr_raw.is_finite())
                    || r <= 0.0
                {
                    return Some(Self {
                        kind: GradientKind::Degenerate,
                        spread: g.spread,
                        all_opaque,
                        inv_tf,
                        lut,
                        fallback_last: last,
                    });
                }
                let (cx64, cy64, r64) = (f64::from(cx), f64::from(cy), f64::from(r));
                let (mut fx64, mut fy64) = (f64::from(fx), f64::from(fy));
                let fr64 = f64::from(fr_raw.max(0.0));
                // SVG 1.1: when fr == 0 and focal point lies outside outer circle, clamp focal
                // point just inside the outer circle boundary.
                if fr64 <= 0.0 {
                    let fdx = fx64 - cx64;
                    let fdy = fy64 - cy64;
                    let dist = fdx.hypot(fdy);
                    if dist > r64 {
                        let scale = (r64 * 0.999_99) / dist;
                        fx64 = cx64 + fdx * scale;
                        fy64 = cy64 + fdy * scale;
                    }
                }
                let dx = cx64 - fx64;
                let dy = cy64 - fy64;
                let dr = r64 - fr64;
                let a = dx * dx + dy * dy - dr * dr;
                if !a.is_finite() {
                    return Some(Self {
                        kind: GradientKind::Degenerate,
                        spread: g.spread,
                        all_opaque,
                        inv_tf,
                        lut,
                        fallback_last: last,
                    });
                }
                // Match the `a.abs() < 1e-12` degenerate threshold so sub-1e-6 radii still
                // fall back to `fallback_last` identically to `eval_radial`.
                let kind = if dx == 0.0
                    && dy == 0.0
                    && fr64 == 0.0
                    && r64 > 0.0
                    && r64.is_finite()
                    && a.abs() >= 1e-12
                {
                    GradientKind::RadialCentered {
                        cx: cx64,
                        cy: cy64,
                        r_sq: -a,
                    }
                } else {
                    GradientKind::Radial {
                        fx: fx64,
                        fy: fy64,
                        fr: fr64,
                        dx,
                        dy,
                        dr,
                        a,
                    }
                };
                Some(Self {
                    kind,
                    spread: g.spread,
                    all_opaque,
                    inv_tf,
                    lut,
                    fallback_last: last,
                })
            }
        }
    }

    /// Evaluates premultiplied RGBA8 at device pixel `(px, py)` (sampled at pixel center `+0.5`).
    #[inline]
    pub(crate) fn sample(&self, px: u32, py: u32) -> [u8; 4] {
        let (gx, gy) = map_pt(self.inv_tf, px as f32 + 0.5, py as f32 + 0.5);
        match self.kind {
            GradientKind::Degenerate => self.fallback_last,
            GradientKind::Linear {
                x1,
                y1,
                dx,
                dy,
                inv_len_sq,
            } => {
                let t = (((f64::from(gx) - x1) * dx + (f64::from(gy) - y1) * dy) * inv_len_sq)
                    as f32;
                self.lookup_t(t)
            }
            GradientKind::RadialCentered { cx, cy, r_sq } => {
                let px0 = f64::from(gx) - cx;
                let py0 = f64::from(gy) - cy;
                // Keep `sqrt(r_sq * d_sq) / r_sq` (not `sqrt(d_sq) / r`) for 0-ULP parity with
                // the quadratic `(-b - sqrt(-a * c)) / a` solver at `a = -r_sq`.
                let t = ((r_sq * (px0 * px0 + py0 * py0)).sqrt() / r_sq) as f32;
                self.lookup_t(t)
            }
            GradientKind::Radial {
                fx,
                fy,
                fr,
                dx,
                dy,
                dr,
                a,
            } => {
                let px0 = f64::from(gx) - fx;
                let py0 = f64::from(gy) - fy;
                let b = -(px0 * dx + py0 * dy + fr * dr);
                let c = px0 * px0 + py0 * py0 - fr * fr;
                self.eval_radial(a, b, c, fr, dr)
            }
        }
    }

    /// Composites one scanline span starting at `(x0, y)` onto `dst_row` (premultiplied RGBA8)
    /// weighted by `mask_row`, hoisting per-row affine terms while keeping `sample` rounding exact.
    pub(crate) fn composite_row(&self, y: u32, x0: u32, mask_row: &[u8], dst_row: &mut [u8]) {
        match self.kind {
            GradientKind::Degenerate => {
                let col = self.fallback_last;
                if col[3] == 0 {
                    return;
                }
                let opaque = col[3] == 255;
                for (dst, &cov) in dst_row.chunks_exact_mut(4).zip(mask_row) {
                    if cov == 0 {
                        continue;
                    }
                    if opaque && cov == 255 {
                        dst.copy_from_slice(&col);
                    } else {
                        src_over_pixel(dst, scale_premul(col, cov));
                    }
                }
            }
            GradientKind::Linear {
                x1,
                y1,
                dx,
                dy,
                inv_len_sq,
            } => {
                let py = y as f32 + 0.5;
                let py_yx = py * self.inv_tf.yx;
                let py_yy = py * self.inv_tf.yy;
                let step_gx = self.inv_tf.xx;
                let step_gy = self.inv_tf.xy;
                let tx = self.inv_tf.x;
                let ty = self.inv_tf.y;
                if step_gy == 0.0 && self.inv_tf.yx == 0.0 {
                    let row_ty = (f64::from(py_yy + ty) - y1) * dy;
                    for (i, (dst, &cov)) in dst_row.chunks_exact_mut(4).zip(mask_row).enumerate() {
                        if cov == 0 {
                            continue;
                        }
                        let gx = pixel_center_x(x0, i) * step_gx + tx;
                        let t = (((f64::from(gx) - x1) * dx + row_ty) * inv_len_sq) as f32;
                        self.composite_t(dst, t, cov);
                    }
                    return;
                }
                for (i, (dst, &cov)) in dst_row.chunks_exact_mut(4).zip(mask_row).enumerate() {
                    if cov == 0 {
                        continue;
                    }
                    let px = pixel_center_x(x0, i);
                    // Preserve left-associative `map_pt` rounding (`(px * xx + py * yx) + x`).
                    let gx = px * step_gx + py_yx + tx;
                    let gy = px * step_gy + py_yy + ty;
                    let t = (((f64::from(gx) - x1) * dx + (f64::from(gy) - y1) * dy) * inv_len_sq)
                        as f32;
                    self.composite_t(dst, t, cov);
                }
            }
            GradientKind::RadialCentered { cx, cy, r_sq } => {
                let py = y as f32 + 0.5;
                let py_yx = py * self.inv_tf.yx;
                let py_yy = py * self.inv_tf.yy;
                let step_gx = self.inv_tf.xx;
                let step_gy = self.inv_tf.xy;
                let tx = self.inv_tf.x;
                let ty = self.inv_tf.y;
                if step_gy == 0.0 && self.inv_tf.yx == 0.0 {
                    let py0 = f64::from(py_yy + ty) - cy;
                    let py0_sq = py0 * py0;
                    for (i, (dst, &cov)) in dst_row.chunks_exact_mut(4).zip(mask_row).enumerate() {
                        if cov == 0 {
                            continue;
                        }
                        let px0 = f64::from(pixel_center_x(x0, i) * step_gx + tx) - cx;
                        let t = ((r_sq * (px0 * px0 + py0_sq)).sqrt() / r_sq) as f32;
                        self.composite_t(dst, t, cov);
                    }
                    return;
                }
                for (i, (dst, &cov)) in dst_row.chunks_exact_mut(4).zip(mask_row).enumerate() {
                    if cov == 0 {
                        continue;
                    }
                    let px = pixel_center_x(x0, i);
                    // Preserve left-associative `map_pt` rounding (`(px * xx + py * yx) + x`).
                    let gx = px * step_gx + py_yx + tx;
                    let gy = px * step_gy + py_yy + ty;
                    let px0 = f64::from(gx) - cx;
                    let py0 = f64::from(gy) - cy;
                    let t = ((r_sq * (px0 * px0 + py0 * py0)).sqrt() / r_sq) as f32;
                    self.composite_t(dst, t, cov);
                }
            }
            GradientKind::Radial {
                fx,
                fy,
                fr,
                dx,
                dy,
                dr,
                a,
            } => {
                let py = y as f32 + 0.5;
                let py_yx = py * self.inv_tf.yx;
                let py_yy = py * self.inv_tf.yy;
                let step_gx = self.inv_tf.xx;
                let step_gy = self.inv_tf.xy;
                let tx = self.inv_tf.x;
                let ty = self.inv_tf.y;
                let fr_dr = fr * dr;
                let fr_sq = fr * fr;
                let opaque_radial = self.all_opaque && self.fallback_last[3] == 255;
                if step_gy == 0.0 && self.inv_tf.yx == 0.0 {
                    let py0 = f64::from(py_yy + ty) - fy;
                    let py0_dy = py0 * dy;
                    let py0_sq = py0 * py0;
                    for (i, (dst, &cov)) in dst_row.chunks_exact_mut(4).zip(mask_row).enumerate() {
                        if cov == 0 {
                            continue;
                        }
                        let px0 = f64::from(pixel_center_x(x0, i) * step_gx + tx) - fx;
                        let b = -(px0 * dx + py0_dy + fr_dr);
                        let c = px0 * px0 + py0_sq - fr_sq;
                        let col = self.eval_radial(a, b, c, fr, dr);
                        composite_radial_col(dst, col, cov, opaque_radial);
                    }
                    return;
                }
                for (i, (dst, &cov)) in dst_row.chunks_exact_mut(4).zip(mask_row).enumerate() {
                    if cov == 0 {
                        continue;
                    }
                    let px = pixel_center_x(x0, i);
                    // Preserve left-associative `map_pt` rounding (`(px * xx + py * yx) + x`).
                    let gx = px * step_gx + py_yx + tx;
                    let gy = px * step_gy + py_yy + ty;
                    let px0 = f64::from(gx) - fx;
                    let py0 = f64::from(gy) - fy;
                    let b = -(px0 * dx + py0 * dy + fr_dr);
                    let c = px0 * px0 + py0 * py0 - fr_sq;
                    let col = self.eval_radial(a, b, c, fr, dr);
                    composite_radial_col(dst, col, cov, opaque_radial);
                }
            }
        }
    }

    #[inline]
    fn composite_t(&self, dst: &mut [u8], t: f32, cov: u8) {
        if self.all_opaque && cov == 255 {
            if t.is_finite() {
                dst.copy_from_slice(&self.lookup_finite_t(t));
            }
            return;
        }
        src_over_pixel(dst, scale_premul(self.lookup_t(t), cov));
    }

    #[inline]
    fn eval_radial(&self, a: f64, b: f64, c: f64, fr: f64, dr: f64) -> [u8; 4] {
        let t64 = if a.abs() < 1e-12 {
            if b.abs() < 1e-12 {
                return self.fallback_last;
            }
            -c / (2.0 * b)
        } else {
            let disc = b * b - a * c;
            if disc < 0.0 {
                return [0, 0, 0, 0];
            }
            let sq = disc.sqrt();
            // IEEE-754 division preserves order for `a > 0` and reverses it for `a < 0`, so
            // evaluating the larger root first matches `t1.max(t2)` bit-for-bit while deferring
            // the second division until the larger root has negative radius.
            let (hi_num, lo_num) = if a > 0.0 {
                (-b + sq, -b - sq)
            } else {
                (-b - sq, -b + sq)
            };
            let hi = hi_num / a;
            if fr + hi * dr >= 0.0 {
                hi
            } else {
                let lo = lo_num / a;
                if fr + lo * dr >= 0.0 {
                    lo
                } else {
                    return [0, 0, 0, 0];
                }
            }
        };
        self.lookup_t(t64 as f32)
    }

    #[inline]
    fn lookup_t(&self, t: f32) -> [u8; 4] {
        if !t.is_finite() {
            return [0, 0, 0, 0];
        }
        self.lookup_finite_t(t)
    }

    #[inline]
    fn lookup_finite_t(&self, t: f32) -> [u8; 4] {
        let u = match self.spread {
            SpreadMethod::Pad => t.clamp(0.0, 1.0),
            SpreadMethod::Repeat => t.rem_euclid(1.0),
            SpreadMethod::Reflect => {
                let m = t.rem_euclid(2.0);
                if m > 1.0 { 2.0 - m } else { m }
            }
        };
        let idx = ((u * (LUT_LEN - 1) as f32).round() as usize).min(LUT_LEN - 1);
        self.lut[idx]
    }
}

#[inline]
fn composite_radial_col(dst: &mut [u8], col: [u8; 4], cov: u8, opaque_radial: bool) {
    if opaque_radial && cov == 255 {
        // Out-of-cone and non-finite radial samples return `[0, 0, 0, 0]`; leave `dst` intact.
        if col[3] == 255 {
            dst.copy_from_slice(&col);
        }
        return;
    }
    src_over_pixel(dst, scale_premul(col, cov));
}

fn resolve_stop_color(stop: &GradientStop, opacity_u8: u8, current_color: [u8; 4]) -> [u8; 4] {
    let mut c = if stop.is_current_color {
        let mut cc = current_color;
        cc[3] = ((f32::from(cc[3]) * stop.stop_opacity).round().clamp(0.0, 255.0)) as u8;
        cc
    } else {
        stop.color
    };
    if opacity_u8 < 255 {
        c[3] = mul255(c[3], u16::from(opacity_u8));
    }
    c
}

#[inline]
fn pixel_center_x(x0: u32, offset: usize) -> f32 {
    x0.saturating_add(u32::try_from(offset).unwrap_or(u32::MAX)) as f32 + 0.5
}

fn build_lut_key(
    stops: &[GradientStop],
    opacity_u8: u8,
    current_color: [u8; 4],
) -> Option<GradientLutKey> {
    if stops.len() > MAX_CACHED_STOPS {
        return None;
    }
    let mut cached = [CachedStop::EMPTY; MAX_CACHED_STOPS];
    for (dst, stop) in cached.iter_mut().zip(stops) {
        *dst = CachedStop {
            offset_bits: stop.offset.to_bits(),
            color: resolve_stop_color(stop, opacity_u8, current_color),
        };
    }
    Some(GradientLutKey {
        len: stops.len() as u8,
        stops: cached,
    })
}

fn segment_metrics(stops: &[GradientStop], seg: usize) -> (f32, f32, f64) {
    let o0 = stops[seg].offset;
    if seg + 1 >= stops.len() {
        return (o0, 0.0, 0.0);
    }
    let span = stops[seg + 1].offset - o0;
    // Use an `f64` reciprocal so `(f64::from(t - o0) * inv_span) as f32` stays bit-exact with
    // `f32` division `(t - o0) / span` across normal `f32` spans while hoisting the divide.
    let inv_span = if span <= 1e-6 {
        0.0
    } else {
        1.0 / f64::from(span)
    };
    (o0, span, inv_span)
}

fn build_lut<'a>(
    stops: &[GradientStop],
    opacity_u8: u8,
    current_color: [u8; 4],
    lut_slot: &'a mut Option<Box<GradientLut>>,
) -> Option<(&'a [[u8; 4]; LUT_LEN], [u8; 4], bool)> {
    if stops.is_empty() {
        return None;
    }
    let key = build_lut_key(stops, opacity_u8, current_color);
    let lut = lut_slot.get_or_insert_with(|| Box::new(GradientLut::new()));
    let is_hit = key.is_some() && lut.key == key;
    if !is_hit {
        fill_lut(stops, opacity_u8, current_color, key, lut);
    }
    Some((&lut.table, lut.last_premul, lut.all_opaque))
}

fn fill_lut(
    stops: &[GradientStop],
    opacity_u8: u8,
    current_color: [u8; 4],
    key: Option<GradientLutKey>,
    lut: &mut GradientLut,
) {
    let first_c = resolve_stop_color(&stops[0], opacity_u8, current_color);
    let last_c = resolve_stop_color(&stops[stops.len() - 1], opacity_u8, current_color);
    let last_premul = premul_rgba(last_c[0], last_c[1], last_c[2], last_c[3]);
    let mut seg = 0usize;
    let mut seg_c0 = first_c;
    let mut seg_c1 = if stops.len() > 1 {
        resolve_stop_color(&stops[1], opacity_u8, current_color)
    } else {
        first_c
    };
    let (mut seg_o0, mut seg_span, mut seg_inv_span) = segment_metrics(stops, 0);

    for (i, slot) in lut.table.iter_mut().enumerate() {
        let t = i as f32 / (LUT_LEN - 1) as f32;
        let prev_seg = seg;
        while seg + 1 < stops.len() && t > stops[seg + 1].offset {
            seg += 1;
        }
        if seg != prev_seg {
            seg_c0 = if seg == prev_seg + 1 {
                seg_c1
            } else {
                resolve_stop_color(&stops[seg], opacity_u8, current_color)
            };
            if seg + 1 < stops.len() {
                seg_c1 = resolve_stop_color(&stops[seg + 1], opacity_u8, current_color);
            }
            (seg_o0, seg_span, seg_inv_span) = segment_metrics(stops, seg);
        }
        let c = if t <= stops[0].offset || stops.len() == 1 {
            first_c
        } else if seg + 1 >= stops.len() {
            last_c
        } else if seg_span <= 1e-6 {
            seg_c1
        } else {
            let f = ((f64::from(t - seg_o0) * seg_inv_span) as f32).clamp(0.0, 1.0);
            let lerp = |a: u8, b: u8| -> u8 {
                (f32::from(a) + (f32::from(b) - f32::from(a)) * f)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            [
                lerp(seg_c0[0], seg_c1[0]),
                lerp(seg_c0[1], seg_c1[1]),
                lerp(seg_c0[2], seg_c1[2]),
                lerp(seg_c0[3], seg_c1[3]),
            ]
        };
        *slot = premul_rgba(c[0], c[1], c[2], c[3]);
    }
    lut.key = key;
    lut.last_premul = last_premul;
    lut.all_opaque = lut.table.iter().all(|c| c[3] == 255);
}
