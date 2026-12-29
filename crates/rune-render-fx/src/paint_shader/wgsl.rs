//! Shared portable WGSL helpers and `PaintShaderPass` runtime shader source.
//!
//! Kept strictly separate from `shader.wgsl` and `fx_wgsl_gen.rs.inc` so precompiled `.dxbc`,
//! `.spv`, and `.metallib` archives remain untouched.

/// Shared WGSL helpers for `TileMode`, sRGB transfer, and all 29 premultiplied `BlendMode`s (`0..=28`).
pub(crate) const COMMON_WGSL: &str = r#"
fn rem_euclid_i32(a: i32, b: i32) -> i32 {
    let r = a % b;
    return select(r, r + b, r < 0);
}

fn tile_index(idx: i32, len: i32, mode: u32) -> i32 {
    if (len <= 0) {
        return -1;
    }
    if (mode == 0u) {
        return clamp(idx, 0, len - 1);
    }
    if (mode == 1u) {
        return rem_euclid_i32(idx, len);
    }
    if (mode == 2u) {
        let period = len * 2;
        let m = rem_euclid_i32(idx, period);
        return select(period - 1 - m, m, m < len);
    }
    if (idx < 0 || idx >= len) {
        return -1;
    }
    return idx;
}

fn load_tiled(tex: texture_2d<f32>, x: i32, y: i32, size: vec2<i32>, tx_mode: u32, ty_mode: u32) -> vec4<f32> {
    let tx = tile_index(x, size.x, tx_mode);
    let ty = tile_index(y, size.y, ty_mode);
    if (tx < 0 || ty < 0) {
        return vec4<f32>(0.0);
    }
    return textureLoad(tex, vec2<i32>(tx, ty), 0);
}

fn sample_bilinear_tiled(tex: texture_2d<f32>, p: vec2<f32>, size: vec2<i32>, tx_mode: u32, ty_mode: u32) -> vec4<f32> {
    let l = p - vec2<f32>(0.5);
    let b = floor(l);
    let f = l - b;
    let x0 = i32(b.x);
    let y0 = i32(b.y);
    let c00 = load_tiled(tex, x0, y0, size, tx_mode, ty_mode);
    let c10 = load_tiled(tex, x0 + 1, y0, size, tx_mode, ty_mode);
    let c01 = load_tiled(tex, x0, y0 + 1, size, tx_mode, ty_mode);
    let c11 = load_tiled(tex, x0 + 1, y0 + 1, size, tx_mode, ty_mode);
    return mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y);
}

fn srgb_encode_ch(v: f32) -> f32 {
    let a = abs(v);
    let e = select(1.055 * pow(max(a, 0.0), 1.0 / 2.4) - 0.055, a * 12.92, a <= 0.0031308);
    return select(e, -e, v < 0.0);
}

fn srgb_decode_ch(v: f32) -> f32 {
    let a = abs(v);
    let d = select(pow((a + 0.055) / 1.055, 2.4), a / 12.92, a <= 0.04045);
    return select(d, -d, v < 0.0);
}

fn apply_color_matrix(
    c: vec4<f32>,
    r0: vec4<f32>,
    r1: vec4<f32>,
    r2: vec4<f32>,
    r3: vec4<f32>,
    bias: vec4<f32>,
    is_srgb: bool,
) -> vec4<f32> {
    var straight = vec4<f32>(0.0);
    if (c.a <= 1e-6) {
        if (bias.a <= 0.0) {
            return vec4<f32>(0.0);
        }
    } else {
        let inv_a = 1.0 / c.a;
        let rgb = c.rgb * inv_a;
        if (is_srgb) {
            straight = vec4<f32>(rgb, clamp(c.a, 0.0, 1.0));
        } else {
            straight = vec4<f32>(
                srgb_encode_ch(rgb.r),
                srgb_encode_ch(rgb.g),
                srgb_encode_ch(rgb.b),
                clamp(c.a, 0.0, 1.0),
            );
        }
    }
    let out = clamp(
        vec4<f32>(
            dot(r0, straight) + bias.r,
            dot(r1, straight) + bias.g,
            dot(r2, straight) + bias.b,
            dot(r3, straight) + bias.a,
        ),
        vec4<f32>(0.0),
        vec4<f32>(1.0),
    );
    if (is_srgb) {
        return vec4<f32>(out.rgb * out.a, out.a);
    }
    return vec4<f32>(
        srgb_decode_ch(out.r) * out.a,
        srgb_decode_ch(out.g) * out.a,
        srgb_decode_ch(out.b) * out.a,
        out.a,
    );
}

