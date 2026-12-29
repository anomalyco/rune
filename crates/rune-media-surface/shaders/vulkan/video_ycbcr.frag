#version 450
// Direct-sampled Vulkan YCbCr / VkExternalFormatANDROID fragment shader for SurfaceRenderer.
//
// Uses a single immutable `COMBINED_IMAGE_SAMPLER` (`sampler2D`) at binding 1 paired with
// `VkSamplerYcbcrConversion` and samples strictly via `textureLod(..., 0.0)` (no `texelFetch` /
// `OpImageFetch`, no `textureSize` / `OpImageQuerySizeLod`, no implicit-LOD `texture()` after
// `discard`). `u.crop` carries the normalized UV crop rect `[x, y, w, h] / coded`, `u.sampling.yz`
// carries `crop_size` in pixels (negated for `ImageFilter::Nearest`), and `u.color.x > 0.5` forces
// opaque alpha (`1.0`). Color transfer, HDR BT.2390 EETF, gamut, Smart Invert, rounded corners,
// edge fades, and clip masking match `src/native_surface/video.wgsl`.
//
// Regenerate `video_ycbcr_fs.spv` with:
//   glslc --target-env=vulkan1.0 -Os -fshader-stage=frag video_ycbcr.frag -o video_ycbcr_fs.spv

layout(std140, set = 0, binding = 0) uniform Uniforms {
    vec4 viewport;
    vec4 node;
    vec4 image;
    vec4 radii;
    vec4 clip;
    uvec4 fade;
    vec4 color;
    vec4 sampling;
    vec4 orient;
    vec4 hdr;
    vec4 crop;
} u;

layout(set = 0, binding = 1) uniform sampler2D u_tex;

layout(location = 0) out vec4 o_color;

float safe_pow(float x, float e) {
    if (x <= 0.0) { return 0.0; }
    return pow(x, e);
}

vec3 srgb_decode(vec3 x) {
    vec3 hi = pow(max((x + 0.055) / 1.055, vec3(0.0)), vec3(2.4));
    vec3 lo = x / 12.92;
    return mix(hi, lo, lessThanEqual(x, vec3(0.04045)));
}

vec3 bt709_decode(vec3 x) {
    vec3 hi = pow(max((x + 0.099) / 1.099, vec3(0.0)), vec3(1.0 / 0.45));
    vec3 lo = x / 4.5;
    return mix(hi, lo, lessThan(x, vec3(0.081)));
}

vec3 srgb_encode(vec3 x) {
    vec3 v = clamp(x, vec3(0.0), vec3(1.0));
    vec3 hi = 1.055 * pow(max(v, vec3(0.0031308)), vec3(1.0 / 2.4)) - 0.055;
    vec3 lo = v * 12.92;
    return mix(hi, lo, lessThanEqual(v, vec3(0.0031308)));
}

// SMPTE ST 2084 (PQ) / ITU-R BT.2100 Table 4 constants.
const float PQ_M1 = 0.1593017578125;
const float PQ_M2 = 78.84375;
const float PQ_C1 = 0.8359375;
const float PQ_C2 = 18.8515625;
const float PQ_C3 = 18.6875;
// ITU-R BT.2408 diffuse white reference: 1.0 == 203 cd/m^2, PQ peak == 10000 cd/m^2.
const float PQ_PEAK_OVER_SDR = 10000.0 / 203.0;
const float SDR_OVER_PQ_PEAK = 203.0 / 10000.0;
// ITU-R BT.2100 Table 5 HLG constants; scale maps 75% HLG (1000 cd/m^2 OOTF, gamma = 1.2) to 1.0.
const float HLG_A = 0.17883277;
const float HLG_B = 0.28466892;
const float HLG_C = 0.55991073;
const float HLG_PEAK_SCALE = 4.922419;

vec3 pq_eotf_edr(vec3 v) {
    vec3 e = clamp(v, vec3(0.0), vec3(1.0));
    vec3 p = pow(max(e, vec3(1e-30)), vec3(1.0 / PQ_M2));
    vec3 num = max(p - PQ_C1, vec3(0.0));
    vec3 den = max(PQ_C2 - PQ_C3 * p, vec3(1e-30));
    vec3 y = mix(
        pow(max(num / den, vec3(1e-30)), vec3(1.0 / PQ_M1)),
        vec3(0.0),
        lessThanEqual(num, vec3(0.0))
    );
    vec3 clamped = mix(y, vec3(1.0), greaterThanEqual(e, vec3(1.0)));
    return mix(clamped, vec3(0.0), lessThanEqual(e, vec3(0.0))) * PQ_PEAK_OVER_SDR;
}

