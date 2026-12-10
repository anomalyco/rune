//! Deliberately scalar transcription of shader.wgsl. No shared shader generator:
//! keeping the implementations independent catches changes to either lane.
use crate::{Atlas, Primitive};
use libm::{atan2f, cosf, expf, floorf, powf, roundf, sinf, sqrtf};

fn clamp(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}
fn mix(a: f32, b: f32, t: f32) -> f32 {
    a * (1.0 - t) + b * t
}
fn sd(p: [f32; 2], h: [f32; 2], radii: [f32; 4]) -> f32 {
    let index = if p[0] > 0.0 {
        if p[1] > 0.0 { 2 } else { 1 }
    } else if p[1] > 0.0 {
        3
    } else {
        0
    };
    if radii[index] < 0.0 {
        return sd_continuous(p, h, (-radii[index]).min(h[0].min(h[1])));
    }
    let r = radii[index].min(h[0].min(h[1]));
    let q = [p[0].abs() - h[0] + r, p[1].abs() - h[1] + r];
    let a = q[0].max(0.0);
    let b = q[1].max(0.0);
    q[0].max(q[1]).min(0.0) + sqrtf(a * a + b * b) - r
}
fn sd_slanted(p: [f32; 2], h: [f32; 2], radii: [f32; 4], slant: f32) -> f32 {
    if slant == 0.0 || !slant.is_finite() || h[1] <= 0.0 {
        return sd(p, h, radii);
    }
    let max_t = h[0] / h[1];
    let t = slant.clamp(-max_t, max_t);
    let hx = (h[0] - t.abs() * h[1]).max(0.0);
    let c = 1.0 / sqrtf(1.0 + t * t);
    sd([(p[0] + t * p[1]) * c, p[1]], [hx * c, h[1]], radii)
}
/// Apple's continuous corner: from (K·r, K·r) inside the corner, the curve lies K·r·g(u) away.
fn sd_continuous(p: [f32; 2], h: [f32; 2], r: f32) -> f32 {
    let e = 1.528_664_8 * r;
    let q = [h[0] - p[0].abs(), h[1] - p[1].abs()];
    let v = [e - q[0], e - q[1]];
    if v[0] <= 0.0 || v[1] <= 0.0 {
        return (-q[0]).max(-q[1]);
    }
    let u = atan2f(v[1], v[0]) * (4.0 / std::f32::consts::PI) - 1.0;
    let u2 = u * u;
    let g = 1.146_022_9 + u2 * (-0.375_731_6 + u2 * (0.307_966_1 - 0.077_243_54 * u2));
    sqrtf(v[0] * v[0] + v[1] * v[1]) - e * g
}
/// Matches WGSL `sign(r) * max(abs(r) - cut, 0.0)`: zero stays zero even when `cut < 0.0`.
fn inset_radius(r: f32, cut: f32) -> f32 {
    if r == 0.0 {
        0.0
    } else {
        (r.abs() - cut).max(0.0).copysign(r)
    }
}
fn ramp(d: f32, fade: f32) -> f32 {
    if fade == 0.0 {
        return clamp(d + 0.5);
    }
    let x = clamp(d / fade.abs());
    if fade < 0.0 { x } else { x * x * (3.0 - 2.0 * x) }
}
fn erf(x: f32) -> f32 {
    let s = if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        0.0
    };
    let a = x.abs();
    let r = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    let r = r * r;
    s - s / (r * r)
}
fn shadow(p: [f32; 2], h: [f32; 2], sigma: f32, radii: [f32; 4]) -> f32 {
    let lo = p[1] - h[1];
    let hi = p[1] + h[1];
    let start = (-3.0 * sigma).clamp(lo, hi);
    let end = (3.0 * sigma).clamp(lo, hi);
    let step = (end - start) / 4.0;
    let mut y = start + step * 0.5;
    let mut v = 0.0;
    for _ in 0..4 {
        let ry = p[1] - y;
        let [cl, cr] = if ry > 0.0 { [radii[3], radii[2]] } else { [radii[0], radii[1]] };
        let dl = (h[1] - cl - ry.abs()).min(0.0);
        let dr = (h[1] - cr - ry.abs()).min(0.0);
        let left_reach = h[0] - cl + sqrtf((cl * cl - dl * dl).max(0.0));
        let right_reach = h[0] - cr + sqrtf((cr * cr - dr * dr).max(0.0));
        let scale = sqrtf(0.5) / sigma;
        let left = 0.5 + 0.5 * erf((p[0] - right_reach) * scale);
        let right = 0.5 + 0.5 * erf((p[0] + left_reach) * scale);
        let gaussian =
            expf(-(y * y) / (2.0 * sigma * sigma)) / (sqrtf(2.0 * std::f32::consts::PI) * sigma);
        v += (right - left) * gaussian * step;
        y += step;
    }
    v
}

