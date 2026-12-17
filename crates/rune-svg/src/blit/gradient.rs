//! Linear and elliptical radial SVG gradients with 1024-entry premultiplied LUTs and
//! `Pad` / `Reflect` / `Repeat` spread modes.

use crate::geom::Transform;

use crate::blit::pixmap::{mul255, premul_rgba};
use crate::compile::defs::{GradientDef, GradientStop, SpreadMethod, Units, bbox_to_user_tf};
use crate::compile::shapes::{concat_tf, invert_tf, map_pt};

const LUT_LEN: usize = 1024;

/// Pre-baked gradient sampler evaluated directly in device pixel coordinates.
pub(crate) struct GradientSampler {
    kind: GradientKind,
    spread: SpreadMethod,
    inv_tf: Transform,
    lut: Box<[[u8; 4]; LUT_LEN]>,
    fallback_last: [u8; 4],
}

enum GradientKind {
    Linear {
        x1: f32,
        y1: f32,
        dx: f32,
        dy: f32,
        inv_len_sq: f32,
    },
    Radial {
        fx: f32,
        fy: f32,
        fr: f32,
        dx: f32,
        dy: f32,
        dr: f32,
        a: f64,
    },
    Degenerate,
}

impl GradientSampler {
    /// Prepares a gradient sampler for a shape with `object_bbox` rendered under `device_ctm`.
    pub(crate) fn new(
        def: &GradientDef,
        object_bbox: [f32; 4],
        device_ctm: Transform,
        opacity: f32,
        current_color: [u8; 4],
        vp: [f32; 2],
    ) -> Option<Self> {
        let opacity_u8 = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        if opacity_u8 == 0 {
            return None;
        }
        match def {
            GradientDef::Linear(g) => {
                let (lut, last) = build_lut(&g.stops, opacity_u8, current_color)?;
                let grad_to_user = match g.units {
                    Units::ObjectBoundingBox => {
                        let bw = object_bbox[2] - object_bbox[0];
                        let bh = object_bbox[3] - object_bbox[1];
                        if bw <= 0.0 || bh <= 0.0 {
                            return None;
                        }
                        bbox_to_user_tf(object_bbox, g.transform)
                    }
                    Units::UserSpaceOnUse => g.transform,
                };
                let (rw, rh) = match g.units {
                    Units::ObjectBoundingBox => (1.0, 1.0),
                    Units::UserSpaceOnUse => (vp[0], vp[1]),
                };
                let x1 = g.x1.resolve(rw, 12.0);
                let y1 = g.y1.resolve(rh, 12.0);
                let x2 = g.x2.resolve(rw, 12.0);
                let y2 = g.y2.resolve(rh, 12.0);
                let dx = x2 - x1;
                let dy = y2 - y1;
                let len_sq = dx * dx + dy * dy;
                let full_tf = concat_tf(device_ctm, grad_to_user);
                let Some(inv_tf) = invert_tf(full_tf) else {
                    return Some(Self {
                        kind: GradientKind::Degenerate,
                        spread: g.spread,
                        inv_tf: Transform::IDENTITY,
                        lut,
                        fallback_last: last,
                    });
                };
                let kind = if len_sq <= 1e-12 || !len_sq.is_finite() {
                    GradientKind::Degenerate
                } else {
                    GradientKind::Linear {
                        x1,
                        y1,
                        dx,
                        dy,
                        inv_len_sq: 1.0 / len_sq,
                    }
                };
                Some(Self {
                    kind,
                    spread: g.spread,
                    inv_tf,
                    lut,
                    fallback_last: last,
                })
            }
            GradientDef::Radial(g) => {
                let (lut, last) = build_lut(&g.stops, opacity_u8, current_color)?;
                let grad_to_user = match g.units {
                    Units::ObjectBoundingBox => {
                        let bw = object_bbox[2] - object_bbox[0];
                        let bh = object_bbox[3] - object_bbox[1];
                        if bw <= 0.0 || bh <= 0.0 {
                            return None;
                        }
                        bbox_to_user_tf(object_bbox, g.transform)
                    }
                    Units::UserSpaceOnUse => g.transform,
                };
                let (rw, rh, rdiag) = match g.units {
                    Units::ObjectBoundingBox => (1.0, 1.0, 1.0),
                    Units::UserSpaceOnUse => {
                        (vp[0], vp[1], ((vp[0] * vp[0] + vp[1] * vp[1]) * 0.5).sqrt())
                    }
                };
                let cx = g.cx.resolve(rw, 12.0);
                let cy = g.cy.resolve(rh, 12.0);
                let r = g.r.resolve(rdiag, 12.0);
                let mut fx = g.fx.map_or(cx, |l| l.resolve(rw, 12.0));
                let mut fy = g.fy.map_or(cy, |l| l.resolve(rh, 12.0));
                let fr = g.fr.resolve(rdiag, 12.0).max(0.0);

                let full_tf = concat_tf(device_ctm, grad_to_user);
                let Some(inv_tf) = invert_tf(full_tf) else {
                    return Some(Self {
                        kind: GradientKind::Degenerate,
                        spread: g.spread,
                        inv_tf: Transform::IDENTITY,
                        lut,
                        fallback_last: last,
                    });
                };
                if !r.is_finite() || r <= 0.0 {
                    return Some(Self {
                        kind: GradientKind::Degenerate,
                        spread: g.spread,
                        inv_tf,
                        lut,
                        fallback_last: last,
                    });
                }
                // SVG 1.1: when fr == 0 and focal point lies outside outer circle, clamp focal
                // point just inside the outer circle boundary.
                if fr <= 0.0 {
                    let fdx = fx - cx;
                    let fdy = fy - cy;
                    let dist_sq = fdx * fdx + fdy * fdy;
                    let r_sq = r * r;
                    if dist_sq > r_sq {
                        let scale = (r * 0.999_99) / dist_sq.sqrt();
                        fx = cx + fdx * scale;
                        fy = cy + fdy * scale;
                    }
                }
                let dx = cx - fx;
                let dy = cy - fy;
                let dr = r - fr;
                let a = f64::from(dx) * f64::from(dx) + f64::from(dy) * f64::from(dy)
                    - f64::from(dr) * f64::from(dr);
                Some(Self {
                    kind: GradientKind::Radial {
                        fx,
                        fy,
                        fr,
                        dx,
                        dy,
                        dr,
                        a,
                    },
                    spread: g.spread,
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
        let t = match self.kind {
            GradientKind::Degenerate => return self.fallback_last,
            GradientKind::Linear {
                x1,
                y1,
                dx,
                dy,
                inv_len_sq,
            } => ((gx - x1) * dx + (gy - y1) * dy) * inv_len_sq,
            GradientKind::Radial {
                fx,
                fy,
                fr,
                dx,
                dy,
                dr,
                a,
            } => {
                let px0 = f64::from(gx - fx);
                let py0 = f64::from(gy - fy);
                let b = -(px0 * f64::from(dx) + py0 * f64::from(dy) + f64::from(fr) * f64::from(dr));
                let c = px0 * px0 + py0 * py0 - f64::from(fr) * f64::from(fr);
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
                    let t1 = (-b - sq) / a;
                    let t2 = (-b + sq) / a;
                    let r1 = f64::from(fr) + t1 * f64::from(dr);
                    let r2 = f64::from(fr) + t2 * f64::from(dr);
                    match (r1 >= 0.0, r2 >= 0.0) {
                        (true, true) => t1.max(t2),
                        (true, false) => t1,
                        (false, true) => t2,
                        (false, false) => return [0, 0, 0, 0],
                    }
                };
                t64 as f32
            }
        };
        if !t.is_finite() {
            return [0, 0, 0, 0];
        }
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

fn build_lut(
    stops: &[GradientStop],
    opacity_u8: u8,
    current_color: [u8; 4],
) -> Option<(Box<[[u8; 4]; LUT_LEN]>, [u8; 4])> {
    if stops.is_empty() {
        return None;
    }
    let resolved: Vec<(f32, [u8; 4])> = stops
        .iter()
        .map(|s| (s.offset, resolve_stop_color(s, opacity_u8, current_color)))
        .collect();
    let last_c = resolved.last()?.1;
    let last_premul = premul_rgba(last_c[0], last_c[1], last_c[2], last_c[3]);
    let mut lut = vec![[0u8; 4]; LUT_LEN].into_boxed_slice();
    let mut seg = 0usize;

    for (i, slot) in lut.iter_mut().enumerate() {
        let t = i as f32 / (LUT_LEN - 1) as f32;
        while seg + 1 < resolved.len() && t > resolved[seg + 1].0 {
            seg += 1;
        }
        let c = if t <= resolved[0].0 || resolved.len() == 1 {
            resolved[0].1
        } else if seg + 1 >= resolved.len() {
            last_c
        } else {
            let (o0, c0) = resolved[seg];
            let (o1, c1) = resolved[seg + 1];
            let span = o1 - o0;
            if span <= 1e-6 {
                c1
            } else {
                let f = ((t - o0) / span).clamp(0.0, 1.0);
                let lerp = |a: u8, b: u8| -> u8 {
                    (f32::from(a) + (f32::from(b) - f32::from(a)) * f)
                        .round()
                        .clamp(0.0, 255.0) as u8
                };
                [
                    lerp(c0[0], c1[0]),
                    lerp(c0[1], c1[1]),
                    lerp(c0[2], c1[2]),
                    lerp(c0[3], c1[3]),
                ]
            }
        };
        *slot = premul_rgba(c[0], c[1], c[2], c[3]);
    }
    let boxed: Box<[[u8; 4]; LUT_LEN]> = lut.try_into().ok()?;
    Some((boxed, last_premul))
}