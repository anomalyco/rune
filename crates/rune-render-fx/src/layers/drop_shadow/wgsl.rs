//! WGSL shaders for alpha-cast drop shadows (`El::drop_shadow`):
//! 1. `ALPHA_BLUR_WGSL`: single `R8Unorm` fullscreen-triangle pass implementing prefilter
//!    downsample (from RGBA `.a`), direct horizontal RGBA `.a` blur, and R8 separable H/V blur.
//! 2. `COMPOSITE_WGSL`: appended to `clip.wgsl`, composites up to 16 tinted, offset alpha
//!    shadows underneath the sharp layer texture with full clip/fade/hole/opacity/blend parity.

/// Fullscreen-triangle alpha-only Gaussian blur shader targeting `wgpu::TextureFormat::R8Unorm`.
#[cfg(all(not(target_arch = "wasm32"), not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks")))))]
pub const ALPHA_BLUR_WGSL: &str = r#"
struct DropShadowBlurUniforms {
    config: vec4<f32>,
    mapping: vec4<f32>,
    src_info: vec4<f32>,
    taps: array<vec4<f32>, 128>,
};

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var linear: sampler;
@group(0) @binding(2) var<uniform> u: DropShadowBlurUniforms;

@vertex
fn vs(@builtin(vertex_index) v: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32((v << 1u) & 2u) * 2.0 - 1.0, f32(v & 2u) * 2.0 - 1.0, 0.0, 1.0);
}

fn bounded_load_a(p: vec2<i32>, src_size: vec2<f32>, additive: bool) -> f32 {
    if (any(p < vec2<i32>(0)) || any(p >= vec2<i32>(src_size))) {
        return 0.0;
    }
    let a = textureLoad(source, p, 0).a;
    return select(a, clamp(a, 0.0, 1.0), additive);
}

fn sample_zero_rgba_a(q: vec2<f32>, src_size: vec2<f32>, additive: bool) -> f32 {
    if (additive) {
        let local = q - vec2<f32>(0.5);
        let base = vec2<i32>(floor(local));
        let f = fract(local);
        let a = bounded_load_a(base, src_size, true);
        let b = bounded_load_a(base + vec2<i32>(1, 0), src_size, true);
        let c = bounded_load_a(base + vec2<i32>(0, 1), src_size, true);
        let d = bounded_load_a(base + vec2<i32>(1, 1), src_size, true);
        return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
    }
    let edge = clamp(q + vec2<f32>(0.5), vec2<f32>(0.0), vec2<f32>(1.0))
        * clamp(src_size + vec2<f32>(0.5) - q, vec2<f32>(0.0), vec2<f32>(1.0));
    if (edge.x <= 0.0 || edge.y <= 0.0) {
        return 0.0;
    }
    let hi = max(src_size - vec2<f32>(0.5), vec2<f32>(0.5));
    let uv = clamp(q, vec2<f32>(0.5), hi) / vec2<f32>(textureDimensions(source));
    return textureSampleLevel(source, linear, uv, 0.0).a * edge.x * edge.y;
}

fn sample_zero_r8(q: vec2<f32>, used: vec2<f32>) -> f32 {
    let edge = clamp(q + vec2<f32>(0.5), vec2<f32>(0.0), vec2<f32>(1.0))
        * clamp(used + vec2<f32>(0.5) - q, vec2<f32>(0.0), vec2<f32>(1.0));
    if (edge.x <= 0.0 || edge.y <= 0.0) {
        return 0.0;
    }
    let hi = max(used - vec2<f32>(0.5), vec2<f32>(0.5));
    let uv = clamp(q, vec2<f32>(0.5), hi) / vec2<f32>(textureDimensions(source));
    return textureSampleLevel(source, linear, uv, 0.0).r * edge.x * edge.y;
}