/// Coverage of a stroke segment from `a` to `b`, `hw` half width, round or butt caps
/// (`shader.wgsl` `segment`).
fn segment(p: [f32; 2], a: [f32; 2], b: [f32; 2], hw: f32, round: bool) -> f32 {
    let w = hw.max(0.5);
    let weight = (hw * 2.0).min(1.0);
    let ab = [b[0] - a[0], b[1] - a[1]];
    let len = sqrtf(ab[0] * ab[0] + ab[1] * ab[1]);
    let ap = [p[0] - a[0], p[1] - a[1]];
    let d = if len < 1e-4 {
        if !round {
            return 0.0;
        }
        sqrtf(ap[0] * ap[0] + ap[1] * ap[1]) - w
    } else {
        let dir = [ab[0] / len, ab[1] / len];
        let along = ap[0] * dir[0] + ap[1] * dir[1];
        if round {
            let t = along.clamp(0.0, len);
            let dx = ap[0] - dir[0] * t;
            let dy = ap[1] - dir[1] * t;
            sqrtf(dx * dx + dy * dy) - w
        } else {
            let across = (dir[0] * ap[1] - dir[1] * ap[0]).abs();
            let q = [(along - len * 0.5).abs() - len * 0.5, across - w];
            let mx = q[0].max(0.0);
            let my = q[1].max(0.0);
            q[0].max(q[1]).min(0.0) + sqrtf(mx * mx + my * my)
        }
    };
    clamp(0.5 - d) * weight
}

/// Signed distance from `p` to edge `a -> b`, positive on `c`'s side (`shader.wgsl` `edge`).
fn edge(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    let e = [b[0] - a[0], b[1] - a[1]];
    let l = sqrtf(e[0] * e[0] + e[1] * e[1]).max(1e-6);
    let n = [-e[1] / l, e[0] / l];
    let s = if (c[0] - a[0]) * n[0] + (c[1] - a[1]) * n[1] >= 0.0 {
        1.0
    } else {
        -1.0
    };
    ((p[0] - a[0]) * n[0] + (p[1] - a[1]) * n[1]) * s
}

/// Tie-breaking shared-edge ownership (`shader.wgsl` `owns`).
fn owns(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let swap = a[0] > b[0] || (a[0] == b[0] && a[1] > b[1]);
    let (lo, hi) = if swap { (b, a) } else { (a, b) };
    let e = [hi[0] - lo[0], hi[1] - lo[1]];
    let side = e[0] * (c[1] - lo[1]) - e[1] * (c[0] - lo[0]);
    let v = e[0] * (p[1] - lo[1]) - e[1] * (p[0] - lo[0]);
    if side > 0.0 { v >= 0.0 } else { v < 0.0 }
}

/// Antialiased coverage across a boundary edge `a -> b` (`shader.wgsl` `soft`).
fn soft(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    let d = edge(p, a, b, c);
    let e = [b[0] - a[0], b[1] - a[1]];
    let t = ((p[0] - a[0]) * e[0] + (p[1] - a[1]) * e[1]) / (e[0] * e[0] + e[1] * e[1]).max(1e-6);
    if !(0.0..=1.0).contains(&t) {
        return if d >= 0.0 { 1.0 } else { 0.0 };
    }
    clamp(d + 0.5)
}

/// Filled triangle coverage with per-edge antialiasing bitmask (`shader.wgsl` `triangle`).
fn triangle(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2], aa: u32) -> f32 {
    let mut cov = 1.0;
    if (aa & 1) == 1 {
        cov *= soft(p, a, b, c);
    } else if !owns(p, a, b, c) {
        return 0.0;
    }
    if (aa & 2) == 2 {
        cov *= soft(p, b, c, a);
    } else if !owns(p, b, c, a) {
        return 0.0;
    }
    if (aa & 4) == 4 {
        cov *= soft(p, c, a, b);
    } else if !owns(p, c, a, b) {
        return 0.0;
    }
    cov
}

fn ring_arc(p: [f32; 2], size: [f32; 2], radii: [f32; 4], bw: f32) -> (f32, f32) {
    let h = bw * 0.5;
    let m = (size[0] * 0.5).min(size[1] * 0.5);
    let rc = radii.map(|r| (r.abs().min(m) - h).max(0.0));
    let e = rc.map(|r| r + h);
    let arc = rc.map(|r| r * 1.5707964);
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
    let s = if p[0] > size[0] * 0.5 {
        if p[1] > size[1] * 0.5 {
            let v = [p[0] - (size[0] - e[2]), p[1] - (size[1] - e[2])];
            if v[0] > 0.0 && v[1] > 0.0 { s_br + atan2f(v[1], v[0]) * rc[2] }
            else if size[0] - p[0] < size[1] - p[1] { right } else { bottom }
        } else {
            let v = [p[0] - (size[0] - e[1]), p[1] - e[1]];
            if v[0] > 0.0 && v[1] < 0.0 { s_tr + atan2f(v[0], -v[1]) * rc[1] }
            else if size[0] - p[0] < p[1] { right } else { top }
        }
    } else if p[1] > size[1] * 0.5 {
        let v = [p[0] - e[3], p[1] - (size[1] - e[3])];
        if v[0] < 0.0 && v[1] > 0.0 { s_bl + atan2f(-v[0], v[1]) * rc[3] }
        else if p[0] < size[1] - p[1] { left } else { bottom }
    } else {
        let v = [p[0] - e[0], p[1] - e[0]];
        if v[0] < 0.0 && v[1] < 0.0 { s_tl + atan2f(-v[1], -v[0]) * rc[0] }
        else if p[0] < p[1] { left } else { top }
    };
    (s, s_tl + arc[0])
}
fn dash_cov(s: f32, total: f32, d: [f32; 3]) -> f32 {
    let nominal = d[0] + d[1];
    let k = total.max(0.001) / ((floorf(total / nominal + 0.5)).max(1.0) * nominal);
    let period = nominal * k;
    let dash = d[0] * k;
    let a = s + d[2] * k - dash * 0.5;
    let m = a - period * floorf(a / period + 0.5);
    clamp(dash * 0.5 - m.abs() + 0.5)
}