float pq_eotf_scalar(float e) {
    if (e <= 0.0) { return 0.0; }
    if (e >= 1.0) { return 1.0; }
    float p = safe_pow(e, 1.0 / PQ_M2);
    float num = max(p - PQ_C1, 0.0);
    float den = max(PQ_C2 - PQ_C3 * p, 1e-30);
    return safe_pow(num / den, 1.0 / PQ_M1);
}

float pq_inv_eotf_scalar(float y) {
    if (y <= 0.0) { return 0.0; }
    if (y >= 1.0) { return 1.0; }
    float ym = safe_pow(y, PQ_M1);
    return safe_pow((PQ_C1 + PQ_C2 * ym) / (1.0 + PQ_C3 * ym), PQ_M2);
}

vec3 hlg_eotf_edr(vec3 v, uint color_flags) {
    vec3 x = clamp(v, vec3(0.0), vec3(1.0));
    vec3 lo = (x * x) * (1.0 / 3.0);
    vec3 hi = (exp((x - HLG_C) / HLG_A) + HLG_B) * (1.0 / 12.0);
    vec3 scene = mix(hi, lo, lessThanEqual(x, vec3(0.5)));
    vec3 w = vec3(0.2126, 0.7152, 0.0722);
    if ((color_flags & 8u) != 0u) {
        w = vec3(0.2627, 0.6780, 0.0593);
    } else if ((color_flags & 2u) != 0u) {
        w = vec3(0.22897456, 0.69173852, 0.07928691);
    }
    float ys = dot(w, scene);
    if (ys <= 0.0) { return vec3(0.0); }
    return scene * (safe_pow(ys, 0.2) * HLG_PEAK_SCALE);
}

// ITU-R BT.2390-10 section 5.4.1 Hermite spline EETF on max(r, g, b) in source linear gamut.
vec3 tone_map_bt2390(vec3 rgb) {
    vec3 c = max(rgb, vec3(0.0));
    float peak = max(c.r, max(c.g, c.b));
    if (peak <= 0.0) { return vec3(0.0); }
    float content_edr = u.hdr.x;
    float target_edr = u.hdr.y;
    float mapped;
    if (content_edr <= target_edr) {
        mapped = min(peak, target_edr);
    } else {
        float src_max_pq = u.hdr.z;
        float dst_max_pq = u.hdr.w;
        if (src_max_pq <= 0.0) { return vec3(0.0); }
        float e_pq = pq_inv_eotf_scalar(min(peak * SDR_OVER_PQ_PEAK, 1.0));
        float e_norm = min(e_pq / src_max_pq, 1.0);
        float max_lum = dst_max_pq / src_max_pq;
        float ks = max(1.5 * max_lum - 0.5, 0.0);
        float e2 = e_norm;
        if (e_norm > ks && ks < 1.0) {
            float t = (e_norm - ks) / (1.0 - ks);
            float t2 = t * t;
            float t3 = t2 * t;
            e2 = (2.0 * t3 - 3.0 * t2 + 1.0) * ks
                + (t3 - 2.0 * t2 + t) * (1.0 - ks)
                + (-2.0 * t3 + 3.0 * t2) * max_lum;
        }
        mapped = min(pq_eotf_scalar(e2 * src_max_pq) * PQ_PEAK_OVER_SDR, target_edr);
    }
    return c * (mapped / peak);
}

vec3 p3_to_srgb_linear(vec3 c) {
    return vec3(
        1.2249402 * c.r - 0.22494018 * c.g,
        -0.042056955 * c.r + 1.042057 * c.g,
        -0.019637555 * c.r - 0.07863605 * c.g + 1.0982736 * c.b
    );
}

vec3 bt2020_to_srgb_linear(vec3 c) {
    return vec3(
        1.660491 * c.r - 0.5876411 * c.g - 0.07284986 * c.b,
        -0.12455048 * c.r + 1.1328999 * c.g - 0.008349422 * c.b,
        -0.018150764 * c.r - 0.1005789 * c.g + 1.1187297 * c.b
    );
}

vec3 apply_gamut(vec3 c, uint color_flags) {
    if ((color_flags & 8u) != 0u) { return bt2020_to_srgb_linear(c); }
    if ((color_flags & 2u) != 0u) { return p3_to_srgb_linear(c); }
    return c;
}