fn ds_dither_r8(a: f32, p: vec2<f32>) -> f32 {
    if (a <= 0.0 || a >= 1.0 || (bitcast<u32>(a) & 0x7F800000u) == 0x7F800000u) {
        return a;
    }
    var vx = bitcast<u32>(i32(floor(p.x))) * 1664525u + 1013904223u;
    var vy = bitcast<u32>(i32(floor(p.y))) * 1664525u + 1013904223u;
    vx = vx + vy * 1664525u;
    vy = vy + vx * 1664525u;
    vx = vx ^ (vx >> 16u);
    vy = vy ^ (vy >> 16u);
    vx = vx + vy * 1664525u;
    vy = vy + vx * 1664525u;
    vx = vx ^ (vx >> 16u);
    vy = vy ^ (vy >> 16u);
    let n = (f32(vx >> 8u) + f32(vy >> 8u)) * (1.0 / 16777216.0) - 1.0;
    let t = clamp(a * (255.0 / 4.0), 0.0, 1.0);
    let gate = t * t * (3.0 - 2.0 * t);
    return clamp(a + n * (3.0 / 255.0) * gate, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let mode = u32(u.config.z + 0.5);
    if (mode == 2u) {
        let pad = u.mapping.z;
        let src_off = u.src_info.xy;
        let src_size = u.src_info.zw;
        let additive = u.mapping.w > 0.5;
        let lo = (p.xy - vec2<f32>(0.5)) * u.mapping.xy - vec2<f32>(pad) + src_off;
        let hi = (p.xy + vec2<f32>(0.5)) * u.mapping.xy - vec2<f32>(pad) + src_off;
        let x0 = max(0, i32(floor(lo.x)));
        let x1 = min(i32(src_size.x), i32(ceil(hi.x)));
        let y0 = max(0, i32(floor(lo.y)));
        let y1 = min(i32(src_size.y), i32(ceil(hi.y)));
        var sum = 0.0;
        for (var y = y0; y < y1; y = y + 1) {
            let wy = max(0.0, min(hi.y, f32(y + 1)) - max(lo.y, f32(y)));
            for (var x = x0; x < x1; x = x + 1) {
                let wx = max(0.0, min(hi.x, f32(x + 1)) - max(lo.x, f32(x)));
                var a = textureLoad(source, vec2<i32>(x, y), 0).a;
                if (additive) {
                    a = clamp(a, 0.0, 1.0);
                }
                sum = sum + a * wx * wy;
            }
        }
        return vec4<f32>(sum / (u.mapping.x * u.mapping.y), 0.0, 0.0, 1.0);
    }
    let tap_count = min(u32(u.config.w + 0.5), 128u);
    if (mode == 3u) {
        let pad = u.mapping.z;
        let src_off = u.src_info.xy;
        let src_size = u.src_info.zw;
        let additive = u.mapping.w > 0.5;
        let q = p.xy - vec2<f32>(pad) + src_off;
        var acc = sample_zero_rgba_a(q, src_size, additive) * u.taps[0].y;
        for (var tap = 1u; tap < tap_count; tap = tap + 1u) {
            let off = vec2<f32>(u.taps[tap].x, 0.0);
            acc = acc + (sample_zero_rgba_a(q + off, src_size, additive)
                + sample_zero_rgba_a(q - off, src_size, additive)) * u.taps[tap].y;
        }
        return vec4<f32>(acc, 0.0, 0.0, 1.0);
    }
    let axis = select(vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0), mode == 1u);
    let used = u.config.xy;
    var acc = sample_zero_r8(p.xy, used) * u.taps[0].y;
    for (var tap = 1u; tap < tap_count; tap = tap + 1u) {
        let off = axis * u.taps[tap].x;
        acc = acc + (sample_zero_r8(p.xy + off, used)
            + sample_zero_r8(p.xy - off, used)) * u.taps[tap].y;
    }
    if (mode == 1u && u.mapping.x > 1.5) {
        acc = ds_dither_r8(acc, p.xy);
    }
    return vec4<f32>(acc, 0.0, 0.0, 1.0);
}
"#;
/// Fullscreen-triangle alpha-only Gaussian blur shader (pre-minified on `wasm32`, or `"b3:<64-hex>"` sentinel on lean native).
#[cfg(any(target_arch = "wasm32", all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks"))))]
pub const ALPHA_BLUR_WGSL: &str = crate::fx_wgsl::DROP_SHADOW_ALPHA_BLUR;

/// Composite quad shader body appended to `clip.wgsl` (`uber_wgsl::CLIP`).
///
/// Shares group 0 (`Renderer::bind_layout`, bound via `Target::composite`) and vertex buffer 0
/// (`Instance`, 128 bytes) with the uber shader; group 1 binds the dynamic-offset
/// `DropShadowCompositeUniforms`, linear sampler, and up to 4 `R8Unorm` blurred alpha textures.
#[cfg(all(not(target_arch = "wasm32"), not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks")))))]
pub const COMPOSITE_WGSL: &str = r#"
struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

