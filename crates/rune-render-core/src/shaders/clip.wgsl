// Shared clip maths: the uber shader and compositor shaders (`rune::render::CLIP_WGSL`) use these.
// `clip_alpha(p, clip, fade)` takes a window device-pixel position, an instance's `clip` and its
// `fade` words (`vec4<u32>`), and returns the coverage of its rectangular, soft-edged and rounded
// (circular or continuous) clip.

// Apple's continuous corner of radius r: its curve leaves each edge K·r from the corner, and
// from the point (K·r, K·r) inside the corner it lies K·r·g(u) away, u running -1..1 across
// the quarter turn (0 on the diagonal; within 0.32% of r). Each quadrant takes its own
// corner's whole curve, as Core Animation does when K·r passes half the shorter side.
const CONTINUOUS_K: f32 = 1.52866483;
fn sd_continuous(p: vec2<f32>, half: vec2<f32>, r: f32) -> f32 {
    let e = CONTINUOUS_K * r;
    let q = half - abs(p);
    let v = vec2<f32>(e) - q;
    if (v.x <= 0.0 || v.y <= 0.0) { return max(-q.x, -q.y); }
    let u = atan2(v.y, v.x) * (4.0 / 3.14159265) - 1.0;
    let u2 = u * u;
    return length(v) - e * (1.14602295 + u2 * (-0.37573161 + u2 * (0.30796609 - 0.07724354 * u2)));
}

fn sd_rounded(p: vec2<f32>, half: vec2<f32>, radii: vec4<f32>) -> f32 {
    // radii: top-left, top-right, bottom-right, bottom-left (y down). Negative is continuous.
    var r = radii.x;
    if (p.x > 0.0) {
        r = select(radii.y, radii.z, p.y > 0.0);
    } else {
        r = select(radii.x, radii.w, p.y > 0.0);
    }
    if (r < 0.0) { return sd_continuous(p, half, min(-r, min(half.x, half.y))); }
    r = min(r, min(half.x, half.y));
    let q = abs(p) - half + vec2<f32>(r);
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0))) - r;
}

// Signed distance to a slanted rounded box inscribed inside `[-half, half]`: `slant` is
// `tan(radians)` (positive leans the top edge right), clamped to `half.x / half.y` so narrow
// boxes stay inside their rect. Scaling `x` by `cos(theta) = inverseSqrt(1 + t * t)` gives true
// Euclidean distance on all four edges (uniform border width and 1 px anti-aliasing).
fn sd_slanted(p: vec2<f32>, half: vec2<f32>, radii: vec4<f32>, slant: f32) -> f32 {
    if (slant == 0.0 || half.y <= 0.0) {
        return sd_rounded(p, half, radii);
    }
    let max_t = half.x / half.y;
    let t = clamp(slant, -max_t, max_t);
    let hx = max(half.x - abs(t) * half.y, 0.0);
    let c = inverseSqrt(1.0 + t * t);
    return sd_rounded(vec2<f32>((p.x + t * p.y) * c, p.y), vec2<f32>(hx * c, half.y), radii);
}

// A soft edge's coverage `d` in from it: smoothstep over `fade`, linear over `-fade` when it's
// negative (`El::clip_fade_linear`), and a hard, anti-aliased edge at zero.
fn ramp(d: f32, fade: f32) -> f32 {
    if (fade == 0.0) {
        return clamp(d + 0.5, 0.0, 1.0);
    }
    let x = clamp(d / abs(fade), 0.0, 1.0);
    if (fade < 0.0) {
        return x;
    }
    return x * x * (3.0 - 2.0 * x);
}

// Piecewise-linear soft edge through up to three interior `(t, alpha)` stops already unpacked
// into `ts` and `ys`, anchored at `(0, 0)` and `(1, 1)` (`ScrollFade::stops`).
fn ramp_stops(d: f32, fade: f32, ts: vec4<f32>, ys: vec4<f32>) -> f32 {
    if (fade == 0.0) {
        return clamp(d + 0.5, 0.0, 1.0);
    }
    let w = abs(fade);
    if (d >= w) {
        return 1.0;
    }
    if (d <= 0.0) {
        return 0.0;
    }
    let x = d / w;
    var px = 0.0;
    var py = 0.0;
    for (var k = 0u; k < 4u; k++) {
        let nx = ts[k];
        let ny = ys[k];
        if (x <= nx) {
            let span = nx - px;
            if (span > 1e-6) {
                return mix(py, ny, (x - px) / span);
            }
            return ny;
        }
        px = nx;
        py = ny;
    }
    return 1.0;
}

