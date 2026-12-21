//! Inline WGSL shader for leaf `El::cutout_circle` / `El::cutout_circles` fast-path draws.
//!
//! Appended to `clip.wgsl` (`uber_wgsl::CLIP`) so precompiled Metal `.metallib` and DX12 `.dxbc`
//! uber blobs remain completely untouched and fresh. Evaluates a single leaf `Kind::Rect` or
//! `Kind::Image` together with up to 4 circular cutouts and its enclosing cutout layer clip
//! directly in the parent render pass (0 offscreen targets, 0 isolated render passes).

/// Vertex + fragment shader body appended to `clip.wgsl` (`uber_wgsl::CLIP`).
///
/// Shares group 0 (`Renderer::bind_layout`, bound via `Renderer::bind_group` / `Renderer::images`
/// or enclosing `Target::base` / `Target::images`) and vertex buffer 0 (`Instance`, 128 bytes)
/// with the uber shader; group 1 binding 0 holds the dynamic-offset `InlineCutoutUniforms` block.
#[cfg(all(not(target_arch = "wasm32"), not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks")))))]
pub const WGSL: &str = r#"
struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

struct InlineCutoutUniforms {
    layer_clip: vec4<f32>,
    layer_fade: vec4<u32>,
    hole_meta: vec4<u32>,
    holes: array<vec4<f32>, 4>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(2) var images: texture_2d<f32>;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(0) @binding(4) var image_sampler: sampler;
@group(0) @binding(6) var images_plain: texture_2d<f32>;
@group(1) @binding(0) var<uniform> cutout: InlineCutoutUniforms;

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
    @location(3) @interpolate(flat) border: vec4<f32>,
    @location(4) @interpolate(flat) params: vec4<f32>,
    @location(5) @interpolate(flat) uv: vec4<f32>,
    @location(6) @interpolate(flat) clip: vec4<f32>,
    @location(7) @interpolate(flat) fade: vec4<u32>,
};

