//! shader.wgsl and clip.wgsl on the CPU, function for function in f32: one pixel's premultiplied
//! colour for each instance kind `cpu_boot` draws. The names are the shader's, so a change there
//! has one obvious place to land here.

mod clip;
mod image;
mod image_sample;
mod shadow;

pub(super) use clip::Clip;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub use image::image;
pub(super) use image_sample::{
    ImageRow, PreparedImage, is_span_opaque, swizzle_opaque_rgba_to_bgra,
};
#[cfg(test)]
pub(super) use shadow::shadow_cov;
pub(super) use shadow::{SHADOW_INSIDE, inset_shadow_row, shadow_cov_dithered, shadow_row};

use rune_paint::dither::{dither_alpha, dither_gradient};

use rune_paint::shader_consts::{self, CONTINUOUS_K};
use rune_paint::{Instance, Kind};

fn clamp01(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

fn mix4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|c| a[c] * (1.0 - t) + b[c] * t)
}

fn scale4(a: [f32; 4], k: f32) -> [f32; 4] {
    a.map(|v| v * k)
}

/// `sd_continuous`.
fn sd_continuous(p: [f32; 2], half: [f32; 2], r: f32) -> f32 {
    let [c0, c1, c2, c3] = shader_consts::CONTINUOUS_POLY;
    let e = CONTINUOUS_K * r;
    let q = [half[0] - p[0].abs(), half[1] - p[1].abs()];
    let v = [e - q[0], e - q[1]];
    if v[0] <= 0.0 || v[1] <= 0.0 {
        return (-q[0]).max(-q[1]);
    }
    let u = v[1].atan2(v[0]) * (4.0 / shader_consts::CONTINUOUS_PI) - 1.0;
    let u2 = u * u;
    (v[0] * v[0] + v[1] * v[1]).sqrt() - e * (c0 + u2 * (c1 + u2 * (c2 + c3 * u2)))
}

/// `sd_rounded`: radii top-left, top-right, bottom-right, bottom-left (y down); negative is
/// continuous.
pub(super) fn sd_rounded(p: [f32; 2], half: [f32; 2], radii: [f32; 4]) -> f32 {
    let r = if p[0] > 0.0 {
        if p[1] > 0.0 { radii[2] } else { radii[1] }
    } else if p[1] > 0.0 {
        radii[3]
    } else {
        radii[0]
    };
    let m = half[0].min(half[1]);
    if r < 0.0 {
        return sd_continuous(p, half, (-r).min(m));
    }
    let r = r.min(m);
    let q = [p[0].abs() - half[0] + r, p[1].abs() - half[1] + r];
    let (a, b) = (q[0].max(0.0), q[1].max(0.0));
    q[0].max(q[1]).min(0.0) + (a * a + b * b).sqrt() - r
}

/// `sd_slanted`: matches `clip.wgsl`'s `sd_slanted`.
pub(super) fn sd_slanted(p: [f32; 2], half: [f32; 2], radii: [f32; 4], slant: f32) -> f32 {
    if slant == 0.0
        || !slant.is_finite()
        || !half[0].is_finite()
        || !half[1].is_finite()
        || half[0] <= 0.0
        || half[1] <= 0.0
    {
        return sd_rounded(p, half, radii);
    }
    let max_t = half[0] / half[1];
    if !max_t.is_finite() || max_t <= 0.0 {
        return sd_rounded(p, half, radii);
    }
    let t = slant.clamp(-max_t, max_t);
    let hx = (half[0] - t.abs() * half[1]).max(0.0);
    let c = 1.0 / (1.0 + t * t).sqrt();
    sd_rounded([(p[0] + t * p[1]) * c, p[1]], [hx * c, half[1]], radii)
}