fn unpack_clip_radii(w: u32) -> vec4<f32> {
    if (w == 0u) { return vec4<f32>(0.0); }
    if ((w & 0x60000000u) != 0x60000000u) {
        return vec4<f32>(bitcast<f32>(w));
    }
    let step = select(0.5, 2.0, (w & 0x10000000u) != 0u);
    let sgn = select(1.0, -1.0, (w & 0x80000000u) != 0u);
    return vec4<f32>(
        f32(w & 0x7fu),
        f32((w >> 7u) & 0x7fu),
        f32((w >> 14u) & 0x7fu),
        f32((w >> 21u) & 0x7fu),
    ) * (step * sgn);
}

// Unpacks two IEEE-754 binary16 half floats (low in bits 0..16, high in 16..32) using only
// core u32/f32 ops, so shaders validate without Naga's `SHADER_FLOAT16_IN_FLOAT32` capability.
// Each half is decoded with scalar selects: a vector select of integers becomes GLSL's
// `mix(uvec2, uvec2, bvec2)`, which GLSL ES 3.00 (WebGL2) doesn't have.
fn unpack_f16(h: u32) -> f32 {
    let sign = (h & 0x8000u) << 16u;
    let exp = (h >> 10u) & 0x1Fu;
    let mant = h & 0x03FFu;
    let sub = sign | bitcast<u32>(f32(mant) * (1.0 / 16777216.0));
    let norm = sign | ((exp + 112u) << 23u) | (mant << 13u);
    let inf_nan = sign | 0x7F800000u | (mant << 13u) | select(0u, 0x00400000u, mant != 0u);
    return bitcast<f32>(select(select(norm, inf_nan, exp == 31u), sub, exp == 0u));
}
fn unpack_f16x2(packed: u32) -> vec2<f32> {
    return vec2<f32>(unpack_f16(packed & 0xFFFFu), unpack_f16(packed >> 16u));
}

fn clip_alpha_stops(p: vec2<f32>, c: vec4<f32>, packed: vec4<u32>, stops: vec2<f32>) -> f32 {
    if (!(c.z > c.x && c.w > c.y)) {
        return 0.0;
    }
    var f = vec4<f32>(0.0);
    if ((packed.x | packed.y) != 0u) {
        f = vec4<f32>(unpack_f16x2(packed.x), unpack_f16x2(packed.y));
    }
    let hard = vec4<f32>(p - c.xy, c.zw - p);
    var alpha = 1.0;
    // `packed.z` is `@interpolate(flat)`, so these branches are uniform across every pixel of an
    // instance: instances without stop-tagged edges never unpack `stops` or run `ramp_stops`.
    if (packed.z == 0u) {
        alpha = ramp(hard.x, f.x) * ramp(hard.y, f.y) * ramp(hard.z, f.z) * ramp(hard.w, f.w);
    } else if ((packed.z & 0x80808080u) == 0u) {
        for (var edge = 0u; edge < 4u; edge++) {
            let off_u = (packed.z >> (edge * 8u)) & 0x7Fu;
            var a: f32;
            if (off_u >= 127u) {
                a = ramp(hard[edge], 0.0);
            } else if (off_u > 0u) {
                let offset = f32(off_u) * (1.0 / 127.0);
                a = min(ramp(hard[edge], 0.0), ramp(hard[edge] + offset * abs(f[edge]), f[edge]));
            } else {
                a = ramp(hard[edge], f[edge]);
            }
            alpha *= a;
        }
    } else {
        // Unpack the three interior `(t, alpha)` stops once outside the edge loop (`1/200` quantization).
        let lo = u32(stops.x + 0.5);
        let hi = u32(stops.y + 0.5);
        let ts = vec4<f32>(
            f32(lo & 0xFFu),
            f32((lo >> 16u) & 0xFFu),
            f32((hi >> 8u) & 0xFFu),
            200.0,
        ) * (1.0 / 200.0);
        let ys = vec4<f32>(
            f32((lo >> 8u) & 0xFFu),
            f32(hi & 0xFFu),
            f32((hi >> 16u) & 0xFFu),
            200.0,
        ) * (1.0 / 200.0);
        for (var edge = 0u; edge < 4u; edge++) {
            let raw_off = (packed.z >> (edge * 8u)) & 0xFFu;
            let is_stops = (raw_off & 0x80u) != 0u;
            let off_u = raw_off & 0x7Fu;
            // Keep the original sub-pixel ramp exactly when its origin is the hard edge.
            var a: f32;
            if (off_u >= 127u) {
                a = ramp(hard[edge], 0.0);
            } else if (off_u > 0u) {
                let shifted = hard[edge] + (f32(off_u) * (1.0 / 127.0)) * abs(f[edge]);
                var r: f32;
                if (is_stops) {
                    r = ramp_stops(shifted, f[edge], ts, ys);
                } else {
                    r = ramp(shifted, f[edge]);
                }
                a = min(ramp(hard[edge], 0.0), r);
            } else if (is_stops) {
                a = ramp_stops(hard[edge], f[edge], ts, ys);
            } else {
                a = ramp(hard[edge], f[edge]);
            }
            alpha *= a;
        }
    }
    if packed.w != 0u {
        let half = (c.zw - c.xy) * 0.5;
        alpha *= clamp(0.5 - sd_rounded(p - c.xy - half, half, unpack_clip_radii(packed.w)), 0.0, 1.0);
    }
    return alpha;
}

