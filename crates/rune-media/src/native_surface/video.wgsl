struct Uniforms {
    viewport: vec4<f32>, node: vec4<f32>, image: vec4<f32>, radii: vec4<f32>,
    clip: vec4<f32>, fade: vec4<u32>, color: vec4<f32>, sampling: vec4<f32>, orient: vec4<f32>,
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
fn srgb_decode(x: vec3<f32>) -> vec3<f32> {
    return select(pow((x + 0.055) / 1.055, vec3<f32>(2.4)), x / 12.92, x <= vec3<f32>(0.04045));
}
fn bt709_decode(x: vec3<f32>) -> vec3<f32> {
    return select(pow((x + 0.099) / 1.099, vec3<f32>(1.0 / 0.45)), x / 4.5, x < vec3<f32>(0.081));
}
fn srgb_encode(x: vec3<f32>) -> vec3<f32> {
    let v = clamp(x, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(1.055 * pow(max(v, vec3<f32>(0.0031308)), vec3<f32>(1.0 / 2.4)) - 0.055, v * 12.92, v <= vec3<f32>(0.0031308));
}
// CSS Color 4 linear Display P3 -> extended linear sRGB (D65; shared blue primary).
fn p3_to_srgb_linear(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        1.2249402 * c.r - 0.22494018 * c.g,
        -0.042056955 * c.r + 1.042057 * c.g,
        -0.019637555 * c.r - 0.07863605 * c.g + 1.0982736 * c.b,
    );
}
fn linear(v: vec3<f32>, display_p3: bool) -> vec3<f32> {
    let x = clamp(v, vec3<f32>(0.0), vec3<f32>(1.0));
    if u.color.z > 2.5 {
        var lin = bt709_decode(x);
        if display_p3 { lin = p3_to_srgb_linear(lin); }
        return srgb_encode(lin);
    }
    if u.color.z > 1.5 {
        if !display_p3 { return x; }
        return srgb_encode(p3_to_srgb_linear(srgb_decode(x)));
    }
    var lin: vec3<f32>;
    if u.color.z < 0.5 {
        lin = srgb_decode(x);
    } else {
        lin = bt709_decode(x);
    }
    if display_p3 { lin = p3_to_srgb_linear(lin); }
    return lin;
}
fn convert(a: vec4<f32>, uv: vec2<f32>) -> vec4<f32> {
    let color_flags = u32(max(u.color.y, 0.0) + 0.5);
    let bt709_matrix = (color_flags & 1u) != 0u;
    let display_p3 = (color_flags & 2u) != 0u;
    if u.color.x < 0.5 { return vec4<f32>(linear(a.rgb, display_p3) * a.a, a.a); }
    var y = a.r;
    var c = uv - vec2<f32>(128.0 / 255.0);
    if u.color.x < 1.5 { y = (y - 16.0 / 255.0) * (255.0 / 219.0); c *= 255.0 / 224.0; }
    var kr = 0.299; var kb = 0.114;
    if bt709_matrix { kr = 0.2126; kb = 0.0722; }
    let r = y + 2.0 * (1.0 - kr) * c.y;
    let b = y + 2.0 * (1.0 - kb) * c.x;
    let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
    return vec4<f32>(linear(vec3<f32>(r,g,b), display_p3), 1.0);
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
    let uv = buffer / size;
    var col: vec4<f32>;
    if u.sampling.x > 0.5 {
        // Integer device-pixel origin + pixel-centre positions: no interpolation, even at Retina 2x.
        let texel = vec2<i32>(floor(buffer));
        col = convert(textureLoad(plane0, texel, 0), textureLoad(plane1, texel / 2, 0).rg);
    } else {
        let ratio = u.sampling.yz / size;
        // Bounded area supersampling for large shrink ratios (up to 8x8 bilinear taps).
        // Convert each sample before accumulating so filtering is in linear light.
        let taps = vec2<i32>(clamp(ceil(ratio), vec2<f32>(1.0), vec2<f32>(8.0)));
        col = vec4<f32>(0.0);
        for (var y = 0; y < taps.y; y++) { for (var x = 0; x < taps.x; x++) {
            let offset = (vec2<f32>(f32(x)+0.5, f32(y)+0.5) / vec2<f32>(taps) - 0.5) / size;
            col += sample_linear(uv + offset);
        }}
        col /= f32(taps.x * taps.y);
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
