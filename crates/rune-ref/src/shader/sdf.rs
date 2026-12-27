use rune_libm::{atan2f, cosf, expf, floorf, sinf, sqrtf};

pub(super) fn clamp(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}
pub(super) fn sd(p: [f32; 2], h: [f32; 2], radii: [f32; 4]) -> f32 {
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
pub(super) fn sd_slanted(p: [f32; 2], h: [f32; 2], radii: [f32; 4], slant: f32) -> f32 {
    if slant == 0.0
        || !slant.is_finite()
        || !h[0].is_finite()
        || !h[1].is_finite()
        || h[0] <= 0.0
        || h[1] <= 0.0
    {
        return sd(p, h, radii);
    }
    let max_t = h[0] / h[1];
    if !max_t.is_finite() || max_t <= 0.0 {
        return sd(p, h, radii);
    }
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
pub(super) fn inset_radius(r: f32, cut: f32) -> f32 {
    if r == 0.0 {
        0.0
    } else {
        (r.abs() - cut).max(0.0).copysign(r)
    }
}
pub(super) fn ramp(d: f32, fade: f32) -> f32 {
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
pub(super) fn shadow(p: [f32; 2], h: [f32; 2], sigma: f32, radii: [f32; 4]) -> f32 {
    if !h[0].is_finite()
        || !h[1].is_finite()
        || h[0] <= 0.0
        || h[1] <= 0.0
        || !sigma.is_finite()
        || sigma <= 0.0
    {
        return 0.0;
    }
    let lo = p[1] - h[1];
    let hi = p[1] + h[1];
    if lo > hi || !lo.is_finite() || !hi.is_finite() {
        return 0.0;
    }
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
pub(super) fn segment(p: [f32; 2], a: [f32; 2], b: [f32; 2], hw: f32, round: bool) -> f32 {
    let w = hw.max(0.5);
    let weight = (hw * 2.0).min(1.0);
    let ab = [b[0] - a[0], b[1] - a[1]];
    let len = sqrtf(ab[0] * ab[0] + ab[1] * ab[1]);
    if !len.is_finite() {
        return 0.0;
    }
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
pub(super) fn triangle(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2], aa: u32) -> f32 {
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

pub(super) fn ring_arc(p: [f32; 2], size: [f32; 2], radii: [f32; 4], bw: f32) -> (f32, f32) {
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
pub(super) fn dash_cov(s: f32, total: f32, d: [f32; 3]) -> f32 {
    if d[0] <= 0.0 || d[1] <= 0.0 {
        return 0.0;
    }
    let nominal = d[0] + d[1];
    let k = total.max(0.001) / ((floorf(total / nominal + 0.5)).max(1.0) * nominal);
    let period = nominal * k;
    let dash = d[0] * k;
    let a = s + d[2] * k - dash * 0.5;
    let m = a - period * floorf(a / period + 0.5);
    clamp(dash * 0.5 - m.abs() + 0.5)
}

/// Analytic 1-quad coverage for styled text-decoration lines (`shader.wgsl` `deco_line_cov`).
pub(super) fn deco_line_cov(local: [f32; 2], size: [f32; 2], thickness: f32, uv: [f32; 4]) -> f32 {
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