fn overlay_ch(s: f32, sa: f32, d: f32, da: f32) -> f32 {
    var b: f32;
    if (2.0 * d <= da) {
        b = 2.0 * s * d;
    } else {
        b = sa * da - 2.0 * (da - d) * (sa - s);
    }
    return b + s * (1.0 - da) + d * (1.0 - sa);
}

fn color_dodge_ch(s: f32, sa: f32, d: f32, da: f32) -> f32 {
    if (d <= 0.0) {
        return s * (1.0 - da);
    }
    if (s >= sa) {
        return sa * da + s * (1.0 - da) + d * (1.0 - sa);
    }
    let delta = min(d * sa / (sa - s), da);
    return delta * sa + s * (1.0 - da) + d * (1.0 - sa);
}

fn color_burn_ch(s: f32, sa: f32, d: f32, da: f32) -> f32 {
    if (d >= da) {
        return sa * da + s * (1.0 - da) + d * (1.0 - sa);
    }
    if (s <= 0.0) {
        return d * (1.0 - sa);
    }
    let delta = da - min((da - d) * sa / s, da);
    return delta * sa + s * (1.0 - da) + d * (1.0 - sa);
}

fn soft_light_ch(s: f32, sa: f32, d: f32, da: f32) -> f32 {
    if (da <= 0.0) {
        return s;
    }
    let cd = max(d / da, 0.0);
    var b: f32;
    if (2.0 * s <= sa) {
        b = d * (2.0 * s + (sa - 2.0 * s) * cd);
    } else {
        var gv: f32;
        if (cd <= 0.25) {
            gv = ((16.0 * cd - 12.0) * cd + 4.0) * cd;
        } else {
            gv = sqrt(cd);
        }
        b = sa * d + (2.0 * s - sa) * da * (gv - cd);
    }
    return b + s * (1.0 - da) + d * (1.0 - sa);
}

fn hsl_lum(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.3, 0.59, 0.11));
}

fn hsl_sat(c: vec3<f32>) -> f32 {
    return max(max(c.r, c.g), c.b) - min(min(c.r, c.g), c.b);
}

fn hsl_set_sat(c: vec3<f32>, sat: f32) -> vec3<f32> {
    let mn = min(min(c.r, c.g), c.b);
    let mx = max(max(c.r, c.g), c.b);
    let delta = mx - mn;
    if (delta > 0.0) {
        return (c - vec3<f32>(mn)) * (sat / delta);
    }
    return vec3<f32>(0.0);
}

fn hsl_clip_color(c_in: vec3<f32>, alpha: f32) -> vec3<f32> {
    var c = c_in;
    let l = hsl_lum(c);
    let mn = min(min(c.r, c.g), c.b);
    let mx = max(max(c.r, c.g), c.b);
    if (mn < 0.0 && l > mn) {
        c = vec3<f32>(l) + (c - vec3<f32>(l)) * (l / (l - mn));
    }
    if (mx > alpha && mx > l) {
        c = vec3<f32>(l) + (c - vec3<f32>(l)) * ((alpha - l) / (mx - l));
    }
    return c;
}

fn finish_hsl(base: vec3<f32>, lum_src: vec3<f32>, src: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
    let shift = hsl_lum(lum_src) - hsl_lum(base);
    let r = hsl_clip_color(base + vec3<f32>(shift), src.a * dst.a);
    let rgb = r + dst.rgb * (1.0 - src.a) + src.rgb * (1.0 - dst.a);
    return vec4<f32>(rgb, src.a + dst.a * (1.0 - src.a));
}