vec3 to_output(vec3 v, uint color_flags) {
    uint mode = uint(max(u.color.z, 0.0) + 0.5);
    if (mode == 2u && (color_flags & 10u) == 0u) {
        return clamp(v, vec3(0.0), vec3(1.0));
    }
    vec3 lin;
    if (mode == 4u || mode == 5u) {
        lin = v;
    } else {
        vec3 x = clamp(v, vec3(0.0), vec3(1.0));
        if (mode == 6u || mode == 7u) {
            lin = tone_map_bt2390(pq_eotf_edr(x));
        } else if (mode == 8u || mode == 9u) {
            lin = tone_map_bt2390(hlg_eotf_edr(x, color_flags));
        } else if (mode == 0u || mode == 2u) {
            lin = srgb_decode(x);
        } else {
            lin = bt709_decode(x);
        }
    }
    lin = apply_gamut(lin, color_flags);
    if (mode == 2u || mode == 3u || mode == 5u || mode == 7u || mode == 9u) {
        return srgb_encode(lin);
    }
    return lin;
}

vec4 sample_rgb(vec2 uv) {
    vec4 a = textureLod(u_tex, uv, 0.0);
    if (u.color.x > 0.5) {
        a.a = 1.0;
    }
    uint color_flags = uint(max(u.color.y, 0.0) + 0.5);
    vec3 rgb = a.rgb;
    if ((color_flags & 16u) != 0u) {
        if (a.a <= 0.0) { return vec4(0.0); }
        rgb = a.rgb / a.a;
    }
    return vec4(to_output(rgb, color_flags) * a.a, a.a);
}

const float CONTINUOUS_K = 1.52866483;

float sd_continuous(vec2 p, vec2 half_sz, float r) {
    float e = CONTINUOUS_K * r;
    vec2 q = half_sz - abs(p);
    vec2 v = vec2(e) - q;
    if (v.x <= 0.0 || v.y <= 0.0) { return max(-q.x, -q.y); }
    float ang = atan(v.y, v.x) * (4.0 / 3.14159265) - 1.0;
    float ang2 = ang * ang;
    return length(v) - e * (1.14602295 + ang2 * (-0.37573161 + ang2 * (0.30796609 - 0.07724354 * ang2)));
}

float sd_rounded(vec2 p, vec2 half_sz, vec4 radii) {
    float r = radii.x;
    if (p.x > 0.0) {
        r = (p.y > 0.0) ? radii.z : radii.y;
    } else {
        r = (p.y > 0.0) ? radii.w : radii.x;
    }
    if (r < 0.0) { return sd_continuous(p, half_sz, min(-r, min(half_sz.x, half_sz.y))); }
    r = min(r, min(half_sz.x, half_sz.y));
    vec2 q = abs(p) - half_sz + vec2(r);
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2(0.0))) - r;
}

vec4 unpack_clip_radii(uint w) {
    if (w == 0u) { return vec4(0.0); }
    if ((w & 0x60000000u) != 0x60000000u) {
        return vec4(uintBitsToFloat(w));
    }
    float step_v = ((w & 0x10000000u) != 0u) ? 2.0 : 0.5;
    float sgn = ((w & 0x80000000u) != 0u) ? -1.0 : 1.0;
    return vec4(
        float(w & 0x7fu),
        float((w >> 7u) & 0x7fu),
        float((w >> 14u) & 0x7fu),
        float((w >> 21u) & 0x7fu)
    ) * (step_v * sgn);
}

float unpack_f16(uint h) {
    uint sign_b = (h & 0x8000u) << 16u;
    uint exp_b = (h >> 10u) & 0x1Fu;
    uint mant = h & 0x03FFu;
    uint sub = sign_b | floatBitsToUint(float(mant) * (1.0 / 16777216.0));
    uint norm = sign_b | ((exp_b + 112u) << 23u) | (mant << 13u);
    uint inf_nan = sign_b | 0x7F800000u | (mant << 13u) | ((mant != 0u) ? 0x00400000u : 0u);
    uint bits = (exp_b == 0u) ? sub : ((exp_b == 31u) ? inf_nan : norm);
    return uintBitsToFloat(bits);
}

vec2 unpack_f16x2(uint packed_v) {
    return vec2(unpack_f16(packed_v & 0xFFFFu), unpack_f16(packed_v >> 16u));
}

float ramp(float d, float width) {
    if (width == 0.0) { return clamp(d + 0.5, 0.0, 1.0); }
    float x = clamp(d / abs(width), 0.0, 1.0);
    if (width < 0.0) { return x; }
    return x * x * (3.0 - 2.0 * x);
}