/// `segment`.
fn segment(p: [f32; 2], a: [f32; 2], b: [f32; 2], hw: f32, round: bool) -> f32 {
    let w = hw.max(0.5);
    let weight = (hw * 2.0).min(1.0);
    let ab = [b[0] - a[0], b[1] - a[1]];
    let len = (ab[0] * ab[0] + ab[1] * ab[1]).sqrt();
    if !len.is_finite() {
        return 0.0;
    }
    let ap = [p[0] - a[0], p[1] - a[1]];
    let d = if len < shader_consts::SEGMENT_MIN_LEN {
        if !round {
            return 0.0;
        }
        (ap[0] * ap[0] + ap[1] * ap[1]).sqrt() - w
    } else {
        let dir = [ab[0] / len, ab[1] / len];
        let along = ap[0] * dir[0] + ap[1] * dir[1];
        if round {
            let t = along.clamp(0.0, len);
            let (dx, dy) = (ap[0] - dir[0] * t, ap[1] - dir[1] * t);
            (dx * dx + dy * dy).sqrt() - w
        } else {
            let across = (dir[0] * ap[1] - dir[1] * ap[0]).abs();
            let q = [(along - len * 0.5).abs() - len * 0.5, across - w];
            let (mx, my) = (q[0].max(0.0), q[1].max(0.0));
            q[0].max(q[1]).min(0.0) + (mx * mx + my * my).sqrt()
        }
    };
    clamp01(0.5 - d) * weight
}

fn edge(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    let e = [b[0] - a[0], b[1] - a[1]];
    let l = (e[0] * e[0] + e[1] * e[1])
        .sqrt()
        .max(shader_consts::EDGE_EPSILON);
    let n = [-e[1] / l, e[0] / l];
    let s = if (c[0] - a[0]) * n[0] + (c[1] - a[1]) * n[1] >= 0.0 {
        1.0
    } else {
        -1.0
    };
    ((p[0] - a[0]) * n[0] + (p[1] - a[1]) * n[1]) * s
}

fn owns(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let swap = a[0] > b[0] || (a[0] == b[0] && a[1] > b[1]);
    let (lo, hi) = if swap { (b, a) } else { (a, b) };
    let e = [hi[0] - lo[0], hi[1] - lo[1]];
    let side = e[0] * (c[1] - lo[1]) - e[1] * (c[0] - lo[0]);
    let v = e[0] * (p[1] - lo[1]) - e[1] * (p[0] - lo[0]);
    if side > 0.0 { v >= 0.0 } else { v < 0.0 }
}

fn soft(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    let d = edge(p, a, b, c);
    let e = [b[0] - a[0], b[1] - a[1]];
    let t = ((p[0] - a[0]) * e[0] + (p[1] - a[1]) * e[1])
        / (e[0] * e[0] + e[1] * e[1]).max(shader_consts::EDGE_EPSILON);
    if !(0.0..=1.0).contains(&t) {
        return if d >= 0.0 { 1.0 } else { 0.0 };
    }
    clamp01(d + 0.5)
}

/// `triangle`.
fn triangle(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2], aa: u32) -> f32 {
    let mut cov = 1.0;
    for (bit, (u, v, w)) in [
        (shader_consts::TRIANGLE_AA_AB, (a, b, c)),
        (shader_consts::TRIANGLE_AA_BC, (b, c, a)),
        (shader_consts::TRIANGLE_AA_CA, (c, a, b)),
    ] {
        if aa & bit != 0 {
            cov *= soft(p, u, v, w);
        } else if !owns(p, u, v, w) {
            return 0.0;
        }
    }
    cov
}

/// `ring_arc`.
fn ring_arc(p: [f32; 2], size: [f32; 2], radii: [f32; 4], bw: f32) -> (f32, f32) {
    let h = bw * 0.5;
    let half = [size[0] * 0.5, size[1] * 0.5];
    let m = half[0].min(half[1]);
    let rc = radii.map(|r| (r.abs().min(m) - h).max(0.0));
    let e = rc.map(|r| r + h);
    let arc = rc.map(|r| r * shader_consts::QUARTER_TURN);
    let s_tr = (size[0] - bw - rc[0] - rc[1]).max(0.0);
    let s_right = s_tr + arc[1];
    let s_br = s_right + (size[1] - bw - rc[1] - rc[2]).max(0.0);
    let s_bottom = s_br + arc[2];
    let s_bl = s_bottom + (size[0] - bw - rc[2] - rc[3]).max(0.0);
    let s_left = s_bl + arc[3];
    let s_tl = s_left + (size[1] - bw - rc[3] - rc[0]).max(0.0);
    let top = p[0] - e[0];
    let right = s_right + p[1] - e[1];
    let bottom = s_bottom + size[0] - e[2] - p[0];
    let left = s_left + size[1] - e[3] - p[1];
    let s = if p[0] > half[0] {
        if p[1] > half[1] {
            let v = [p[0] - (size[0] - e[2]), p[1] - (size[1] - e[2])];
            if v[0] > 0.0 && v[1] > 0.0 {
                s_br + v[1].atan2(v[0]) * rc[2]
            } else if size[0] - p[0] < size[1] - p[1] {
                right
            } else {
                bottom
            }
        } else {
            let v = [p[0] - (size[0] - e[1]), p[1] - e[1]];
            if v[0] > 0.0 && v[1] < 0.0 {
                s_tr + v[0].atan2(-v[1]) * rc[1]
            } else if size[0] - p[0] < p[1] {
                right
            } else {
                top
            }
        }
    } else if p[1] > half[1] {
        let v = [p[0] - e[3], p[1] - (size[1] - e[3])];
        if v[0] < 0.0 && v[1] > 0.0 {
            s_bl + (-v[0]).atan2(v[1]) * rc[3]
        } else if p[0] < size[1] - p[1] {
            left
        } else {
            bottom
        }
    } else {
        let v = [p[0] - e[0], p[1] - e[0]];
        if v[0] < 0.0 && v[1] < 0.0 {
            s_tl + (-v[1]).atan2(-v[0]) * rc[0]
        } else if p[0] < p[1] {
            left
        } else {
            top
        }
    };
    (s, s_tl + arc[0])
}