/// Analytic 1-quad coverage for styled text-decoration lines (`shader.wgsl` `deco_line_cov`).
fn deco_line_cov(local: [f32; 2], size: [f32; 2], thickness: f32, uv: [f32; 4]) -> f32 {
    if thickness <= 0.0 || size[0] <= 0.0 || size[1] <= 0.0 { return 0.0; }
    let hx = clamp(size[0].min(local[0] + 0.5) - 0.0_f32.max(local[0] - 0.5));
    if hx <= 0.0 { return 0.0; }
    let period = uv[0].max(1.0);
    let y_mid = local[1] - size[1] * 0.5;
    let hw = thickness * 0.5;
    let r = hw.max(0.5);
    let weight = thickness.min(1.0);
    if uv[3] < 1.5 {
        let u = local[0] + uv[2];
        let dx = u - (floorf(u / period) + 0.5) * period;
        let d = sqrtf(dx * dx + y_mid * y_mid) - r;
        return clamp(0.5 - d) * weight * hx;
    }
    if uv[3] < 2.5 {
        let dash = uv[1].clamp(0.0, period);
        let hy = clamp(hw.min(y_mid + 0.5) - (-hw).max(y_mid - 0.5));
        if dash >= period { return hx * hy; }
        let a = local[0] + uv[2] - dash * 0.5;
        let m = a - period * floorf(a / period + 0.5);
        let dh = dash * 0.5;
        let cx = clamp(dh.min(m + 0.5) - (-dh).max(m - 0.5));
        return cx * hx * hy;
    }
    let amp = uv[1].max(0.0);
    let half_p = period * 0.5;
    let quarter_p = period * 0.25;
    let k = std::f32::consts::TAU / period;
    let x = local[0] + uv[2];
    let mut u = x - period * floorf(x / period);
    let mut y = y_mid;
    if u >= half_p { u -= half_p; y = -y; }
    if u > quarter_p { u = half_p - u; }
    let hm = quarter_p * 0.5;
    let mut t = 0.0_f32;
    let mut best = u * u + y * y;
    let d45 = amp * std::f32::consts::FRAC_1_SQRT_2;
    for (cand, sy) in [(hm, d45), (quarter_p, amp), (-hm, -d45)] {
        let dy = sy - y;
        let d2 = (cand - u) * (cand - u) + dy * dy;
        if d2 < best { best = d2; t = cand; }
    }
    for _ in 0..2 {
        let f = amp * sinf(k * t) - y;
        let fp = amp * k * cosf(k * t);
        t = (t - ((t - u) + f * fp) / (1.0 + fp * fp)).clamp(-quarter_p, quarter_p);
    }
    let dy = amp * sinf(k * t) - y;
    let dist = sqrtf((t - u) * (t - u) + dy * dy);
    clamp(0.5 - (dist - r)) * weight * hx
}

/// A border over its own background, as CSS paints one (shader.wgsl `border_over`).
#[allow(clippy::too_many_arguments)]
fn border_over(fill: [f32; 4], edge: [f32; 4], d: f32, inner_d: f32, soft: f32, bw: f32, opacity: f32, shrink: bool) -> [f32; 4] {
    let cov = clamp(0.5 - d / (soft * 2.0));
    let ring = (cov - clamp(0.5 - inner_d / (soft * 2.0))).max(0.0);
    let hide = clamp(edge[3] / opacity.clamp(1e-6, 1.0));
    let pull = if shrink && hide > 0.999 { bw * 0.5 } else { 0.0 };
    let under = clamp(0.5 - (d + pull) / (soft * 2.0));
    std::array::from_fn(|c| edge[c] * ring + fill[c] * (under * (1.0 - hide * ring)))
}

/// How much of the pixel at `p` the box covers: the exact area at a square corner, the distance
/// estimate at a rounded one (shader.wgsl `box_cov`).
fn box_cov(p: [f32; 2], h: [f32; 2], radii: [f32; 4]) -> f32 {
    let r = if p[0] > 0.0 {
        if p[1] > 0.0 { radii[2] } else { radii[1] }
    } else if p[1] > 0.0 {
        radii[3]
    } else {
        radii[0]
    };
    if r == 0.0 {
        let e = |a: usize| clamp(h[a].min(p[a] + 0.5) - (-h[a]).max(p[a] - 0.5));
        return e(0) * e(1);
    }
    clamp(0.5 - sd(p, h, radii))
}