fn blend_premul_unorm(src_in: vec4<f32>, dst_in: vec4<f32>, mode: u32) -> vec4<f32> {
    let s = clamp(src_in, vec4<f32>(0.0), vec4<f32>(1.0));
    let d = clamp(dst_in, vec4<f32>(0.0), vec4<f32>(1.0));
    let inv_sa = 1.0 - s.a;
    let inv_da = 1.0 - d.a;
    let out_a = s.a + d.a * inv_sa;
    var r = vec4<f32>(0.0);
    if (mode == 0u) {
        r = s + d * inv_sa;
    } else if (mode == 1u) {
        r = s + d;
    } else if (mode == 2u) {
        r = vec4<f32>(s.rgb * d.rgb + s.rgb * inv_da + d.rgb * inv_sa, out_a);
    } else if (mode == 3u) {
        r = vec4<f32>(s.rgb + d.rgb * (vec3<f32>(1.0) - s.rgb), out_a);
    } else if (mode == 4u) {
        r = vec4<f32>(min(s.rgb * d.a, d.rgb * s.a) + s.rgb * inv_da + d.rgb * inv_sa, out_a);
    } else if (mode == 5u) {
        r = vec4<f32>(max(s.rgb * d.a, d.rgb * s.a) + s.rgb * inv_da + d.rgb * inv_sa, out_a);
    } else if (mode == 6u) {
        r = s * inv_da + d;
    } else if (mode == 7u) {
        r = vec4<f32>(s.rgb * d.a + d.rgb * inv_sa, d.a);
    } else if (mode == 8u) {
        r = d * inv_sa;
    } else if (mode == 9u) {
        r = s * inv_da + d * inv_sa;
    } else if (mode == 10u) {
        r = s * d.a;
    } else if (mode == 11u) {
        r = d * s.a;
    } else if (mode == 12u) {
        r = vec4<f32>(0.0);
    } else if (mode == 13u) {
        r = s;
    } else if (mode == 14u) {
        r = d;
    } else if (mode == 15u) {
        r = s * inv_da;
    } else if (mode == 16u) {
        r = vec4<f32>(s.rgb * inv_da + d.rgb * s.a, s.a);
    } else if (mode == 17u) {
        r = s * d;
    } else if (mode == 18u) {
        r = vec4<f32>(s.rgb + d.rgb - 2.0 * min(s.rgb * d.a, d.rgb * s.a), out_a);
    } else if (mode == 19u) {
        r = vec4<f32>(overlay_ch(s.r, s.a, d.r, d.a), overlay_ch(s.g, s.a, d.g, d.a), overlay_ch(s.b, s.a, d.b, d.a), out_a);
    } else if (mode == 20u) {
        r = vec4<f32>(color_dodge_ch(s.r, s.a, d.r, d.a), color_dodge_ch(s.g, s.a, d.g, d.a), color_dodge_ch(s.b, s.a, d.b, d.a), out_a);
    } else if (mode == 21u) {
        r = vec4<f32>(color_burn_ch(s.r, s.a, d.r, d.a), color_burn_ch(s.g, s.a, d.g, d.a), color_burn_ch(s.b, s.a, d.b, d.a), out_a);
    } else if (mode == 22u) {
        r = vec4<f32>(overlay_ch(d.r, d.a, s.r, s.a), overlay_ch(d.g, d.a, s.g, s.a), overlay_ch(d.b, d.a, s.b, s.a), out_a);
    } else if (mode == 23u) {
        r = vec4<f32>(soft_light_ch(s.r, s.a, d.r, d.a), soft_light_ch(s.g, s.a, d.g, d.a), soft_light_ch(s.b, s.a, d.b, d.a), out_a);
    } else if (mode == 24u) {
        r = vec4<f32>(s.rgb + d.rgb - 2.0 * s.rgb * d.rgb, out_a);
    } else if (mode == 25u) {
        let sda = s.rgb * d.a;
        let dsa = d.rgb * s.a;
        r = finish_hsl(hsl_set_sat(sda, hsl_sat(dsa)), dsa, s, d);
    } else if (mode == 26u) {
        let sda = s.rgb * d.a;
        let dsa = d.rgb * s.a;
        r = finish_hsl(hsl_set_sat(dsa, hsl_sat(sda)), dsa, s, d);
    } else if (mode == 27u) {
        r = finish_hsl(s.rgb * d.a, d.rgb * s.a, s, d);
    } else {
        r = finish_hsl(d.rgb * s.a, s.rgb * d.a, s, d);
    }
    return clamp(r, vec4<f32>(0.0), vec4<f32>(1.0));
}

