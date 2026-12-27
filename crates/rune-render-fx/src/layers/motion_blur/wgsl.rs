/// Vertex + fragment shader body appended to `clip.wgsl` (`uber_wgsl::CLIP`).
///
/// Shares group 0 (`Renderer::bind_layout`, bound via `Target::composite`) and vertex buffer 0
/// (`Instance`, 128 bytes) with the uber shader; group 1 binding 0 holds the dynamic-offset
/// `MotionBlurUniforms` block. Integrates premultiplied RGBA taps along the local clamped affine
/// velocity field over the centered shutter `[-0.5, +0.5]`, preserving the premultiplied
/// invariant (`rgb <= a`) in both sRGB and linear blend modes.
#[cfg(all(not(target_arch = "wasm32"), not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks")))))]
pub const WGSL: &str = r#"
struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

struct MotionBlurUniforms {
    pivot_offset: vec4<f32>,
    linear: vec4<f32>,
    bounds_meta: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(2) var images: texture_2d<f32>;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(1) @binding(0) var<uniform> mb: MotionBlurUniforms;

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
    let pad = mb.bounds_meta.xy + vec2<f32>(1.0);
    let lo = i.rect.xy - pad;
    let hi = i.rect.xy + i.rect.zw + pad;
    let screen = select(lo, hi, corner > vec2<f32>(0.5));
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = screen - projection.xy;
    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.rect = i.rect;
    o.radii = i.radii;
    o.fill = i.fill;
    o.params = i.params;
    o.uv = i.uv;
    o.clip = i.clip;
    o.fade = i.fade;
    return o;
}

fn mb_hole_alpha(p: vec2<f32>, h: vec4<f32>) -> f32 {
    if (h.w <= 0.0) { return 1.0; }
    return clamp((length(p - h.xy) - (h.z + h.w) * 0.5) / max(h.w - h.z, 1.0) + 0.5, 0.0, 1.0);
}

fn mb_texel(t: vec2<i32>, size: vec2<f32>, clamp_unit: bool) -> vec4<f32> {
    if (any(t < vec2<i32>(0)) || any(t >= vec2<i32>(size))) { return vec4<f32>(0.0); }
    let c = textureLoad(images, t, 0);
    return select(c, clamp(c, vec4<f32>(0.0), vec4<f32>(1.0)), clamp_unit);
}

fn mb_sample(p: vec2<f32>, span: vec2<f32>, clamp_unit: bool) -> vec4<f32> {
    if (p.x <= -0.5 || p.y <= -0.5 || p.x >= span.x + 0.5 || p.y >= span.y + 0.5) {
        return vec4<f32>(0.0);
    }
    let local = p - vec2<f32>(0.5);
    let base = floor(local);
    let f = local - base;
    let t0 = vec2<i32>(base);
    return mix(
        mix(mb_texel(t0, span, clamp_unit), mb_texel(t0 + vec2<i32>(1, 0), span, clamp_unit), f.x),
        mix(mb_texel(t0 + vec2<i32>(0, 1), span, clamp_unit), mb_texel(t0 + vec2<i32>(1, 1), span, clamp_unit), f.x),
        f.y,
    );
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let mask_a = i.fill.a
        * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw)
        * mb_hole_alpha(screen, i.radii);
    if (mask_a <= 0.0) {
        discard;
    }
    let q = screen - mb.pivot_offset.xy;
    var v = mb.pivot_offset.zw + vec2<f32>(
        mb.linear.x * q.x + mb.linear.y * q.y,
        mb.linear.z * q.x + mb.linear.w * q.y,
    );
    let max_r = mb.bounds_meta.z;
    let raw_len = length(v);
    let clamped_len = min(raw_len, max_r);
    if (raw_len > max_r && raw_len > 1e-6) {
        v = v * (max_r / raw_len);
    }
    let scaled = i.uv.z > 0.0 && i.uv.w > 0.0 && i.rect.z > 0.0 && i.rect.w > 0.0;
    let span = select(i.rect.zw, i.uv.zw, scaled);
    let layer_flags = u32(max(i.params.x, 0.0) + 0.5);
    let additive = (layer_flags & 1u) != 0u;

    var color = vec4<f32>(0.0);
    if (clamped_len < 0.25) {
        var p = screen - i.rect.xy;
        if (scaled) {
            p = p * span / i.rect.zw;
        }
        color = mb_sample(p, span, additive);
    } else {
        let count = clamp(u32(ceil(clamped_len)), 3u, 64u);
        let smooth_win = mb.bounds_meta.w > 0.5;
        let inv_n = 1.0 / f32(count);
        var acc = vec4<f32>(0.0);
        var wsum = 0.0;
        for (var k = 0u; k < 64u; k = k + 1u) {
            if (k >= count) { break; }
            let t = (f32(k) + 0.5) * inv_n - 0.5;
            let sample_screen = screen - t * v;
            var p = sample_screen - i.rect.xy;
            if (scaled) {
                p = p * span / i.rect.zw;
            }
            let s = mb_sample(p, span, additive);
            let w = select(1.0, 0.5 * (1.0 + cos(6.2831853 * t)), smooth_win);
            acc = acc + s * w;
            wsum = wsum + w;
        }
        color = acc / max(wsum, 1e-4);
    }
    let out_c = color * mask_a;
    if (dither_target_on(g.pad.y, projection.z)) {
        let dither_flags = select(layer_flags, layer_flags | 8192u, clamped_len >= 0.25);
        return dither_layer(out_c, dither_flags, screen - i.rect.xy, g.flags.x > 0.5);
    }
    return out_c;
}
"#;
/// Motion-blur layer composite shader body (pre-minified on `wasm32`, or `"b3:<64-hex>"` sentinel on lean native).
#[cfg(any(target_arch = "wasm32", all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks"))))]
pub const WGSL: &str = crate::fx_wgsl::MOTION_BLUR;

/// Complete WGSL source (`clip.wgsl` + [`WGSL`]) compiled for shutter motion-blur layer composites.
pub fn source() -> String {
    crate::fx_wgsl::clip_with(WGSL)
}