/// `dash_cov`.
fn dash_cov(s: f32, total: f32, d: [f32; 3]) -> f32 {
    let nominal = d[0] + d[1];
    let k = total.max(shader_consts::DASH_MIN_TOTAL)
        / ((total / nominal + 0.5).floor().max(1.0) * nominal);
    let period = nominal * k;
    let dash = d[0] * k;
    let a = s + d[2] * k - dash * 0.5;
    let m = a - period * (a / period + 0.5).floor();
    clamp01(dash * 0.5 - m.abs() + 0.5)
}

/// `deco_line_cov`: 1-quad analytic SDF coverage for dotted/dashed/wavy text decorations.
fn deco_line_cov(local: [f32; 2], size: [f32; 2], thickness: f32, uv: [f32; 4]) -> f32 {
    if thickness <= 0.0 || size[0] <= 0.0 || size[1] <= 0.0 {
        return 0.0;
    }
    let hx = clamp01(size[0].min(local[0] + 0.5) - 0.0_f32.max(local[0] - 0.5));
    if hx <= 0.0 {
        return 0.0;
    }
    let (period, y_mid, hw) = (uv[0].max(1.0), local[1] - size[1] * 0.5, thickness * 0.5);
    let (r, weight) = (hw.max(0.5), thickness.min(1.0));
    if uv[3] < 1.5 {
        let u = local[0] + uv[2];
        let dx = u - ((u / period).floor() + 0.5) * period;
        return clamp01(0.5 - ((dx * dx + y_mid * y_mid).sqrt() - r)) * weight * hx;
    }
    if uv[3] < 2.5 {
        let dash = uv[1].clamp(0.0, period);
        let hy = clamp01(hw.min(y_mid + 0.5) - (-hw).max(y_mid - 0.5));
        if dash >= period {
            return hx * hy;
        }
        let a = local[0] + uv[2] - dash * 0.5;
        let m = a - period * (a / period + 0.5).floor();
        let dh = dash * 0.5;
        return clamp01(dh.min(m + 0.5) - (-dh).max(m - 0.5)) * hx * hy;
    }
    let (amp, half_p, quarter_p, k) = (
        uv[1].max(0.0),
        period * 0.5,
        period * 0.25,
        std::f32::consts::TAU / period,
    );
    let x = local[0] + uv[2];
    let (mut u, mut y) = (x - period * (x / period).floor(), y_mid);
    if u >= half_p {
        u -= half_p;
        y = -y;
    }
    if u > quarter_p {
        u = half_p - u;
    }
    let (hm, d45) = (quarter_p * 0.5, amp * std::f32::consts::FRAC_1_SQRT_2);
    let (mut t, mut best) = (0.0_f32, u * u + y * y);
    for (cand, sy) in [(hm, d45), (quarter_p, amp), (-hm, -d45)] {
        let d2 = (cand - u) * (cand - u) + (sy - y) * (sy - y);
        if d2 < best {
            best = d2;
            t = cand;
        }
    }
    for _ in 0..2 {
        // One `sin_cos` per Newton step instead of separate `sin` and `cos` of the same angle.
        let (s, c) = (k * t).sin_cos();
        let (f, fp) = (amp * s - y, amp * k * c);
        t = (t - ((t - u) + f * fp) / (1.0 + fp * fp)).clamp(-quarter_p, quarter_p);
    }
    let dy = amp * (k * t).sin() - y;
    let dist = ((t - u) * (t - u) + dy * dy).sqrt();
    clamp01(0.5 - (dist - r)) * weight * hx
}