pub(crate) fn fragment(i: &Primitive, atlas: &Atlas, screen: [f32; 2]) -> [f32; 4] {
    let kind = i.params[1] as u32;
    // An effect slot (kind 12) holds a compositor's place in the stream and covers no pixels.
    if kind == 12 {
        return [0.0; 4];
    }
    // A glyph's params[0] turns its quad clockwise about the rect centre. Undo the turn so
    // bounds and sampling run in the glyph's own frame; the clip stays on screen.
    let rotated = kind == 2 && i.params[0] != 0.0;
    let p = if rotated {
        let (s, c) = (sinf(i.params[0]), cosf(i.params[0]));
        let center = [i.rect[0] + i.rect[2] * 0.5, i.rect[1] + i.rect[3] * 0.5];
        let d = [screen[0] - center[0], screen[1] - center[1]];
        [center[0] + (c * d[0] + s * d[1]), center[1] + (c * d[1] - s * d[0])]
    } else {
        screen
    };
    let grow = match kind {
        1 => i.params[2] * 3.0 + 1.0,
        2 => 0.0,
        3 | 5 | 6 => 1.0,
        _ => 1.0 + i.params[2] * 2.0,
    };
    let mut lo = [i.rect[0] - grow, i.rect[1] - grow];
    let mut hi = [lo[0] + (i.rect[2] + 2.0 * grow), lo[1] + (i.rect[3] + 2.0 * grow)];
    // One band of a big shadow or border ring rasterizes only its window (`shader.wgsl` `base_vs`).
    if kind <= 1 && i.uv[2] < 0.0 {
        lo = [lo[0].max(i.rect[0] + i.uv[0]), lo[1].max(i.rect[1] + i.uv[1])];
        hi = [hi[0].min(i.rect[0] - i.uv[2]).max(lo[0]), hi[1].min(i.rect[1] + i.uv[3]).max(lo[1])];
    }
    // Rasterization bounds matter for glyphs, bands and very soft shadows. Pixel centers,
    // half-open right/bottom edges, matching the two axis-aligned GPU triangles.
    if p[0] < lo[0] || p[1] < lo[1] || p[0] >= hi[0] || p[1] >= hi[1] {
        return [0.0; 4];
    }
    let h = [i.rect[2] * 0.5, i.rect[3] * 0.5];
    let q = [p[0] - (i.rect[0] + h[0]), p[1] - (i.rect[1] + h[1])];
    let mut col = [0.0; 4];
    match kind {
        0 => {
            let slanted = i.uv[2] == 0.0 && i.uv[3] < 0.0;
            let d = if slanted { sd_slanted(q, h, i.radii, i.uv[0]) } else { sd(q, h, i.radii) };
            let soft = i.params[2].max(0.5);
            let bw = i.params[0];
            if bw > 0.0 {
                // Per-side widths (top, right, bottom, left) in `uv`; a band window has uv[2] < 0;
                // a slanted rect carries `[tan, 0, 0, -1]`.
                let w = i.uv;
                let sides = !slanted && w[2] >= 0.0 && w != [0.0; 4];
                let inner_d = if sides {
                    let ih = [(h[0] - (w[1] + w[3]) * 0.5).max(0.0), (h[1] - (w[0] + w[2]) * 0.5).max(0.0)];
                    let at = [q[0] - (w[3] - w[1]) * 0.5, q[1] - (w[0] - w[2]) * 0.5];
                    let cut = [w[0].max(w[3]), w[0].max(w[1]), w[2].max(w[1]), w[2].max(w[3])];
                    sd(at, ih, std::array::from_fn(|n| inset_radius(i.radii[n], cut[n])))
                } else {
                    d + bw
                };
                col = border_over(i.fill, i.border, d, inner_d, soft, bw, i.params[3], !sides && (slanted || i.radii != [0.0; 4]));
            } else {
                col = i.fill.map(|c| c * clamp(0.5 - d / (soft * 2.0)));
            }
        }
        1 => {
            let m = h[0].min(h[1]);
            let raw = if i.uv[2] > 0.0 { [i.radii[0]; 4] } else { i.radii };
            let mut cov = shadow(q, h, i.params[2].max(0.01), raw.map(|r| r.abs().min(m)));
            if i.uv[2] > 0.0 {
                let hole = [i.uv[2] * 0.5, i.uv[3] * 0.5];
                let at = [p[0] - (i.rect[0] + i.uv[0] + hole[0]), p[1] - (i.rect[1] + i.uv[1] + hole[1])];
                cov *= clamp(0.5 + sd(at, hole, [i.radii[3]; 4]));
            }
            col = i.fill.map(|c| c * cov);
        }
        2 => {
            let cov = if i.uv[2] > 0.0 || rotated {
                let span = if i.uv[2] > 0.0 { [i.uv[2], i.uv[3]] } else { [i.rect[2], i.rect[3]] };
                let px = (p[0] - i.rect[0]) * span[0] / i.rect[2] - 0.5;
                let py = (p[1] - i.rect[1]) * span[1] / i.rect[3] - 0.5;
                let x = (i.uv[0] + floorf(px)) as i32;
                let y = (i.uv[1] + floorf(py)) as i32;
                let fx = px - floorf(px);
                let fy = py - floorf(py);
                mix(
                    mix(atlas.load(x, y), atlas.load(x + 1, y), fx),
                    mix(atlas.load(x, y + 1), atlas.load(x + 1, y + 1), fx),
                    fy,
                )
            } else {
                atlas.load(
                    (i.uv[0] + floorf(p[0] - i.rect[0])) as i32,
                    (i.uv[1] + floorf(p[1] - i.rect[1])) as i32,
                )
            };
            col = i.fill.map(|c| c * powf(cov, i.params[3]));
        }
        3 => {
            let cov = box_cov(q, h, i.radii);
            let spread = i.params[0];
            let ih = h.map(|v| (v - spread).max(0.0));
            let q = [q[0] - i.uv[0], q[1] - i.uv[1]];
            let lit = if i.params[2] < 0.3 {
                box_cov(q, ih, i.radii.map(|r| inset_radius(r, spread)))
            } else {
                let m = ih[0].min(ih[1]);
                shadow(
                    q,
                    ih,
                    i.params[2],
                    i.radii.map(|r| (r.abs() - spread).min(m).max(0.0)),
                )
            };
            col = i.fill.map(|c| c * cov * (1.0 - clamp(lit)));
        }
        4 => {
            let d = sd(q, h, i.radii);
            let soft = i.params[2].max(0.5);
            let bw = i.params[0];
            let t = clamp((p[1] - i.rect[1]) / i.rect[3].max(1.0));
            col = if bw > 0.0 {
                let edge = std::array::from_fn(|c| mix(i.border[c], i.uv[c], t));
                border_over(i.fill, edge, d, d + bw, soft, bw, i.params[3], i.radii != [0.0; 4])
            } else {
                let cov = clamp(0.5 - d / (soft * 2.0));
                std::array::from_fn(|c| mix(i.fill[c], i.uv[c], t) * cov)
            };
        }
        5 => {
            let cov = segment(
                screen,
                [i.radii[0], i.radii[1]],
                [i.radii[2], i.radii[3]],
                i.params[0],
                i.params[2] > 0.5,
            );
            col = i.fill.map(|c| c * cov);
        }
        6 => {
            let cov = triangle(
                screen,
                [i.radii[0], i.radii[1]],
                [i.radii[2], i.radii[3]],
                [i.uv[0], i.uv[1]],
                (i.params[0] + 0.5) as u32,
            );
            col = i.fill.map(|c| c * cov);
        }
        10 => {
            let local = [p[0] - i.rect[0], p[1] - i.rect[1]];
            if i.uv[3] > 0.5 {
                let cov = deco_line_cov(local, [i.rect[2], i.rect[3]], i.params[0], i.uv);
                col = i.fill.map(|c| c * cov);
            } else {
                let d = sd(q, h, i.radii);
                let soft = i.params[2].max(0.5);
                let ring = clamp(0.5 - d / (soft * 2.0)) - clamp(0.5 - (d + i.params[0]) / (soft * 2.0));
                let t = clamp((p[1] - i.rect[1]) / i.rect[3].max(1.0));
                let (s, total) = ring_arc(local, [i.rect[2], i.rect[3]], i.radii, i.params[0]);
                let cov = ring * dash_cov(s, total, [i.uv[0], i.uv[1], i.uv[2]]);
                col = std::array::from_fn(|c| mix(i.fill[c], i.border[c], t) * cov);
            }
        }
        11 => {
            let d = if i.uv[2] == 0.0 && i.uv[3] != 0.0 {
                sd_slanted(q, h, i.radii, i.uv[3])
            } else {
                sd(q, h, i.radii)
            };
            let soft = i.params[2].max(0.5);
            let cov = clamp(0.5 - d / (soft * 2.0));
            let t0_raw = i.params[0];
            let t1_raw = i.params[3];
            let lower_open = t0_raw >= 1.5;
            let upper_open = t1_raw >= 1.5;
            let t0 = if lower_open { t0_raw - 2.0 } else { t0_raw };
            let t1 = if upper_open { t1_raw - 2.0 } else { t1_raw };
            let t = if i.uv[2] > 0.0 {
                let dx = (p[0] - i.rect[0] - i.uv[0]) / i.uv[2];
                let dy = (p[1] - i.rect[1] - i.uv[1]) / i.uv[3];
                sqrtf(dx * dx + dy * dy)
            } else {
                0.5 + (q[0] * i.uv[0] + q[1] * i.uv[1])
            };
            if !((lower_open && t < t0) || (upper_open && t >= t1)) {
                let u = if t1 <= t0 + 1e-6 {
                    if t >= t0 { 1.0 } else { 0.0 }
                } else {
                    clamp((t - t0) / (t1 - t0))
                };
                col = std::array::from_fn(|c| mix(i.fill[c], i.border[c], u) * cov);
            }
        }
        _ => panic!("unsupported primitive kind"),
    }
    let clip = clip_coverage(i, screen);
    col.map(|c| c * clip)
}