fn clip_alpha(p: vec2<f32>, c: vec4<f32>, packed: vec4<u32>) -> f32 {
    return clip_alpha_stops(p, c, packed, vec2<f32>(0.0));
}

fn srgb_encode(x: vec3<f32>) -> vec3<f32> {
    let v = clamp(x, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(1.055 * pow(v, vec3<f32>(1.0 / 2.4)) - 0.055, v * 12.92, v <= vec3<f32>(0.0031308));
}

// CSS Color 4 linear Display P3 / Rec. 2020 -> extended linear sRGB (D65).
fn p3_to_srgb_linear(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(1.2249402 * c.r - 0.22494018 * c.g, -0.042056955 * c.r + 1.042057 * c.g, -0.019637555 * c.r - 0.07863605 * c.g + 1.0982736 * c.b);
}
fn bt2020_to_srgb_linear(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(1.660491 * c.r - 0.5876411 * c.g - 0.07284986 * c.b, -0.12455048 * c.r + 1.1328999 * c.g - 0.008349422 * c.b, -0.018150764 * c.r - 0.1005789 * c.g + 1.1187297 * c.b);
}

// Wraps integer texel index `k` into `[0, n)` (`n >= 1`) so wrapped images never bleed into
// neighbouring atlas slots: 3 = Repeat, 4 = Mirror (period 2n), otherwise Extend (2, clamp).
fn wrap_texel(k: i32, n: i32, mode: u32) -> i32 {
    if (mode == 3u) {
        var m = k % n;
        if (m < 0) {
            m = m + n;
        }
        return m;
    }
    if (mode == 4u) {
        let p = 2 * n;
        var m = k % p;
        if (m < 0) {
            m = m + p;
        }
        if (m >= n) {
            return p - 1 - m;
        }
        return m;
    }
    return clamp(k, 0, n - 1);
}

// A layer composite's round hole (`El::cutout_circle`): centre `h.xy`, clear within `h.z`, whole
// from `h.w`, linear between and at least a pixel wide; none when `h.w` is zero.
fn hole_alpha(p: vec2<f32>, h: vec4<f32>) -> f32 {
    if (h.w <= 0.0) { return 1.0; }
    return clamp((length(p - h.xy) - (h.z + h.w) * 0.5) / max(h.w - h.z, 1.0) + 0.5, 0.0, 1.0);
}

// Element-local triangular-PDF (TPDF) dithering matching `crates/rune-paint/src/dither.rs`.
// `g.pad.y` packs bit 0 (1 = dither window target, `projection.z == 0`) and bit 1
// (2 = dither offscreen 8-bit layer targets, `projection.z > 0`).
fn dither_target_on(pad_y: f32, proj_z: f32) -> bool {
    let mask = u32(max(pad_y, 0.0) + 0.5);
    let bit = select(2u, 1u, proj_z == 0.0);
    return (mask & bit) != 0u;
}

fn dither_is_finite(x: f32) -> bool {
    return (bitcast<u32>(x) & 0x7F800000u) != 0x7F800000u;
}

fn dither_pcg2d(v_in: vec2<u32>) -> vec2<u32> {
    var vx = v_in.x * 1664525u + 1013904223u;
    var vy = v_in.y * 1664525u + 1013904223u;
    vx = vx + vy * 1664525u;
    vy = vy + vx * 1664525u;
    vx = vx ^ (vx >> 16u);
    vy = vy ^ (vy >> 16u);
    vx = vx + vy * 1664525u;
    vy = vy + vx * 1664525u;
    vx = vx ^ (vx >> 16u);
    vy = vy ^ (vy >> 16u);
    return vec2<u32>(vx, vy);
}

fn dither_grain(local: vec2<f32>) -> f32 {
    if (!dither_is_finite(local.x) || !dither_is_finite(local.y)) {
        return 0.0;
    }
    let h = dither_pcg2d(vec2<u32>(bitcast<u32>(i32(floor(local.x))), bitcast<u32>(i32(floor(local.y)))));
    let u0 = f32(h.x >> 8u) * (1.0 / 16777216.0);
    let u1 = f32(h.y >> 8u) * (1.0 / 16777216.0);
    return u0 + u1 - 1.0;
}

fn dither_zero_gate(a: f32) -> f32 {
    if (!dither_is_finite(a)) {
        return 0.0;
    }
    let t = clamp(a * (255.0 / 4.0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn dither_srgb_decode(x: vec3<f32>) -> vec3<f32> {
    let v = clamp(x, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(pow((v + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4)), v / 12.92, v <= vec3<f32>(0.04045));
}

fn dither_rgb_premul(premul: vec3<f32>, a0: f32, alpha: f32, n: f32, srgb_blend: bool) -> vec3<f32> {
    let safe = vec3<f32>(
        select(0.0, premul.r, dither_is_finite(premul.r)),
        select(0.0, premul.g, dither_is_finite(premul.g)),
        select(0.0, premul.b, dither_is_finite(premul.b)),
    );
    let straight = clamp(safe / a0, vec3<f32>(0.0), vec3<f32>(1.0));
    var rgb: vec3<f32>;
    if (srgb_blend) {
        rgb = clamp(straight + vec3<f32>(n * (2.0 / 255.0)), vec3<f32>(0.0), vec3<f32>(1.0));
    } else {
        let nudged = clamp(srgb_encode(straight) + vec3<f32>(n * (2.0 / 255.0)), vec3<f32>(0.0), vec3<f32>(1.0));
        rgb = dither_srgb_decode(nudged);
    }
    return clamp(rgb * alpha, vec3<f32>(0.0), vec3<f32>(alpha));
}

fn dither_gradient(col: vec4<f32>, a: vec4<f32>, b: vec4<f32>, local: vec2<f32>, srgb_blend: bool) -> vec4<f32> {
    if (col.a <= 0.0 || !dither_is_finite(col.a) || all(a == b)) {
        return col;
    }
    let n = dither_grain(local);
    let alpha = select(clamp(col.a + n * (3.0 / 255.0), 0.0, 1.0), 1.0, a.a >= 1.0 && b.a >= 1.0);
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(dither_rgb_premul(col.rgb, col.a, alpha, n, srgb_blend), alpha);
}

fn dither_alpha(col: vec4<f32>, local: vec2<f32>) -> vec4<f32> {
    let a0 = col.a;
    if (a0 <= 0.0 || !dither_is_finite(a0)) {
        return col;
    }
    let a = clamp(a0 + dither_grain(local) * (3.0 / 255.0) * dither_zero_gate(a0), 0.0, 1.0);
    if (a <= 0.0) {
        return vec4<f32>(0.0);
    }
    let scale = a / a0;
    let rgb = vec3<f32>(
        select(0.0, clamp(col.r * scale, 0.0, a), dither_is_finite(col.r)),
        select(0.0, clamp(col.g * scale, 0.0, a), dither_is_finite(col.g)),
        select(0.0, clamp(col.b * scale, 0.0, a), dither_is_finite(col.b)),
    );
    return vec4<f32>(rgb, a);
}

// `flags` carries `Kind::Layer` `params.x` bits: 4096 = alpha-only (bit 12), 8192 = full (bit 13).
fn dither_layer(col: vec4<f32>, flags: u32, local: vec2<f32>, srgb_blend: bool) -> vec4<f32> {
    let full = (flags & 8192u) != 0u;
    let alpha_only = (flags & 4096u) != 0u;
    let a0 = col.a;
    if ((!full && !alpha_only) || a0 <= 0.0 || !dither_is_finite(a0)) {
        return col;
    }
    if (!full) {
        if (a0 >= 1.0) {
            return col;
        }
        return dither_alpha(col, local);
    }
    let n = dither_grain(local);
    let alpha = select(clamp(a0 + n * (3.0 / 255.0) * dither_zero_gate(a0), 0.0, 1.0), a0, a0 >= 1.0);
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    return vec4<f32>(dither_rgb_premul(col.rgb, a0, alpha, n, srgb_blend), alpha);
}
