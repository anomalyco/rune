//! WGSL sources for `ScrollFade::blur`: Pass 1 (fade-axis blur into a strip target) and Pass 2
//! (`clip.wgsl` + cross-axis blur + alpha fade composite), sharing one progressive Gaussian.

/// Shared progressive 1D paired-bilinear Gaussian WGSL helper (expects module-scope
/// `sample_clamped(p: vec2<f32>, vb: vec4<f32>) -> vec4<f32>`).
#[cfg(all(not(target_arch = "wasm32"), not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks")))))]
const PROGRESSIVE_GAUSSIAN_WGSL: &str = r#"
fn progressive_gaussian_1d(p: vec2<f32>, axis: vec2<f32>, sigma: f32, vb: vec4<f32>) -> vec4<f32> {
    if (sigma <= 0.05) {
        return sample_clamped(p, vb);
    }
    let radius = ceil(3.0 * sigma);
    let step = max(1.0, radius / 96.0);
    let inv_2s2 = 0.5 / (sigma * sigma);
    var acc = sample_clamped(p, vb);
    var wsum = 1.0;
    for (var k = 0u; k < 48u; k = k + 1u) {
        let o0 = (f32(k) * 2.0 + 1.0) * step;
        if (o0 > radius) {
            break;
        }
        let w0 = exp(-(o0 * o0) * inv_2s2);
        let o1 = o0 + step;
        var w1 = 0.0;
        if (o1 <= radius) {
            w1 = exp(-(o1 * o1) * inv_2s2);
        }
        let w = w0 + w1;
        let off = o0 + step * (w1 / max(w, 1e-8));
        let d = axis * off;
        acc = acc + (sample_clamped(p + d, vb) + sample_clamped(p - d, vb)) * w;
        wsum = wsum + 2.0 * w;
    }
    return acc / wsum;
}
"#;
/// Shared progressive 1D paired-bilinear Gaussian helper (pre-minified on `wasm32`).
#[cfg(target_arch = "wasm32")]
const PROGRESSIVE_GAUSSIAN_WGSL: &str = crate::fx_wgsl::SCROLL_FADE_BLUR_PROGRESSIVE_GAUSSIAN;

/// Pass 1 fullscreen-triangle WGSL shader: 1D progressive Gaussian along the fade axis (`src` -> `tmp`).
#[cfg(all(not(target_arch = "wasm32"), not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks")))))]
const BLUR_PASS_BODY_WGSL: &str = r#"
struct ScrollFadeBlurUniforms {
    edge_dir: vec4<f32>,
    curve_origin: vec4<f32>,
    valid_bounds: vec4<f32>,
    pass_axis: vec4<f32>,
};

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
@group(0) @binding(2) var<uniform> u: ScrollFadeBlurUniforms;

@vertex
fn vs(@builtin(vertex_index) v: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32((v << 1u) & 2u) * 2.0 - 1.0, f32(v & 2u) * 2.0 - 1.0, 0.0, 1.0);
}

fn sample_clamped(p: vec2<f32>, vb: vec4<f32>) -> vec4<f32> {
    let clamped = clamp(p, vb.xy, vb.zw);
    let dims = vec2<f32>(textureDimensions(source));
    return textureSampleLevel(source, linear_sampler, clamped / dims, 0.0);
}

@fragment
fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let screen = p.xy + u.pass_axis.xy;
    let dist_inward = dot(screen - u.edge_dir.xy, u.edge_dir.zw);
    let d = clamp(1.0 - dist_inward / max(u.curve_origin.x, 1e-4), 0.0, 1.0);
    let sigma = u.curve_origin.y * d * d;
    let src_p = screen - u.curve_origin.zw;
    return progressive_gaussian_1d(src_p, u.pass_axis.zw, sigma, u.valid_bounds);
}
"#;
/// Pass 1 fullscreen-triangle progressive Gaussian blur body (pre-minified on `wasm32`, or pre-hashed Pass 1 `"b3:<64-hex>"` sentinel on lean native).
#[cfg(any(target_arch = "wasm32", all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks"))))]
const BLUR_PASS_BODY_WGSL: &str = crate::fx_wgsl::SCROLL_FADE_BLUR_PASS1_BODY;

