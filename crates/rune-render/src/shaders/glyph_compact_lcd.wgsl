// Specialized 24 B compact subpixel LCD atlas glyph shader (`128 B -> 24 B` per glyph).
//
// Assembled by `uber_wgsl::glyph_compact_lcd()` with `enable dual_source_blending;` and `clip.wgsl`
// prepended ahead of this body. Shares the exact same group 0 bind layout, group 1 dynamic 4 KiB
// `CompactStyleBlock` uniform, and `24 B` `CompactGlyphInstance` vertex buffer as
// `glyph_compact.wgsl`, emitting dual-source `SRC1_COLOR` channel coverage for ClearType /
// Windfoil `lcd_mask` atlas runs with zero `outline.wgsl` curve loops and zero non-glyph kinds.

struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

struct CompactGlyphStyle {
    fill: vec4<f32>,
    clip: vec4<f32>,
    fade: vec4<u32>,
    gamma_and_pad: vec4<f32>,
};

struct CompactStyleBlock {
    styles: array<CompactGlyphStyle, 64>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(1) @binding(0) var<uniform> style_block: CompactStyleBlock;

struct In {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) uv_origin: vec2<u32>,
    @location(2) style_index: u32,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    // `rect.xy` in `.xy` and exact integer atlas texel origin `uv_origin` in `.zw`.
    @location(0) @interpolate(flat) rect_uv: vec4<f32>,
    @location(1) @interpolate(flat) fill: vec4<f32>,
    @location(2) @interpolate(flat) clip: vec4<f32>,
    @location(3) @interpolate(flat) gamma: f32,
    @location(4) @interpolate(flat) fade: vec4<u32>,
};

struct DualOut {
    @location(0) @blend_src(0) color: vec4<f32>,
    @location(0) @blend_src(1) blend: vec4<f32>,
};

@vertex
fn vs_glyph_compact_lcd(i: In) -> Out {
    let style = style_block.styles[min(i.style_index, 63u)];
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    var lo = i.rect.xy;
    var hi = lo + i.rect.zw;
    // Match `shader.wgsl`'s `base_vs` axis-aligned clip clamp (±1 px AA apron).
    let clip_finite = all((bitcast<vec4<u32>>(style.clip) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
    let quad_finite = all((bitcast<vec4<u32>>(vec4<f32>(lo, hi)) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x7F800000u));
    if (clip_finite && quad_finite) {
        if (style.clip.z <= style.clip.x || style.clip.w <= style.clip.y) {
            hi = lo;
        } else {
            lo = max(lo, style.clip.xy - vec2<f32>(1.0));
            hi = min(hi, style.clip.zw + vec2<f32>(1.0));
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
    o.rect_uv = vec4<f32>(i.rect.xy, vec2<f32>(i.uv_origin));
    o.fill = style.fill;
    o.clip = style.clip;
    o.gamma = style.gamma_and_pad.x;
    o.fade = style.fade;
    return o;
}

fn compact_lcd_clip_alpha(screen: vec2<f32>, clip: vec4<f32>, fade: vec4<u32>) -> f32 {
    if ((fade.x | fade.y | fade.z | fade.w) == 0u) {
        if (clip.z > clip.x && clip.w > clip.y) {
            let hard = vec4<f32>(screen - clip.xy, clip.zw - screen);
            return clamp(hard.x + 0.5, 0.0, 1.0)
                * clamp(hard.y + 0.5, 0.0, 1.0)
                * clamp(hard.z + 0.5, 0.0, 1.0)
                * clamp(hard.w + 0.5, 0.0, 1.0);
        }
        return 0.0;
    }
    return clip_alpha_stops(screen, clip, fade, g.flags.zw);
}

@fragment
fn fs_glyph_compact_lcd(i: Out) -> DualOut {
    let screen = i.pos.xy + projection.xy;
    let p = floor(screen - i.rect_uv.xy);
    let t = vec2<i32>(i.rect_uv.zw) + vec2<i32>(i32(p.x) * 3, i32(p.y));
    let cov = vec3<f32>(
        textureLoad(atlas, t, 0).r,
        textureLoad(atlas, t + vec2<i32>(1, 0), 0).r,
        textureLoad(atlas, t + vec2<i32>(2, 0), 0).r,
    );
    let raw_mean = (cov.x + cov.y + cov.z) / 3.0;
    var mean = raw_mean;
    if (i.gamma != 1.0) {
        mean = pow(raw_mean, i.gamma);
    }
    if (mean < 1.0e-5) {
        return DualOut(vec4<f32>(0.0), vec4<f32>(0.0));
    }
    var cov_g = cov;
    if (i.gamma != 1.0) {
        cov_g = pow(cov, vec3<f32>(i.gamma));
    }
    // Match `shader.wgsl` + `variant.rs` `DUAL_ENTRY` operation-for-operation so f32 rounding
    // stays 0-LSB bit-identical to the monolithic dual-source uber shader.
    let col = i.fill * mean;
    let c = col * compact_lcd_clip_alpha(screen, i.clip, i.fade);
    let k = cov_g / mean;
    return DualOut(vec4<f32>(c.rgb * k, c.a), vec4<f32>(c.a * k, c.a));
}
