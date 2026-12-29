struct Uniforms {
    viewport: vec4<f32>, node: vec4<f32>, image: vec4<f32>, radii: vec4<f32>,
    clip: vec4<f32>, fade: vec4<u32>, color: vec4<f32>, sampling: vec4<f32>, orient: vec4<f32>,
    // [content_edr, target_edr, src_max_pq, dst_max_pq] for PQ/HLG BT.2390 EETF tone mapping.
    hdr: vec4<f32>,
    // Clean-aperture crop rectangle [x, y, width, height] in coded buffer pixels.
    crop: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var plane0: texture_2d<f32>;
@group(0) @binding(2) var plane1: texture_2d<f32>;
@group(0) @binding(3) var filtering: sampler;
struct Out { @builtin(position) pos: vec4<f32> };
@vertex fn vs(@builtin(vertex_index) vi: u32) -> Out {
    let corner = vec2<f32>(f32(vi & 1u), f32(vi >> 1u));
    let p = u.node.xy + corner * u.node.zw;
    let local = p - u.viewport.zw;
    return Out(vec4<f32>(local.x / u.viewport.x * 2.0 - 1.0, 1.0 - local.y / u.viewport.y * 2.0, 0.0, 1.0));
}
fn safe_pow(x: f32, e: f32) -> f32 {
    if x <= 0.0 { return 0.0; }
    return pow(x, e);
}
fn srgb_decode(x: vec3<f32>) -> vec3<f32> {
    return select(pow((x + 0.055) / 1.055, vec3<f32>(2.4)), x / 12.92, x <= vec3<f32>(0.04045));
}
// BT.709 SDR video displays with CoreMedia709's 502/256 gamma (matches AVFoundation/QuickTime).
fn bt709_decode(x: vec3<f32>) -> vec3<f32> {
    return pow(clamp(x, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.9609375));
}
fn srgb_encode(x: vec3<f32>) -> vec3<f32> {
    let v = clamp(x, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(1.055 * pow(max(v, vec3<f32>(0.0031308)), vec3<f32>(1.0 / 2.4)) - 0.055, v * 12.92, v <= vec3<f32>(0.0031308));
}
// SMPTE ST 2084 (PQ) / ITU-R BT.2100 Table 4 constants.
const PQ_M1: f32 = 0.1593017578125;
const PQ_M2: f32 = 78.84375;
const PQ_C1: f32 = 0.8359375;
const PQ_C2: f32 = 18.8515625;
const PQ_C3: f32 = 18.6875;
// ITU-R BT.2408 diffuse white reference: 1.0 == 203 cd/m², PQ peak == 10000 cd/m².
const PQ_PEAK_OVER_SDR: f32 = 10000.0 / 203.0;
const SDR_OVER_PQ_PEAK: f32 = 203.0 / 10000.0;
// ITU-R BT.2100 Table 5 HLG constants; scale maps 75% HLG (1000 cd/m² OOTF, γ = 1.2) to 1.0.
const HLG_A: f32 = 0.17883277;
const HLG_B: f32 = 0.28466892;
const HLG_C: f32 = 0.55991073;
const HLG_PEAK_SCALE: f32 = 4.922419;

fn pq_eotf_scalar(e: f32) -> f32 {
    if e <= 0.0 { return 0.0; }
    if e >= 1.0 { return 1.0; }
    let p = safe_pow(e, 1.0 / PQ_M2);
    let num = max(p - PQ_C1, 0.0);
    let den = max(PQ_C2 - PQ_C3 * p, 1e-30);
    return safe_pow(num / den, 1.0 / PQ_M1);
}
fn pq_eotf_edr(v: vec3<f32>) -> vec3<f32> {
    let e = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let p = pow(max(e, vec3<f32>(1e-30)), vec3<f32>(1.0 / PQ_M2));
    let num = max(p - PQ_C1, vec3<f32>(0.0));
    let den = max(PQ_C2 - PQ_C3 * p, vec3<f32>(1e-30));
    let y = select(pow(max(num / den, vec3<f32>(1e-30)), vec3<f32>(1.0 / PQ_M1)), vec3<f32>(0.0), num <= vec3<f32>(0.0));
    return select(select(y, vec3<f32>(1.0), e >= vec3<f32>(1.0)), vec3<f32>(0.0), e <= vec3<f32>(0.0)) * PQ_PEAK_OVER_SDR;
}
fn pq_inv_eotf_scalar(y: f32) -> f32 {
    if y <= 0.0 { return 0.0; }
    if y >= 1.0 { return 1.0; }
    let ym = safe_pow(y, PQ_M1);
    return safe_pow((PQ_C1 + PQ_C2 * ym) / (1.0 + PQ_C3 * ym), PQ_M2);
}
fn hlg_eotf_edr(v: vec3<f32>, color_flags: u32) -> vec3<f32> {
    let x = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    let lo = (x * x) * (1.0 / 3.0);
    let hi = (exp((x - HLG_C) / HLG_A) + HLG_B) * (1.0 / 12.0);
    let scene = select(hi, lo, x <= vec3<f32>(0.5));
    var w = vec3<f32>(0.2126, 0.7152, 0.0722);
    if (color_flags & 8u) != 0u {
        w = vec3<f32>(0.2627, 0.6780, 0.0593);
    } else if (color_flags & 2u) != 0u {
        w = vec3<f32>(0.22897456, 0.69173852, 0.07928691);
    }
    let ys = dot(w, scene);
    if ys <= 0.0 { return vec3<f32>(0.0); }
    return scene * (safe_pow(ys, 0.2) * HLG_PEAK_SCALE);
}
// ITU-R BT.2390-10 §5.4.1 Hermite spline EETF on max(r, g, b) in source linear gamut.
fn tone_map_bt2390(rgb: vec3<f32>) -> vec3<f32> {
    let c = max(rgb, vec3<f32>(0.0));
    let peak = max(c.r, max(c.g, c.b));
    if peak <= 0.0 { return vec3<f32>(0.0); }
    let content_edr = u.hdr.x;
    let target_edr = u.hdr.y;
    var mapped: f32;
    if content_edr <= target_edr {
        mapped = min(peak, target_edr);
    } else {
        let src_max_pq = u.hdr.z;
        let dst_max_pq = u.hdr.w;
        if src_max_pq <= 0.0 { return vec3<f32>(0.0); }
        let e_pq = pq_inv_eotf_scalar(min(peak * SDR_OVER_PQ_PEAK, 1.0));
        let e_norm = min(e_pq / src_max_pq, 1.0);
        let max_lum = dst_max_pq / src_max_pq;
        let ks = max(1.5 * max_lum - 0.5, 0.0);
        var e2 = e_norm;
        if e_norm > ks && ks < 1.0 {
            let t = (e_norm - ks) / (1.0 - ks);
            let t2 = t * t;
            let t3 = t2 * t;
            e2 = (2.0 * t3 - 3.0 * t2 + 1.0) * ks
                + (t3 - 2.0 * t2 + t) * (1.0 - ks)
                + (-2.0 * t3 + 3.0 * t2) * max_lum;
        }
        mapped = min(pq_eotf_scalar(e2 * src_max_pq) * PQ_PEAK_OVER_SDR, target_edr);
    }
    return c * (mapped / peak);
}
// CSS Color 4 linear Display P3 -> extended linear sRGB (D65; shared blue primary).
fn p3_to_srgb_linear(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        1.2249402 * c.r - 0.22494018 * c.g,
        -0.042056955 * c.r + 1.042057 * c.g,
        -0.019637555 * c.r - 0.07863605 * c.g + 1.0982736 * c.b,
    );
}
// ITU-R BT.2020 / CSS Color 4 linear Rec. 2020 -> extended linear sRGB (D65 white point).
fn bt2020_to_srgb_linear(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        1.660491 * c.r - 0.5876411 * c.g - 0.07284986 * c.b,
        -0.12455048 * c.r + 1.1328999 * c.g - 0.008349422 * c.b,
        -0.018150764 * c.r - 0.1005789 * c.g + 1.1187297 * c.b,
    );
}
fn apply_gamut(c: vec3<f32>, color_flags: u32) -> vec3<f32> {
    if (color_flags & 8u) != 0u { return bt2020_to_srgb_linear(c); }
    if (color_flags & 2u) != 0u { return p3_to_srgb_linear(c); }
    return c;
}
fn linear(v: vec3<f32>, color_flags: u32) -> vec3<f32> {
    let mode = u32(max(u.color.z, 0.0) + 0.5);
    if mode == 2u && (color_flags & 10u) == 0u {
        return clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    var lin: vec3<f32>;
    if mode == 4u || mode == 5u {
        // Transfer::Linear: keep negative wide-gamut and > 1.0 EDR channels unclamped on linear targets.
        lin = v;
    } else {
        let x = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
        if mode == 6u || mode == 7u {
            lin = tone_map_bt2390(pq_eotf_edr(x));
        } else if mode == 8u || mode == 9u {
            lin = tone_map_bt2390(hlg_eotf_edr(x, color_flags));
        } else if mode == 0u || mode == 2u {
            lin = srgb_decode(x);
        } else {
            lin = bt709_decode(x);
        }
    }
    lin = apply_gamut(lin, color_flags);
    if mode == 2u || mode == 3u || mode == 5u || mode == 7u || mode == 9u {
        return srgb_encode(lin);
    }
    return lin;
}
fn convert(a: vec4<f32>, uv: vec2<f32>) -> vec4<f32> {
    let color_flags = u32(max(u.color.y, 0.0) + 0.5);
    let fmt = u32(max(u.color.x, 0.0) + 0.5);
    if fmt == 0u {
        if (color_flags & 16u) != 0u {
            if a.a <= 0.0 { return vec4<f32>(0.0); }
            return vec4<f32>(linear(a.rgb / a.a, color_flags) * a.a, a.a);
        }
        return vec4<f32>(linear(a.rgb, color_flags) * a.a, a.a);
    }
    var y = a.r;
    var cbcr = uv;
    if fmt == 5u || fmt == 6u {
        // 8-bit packed 4:4:4 AYUV viewed as RGBA8: R=V (Cr), G=U (Cb), B=Y, A ignored.
        y = a.b;
        cbcr = a.gr;
    } else if fmt >= 7u {
        // 10-bit packed 4:4:4 Y410 viewed as RGB10A2: R=U (Cb), G=Y, B=V (Cr), A ignored.
        y = a.g;
        cbcr = a.rb;
    }
    var c: vec2<f32>;
    if fmt == 1u || fmt == 5u {
        // 8-bit NV12/AYUV video range (Y: 16..235, CbCr: 128 ± 112).
        y = (y - 16.0 / 255.0) * (255.0 / 219.0);
        c = (cbcr - vec2<f32>(128.0 / 255.0)) * (255.0 / 224.0);
    } else if fmt == 2u || fmt == 6u {
        // 8-bit NV12/AYUV full range (Y: 0..255, CbCr: 128 ± 127.5).
        c = cbcr - vec2<f32>(128.0 / 255.0);
    } else if fmt == 3u {
        // 10-bit left-aligned P010 video range on /65535 unorm samples (64..940 << 6, 512 ± 448 << 6).
        y = (y - 4096.0 / 65535.0) * (65535.0 / 56064.0);
        c = (cbcr - vec2<f32>(32768.0 / 65535.0)) * (65535.0 / 57344.0);
    } else if fmt == 4u {
        // 10-bit left-aligned P010 full range on /65535 unorm samples (1023 << 6 = 65472).
        y = y * (65535.0 / 65472.0);
        c = (cbcr - vec2<f32>(32768.0 / 65535.0)) * (65535.0 / 65472.0);
    } else if fmt == 7u {
        // 10-bit packed Y410 video range on /1023 unorm samples (Y: 64..940, CbCr: 512 ± 448).
        y = (y - 64.0 / 1023.0) * (1023.0 / 876.0);
        c = (cbcr - vec2<f32>(512.0 / 1023.0)) * (1023.0 / 896.0);
    } else {
        // 10-bit packed Y410 full range on /1023 unorm samples (Y: 0..1023, CbCr: 512 ± 511.5).
        c = cbcr - vec2<f32>(512.0 / 1023.0);
    }
    var kr = 0.299; var kb = 0.114;
    if (color_flags & 4u) != 0u {
        kr = 0.2627; kb = 0.0593;
    } else if (color_flags & 1u) != 0u {
        kr = 0.2126; kb = 0.0722;
    }
    let r = y + 2.0 * (1.0 - kr) * c.y;
    let b = y + 2.0 * (1.0 - kb) * c.x;
    let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
    return vec4<f32>(linear(vec3<f32>(r, g, b), color_flags), 1.0);
}
fn sample_linear(uv: vec2<f32>) -> vec4<f32> {
    return convert(textureSampleLevel(plane0, filtering, uv, 0.0), textureSampleLevel(plane1, filtering, uv, 0.0).rg);
}
// Apple's continuous corner (crates/rune/src/shaders/clip.wgsl `sd_continuous` / `sd_rounded`).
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
fn ramp(d: f32, width: f32) -> f32 {
    if width == 0.0 { return clamp(d + 0.5, 0.0, 1.0); }
    let x = clamp(d / abs(width), 0.0, 1.0);
    if width < 0.0 { return x; }
    return x*x*(3.0-2.0*x);
}
@fragment fn fs(i: Out) -> @location(0) vec4<f32> {
    let p = i.pos.xy + u.viewport.zw;
    var local = p - u.image.xy;
    let unflipped = local / u.image.zw;
    if any(unflipped < vec2<f32>(0.0)) || any(unflipped >= vec2<f32>(1.0)) { discard; }
    // Mirror about the image centre: Fill crops stay centred and 1:1 texels stay exact.
    if u.sampling.w > 0.5 { local.x = u.image.z - local.x; }
    // Quarter turns and flips about the centre, into the buffer's (unrotated) image space.
    let m = mat2x2<f32>(u.orient.xz, u.orient.yw);
    let size = abs(u.orient.xz) * u.image.z + abs(u.orient.yw) * u.image.w;
    let buffer = m * (local - u.image.zw * 0.5) + size * 0.5;
    let coded = vec2<f32>(textureDimensions(plane0));
    let crop_origin = u.crop.xy;
    let crop_size = u.crop.zw;
    var col: vec4<f32>;
    if u.sampling.x > 0.5 {
        // Integer device-pixel origin + pixel-centre positions: no interpolation, even at Retina 2x.
        let lo = vec2<i32>(crop_origin);
        let hi = vec2<i32>(crop_origin + crop_size) - vec2<i32>(1);
        let texel = clamp(vec2<i32>(floor(buffer)) + lo, lo, hi);
        col = convert(textureLoad(plane0, texel, 0), textureLoad(plane1, texel / 2, 0).rg);
    } else {
        let uv_crop = buffer / size;
        let uv = (crop_origin + uv_crop * crop_size) / coded;
        let uv_lo = (crop_origin + vec2<f32>(0.5)) / coded;
        let uv_hi = (crop_origin + max(crop_size - vec2<f32>(0.5), vec2<f32>(0.5))) / coded;
        let uv_scale = crop_size / coded;
        let ratio = u.sampling.yz / size;
        // Bounded area supersampling for large shrink ratios (up to 8x8 bilinear taps).
        // Convert each sample before accumulating so filtering is in linear light.
        let taps = vec2<i32>(clamp(ceil(ratio), vec2<f32>(1.0), vec2<f32>(8.0)));
        col = vec4<f32>(0.0);
        for (var y = 0; y < taps.y; y++) { for (var x = 0; x < taps.x; x++) {
            let offset = ((vec2<f32>(f32(x)+0.5, f32(y)+0.5) / vec2<f32>(taps) - 0.5) / size) * uv_scale;
            col += sample_linear(clamp(uv + offset, uv_lo, uv_hi));
        }}
        col /= f32(taps.x * taps.y);
    }
    let color_flags = u32(max(u.color.y, 0.0) + 0.5);
    if (color_flags & 64u) != 0u {
        let mode = u32(max(u.color.z, 0.0) + 0.5);
        let srgb_blend = mode == 2u || mode == 3u || mode == 5u || mode == 7u || mode == 9u;
        if srgb_blend {
            col = vec4<f32>(max(vec3<f32>(col.a) - col.rgb, vec3<f32>(0.0)), col.a);
        } else if col.a > 0.0 {
            let straight = clamp(col.rgb / col.a, vec3<f32>(0.0), vec3<f32>(1.0));
            let inv_srgb = vec3<f32>(1.0) - srgb_encode(straight);
            col = vec4<f32>(srgb_decode(inv_srgb) * col.a, col.a);
        }
    }
    let half = u.node.zw*0.5;
    let distance = sd_rounded(p-u.node.xy-half, half, u.radii);
    let hard = vec4<f32>(p - u.clip.xy, u.clip.zw - p);
    var fade = vec4<f32>(0.0);
    if (u.fade.x | u.fade.y) != 0u { fade = vec4<f32>(unpack_f16x2(u.fade.x), unpack_f16x2(u.fade.y)); }
    var clip = 1.0;
    if u.fade.z == 0u {
        clip = ramp(hard.x, fade.x) * ramp(hard.y, fade.y) * ramp(hard.z, fade.z) * ramp(hard.w, fade.w);
    } else {
        for (var edge = 0u; edge < 4u; edge++) {
            let raw_off = (u.fade.z >> (edge * 8u)) & 0xFFu;
            let is_stops = (raw_off & 0x80u) != 0u;
            let off_u = raw_off & 0x7Fu;
            // Native surfaces carry no frame-globals stop table; degrade stop-tagged edges to a
            // linear ramp while preserving exact 7-bit offset and hard-edge (`off_u >= 127`) semantics.
            let fw = select(fade[edge], -abs(fade[edge]), is_stops);
            var a: f32;
            if off_u >= 127u {
                a = ramp(hard[edge], 0.0);
            } else if off_u > 0u {
                let offset = f32(off_u) * (1.0 / 127.0);
                a = min(ramp(hard[edge], 0.0), ramp(hard[edge] + offset * abs(fw), fw));
            } else {
                a = ramp(hard[edge], fw);
            }
            clip *= a;
        }
    }
    var mask = 1.0;
    if u.fade.w != 0u {
        let h = (u.clip.zw-u.clip.xy)*0.5;
        mask = clamp(0.5 - sd_rounded(p-u.clip.xy-h, h, unpack_clip_radii(u.fade.w)), 0.0, 1.0);
    }
    return col * (clamp(0.5-distance,0.0,1.0)*clip*mask*u.color.w);
}