/// `border_over`.
#[allow(clippy::too_many_arguments)]
fn border_over(
    fill: [f32; 4],
    edge: [f32; 4],
    d: f32,
    inner_d: f32,
    soft: f32,
    bw: f32,
    opacity: f32,
    shrink: bool,
) -> [f32; 4] {
    let cov = clamp01(0.5 - d / (soft * 2.0));
    let ring = (cov - clamp01(0.5 - inner_d / (soft * 2.0))).max(0.0);
    let hide = clamp01(edge[3] / opacity.clamp(shader_consts::OPACITY_EPSILON, 1.0));
    let under = clamp01(
        0.5 - (d + if shrink && hide > shader_consts::OPAQUE_HIDE_THRESHOLD {
            bw * 0.5
        } else {
            0.0
        }) / (soft * 2.0),
    );
    std::array::from_fn(|c| edge[c] * ring + fill[c] * (under * (1.0 - hide * ring)))
}

/// `box_cov`.
pub(super) fn box_cov(p: [f32; 2], half: [f32; 2], radii: [f32; 4]) -> f32 {
    let r = if p[0] > 0.0 {
        if p[1] > 0.0 { radii[2] } else { radii[1] }
    } else if p[1] > 0.0 {
        radii[3]
    } else {
        radii[0]
    };
    if r == 0.0 {
        let e = |a: usize| clamp01(half[a].min(p[a] + 0.5) - (-half[a]).max(p[a] - 0.5));
        return e(0) * e(1);
    }
    clamp01(0.5 - sd_rounded(p, half, radii))
}

/// The per-side widths' inner box of a `KIND_RECT` border: its centre, half size and radii.
pub(super) fn sides_inner(
    i: &Instance,
    center: [f32; 2],
    half: [f32; 2],
) -> ([f32; 2], [f32; 2], [f32; 4]) {
    let w = i.uv;
    let ih = [
        (half[0] - (w[1] + w[3]) * 0.5).max(0.0),
        (half[1] - (w[0] + w[2]) * 0.5).max(0.0),
    ];
    let ic = [
        center[0] + (w[3] - w[1]) * 0.5,
        center[1] + (w[0] - w[2]) * 0.5,
    ];
    let cut = [
        w[0].max(w[3]),
        w[0].max(w[1]),
        w[2].max(w[1]),
        w[2].max(w[3]),
    ];
    let r = i.radii;
    (
        ic,
        ih,
        std::array::from_fn(|n| (r[n].abs() - cut[n]).max(0.0).copysign(r[n])),
    )
}

/// Whether a `KIND_RECT` carries a horizontal box slant (`uv = [tan, 0, 0, -1]`).
pub(super) fn is_slanted(i: &Instance) -> bool {
    i.uv[2] == 0.0 && i.uv[3] < 0.0
}

/// Whether a `KIND_RECT` border has per-side widths.
pub(super) fn has_sides(i: &Instance) -> bool {
    !is_slanted(i) && i.uv[2] >= 0.0 && i.uv != [0.0; 4]
}

/// The colour (premultiplied, before the clip) of one of the box kinds (`KIND_RECT`,
/// `KIND_SHADOW`, `KIND_INSET`, `KIND_GRADIENT`, `KIND_SEGMENT`, `KIND_TRIANGLE`, `KIND_DASHED`,
/// `KIND_RADIAL`) at pixel centre `p`: the `fs` branch for its kind.
#[inline]
pub(super) fn boxes(i: &Instance, kind: Kind, p: [f32; 2]) -> [f32; 4] {
    boxes_dithered(i, kind, p, false, true)
}