fn decode_blend_src(color: vec4<f32>, is_srgb: bool) -> vec4<f32> {
    if (is_srgb) {
        return color;
    }
    let a = clamp(color.a, 0.0, 1.0);
    if (a <= 1e-6) {
        return vec4<f32>(0.0);
    }
    let inv = 1.0 / a;
    return vec4<f32>(
        srgb_decode_ch(color.r * inv) * a,
        srgb_decode_ch(color.g * inv) * a,
        srgb_decode_ch(color.b * inv) * a,
        a,
    );
}

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vi << 1u) & 2u) * 2.0 - 1.0;
    let y = 1.0 - f32(vi & 2u) * 2.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}
"#;

/// Fragment shader body for `PaintShaderPass`, appended after [`COMMON_WGSL`].
pub(super) const BODY_WGSL: &str = r#"
struct ShaderUniforms {
    shader_meta: vec4<u32>,
    meta2: vec4<u32>,
    inv0: vec4<f32>,
    inv1: vec4<f32>,
    inv2: vec4<f32>,
    geom0: vec4<f32>,
    geom1: vec4<f32>,
    geom2: vec4<f32>,
    color: vec4<f32>,
    stop_colors: array<vec4<f32>, 16>,
    stop_pos: array<vec4<f32>, 4>,
};

@group(0) @binding(0) var tex_a: texture_2d<f32>;
@group(0) @binding(1) var tex_b: texture_2d<f32>;
@group(0) @binding(2) var<uniform> u: ShaderUniforms;

fn stop_pos_at(idx: u32) -> f32 {
    let v = u.stop_pos[idx >> 2u];
    let lane = idx & 3u;
    if (lane == 0u) { return v.x; }
    if (lane == 1u) { return v.y; }
    if (lane == 2u) { return v.z; }
    return v.w;
}

fn premul_straight(c: vec4<f32>) -> vec4<f32> {
    let cl = clamp(c, vec4<f32>(0.0), vec4<f32>(1.0));
    return vec4<f32>(cl.rgb * cl.a, cl.a);
}