void main() {
    vec2 p = gl_FragCoord.xy + u.viewport.zw;
    vec2 local = p - u.image.xy;
    vec2 unflipped = local / u.image.zw;
    if (any(lessThan(unflipped, vec2(0.0))) || any(greaterThanEqual(unflipped, vec2(1.0)))) {
        discard;
    }
    if (u.sampling.w > 0.5) { local.x = u.image.z - local.x; }
    mat2 m = mat2(u.orient.xz, u.orient.yw);
    vec2 size = abs(u.orient.xz) * u.image.z + abs(u.orient.yw) * u.image.w;
    vec2 buf = m * (local - u.image.zw * 0.5) + size * 0.5;

    bool is_nearest = u.sampling.y < 0.0;
    vec2 crop_px = max(abs(u.sampling.yz), vec2(1.0));
    vec2 uv_origin = u.crop.xy;
    vec2 uv_scale = u.crop.zw;
    vec2 half_texel = (0.5 * uv_scale) / crop_px;
    vec2 uv_lo = uv_origin + half_texel;
    vec2 uv_hi = uv_origin + max(uv_scale - half_texel, half_texel);

    bool point_sample = u.sampling.x > 0.5 || is_nearest;
    vec2 base_uv;
    ivec2 taps;
    if (point_sample) {
        vec2 coord = (u.sampling.x > 0.5) ? buf : (buf / size) * crop_px;
        vec2 texel = clamp(floor(coord), vec2(0.0), crop_px - vec2(1.0));
        base_uv = uv_origin + ((texel + vec2(0.5)) / crop_px) * uv_scale;
        taps = ivec2(1);
    } else {
        base_uv = uv_origin + (buf / size) * uv_scale;
        taps = ivec2(clamp(ceil(crop_px / size), vec2(1.0), vec2(8.0)));
    }
    vec4 col = vec4(0.0);
    for (int y = 0; y < taps.y; y++) {
        for (int x = 0; x < taps.x; x++) {
            vec2 offset = ((vec2(float(x) + 0.5, float(y) + 0.5) / vec2(taps) - 0.5) / size) * uv_scale;
            col += sample_rgb(clamp(base_uv + offset, uv_lo, uv_hi));
        }
    }
    col /= float(taps.x * taps.y);

    uint color_flags = uint(max(u.color.y, 0.0) + 0.5);
    if ((color_flags & 64u) != 0u) {
        uint mode = uint(max(u.color.z, 0.0) + 0.5);
        bool srgb_blend = mode == 2u || mode == 3u || mode == 5u || mode == 7u || mode == 9u;
        if (srgb_blend) {
            col = vec4(max(vec3(col.a) - col.rgb, vec3(0.0)), col.a);
        } else if (col.a > 0.0) {
            vec3 straight = clamp(col.rgb / col.a, vec3(0.0), vec3(1.0));
            vec3 inv_srgb = vec3(1.0) - srgb_encode(straight);
            col = vec4(srgb_decode(inv_srgb) * col.a, col.a);
        }
    }

    vec2 half_sz = u.node.zw * 0.5;
    float dist = sd_rounded(p - u.node.xy - half_sz, half_sz, u.radii);
    vec4 hard = vec4(p - u.clip.xy, u.clip.zw - p);
    vec4 fade = vec4(0.0);
    if ((u.fade.x | u.fade.y) != 0u) {
        fade = vec4(unpack_f16x2(u.fade.x), unpack_f16x2(u.fade.y));
    }
    float clip_v = 1.0;
    if (u.fade.z == 0u) {
        clip_v = ramp(hard.x, fade.x) * ramp(hard.y, fade.y) * ramp(hard.z, fade.z) * ramp(hard.w, fade.w);
    } else {
        for (uint edge = 0u; edge < 4u; edge++) {
            uint raw_off = (u.fade.z >> (edge * 8u)) & 0xFFu;
            bool is_stops = (raw_off & 0x80u) != 0u;
            uint off_u = raw_off & 0x7Fu;
            float fw = is_stops ? -abs(fade[edge]) : fade[edge];
            float a;
            if (off_u >= 127u) {
                a = ramp(hard[edge], 0.0);
            } else if (off_u > 0u) {
                float offset = float(off_u) * (1.0 / 127.0);
                a = min(ramp(hard[edge], 0.0), ramp(hard[edge] + offset * abs(fw), fw));
            } else {
                a = ramp(hard[edge], fw);
            }
            clip_v *= a;
        }
    }
    float mask = 1.0;
    if (u.fade.w != 0u) {
        vec2 h = (u.clip.zw - u.clip.xy) * 0.5;
        mask = clamp(0.5 - sd_rounded(p - u.clip.xy - h, h, unpack_clip_radii(u.fade.w)), 0.0, 1.0);
    }
    o_color = col * (clamp(0.5 - dist, 0.0, 1.0) * clip_v * mask * u.color.w);
}