/// [`boxes`] with optional element-local TPDF dithering (`srgb_blend` selects the gradient space).
pub(super) fn boxes_dithered(
    i: &Instance,
    kind: Kind,
    p: [f32; 2],
    dither: bool,
    srgb_blend: bool,
) -> [f32; 4] {
    let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
    let center = [i.rect[0] + half[0], i.rect[1] + half[1]];
    let local = [p[0] - i.rect[0], p[1] - i.rect[1]];
    let q = [p[0] - center[0], p[1] - center[1]];
    let soft = i.params[2].max(shader_consts::SOFT_MIN);
    let t_y = || clamp01(local[1] / i.rect[3].max(1.0));
    match kind {
        Kind::Rect => {
            let slanted = is_slanted(i);
            let d = if slanted {
                sd_slanted(q, half, i.radii, i.uv[0])
            } else {
                sd_rounded(q, half, i.radii)
            };
            let bw = i.params[0];
            if bw <= 0.0 {
                return scale4(i.fill, clamp01(0.5 - d / (soft * 2.0)));
            }
            let sides = has_sides(i);
            let inner_d = if sides {
                let (ic, ih, ir) = sides_inner(i, center, half);
                sd_rounded([p[0] - ic[0], p[1] - ic[1]], ih, ir)
            } else {
                d + bw
            };
            border_over(
                i.fill,
                i.border,
                d,
                inner_d,
                soft,
                bw,
                i.params[3],
                !sides && (slanted || i.radii != [0.0; 4]),
            )
        }
        Kind::Shadow => {
            let sigma = i.params[2].max(shader_consts::SHADOW_MIN_SIGMA);
            let cov = shadow::shadow(q, half, sigma, shadow::shadow_radii(i, half));
            shadow::shadow_cutout(i, p, cov, dither)
        }
        Kind::Inset => {
            let spread = i.params[0];
            let ih = half.map(|v| (v - spread).max(0.0));
            let qs = [q[0] - i.uv[0], q[1] - i.uv[1]];
            let lit = if i.params[2] < shader_consts::INSET_SHARP_SIGMA {
                box_cov(
                    qs,
                    ih,
                    i.radii.map(|r| (r.abs() - spread).max(0.0).copysign(r)),
                )
            } else {
                let m = ih[0].min(ih[1]);
                shadow::shadow(
                    qs,
                    ih,
                    i.params[2],
                    i.radii.map(|r| (r.abs() - spread).min(m).max(0.0)),
                )
            };
            let c = scale4(i.fill, box_cov(q, half, i.radii) * (1.0 - clamp01(lit)));
            if dither && i.params[2] >= shader_consts::INSET_SHARP_SIGMA { dither_alpha(c, local) } else { c }
        }
        Kind::Gradient => {
            let d = sd_rounded(q, half, i.radii);
            let t = t_y();
            let bw = i.params[0];
            if bw > 0.0 {
                let raw = mix4(i.border, i.uv, t);
                let edge = if dither { dither_gradient(raw, i.border, i.uv, local, srgb_blend) } else { raw };
                border_over(
                    i.fill,
                    edge,
                    d,
                    d + bw,
                    soft,
                    bw,
                    i.params[3],
                    i.radii != [0.0; 4],
                )
            } else {
                let raw = mix4(i.fill, i.uv, t);
                let col = if dither { dither_gradient(raw, i.fill, i.uv, local, srgb_blend) } else { raw };
                scale4(col, clamp01(0.5 - d / (soft * 2.0)))
            }
        }
        Kind::Segment => scale4(
            i.fill,
            segment(
                p,
                [i.radii[0], i.radii[1]],
                [i.radii[2], i.radii[3]],
                i.params[0],
                i.params[2] > shader_consts::FLAG_ON_THRESHOLD,
            ),
        ),
        Kind::Triangle => scale4(
            i.fill,
            triangle(
                p,
                [i.radii[0], i.radii[1]],
                [i.radii[2], i.radii[3]],
                [i.uv[0], i.uv[1]],
                (i.params[0] + 0.5) as u32,
            ),
        ),
        Kind::Dashed if i.uv[3] > 0.5 => {
            scale4(
                i.fill,
                deco_line_cov(local, [i.rect[2], i.rect[3]], i.params[0], i.uv),
            )
        }
        Kind::Dashed => {
            let d = sd_rounded(q, half, i.radii);
            let bw = i.params[0];
            let ring = clamp01(0.5 - d / (soft * 2.0)) - clamp01(0.5 - (d + bw) / (soft * 2.0));
            if ring == 0.0 {
                return [0.0; 4];
            }
            let (s, total) = ring_arc(local, [i.rect[2], i.rect[3]], i.radii, bw);
            let raw = mix4(i.fill, i.border, t_y());
            let col = if dither { dither_gradient(raw, i.fill, i.border, local, srgb_blend) } else { raw };
            scale4(col, ring * dash_cov(s, total, [i.uv[0], i.uv[1], i.uv[2]]))
        }
        Kind::Radial => radial(i, p, false, dither, srgb_blend),
        Kind::Glyph
        | Kind::Image
        | Kind::Layer
        | Kind::LayerEnd
        | Kind::Effect
        | Kind::BackdropBlur => [0.0; 4],
    }
}