@vertex
fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    let kind = i.params.y;
    let grow = select(1.0, 1.0 + i.params.z * 2.0, kind < 0.5);
    var lo = i.rect.xy - vec2<f32>(grow);
    var hi = i.rect.xy + i.rect.zw + vec2<f32>(grow);
    if (kind < 0.5 && i.uv.z < 0.0) {
        lo = max(lo, i.rect.xy + i.uv.xy);
        hi = max(min(hi, i.rect.xy + vec2<f32>(-i.uv.z, i.uv.w)), lo);
    }
    let clip_finite = all((bitcast<vec4<u32>>(i.clip) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
    let quad_finite = all((bitcast<vec4<u32>>(vec4<f32>(lo, hi)) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x7F800000u));
    if (clip_finite && quad_finite) {
        if (i.clip.z <= i.clip.x || i.clip.w <= i.clip.y) {
            hi = lo;
        } else {
            lo = max(lo, i.clip.xy - vec2<f32>(1.0));
            hi = min(hi, i.clip.zw + vec2<f32>(1.0));
            if (hi.x <= lo.x || hi.y <= lo.y) {
                hi = lo;
            }
        }
    }
    let screen = select(lo, hi, corner > vec2<f32>(0.5));
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = screen - projection.xy;
    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.rect = i.rect;
    o.radii = i.radii;
    o.fill = i.fill;
    o.border = i.border;
    o.params = i.params;
    o.uv = i.uv;
    o.clip = i.clip;
    o.fade = i.fade;
    return o;
}

fn cutout_hole_alpha(p: vec2<f32>, h: vec4<f32>) -> f32 {
    if (h.w <= 0.0) { return 1.0; }
    return clamp((length(p - h.xy) - (h.z + h.w) * 0.5) / max(h.w - h.z, 1.0) + 0.5, 0.0, 1.0);
}

fn cutout_border_over(fill: vec4<f32>, edge: vec4<f32>, d: f32, inner_d: f32, soft: f32, bw: f32, opacity: f32, shrink: bool) -> vec4<f32> {
    let cov = clamp(0.5 - d / (soft * 2.0), 0.0, 1.0);
    let ring = max(cov - clamp(0.5 - inner_d / (soft * 2.0), 0.0, 1.0), 0.0);
    let hide = clamp(edge.a / clamp(opacity, 1e-6, 1.0), 0.0, 1.0);
    let under = clamp(0.5 - (d + select(0.0, bw * 0.5, shrink && hide > 0.999)) / (soft * 2.0), 0.0, 1.0);
    return edge * ring + fill * (under * (1.0 - hide * ring));
}

fn cutout_srgb_encode(x: vec3<f32>) -> vec3<f32> {
    let v = clamp(x, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(1.055 * pow(v, vec3<f32>(1.0 / 2.4)) - 0.055, v * 12.92, v <= vec3<f32>(0.0031308));
}

fn cutout_p3_to_srgb_linear(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(1.2249402 * c.r - 0.22494018 * c.g, -0.042056955 * c.r + 1.042057 * c.g, -0.019637555 * c.r - 0.07863605 * c.g + 1.0982736 * c.b);
}

fn cutout_bt2020_to_srgb_linear(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(1.660491 * c.r - 0.5876411 * c.g - 0.07284986 * c.b, -0.12455048 * c.r + 1.1328999 * c.g - 0.008349422 * c.b, -0.018150764 * c.r - 0.1005789 * c.g + 1.1187297 * c.b);
}

fn cutout_image_texel(t: vec2<i32>, premultiplied: bool, gamut: u32, linear: bool) -> vec4<f32> {
    if (g.flags.x > 0.5) {
        if (!premultiplied && gamut == 0u && !linear && g.pad.x > 0.5) {
            let e = textureLoad(images_plain, t, 0);
            return vec4<f32>(e.rgb * e.a, e.a);
        }
        let c = textureLoad(images, t, 0);
        if (c.a <= 0.0) { return vec4<f32>(0.0); }
        let lin = select(c.rgb, c.rgb / c.a, premultiplied && c.a < 1.0);
        let srgb_lin = select(select(lin, cutout_p3_to_srgb_linear(lin), gamut == 1u), cutout_bt2020_to_srgb_linear(lin), gamut == 2u);
        return vec4<f32>(cutout_srgb_encode(srgb_lin) * c.a, c.a);
    }
    let c = textureLoad(images, t, 0);
    if (premultiplied) { return c; }
    return vec4<f32>(c.rgb * c.a, c.a);
}

fn cutout_image_sample_clamped(uv_pos: vec2<f32>, lo: vec2<i32>, hi: vec2<i32>, plain: bool) -> vec4<f32> {
    let tex_dim = vec2<f32>(textureDimensions(images, 0));
    let lo_f = vec2<f32>(lo);
    let hi_f = vec2<f32>(hi);
    let sample_uv = clamp(lo_f + uv_pos, lo_f + vec2<f32>(0.5), hi_f + vec2<f32>(0.5)) / tex_dim;
    if (plain) { return textureSampleLevel(images_plain, image_sampler, sample_uv, 0.0); }
    return textureSampleLevel(images, image_sampler, sample_uv, 0.0);
}

fn cutout_wrap_texel(k: i32, n: i32, mode: u32) -> i32 {
    if (mode == 3u) {
        var m = k % n;
        if (m < 0) { m = m + n; }
        return m;
    }
    if (mode == 4u) {
        let p = 2 * n;
        var m = k % p;
        if (m < 0) { m = m + p; }
        if (m >= n) { return p - 1 - m; }
        return m;
    }
    return clamp(k, 0, n - 1);
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let count = min(cutout.hole_meta.x, 4u);
    var hole = 1.0;
    if (count > 0u) { hole = hole * cutout_hole_alpha(screen, cutout.holes[0]); }
    if (count > 1u) { hole = hole * cutout_hole_alpha(screen, cutout.holes[1]); }
    if (count > 2u) { hole = hole * cutout_hole_alpha(screen, cutout.holes[2]); }
    if (count > 3u) { hole = hole * cutout_hole_alpha(screen, cutout.holes[3]); }
    if (hole <= 0.0) {
        return vec4<f32>(0.0);
    }
    let clip_a = clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw)
        * clip_alpha_stops(screen, cutout.layer_clip, cutout.layer_fade, g.flags.zw);
    if (clip_a <= 0.0) {
        return vec4<f32>(0.0);
    }
    let half = i.rect.zw * 0.5;
    let center = i.rect.xy + half;
    let kind = i.params.y;
    var col = vec4<f32>(0.0);
    if (kind < 0.5) {
        let slanted = i.uv.z == 0.0 && i.uv.w < 0.0;
        var d: f32;
        if (slanted) {
            d = sd_slanted(screen - center, half, i.radii, i.uv.x);
        } else {
            d = sd_rounded(screen - center, half, i.radii);
        }
        let soft = max(i.params.z, 0.5);
        let bw = i.params.x;
        if (bw > 0.0) {
            let w = i.uv;
            let sides = !slanted && w.z >= 0.0 && any(w != vec4<f32>(0.0));
            var inner_d = d + bw;
            if (sides) {
                let ih = max(half - vec2<f32>(w.y + w.w, w.x + w.z) * 0.5, vec2<f32>(0.0));
                let ic = center + vec2<f32>(w.w - w.y, w.x - w.z) * 0.5;
                let cut = vec4<f32>(max(w.x, w.w), max(w.x, w.y), max(w.z, w.y), max(w.z, w.w));
                inner_d = sd_rounded(screen - ic, ih, sign(i.radii) * max(abs(i.radii) - cut, vec4<f32>(0.0)));
            }
            col = cutout_border_over(i.fill, i.border, d, inner_d, soft, bw, i.params.w, !sides && (slanted || any(i.radii != vec4<f32>(0.0))));
        } else {
            col = i.fill * clamp(0.5 - d / (soft * 2.0), 0.0, 1.0);
        }
    } else {
        let d = sd_rounded(screen - center, half, i.radii);
        let cov = clamp(0.5 - d, 0.0, 1.0);
        if (cov <= 0.0) {
            return vec4<f32>(0.0);
        }
        let flags = u32(max(i.params.z, 0.0) + 0.5);
        let premultiplied = (flags & 1u) != 0u;
        let tinted = (flags & 2u) != 0u;
        let nearest = (flags & 4u) != 0u;
        let display_p3 = (flags & 8u) != 0u;
        let linear = (flags & 16u) != 0u;
        let bt2020 = (flags & 32u) != 0u;
        let gamut = select(select(0u, 1u, display_p3), 2u, bt2020);
        let srgb_blend = g.flags.x > 0.5;
        let hw_bilinear = tinted || (premultiplied && !srgb_blend);
        let wrap = u32(max(i.params.w, 0.0) + 0.5);
        let lo = vec2<i32>(i.uv.xy);
        let hi = max(lo + vec2<i32>(i.uv.zw) - vec2<i32>(1), lo);
        var c: vec4<f32>;
        if (wrap <= 1u || (i.border.z > 0.0 && i.border.w > 0.0)) {
            let dim = hi - lo + vec2<i32>(1);
            var uv_pos: vec2<f32>;
            if (wrap <= 1u) {
                uv_pos = (screen - i.rect.xy) * i.uv.zw / i.rect.zw;
            } else {
                uv_pos = (screen - i.border.xy) * i.uv.zw / i.border.zw;
                if (wrap == 2u) {
                    uv_pos = clamp(uv_pos, vec2<f32>(-1.0), vec2<f32>(dim) + vec2<f32>(1.0));
                } else {
                    let period = vec2<f32>(dim) * select(1.0, 2.0, wrap == 4u);
                    if (abs(uv_pos.x) > 1048576.0) { uv_pos.x = uv_pos.x - period.x * floor(uv_pos.x / period.x); }
                    if (abs(uv_pos.y) > 1048576.0) { uv_pos.y = uv_pos.y - period.y * floor(uv_pos.y / period.y); }
                }
            }
            if (nearest) {
                let b = vec2<i32>(floor(uv_pos));
                let t = lo + vec2<i32>(cutout_wrap_texel(b.x, dim.x, wrap), cutout_wrap_texel(b.y, dim.y, wrap));
                c = cutout_image_texel(t, premultiplied, gamut, linear);
            } else if (wrap < 3u && hw_bilinear) {
                c = cutout_image_sample_clamped(uv_pos, lo, hi, false);
            } else {
                var tapped = false;
                if (wrap < 3u && srgb_blend && !premultiplied && gamut == 0u && !linear && g.pad.x > 0.5) {
                    c = cutout_image_sample_clamped(uv_pos, lo, hi, true);
                    tapped = c.a >= 1.0;
                }
                if (!tapped) {
                    let local = uv_pos - vec2<f32>(0.5);
                    let base = floor(local);
                    let f = local - base;
                    let b = vec2<i32>(base);
                    let tx0 = lo.x + cutout_wrap_texel(b.x, dim.x, wrap);
                    let ty0 = lo.y + cutout_wrap_texel(b.y, dim.y, wrap);
                    let tx1 = lo.x + cutout_wrap_texel(b.x + 1, dim.x, wrap);
                    let ty1 = lo.y + cutout_wrap_texel(b.y + 1, dim.y, wrap);
                    c = mix(mix(cutout_image_texel(vec2<i32>(tx0, ty0), premultiplied, gamut, linear), cutout_image_texel(vec2<i32>(tx1, ty0), premultiplied, gamut, linear), f.x),
                            mix(cutout_image_texel(vec2<i32>(tx0, ty1), premultiplied, gamut, linear), cutout_image_texel(vec2<i32>(tx1, ty1), premultiplied, gamut, linear), f.x), f.y);
                }
            }
        } else {
            c = vec4<f32>(0.0);
        }
        if (gamut != 0u && !tinted && !srgb_blend) {
            c = vec4<f32>(select(cutout_p3_to_srgb_linear(c.rgb), cutout_bt2020_to_srgb_linear(c.rgb), gamut == 2u), c.a);
        }
        if (tinted) {
            col = i.fill * (c.a * cov);
        } else {
            col = c * (i.fill.a * cov);
        }
    }
    let source = col * (clip_a * hole);
    let flat_fill = kind == 0.0 && i.params.x == 0.0 && i.fill.a > 0.0 && i.fill.a < 1.0;
    if (g.flags.y > 0.5 && projection.z == 0.0 && flat_fill) {
        return round(clamp(source, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0) / 255.0;
    }
    return source;
}
"#;
/// Inline cutout leaf shader body (pre-minified on `wasm32`, or `"b3:<64-hex>"` sentinel on lean native).
#[cfg(any(target_arch = "wasm32", all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks"))))]
pub const WGSL: &str = crate::fx_wgsl::CUTOUT;