struct DropShadowCompositeUniforms {
    reach: vec4<f32>,
    origin_meta: vec4<f32>,
    blur_map: array<vec4<f32>, 4>,
    blur_size: array<vec4<f32>, 4>,
    shadow_geo: array<vec4<f32>, 16>,
    shadow_color: array<vec4<f32>, 16>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(2) var images: texture_2d<f32>;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;

@group(1) @binding(0) var<uniform> ds: DropShadowCompositeUniforms;
@group(1) @binding(1) var blur_sampler: sampler;
@group(1) @binding(2) var blur0: texture_2d<f32>;
@group(1) @binding(3) var blur1: texture_2d<f32>;
@group(1) @binding(4) var blur2: texture_2d<f32>;
@group(1) @binding(5) var blur3: texture_2d<f32>;

struct In {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) radii: vec4<f32>,
    @location(2) fill: vec4<f32>,
    @location(3) border: vec4<f32>,
    @location(4) params: vec4<f32>,
    @location(5) uv: vec4<f32>,
    @location(6) clip: vec4<f32>,
    @location(7) fade: vec4<u32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) rect: vec4<f32>,
    @location(1) @interpolate(flat) radii: vec4<f32>,
    @location(2) @interpolate(flat) fill: vec4<f32>,
    @location(3) @interpolate(flat) params: vec4<f32>,
    @location(4) @interpolate(flat) uv: vec4<f32>,
    @location(5) @interpolate(flat) clip: vec4<f32>,
    @location(6) @interpolate(flat) fade: vec4<u32>,
};

@vertex
fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    var o: Out;
    if (ds.origin_meta.w > 0.5 && ds.origin_meta.w < 1.5) {
        o.pos = vec4<f32>(corner.x * 2.0 - 1.0, 1.0 - corner.y * 2.0, 0.0, 1.0);
    } else {
        let lo = i.rect.xy - ds.reach.xy - vec2<f32>(1.0);
        let hi = i.rect.xy + i.rect.zw + ds.reach.zw + vec2<f32>(1.0);
        let screen = select(lo, hi, corner > vec2<f32>(0.5));
        let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
        let local = screen - projection.xy;
        o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    }
    o.rect = i.rect;
    o.radii = i.radii;
    o.fill = i.fill;
    o.params = i.params;
    o.uv = i.uv;
    o.clip = i.clip;
    o.fade = i.fade;
    return o;
}

fn ds_hole_alpha(p: vec2<f32>, h: vec4<f32>) -> f32 {
    if (h.w <= 0.0) { return 1.0; }
    return clamp((length(p - h.xy) - (h.z + h.w) * 0.5) / max(h.w - h.z, 1.0) + 0.5, 0.0, 1.0);
}

fn ds_texel(t: vec2<i32>, size: vec2<f32>, clamp_unit: bool) -> vec4<f32> {
    if (any(t < vec2<i32>(0)) || any(t >= vec2<i32>(size))) {
        return vec4<f32>(0.0);
    }
    let c = textureLoad(images, t, 0);
    return select(c, clamp(c, vec4<f32>(0.0), vec4<f32>(1.0)), clamp_unit);
}

fn ds_sample_sharp(p: vec2<f32>, span: vec2<f32>, clamp_unit: bool) -> vec4<f32> {
    if (p.x < 0.0 || p.y < 0.0 || p.x >= span.x || p.y >= span.y) {
        return vec4<f32>(0.0);
    }
    return ds_texel(vec2<i32>(floor(p)), span, clamp_unit);
}

fn ds_sample_sharp_alpha_bilinear(p: vec2<f32>, span: vec2<f32>, clamp_unit: bool) -> f32 {
    if (p.x <= -0.5 || p.y <= -0.5 || p.x >= span.x + 0.5 || p.y >= span.y + 0.5) {
        return 0.0;
    }
    let local = p - vec2<f32>(0.5);
    let base = floor(local);
    let f = local - base;
    let t0 = vec2<i32>(base);
    let a00 = ds_texel(t0, span, clamp_unit).a;
    let a10 = ds_texel(t0 + vec2<i32>(1, 0), span, clamp_unit).a;
    let a01 = ds_texel(t0 + vec2<i32>(0, 1), span, clamp_unit).a;
    let a11 = ds_texel(t0 + vec2<i32>(1, 1), span, clamp_unit).a;
    return mix(mix(a00, a10, f.x), mix(a01, a11, f.x), f.y);
}

fn ds_sample_blur(slot: u32, p: vec2<f32>, used: vec2<f32>) -> f32 {
    let edge = clamp(p + vec2<f32>(0.5), vec2<f32>(0.0), vec2<f32>(1.0))
        * clamp(used + vec2<f32>(0.5) - p, vec2<f32>(0.0), vec2<f32>(1.0));
    if (edge.x <= 0.0 || edge.y <= 0.0) {
        return 0.0;
    }
    let hi = max(used - vec2<f32>(0.5), vec2<f32>(0.5));
    let clamped = clamp(p, vec2<f32>(0.5), hi);
    if (slot == 0u) {
        let uv = clamped / vec2<f32>(textureDimensions(blur0));
        return textureSampleLevel(blur0, blur_sampler, uv, 0.0).r * edge.x * edge.y;
    } else if (slot == 1u) {
        let uv = clamped / vec2<f32>(textureDimensions(blur1));
        return textureSampleLevel(blur1, blur_sampler, uv, 0.0).r * edge.x * edge.y;
    } else if (slot == 2u) {
        let uv = clamped / vec2<f32>(textureDimensions(blur2));
        return textureSampleLevel(blur2, blur_sampler, uv, 0.0).r * edge.x * edge.y;
    } else {
        let uv = clamped / vec2<f32>(textureDimensions(blur3));
        return textureSampleLevel(blur3, blur_sampler, uv, 0.0).r * edge.x * edge.y;
    }
}

