//! Row-based rasterization for linear `KIND_RADIAL` stop segments (`uv[2] == 0.0`) and dithered
//! `KIND_GRADIENT` interior spans.
//!
//! Computes each row's exact drawn pixel range `[gx0, gx1)` once from the open stop bounds (with
//! exact `f32` boundary verification so adjacent segments never leak a 1-ULP gap or overlap),
//! caches undithered horizontal gradient colours across rows of a tile, and blends interior spans
//! through [`Painter::put_row`] (SIMD `blend::composite_row` / `composite_row_by` at `depth == 0`).

use super::Painter;
use super::segments::row_segments;
use super::super::bin::{Solid, TILE_W};
use super::super::shade::Clip;
use rune_paint::dither::dither_gradient;
use rune_paint::{Instance, Kind, shader_consts};

struct LinearGrad {
    cx: f32,
    cy: f32,
    ux: f32,
    uy: f32,
    t0: f32,
    t1: f32,
    span: f32,
    lower_open: bool,
    upper_open: bool,
    hard_stop: bool,
    fill: [f32; 4],
    border: [f32; 4],
}

impl LinearGrad {
    #[inline]
    fn new(i: &Instance) -> Option<Self> {
        if i.uv[2] != 0.0 {
            return None;
        }
        let cx = i.rect[0] + i.rect[2] * 0.5;
        let cy = i.rect[1] + i.rect[3] * 0.5;
        let (ux, uy) = (i.uv[0], i.uv[1]);
        let (t0_raw, t1_raw) = (i.params[0], i.params[3]);
        let lower_open = t0_raw >= shader_consts::RADIAL_OPEN_THRESHOLD;
        let upper_open = t1_raw >= shader_consts::RADIAL_OPEN_THRESHOLD;
        let t0 = if lower_open {
            t0_raw - shader_consts::RADIAL_OPEN_OFFSET
        } else {
            t0_raw
        };
        let t1 = if upper_open {
            t1_raw - shader_consts::RADIAL_OPEN_OFFSET
        } else {
            t1_raw
        };
        if !(cx.is_finite()
            && cy.is_finite()
            && ux.is_finite()
            && uy.is_finite()
            && t0.is_finite()
            && t1.is_finite())
        {
            return None;
        }
        Some(Self {
            cx,
            cy,
            ux,
            uy,
            t0,
            t1,
            span: t1 - t0,
            lower_open,
            upper_open,
            hard_stop: t1 <= t0 + shader_consts::RADIAL_STOP_EPSILON,
            fill: i.fill,
            border: i.border,
        })
    }

    #[inline]
    fn t_at(&self, px: f32, ty: f32) -> f32 {
        0.5 + ((px - self.cx) * self.ux + ty)
    }

    #[inline]
    fn inside(&self, t: f32) -> bool {
        !(self.lower_open && t < self.t0) && !(self.upper_open && t >= self.t1)
    }

    #[inline]
    fn raw_at(&self, t: f32) -> [f32; 4] {
        let u = if self.hard_stop {
            if t >= self.t0 { 1.0 } else { 0.0 }
        } else {
            ((t - self.t0) / self.span).clamp(0.0, 1.0)
        };
        let inv = 1.0 - u;
        [
            self.fill[0] * inv + self.border[0] * u,
            self.fill[1] * inv + self.border[1] * u,
            self.fill[2] * inv + self.border[2] * u,
            self.fill[3] * inv + self.border[3] * u,
        ]
    }