pub(crate) fn layer_clip_coverage(i: &Primitive, screen: [f32; 2]) -> f32 {
    clip_coverage(i, screen) * if i.params[3] != 1.0 { hole_alpha(screen, i.radii) } else { 1.0 }
}

/// A layer's round hole (`El::cutout_circle`): centre `h[0..2]`, clear within `h[2]`, whole from
/// `h[3]`, linear between and at least a pixel wide; none when `h[3]` is zero.
fn hole_alpha(p: [f32; 2], h: [f32; 4]) -> f32 {
    if h[3] <= 0.0 { return 1.0; }
    let (dx, dy) = (p[0] - h[0], p[1] - h[1]);
    clamp((sqrtf(dx * dx + dy * dy) - (h[2] + h[3]) * 0.5) / (h[3] - h[2]).max(1.0) + 0.5)
}

/// Matches `instance.rs::pack_clip_radii` so CPU clipping sees the same packed quantization
/// (`0.5` px / `2.0` px mixed steps, clamped to half the shorter clip side) as `clip.wgsl`.
/// `NaN` corner radii and clips with non-positive or `NaN` extents clamp to `0.0`.
pub(crate) fn pack_clip_radii(clip: [f32; 4], radii: [f32; 4]) -> u32 {
    const UNIFORM_MAX: f32 = f32::from_bits(0x5fff_ffff);
    let w = (clip[2] - clip[0]).max(0.0);
    let h = (clip[3] - clip[1]).max(0.0);
    let half = (w.min(h) * 0.5).min(UNIFORM_MAX);
    let clamped = radii.map(|radius| {
        // Guard NaN before `.min(half)`: IEEE 754 `f32::min` returns the non-NaN operand (`half`).
        let r = if radius.is_nan() { 0.0 } else { radius.abs().min(half) };
        if r == 0.0 { 0.0 } else if radius < 0.0 { -r } else { r }
    });
    if clamped[0] == clamped[1] && clamped[1] == clamped[2] && clamped[2] == clamped[3] {
        return if clamped[0] == 0.0 { 0 } else { clamped[0].to_bits() };
    }
    let continuous = clamped.iter().any(|&r| r < 0.0);
    let max_r = clamped.iter().fold(0.0f32, |m, r| m.max(r.abs()));
    let coarse = max_r > 63.5;
    let inv_step = if coarse { 0.5 } else { 2.0 };
    let mut bits = 0x6000_0000u32
        | if continuous { 0x8000_0000 } else { 0 }
        | if coarse { 0x1000_0000 } else { 0 };
    for (idx, r) in clamped.into_iter().enumerate() {
        let q = roundf(r.abs() * inv_step).clamp(0.0, 127.0) as u32;
        bits |= q << (idx * 7);
    }
    bits
}