/// Pass 2 composite quad WGSL shader body (appended to `clip.wgsl`): 1D progressive Gaussian along
/// the cross axis fused with `clip_alpha_stops` (applied AFTER blur).
#[cfg(all(not(target_arch = "wasm32"), not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks")))))]
const COMPOSITE_BODY_WGSL: &str = r#"
struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

struct ScrollFadeBlurUniforms {
    edge_dir: vec4<f32>,
    curve_origin: vec4<f32>,
    valid_bounds: vec4<f32>,
    pass_axis: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(2) var images: texture_2d<f32>;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(0) @binding(4) var image_sampler: sampler;
@group(1) @binding(0) var<uniform> u: ScrollFadeBlurUniforms;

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
    @location(0) @interpolate(flat) fill: vec4<f32>,
    @location(1) @interpolate(flat) clip: vec4<f32>,
    @location(2) @interpolate(flat) fade: vec4<u32>,
    @location(3) @interpolate(flat) params_x: f32,
};

@vertex
fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    let screen = i.rect.xy + corner * i.rect.zw;
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = screen - projection.xy;
    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.fill = i.fill;
    o.clip = i.clip;
    o.fade = i.fade;
    o.params_x = i.params.x;
    return o;
}

fn sample_clamped(p: vec2<f32>, vb: vec4<f32>) -> vec4<f32> {
    let clamped = clamp(p, vb.xy, vb.zw);
    let dims = vec2<f32>(textureDimensions(images));
    return textureSampleLevel(images, image_sampler, clamped / dims, 0.0);
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let mask_a = i.fill.a * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw);
    if (mask_a <= 0.0) {
        discard;
    }
    let dist_inward = dot(screen - u.edge_dir.xy, u.edge_dir.zw);
    let d = clamp(1.0 - dist_inward / max(u.curve_origin.x, 1e-4), 0.0, 1.0);
    let sigma = u.curve_origin.y * d * d;
    let p_tmp = screen - u.curve_origin.zw;
    let blurred = progressive_gaussian_1d(p_tmp, u.pass_axis.zw, sigma, u.valid_bounds);
    let out_c = blurred * mask_a;
    if (dither_target_on(g.pad.y, projection.z)) {
        let layer_flags = u32(max(i.params_x, 0.0) + 0.5);
        let dither_flags = select(layer_flags, layer_flags | 8192u, sigma > 0.0);
        return dither_layer(out_c, dither_flags, p_tmp, g.flags.x > 0.5);
    }
    return out_c;
}
"#;
/// Pass 2 composite quad progressive Gaussian blur body (pre-minified on `wasm32`, or pre-hashed Pass 2 `"b3:<64-hex>"` sentinel on lean native).
#[cfg(any(target_arch = "wasm32", all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks"))))]
const COMPOSITE_BODY_WGSL: &str = crate::fx_wgsl::SCROLL_FADE_BLUR_COMPOSITE_BODY;

/// Complete WGSL source for Pass 1 (1D fade-axis blur).
pub fn pass1_source() -> String {
    crate::uber_wgsl::lean_native_select!(
        lean => BLUR_PASS_BODY_WGSL.to_owned(),
        full => [BLUR_PASS_BODY_WGSL, "\n", PROGRESSIVE_GAUSSIAN_WGSL].concat(),
    )
}

/// Complete WGSL source for Pass 2 (`clip.wgsl` + cross-axis blur + fade composite).
pub fn composite_source() -> String {
    crate::uber_wgsl::lean_native_select!(
        lean => COMPOSITE_BODY_WGSL.to_owned(),
        full => [crate::CLIP_WGSL, "\n", COMPOSITE_BODY_WGSL, "\n", PROGRESSIVE_GAUSSIAN_WGSL].concat(),
    )
}