fn ds_sample_accum(p: vec2<f32>, used: vec2<f32>) -> vec4<f32> {
    let edge = clamp(p + vec2<f32>(0.5), vec2<f32>(0.0), vec2<f32>(1.0))
        * clamp(used + vec2<f32>(0.5) - p, vec2<f32>(0.0), vec2<f32>(1.0));
    if (edge.x <= 0.0 || edge.y <= 0.0) {
        return vec4<f32>(0.0);
    }
    let hi = max(used - vec2<f32>(0.5), vec2<f32>(0.5));
    let clamped = clamp(p, vec2<f32>(0.5), hi);
    let uv = clamped / vec2<f32>(textureDimensions(blur0));
    return textureSampleLevel(blur0, blur_sampler, uv, 0.0) * (edge.x * edge.y);
}

fn ds_eval_shadows(screen: vec2<f32>, rect_xy: vec2<f32>, span: vec2<f32>, additive: bool) -> vec4<f32> {
    let count = min(u32(ds.origin_meta.z + 0.5), 16u);
    var acc = vec4<f32>(0.0);
    for (var k = 0u; k < 16u; k = k + 1u) {
        if (k >= count) {
            break;
        }
        let geo = ds.shadow_geo[k];
        let col = ds.shadow_color[k];
        var sa = 0.0;
        if (geo.z < -0.5) {
            sa = ds_sample_sharp_alpha_bilinear(screen - geo.xy - rect_xy, span, additive);
        } else {
            let slot = min(u32(geo.z + 0.5), 3u);
            let bm = ds.blur_map[slot];
            let bs = ds.blur_size[slot].xy;
            let p_blur = (screen - ds.origin_meta.xy - geo.xy + vec2<f32>(bm.x)) * bm.yz;
            sa = ds_sample_blur(slot, p_blur, bs);
        }
        let sh = col * sa;
        acc = sh + acc * (1.0 - sh.a);
    }
    return acc;
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let mode = u32(ds.origin_meta.w + 0.5);
    let span = i.rect.zw;
    let layer_flags = u32(max(i.params.x, 0.0) + 0.5);
    let additive = (layer_flags & 1u) != 0u;
    if (mode == 1u) {
        let screen = ds.blur_size[0].zw + i.pos.xy * ds.blur_size[1].zw;
        return ds_eval_shadows(screen, i.rect.xy, span, additive);
    }
    let screen = i.pos.xy + projection.xy;
    let mask_a = i.fill.a
        * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw)
        * ds_hole_alpha(screen, i.radii);
    if (mask_a <= 0.0) {
        discard;
    }
    var acc = vec4<f32>(0.0);
    if (mode == 2u) {
        let bm = ds.blur_map[0];
        let bs = ds.blur_size[0].xy;
        acc = ds_sample_accum((screen - bm.xy) * bm.zw, bs);
    } else {
        acc = ds_eval_shadows(screen, i.rect.xy, span, additive);
    }
    let local = screen - i.rect.xy;
    var sharp = ds_sample_sharp(local, span, additive);
    if (dither_target_on(g.pad.y, projection.z)) {
        var has_blur = mode == 2u;
        if (!has_blur) {
            let count = min(u32(ds.origin_meta.z + 0.5), 16u);
            for (var k = 0u; k < 16u; k = k + 1u) {
                if (k >= count) { break; }
                if (ds.shadow_geo[k].z >= -0.5) { has_blur = true; break; }
            }
        }
        if (has_blur) {
            acc = dither_layer(acc, 4096u, local, false);
        }
        sharp = dither_layer(sharp, layer_flags, local, g.flags.x > 0.5);
    }
    let out_c = sharp + acc * (1.0 - sharp.a);
    return out_c * mask_a;
}
"#;
/// Drop-shadow composite quad shader body (pre-minified on `wasm32`, or `"b3:<64-hex>"` sentinel on lean native).
#[cfg(any(target_arch = "wasm32", all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks"))))]
pub const COMPOSITE_WGSL: &str = crate::fx_wgsl::DROP_SHADOW_COMPOSITE;

/// Complete WGSL source (`clip.wgsl` + [`COMPOSITE_WGSL`]) compiled for drop-shadow composites.
pub fn composite_source() -> String {
    crate::fx_wgsl::clip_with(COMPOSITE_WGSL)
}