fn unpack_clip_radii(w: u32) -> [f32; 4] {
    if w == 0 {
        return [0.0; 4];
    }
    if (w & 0x6000_0000) != 0x6000_0000 {
        return [f32::from_bits(w); 4];
    }
    let step = if (w & 0x1000_0000) != 0 { 2.0 } else { 0.5 };
    let sign = if (w & 0x8000_0000) != 0 { -1.0 } else { 1.0 };
    std::array::from_fn(|idx| {
        let q = (w >> (idx * 7)) & 0x7f;
        if q == 0 { 0.0 } else { q as f32 * step * sign }
    })
}

fn clip_coverage(i: &Primitive, screen: [f32; 2]) -> f32 {
    let origin = i.fade_origin.unwrap_or(i.clip);
    let p = screen;
    let hard = [p[0] - i.clip[0], p[1] - i.clip[1], i.clip[2] - p[0], i.clip[3] - p[1]];
    let mut alpha: f32 = (0..4).map(|edge| {
        let width = half::f16::from_f32(i.fade[edge].clamp(-65504.0, 65504.0)).to_f32();
        let distance = if edge < 2 { i.clip[edge] - origin[edge] } else { origin[edge] - i.clip[edge] };
        let w = i.fade[edge].abs();
        let offset = if w > 0.0 { (distance / w).clamp(0.0, 1.0) } else { 0.0 };
        let offset = libm::floorf(offset * 255.0 + 0.5) / 255.0;
        if offset >= 1.0 { ramp(hard[edge], 0.0) }
        else if offset > 0.0 { ramp(hard[edge], 0.0).min(ramp(hard[edge] + offset * width.abs(), width)) }
        else { ramp(hard[edge], width) }
    }).product();
    let radii = if i.params[1] == 8.0 && !matches!(i.params[3], 3.0 | 5.0) { i.clip_radii.unwrap_or(i.border) } else { i.clip_radii.unwrap_or([0.0; 4]) };
    let packed = pack_clip_radii(i.clip, radii);
    if packed != 0 {
        let half = [(i.clip[2] - i.clip[0]) * 0.5, (i.clip[3] - i.clip[1]) * 0.5];
        let q = [p[0] - i.clip[0] - half[0], p[1] - i.clip[1] - half[1]];
        alpha *= clamp(0.5 - sd(q, half, unpack_clip_radii(packed)));
    }
    alpha
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_negative_fade_ramps_linearly_and_a_positive_one_eases() {
        for (d, linear) in [(0.0, 0.0), (4.0, 0.25), (8.0, 0.5), (12.0, 0.75), (16.0, 1.0), (20.0, 1.0)] {
            assert!((ramp(d, -16.0) - linear).abs() < 1e-6, "linear at {d}: {}", ramp(d, -16.0));
        }
        assert!((ramp(4.0, 16.0) - 0.15625).abs() < 1e-6, "smoothstep a quarter in");
        assert_eq!(ramp(8.0, 16.0), ramp(8.0, -16.0), "both are half way at the middle");
    }

    // Walking the ring's centre line clockwise, arc length grows by the distance walked and
    // comes back round to zero after exactly the line's length.
    #[test]
    fn ring_arc_walks_the_centre_line() {
        for (size, radii, bw) in [
            ([40.0f32, 20.0], [10.0f32; 4], 2.0f32),
            ([30.0, 30.0], [0.0, 6.0, 15.0, 3.0], 1.0),
            ([50.0, 12.0], [6.0; 4], 0.5),
            ([24.0, 18.0], [0.0; 4], 1.5),
        ] {
            let h = bw * 0.5;
            let rc = radii.map(|r: f32| (r.min(size[0].min(size[1]) * 0.5) - h).max(0.0));
            let (_, total) = ring_arc([size[0] * 0.5, h], size, radii, bw);
            let expected = 2.0 * (size[0] + size[1] - 2.0 * bw)
                - (2.0 - std::f32::consts::FRAC_PI_2) * rc.iter().sum::<f32>();
            assert!((total - expected).abs() < 1e-3, "{total} vs {expected}");
            // Sample the centre line by marching a point round the inset rounded rect.
            let mut points = Vec::new();
            let steps = 400;
            for n in 0..steps {
                let angle = n as f32 / steps as f32 * std::f32::consts::TAU;
                let dir = [libm::sinf(angle), -libm::cosf(angle)];
                // Ray from the centre to the centre line: bisect on the ring's centre distance.
                let (mut lo, mut hi) = (0.0, size[0] + size[1]);
                for _ in 0..60 {
                    let mid = (lo + hi) * 0.5;
                    let q = [dir[0] * mid, dir[1] * mid];
                    if sd(q, [size[0] * 0.5, size[1] * 0.5], radii) + h < 0.0 { lo = mid } else { hi = mid }
                }
                points.push([size[0] * 0.5 + dir[0] * lo, size[1] * 0.5 + dir[1] * lo]);
            }
            // Each step advances s by the chord, or up to a corner's detour where the line turns
            // sharply, and the steps add up to one trip round.
            let mut trip = 0.0;
            for n in 1..=steps {
                let (a, b) = (points[n - 1], points[n % steps]);
                let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                let chord = sqrtf(dx * dx + dy * dy);
                let ds = (ring_arc(b, size, radii, bw).0 - ring_arc(a, size, radii, bw).0).rem_euclid(total);
                assert!(ds > chord - 1e-3 && ds < chord * 1.5 + 1e-3, "{size:?} {radii:?} step {n}: {ds} vs {chord}");
                trip += ds;
            }
            assert!((trip - total).abs() < 1e-2, "{trip} vs {total}");
        }
    }

    #[test]
    fn dash_pattern_closes_at_the_seam() {
        for total in [37.3, 100.0, 251.9, 3.0] {
            for d in [[4.0, 3.0, 0.0], [6.0, 2.5, 1.7], [10.0, 10.0, -4.0]] {
                for n in 0..50 {
                    let s = n as f32 * 0.37;
                    assert!((dash_cov(s, total, d) - dash_cov(s + total, total, d)).abs() < 1e-3);
                    assert!((dash_cov(s, total, d) - dash_cov(s - total, total, d)).abs() < 1e-3);
                }
            }
        }
        // With no phase the pattern starts on a dash: half covered at s = 0, full just after.
        assert!((dash_cov(0.0, 100.0, [4.0, 3.0, 0.0]) - 0.5).abs() < 1e-4);
        assert_eq!(dash_cov(1.0, 100.0, [4.0, 3.0, 0.0]), 1.0);
        // One nominal period of phase is one whole stretched period.
        for n in 0..50 {
            let s = n as f32 * 1.3;
            assert!((dash_cov(s, 100.0, [4.0, 3.0, 7.0]) - dash_cov(s, 100.0, [4.0, 3.0, 0.0])).abs() < 1e-3);
        }
    }

    #[test]
    fn pack_clip_radii_matches_uniform_fine_coarse_and_continuous_encoding() {
        let clip = [0.0, 0.0, 600.0, 600.0];
        assert_eq!(pack_clip_radii(clip, [0.0; 4]), 0);
        // Uniform corners round-trip as exact f32 bits.
        let uniform = pack_clip_radii(clip, [-12.25; 4]);
        assert_eq!(unpack_clip_radii(uniform), [-12.25; 4]);
        // Mixed corners <= 63.5 px quantize to 0.5 px steps.
        let fine = pack_clip_radii(clip, [10.2, 4.8, 0.0, 63.4]);
        assert_eq!(unpack_clip_radii(fine), [10.0, 5.0, 0.0, 63.5]);
        // Mixed corners > 63.5 px quantize to 2.0 px steps and saturate at 254 px.
        let coarse = pack_clip_radii(clip, [-71.3, -280.0, 0.0, -13.1]);
        assert_eq!(unpack_clip_radii(coarse), [-72.0, -254.0, 0.0, -14.0]);
        // Radii clamp to half the shorter clip side.
        let small_clip = [0.0, 0.0, 20.0, 40.0];
        assert_eq!(unpack_clip_radii(pack_clip_radii(small_clip, [50.0, 12.0, 15.0, 10.0])), [10.0; 4]);
    }

    #[test]
    fn pack_clip_radii_clamps_nan_neg_zero_infinities_and_degenerate_clips() {
        let clip = [0.0, 0.0, 40.0, 40.0];
        let uniform_max = f32::from_bits(0x5fff_ffff);

        for nan in [f32::NAN, f32::from_bits(0xffc0_0000), f32::from_bits(0x7f80_0001)] {
            assert_eq!(pack_clip_radii(clip, [nan; 4]), 0);
            assert_eq!(pack_clip_radii(clip, [nan, 0.0, 0.0, 0.0]), 0);
        }
        assert_eq!(
            unpack_clip_radii(pack_clip_radii(clip, [f32::NAN, 8.0, 0.0, 4.5])),
            [0.0, 8.0, 0.0, 4.5]
        );
        let mixed_neg = unpack_clip_radii(pack_clip_radii(clip, [f32::NAN, -8.0, 0.0, -4.5]));
        assert_eq!(mixed_neg, [0.0, -8.0, 0.0, -4.5]);
        assert_eq!(mixed_neg[0].to_bits(), 0);
        assert_eq!(pack_clip_radii(clip, [-0.0; 4]), 0);
        assert_eq!(pack_clip_radii(clip, [f32::INFINITY; 4]), 20.0_f32.to_bits());
        assert_eq!(pack_clip_radii(clip, [f32::NEG_INFINITY; 4]), (-20.0_f32).to_bits());
        assert_eq!(
            pack_clip_radii([0.0, 0.0, 1e35, 1e35], [f32::INFINITY; 4]),
            uniform_max.to_bits()
        );
        assert_eq!(
            pack_clip_radii([0.0, 0.0, 1e35, 1e35], [f32::NEG_INFINITY; 4]),
            (-uniform_max).to_bits()
        );
        for bad_clip in [
            [f32::NAN, 0.0, 40.0, 40.0],
            [0.0, 0.0, 40.0, f32::NAN],
            [f32::INFINITY, 0.0, f32::INFINITY, 40.0],
            [40.0, 0.0, 10.0, 40.0],
            [0.0, 0.0, -0.0, 40.0],
        ] {
            assert_eq!(pack_clip_radii(bad_clip, [10.0; 4]), 0);
            assert_eq!(pack_clip_radii(bad_clip, [-10.0; 4]), 0);
        }
        assert_eq!(pack_clip_radii([0.0, 0.0, f32::INFINITY, 40.0], [30.0; 4]), 20.0_f32.to_bits());
        assert_eq!(
            pack_clip_radii([0.0, 0.0, f32::INFINITY, f32::INFINITY], [f32::INFINITY; 4]),
            uniform_max.to_bits()
        );
    }

    #[test]
    fn inset_radius_keeps_zero_corners_square_under_negative_spread() {
        assert_eq!(inset_radius(0.0, -4.0), 0.0);
        assert_eq!(inset_radius(6.0, -4.0), 10.0);
        assert_eq!(inset_radius(-6.0, -4.0), -10.0);
        assert_eq!(inset_radius(-6.0, 8.0), -0.0);
    }

    #[test]
    fn deco_line_cov_renders_dotted_dashed_and_wavy_in_one_quad() {
        // Dotted 1 px: alternating crisp dots and clear gaps.
        assert_eq!(deco_line_cov([0.5, 0.5], [10.0, 1.0], 1.0, [2.0, 0.0, 0.5, 1.0]), 1.0);
        assert_eq!(deco_line_cov([1.5, 0.5], [10.0, 1.0], 1.0, [2.0, 0.0, 0.5, 1.0]), 0.0);
        assert_eq!(deco_line_cov([2.5, 0.5], [10.0, 1.0], 1.0, [2.0, 0.0, 0.5, 1.0]), 1.0);
        assert_eq!(deco_line_cov([10.5, 0.5], [10.0, 1.0], 1.0, [2.0, 0.0, 0.5, 1.0]), 0.0);

        // Dashed 1 px: 3-on / 2-off.
        let dash_row: Vec<f32> = (0..6)
            .map(|x| deco_line_cov([x as f32 + 0.5, 0.5], [12.0, 1.0], 1.0, [5.0, 3.0, 0.0, 2.0]))
            .collect();
        assert_eq!(dash_row, vec![1.0, 1.0, 1.0, 0.0, 0.0, 1.0]);

        // Wavy 2x (period 12, amp 2, thickness 2, height 6): hits trough at x=3, crest at x=9.
        let uv_wave = [12.0, 2.0, 0.0, 3.0];
        assert!(deco_line_cov([3.0, 5.0], [24.0, 6.0], 2.0, uv_wave) > 0.9);
        assert!(deco_line_cov([3.0, 1.0], [24.0, 6.0], 2.0, uv_wave) < 0.05);
        assert!(deco_line_cov([9.0, 1.0], [24.0, 6.0], 2.0, uv_wave) > 0.9);
        assert!(deco_line_cov([9.0, 5.0], [24.0, 6.0], 2.0, uv_wave) < 0.05);

        // Degenerate zero thickness draws nothing.
        assert_eq!(deco_line_cov([3.0, 3.0], [24.0, 6.0], 0.0, uv_wave), 0.0);
    }
}