    /// Exact sub-range `[lo, hi)` of `x0..x1` whose pixel centres satisfy the segment's open stop
    /// bounds for finite `ty = (py - cy) * uy`, matching `shade::radial` bit-for-bit.
    #[inline]
    fn row_range(&self, ty: f32, x0: u32, x1: u32) -> (u32, u32) {
        if !self.lower_open && !self.upper_open {
            return (x0, x1);
        }
        if self.ux == 0.0 {
            return if self.inside(0.5 + ty) { (x0, x1) } else { (x1, x1) };
        }
        let solve_x = |bound: f32| {
            f64::from(self.cx) + (f64::from(bound) - 0.5 - f64::from(ty)) / f64::from(self.ux) - 0.5
        };
        let (mut lo, mut hi) = (x0, x1);
        if self.ux > 0.0 {
            if self.lower_open {
                let est = solve_x(self.t0);
                let mut k = est.floor().clamp(f64::from(lo), f64::from(hi)) as u32;
                while k > lo && self.t_at((k - 1) as f32 + 0.5, ty) >= self.t0 {
                    k -= 1;
                }
                while k < hi && self.t_at(k as f32 + 0.5, ty) < self.t0 {
                    k += 1;
                }
                lo = k;
            }
            if self.upper_open && lo < hi {
                let est = solve_x(self.t1);
                let mut k = est.ceil().clamp(f64::from(lo), f64::from(hi)) as u32;
                while k < hi && self.t_at(k as f32 + 0.5, ty) < self.t1 {
                    k += 1;
                }
                while k > lo && self.t_at((k - 1) as f32 + 0.5, ty) >= self.t1 {
                    k -= 1;
                }
                hi = k;
            }
        } else {
            if self.upper_open {
                let est = solve_x(self.t1);
                let mut k = est.floor().clamp(f64::from(lo), f64::from(hi)) as u32;
                while k > lo && self.t_at((k - 1) as f32 + 0.5, ty) < self.t1 {
                    k -= 1;
                }
                while k < hi && self.t_at(k as f32 + 0.5, ty) >= self.t1 {
                    k += 1;
                }
                lo = k;
            }
            if self.lower_open && lo < hi {
                let est = solve_x(self.t0);
                let mut k = est.ceil().clamp(f64::from(lo), f64::from(hi)) as u32;
                while k < hi && self.t_at(k as f32 + 0.5, ty) >= self.t0 {
                    k += 1;
                }
                while k > lo && self.t_at((k - 1) as f32 + 0.5, ty) < self.t0 {
                    k -= 1;
                }
                hi = k;
            }
        }
        (lo, hi)
    }
}

/// Fills `out` with dithered samples of a row-constant gradient colour `raw` at `x0..x0 + out.len()`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn dither_const_row(
    out: &mut [[f32; 4]],
    raw: [f32; 4],
    a: [f32; 4],
    b: [f32; 4],
    x0: u32,
    rect_x: f32,
    local_y: f32,
    srgb_blend: bool,
) {
    for (k, dst) in out.iter_mut().enumerate() {
        let local_x = (x0 + k as u32) as f32 + 0.5 - rect_x;
        *dst = dither_gradient(raw, a, b, [local_x, local_y], srgb_blend);
    }
}