/// `KIND_RADIAL` at `p`: a radial, conic or angled linear stop segment. `inside` says `p` is where the
/// rounded rect covers the pixel whole, so its distance needn't be taken (its coverage is 1).
pub(super) fn radial(i: &Instance, p: [f32; 2], inside: bool, dither: bool, srgb_blend: bool) -> [f32; 4] {
    let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
    let q = [p[0] - (i.rect[0] + half[0]), p[1] - (i.rect[1] + half[1])];
    let soft = i.params[2].max(shader_consts::SOFT_MIN);
    let (t0_raw, t1_raw) = (i.params[0], i.params[3]);
    let (lower_open, upper_open) = (
        t0_raw >= shader_consts::RADIAL_OPEN_THRESHOLD,
        t1_raw >= shader_consts::RADIAL_OPEN_THRESHOLD,
    );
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
    let t = if i.uv[2] > 0.0 {
        let (dx, dy) = (
            (p[0] - i.rect[0] - i.uv[0]) / i.uv[2],
            (p[1] - i.rect[1] - i.uv[1]) / i.uv[3],
        );
        (dx * dx + dy * dy).sqrt()
    } else if i.uv[2] < 0.0 {
        let (dx, dy) = (p[0] - i.rect[0] - i.uv[0], p[1] - i.rect[1] - i.uv[1]);
        let a = if dx != 0.0 || dy != 0.0 {
            dx.atan2(-dy)
        } else {
            0.0
        } - i.uv[3];
        let turn = a * (1.0 / std::f32::consts::TAU);
        turn - turn.floor()
    } else {
        0.5 + (q[0] * i.uv[0] + q[1] * i.uv[1])
    };
    // Outside its stops a segment draws nothing, whatever its coverage: decided first.
    if (lower_open && t < t0) || (upper_open && t >= t1) {
        return [0.0; 4];
    }
    let cov = if inside {
        1.0
    } else {
        let d = if i.uv[2] == 0.0 && i.uv[3] != 0.0 {
            sd_slanted(q, half, i.radii, i.uv[3])
        } else {
            sd_rounded(q, half, i.radii)
        };
        clamp01(0.5 - d / (soft * 2.0))
    };
    let u = if t1 <= t0 + shader_consts::RADIAL_STOP_EPSILON {
        if t >= t0 { 1.0 } else { 0.0 }
    } else {
        clamp01((t - t0) / (t1 - t0))
    };
    let raw = mix4(i.fill, i.border, u);
    let col = if dither { dither_gradient(raw, i.fill, i.border, [p[0] - i.rect[0], p[1] - i.rect[1]], srgb_blend) } else { raw };
    scale4(col, cov)
}

/// Whether row `py`, from pixel centre `x0` to `x1`, is all outside a linear `KIND_RADIAL`
/// segment's open stops: `t` is linear along the row, so both ends on one side means every
/// pixel between is.
pub(super) fn linear_row_outside(i: &Instance, py: f32, x0: f32, x1: f32) -> bool {
    if i.uv[2] != 0.0 {
        return false;
    }
    let (cx, cy) = (i.rect[0] + i.rect[2] * 0.5, i.rect[1] + i.rect[3] * 0.5);
    let t = |px: f32| 0.5 + ((px - cx) * i.uv[0] + (py - cy) * i.uv[1]);
    let (ta, tb) = (t(x0), t(x1));
    let (t0_raw, t1_raw) = (i.params[0], i.params[3]);
    let (thr, off) = (
        shader_consts::RADIAL_OPEN_THRESHOLD,
        shader_consts::RADIAL_OPEN_OFFSET,
    );
    (t0_raw >= thr && ta < t0_raw - off && tb < t0_raw - off)
        || (t1_raw >= thr && ta >= t1_raw - off && tb >= t1_raw - off)
}

#[cfg(test)]
#[path = "shade_tests.rs"]
mod tests;