fn eval_gradient_stops(t_raw: f32, tile: u32, interp: u32, count: u32) -> vec4<f32> {
    if (count == 0u) {
        return vec4<f32>(0.0);
    }
    var t = t_raw;
    if (tile == 0u) {
        t = clamp(t_raw, 0.0, 1.0);
    } else if (tile == 1u) {
        let r = t_raw - floor(t_raw);
        t = select(r, 0.0, r >= 1.0 || r < 0.0);
    } else if (tile == 2u) {
        let r = t_raw - 2.0 * floor(t_raw * 0.5);
        t = clamp(select(2.0 - r, r, r <= 1.0), 0.0, 1.0);
    } else {
        if (t_raw < 0.0 || t_raw > 1.0) {
            return vec4<f32>(0.0);
        }
    }
    let first_p = stop_pos_at(0u);
    let first_c = u.stop_colors[0u];
    if (count == 1u || t < first_p) {
        return premul_straight(first_c);
    }
    let last_i = min(count, 16u) - 1u;
    let last_p = stop_pos_at(last_i);
    let last_c = u.stop_colors[last_i];
    if (t >= last_p) {
        return premul_straight(last_c);
    }
    var prev_p = first_p;
    var prev_c = first_c;
    for (var i: u32 = 1u; i < 16u; i = i + 1u) {
        if (i >= count) {
            break;
        }
        let next_p = stop_pos_at(i);
        let next_c = u.stop_colors[i];
        if (t < next_p) {
            let span = next_p - prev_p;
            let f = select(0.0, clamp((t - prev_p) / max(span, 1e-6), 0.0, 1.0), span > 1e-6);
            if (interp == 0u) {
                return premul_straight(mix(prev_c, next_c, f));
            }
            return mix(premul_straight(prev_c), premul_straight(next_c), f);
        }
        prev_p = next_p;
        prev_c = next_c;
    }
    return premul_straight(last_c);
}

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let op = u.shader_meta.x;
    if (op == 0u) {
        return clamp(u.color, vec4<f32>(0.0), vec4<f32>(1.0));
    }
    if (op == 3u) {
        let coord = vec2<i32>(floor(pos.xy));
        let dst = textureLoad(tex_a, coord, 0);
        let src = textureLoad(tex_b, coord, 0);
        return blend_premul_unorm(src, dst, u.shader_meta.y);
    }
    if (op == 4u) {
        let coord = vec2<i32>(floor(pos.xy));
        let c = textureLoad(tex_a, coord, 0);
        return apply_color_matrix(
            c,
            u.stop_colors[0u],
            u.stop_colors[1u],
            u.stop_colors[2u],
            u.stop_colors[3u],
            u.stop_colors[4u],
            u.shader_meta.y != 0u,
        );
    }
    if (op == 5u) {
        let coord = vec2<i32>(floor(pos.xy));
        let dst = textureLoad(tex_a, coord, 0);
        let src = decode_blend_src(u.color, u.shader_meta.z != 0u);
        return blend_premul_unorm(src, dst, u.shader_meta.y);
    }

    let canvas = u.geom0.xy + pos.xy;
    let hp = vec3<f32>(canvas, 1.0);
    let inv_w = dot(u.inv2.xyz, hp);
    if (inv_w <= 1e-6) {
        return vec4<f32>(0.0);
    }
    let local = vec2<f32>(dot(u.inv0.xyz, hp), dot(u.inv1.xyz, hp)) / inv_w;

    if (op == 1u) {
        let size = vec2<i32>(u.geom0.zw);
        if (u.shader_meta.w == 0u) {
            let ic = vec2<i32>(floor(local));
            return load_tiled(tex_a, ic.x, ic.y, size, u.shader_meta.y, u.shader_meta.z);
        }
        return sample_bilinear_tiled(tex_a, local, size, u.shader_meta.y, u.shader_meta.z);
    }

    // op == 2u: Gradient
    let kind = u.shader_meta.y;
    var t = 0.0;
    if (kind == 0u) {
        let start = u.geom1.xy;
        let d = u.geom1.zw - start;
        let len_sq = dot(d, d);
        if (len_sq > 1e-12) {
            t = dot(local - start, d) / len_sq;
        }
    } else if (kind == 1u) {
        let radius = u.geom1.z;
        if (radius <= 0.0) {
            return vec4<f32>(0.0);
        }
        t = length(local - u.geom1.xy) / radius;
    } else if (kind == 2u) {
        let c0 = u.geom1.xy;
        let r0 = u.geom1.z;
        let c1 = u.geom2.xy;
        let r1 = u.geom2.z;
        if (r0 < 0.0 || r1 < 0.0) {
            return vec4<f32>(0.0);
        }
        let cd = c1 - c0;
        let dr = r1 - r0;
        let p = local - c0;
        let a = dot(cd, cd) - dr * dr;
        let b = dot(p, cd) + r0 * dr;
        let c = dot(p, p) - r0 * r0;
        if (abs(a) < 1e-6) {
            if (abs(b) < 1e-6) {
                return vec4<f32>(0.0);
            }
            let v = c / (2.0 * b);
            if (r0 + v * dr < 0.0) {
                return vec4<f32>(0.0);
            }
            t = v;
        } else {
            let disc = b * b - a * c;
            if (disc < 0.0) {
                return vec4<f32>(0.0);
            }
            let s = sqrt(disc);
            let t1 = (b + s) / a;
            let t2 = (b - s) / a;
            let hi = max(t1, t2);
            let lo = min(t1, t2);
            if (r0 + hi * dr >= 0.0) {
                t = hi;
            } else if (r0 + lo * dr >= 0.0) {
                t = lo;
            } else {
                return vec4<f32>(0.0);
            }
        }
    } else {
        let d = local - u.geom1.xy;
        var angle = atan2(d.y, d.x) * 57.29577951308232;
        if (angle < 0.0) {
            angle = angle + 360.0;
        }
        let start_deg = u.geom1.z;
        let span = u.geom1.w - start_deg;
        if (abs(span) <= 1e-6) {
            t = select(1.0, 0.0, angle < start_deg);
        } else {
            t = (angle - start_deg) / span;
        }
    }
    return eval_gradient_stops(t, u.shader_meta.z, u.shader_meta.w, u.meta2.x);
}
"#;