impl Painter<'_, '_> {
    /// Paints a linear `KIND_RADIAL` stop segment (`i.uv[2] == 0.0`) by row.
    #[inline(never)]
    pub(super) fn linear_gradient(
        &mut self,
        i: &Instance,
        r: [u32; 4],
        clip: &Clip,
        solid: Option<Solid>,
    ) {
        if r[2] <= r[0] || r[3] <= r[1] {
            return;
        }
        let Some(grad) = (r[2] - r[0] <= TILE_W).then(|| LinearGrad::new(i)).flatten() else {
            self.shaded(i, Kind::Radial, r, clip, solid);
            return;
        };
        let (dither, srgb_blend) = (self.dither_on(), self.scene.srgb_blend);
        let dither_active = dither && i.fill != i.border;
        let vertical = grad.ux == 0.0;
        let horizontal = grad.uy == 0.0 && !vertical;
        let (hx0, hx1) = if horizontal {
            let range = grad.row_range(0.0, r[0], r[2]);
            if range.0 >= range.1 {
                return;
            }
            range
        } else {
            (r[0], r[2])
        };
        let mut horiz = [[0.0f32; 4]; TILE_W as usize];
        let mut horiz_ready = false;
        let mut buf = [[0.0f32; 4]; TILE_W as usize];
        let segs = self.segments(r, solid, clip);
        for (y, seg) in row_segments(&segs, r[1]..r[3]) {
            if seg.vis.is_empty() {
                continue;
            }
            let py = y as f32 + 0.5;
            let row_alpha = seg.row_alpha(clip, py);
            if row_alpha <= 0.0 {
                continue;
            }
            let (whole, (ia, ib)) = (seg.whole, seg.solid);
            let ty = (py - grad.cy) * grad.uy;
            if !ty.is_finite() {
                for (va, vb) in seg.vis.iter() {
                    for x in va..vb {
                        self.pixel(i, Kind::Radial, clip, whole, row_alpha, x, y);
                    }
                }
                continue;
            }
            let (gx0, gx1) = if horizontal {
                (hx0, hx1)
            } else {
                grad.row_range(ty, r[0], r[2])
            };
            if gx0 >= gx1 {
                continue;
            }
            let local_y = py - i.rect[1];
            let vert_raw = (vertical && ib > ia).then(|| grad.raw_at(0.5 + ty));
            for (va, vb) in seg.vis.iter() {
                let va = va.max(gx0);
                let vb = vb.min(gx1);
                if va >= vb {
                    continue;
                }
                for x in va..ia.clamp(va, vb) {
                    self.pixel(i, Kind::Radial, clip, whole, row_alpha, x, y);
                }
                let (sa, sb) = (ia.max(va), ib.min(vb));
                if sb > sa {
                    let len = (sb - sa) as usize;
                    if let Some(raw) = vert_raw {
                        if !dither_active {
                            if raw != [0.0; 4] {
                                let c = if row_alpha == 1.0 { raw } else { raw.map(|v| v * row_alpha) };
                                self.put_span(sa, sb, y, c);
                            }
                        } else if raw != [0.0; 4] {
                            dither_const_row(
                                &mut buf[..len],
                                raw,
                                i.fill,
                                i.border,
                                sa,
                                i.rect[0],
                                local_y,
                                srgb_blend,
                            );
                            self.put_row(sa, y, &buf[..len], row_alpha);
                        }
                    } else if horizontal {
                        if !horiz_ready {
                            let hlen = (hx1 - hx0) as usize;
                            for (k, dst) in horiz[..hlen].iter_mut().enumerate() {
                                let px = (hx0 + k as u32) as f32 + 0.5;
                                *dst = grad.raw_at(grad.t_at(px, 0.0));
                            }
                            horiz_ready = true;
                        }
                        let off = (sa - hx0) as usize;
                        let src = &horiz[off..off + len];
                        if !dither_active {
                            self.put_row(sa, y, src, row_alpha);
                        } else {
                            for (k, (dst, &raw)) in buf[..len].iter_mut().zip(src).enumerate() {
                                let local_x = (sa + k as u32) as f32 + 0.5 - i.rect[0];
                                *dst = dither_gradient(raw, i.fill, i.border, [local_x, local_y], srgb_blend);
                            }
                            self.put_row(sa, y, &buf[..len], row_alpha);
                        }
                    } else {
                        if !dither_active {
                            for (k, dst) in buf[..len].iter_mut().enumerate() {
                                let px = (sa + k as u32) as f32 + 0.5;
                                *dst = grad.raw_at(grad.t_at(px, ty));
                            }
                        } else {
                            for (k, dst) in buf[..len].iter_mut().enumerate() {
                                let px = (sa + k as u32) as f32 + 0.5;
                                let raw = grad.raw_at(grad.t_at(px, ty));
                                *dst = dither_gradient(
                                    raw,
                                    i.fill,
                                    i.border,
                                    [px - i.rect[0], local_y],
                                    srgb_blend,
                                );
                            }
                        }
                        self.put_row(sa, y, &buf[..len], row_alpha);
                    }
                }
                for x in ib.clamp(va, vb)..vb {
                    self.pixel(i, Kind::Radial, clip, whole, row_alpha, x, y);
                }
            }
        }
        self.segs = segs;
    }
}

#[cfg(test)]
#[path = "gradient_tests.rs"]
mod tests;
