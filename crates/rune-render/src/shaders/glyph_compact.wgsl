// Specialized 24 B compact gray-glyph vertex + fragment shader (`128 B -> 24 B` per glyph).
//
// Appended after `clip.wgsl` (`uber_wgsl::glyph_compact()`) so scroll-faded and rounded-clip
// glyphs (`fade != [0; 4]`) share the canonical `clip_alpha_stops` maths bit-for-bit while plain
// rectangular clips (`fade == [0; 4]`) fast-path past `clip_alpha_stops` with zero divergence.
//
// Shares the uber pipeline's group 0 bind layout (Globals @ binding 0, glyph atlas @ binding 1,
// projection @ binding 3) so switching between uber/pinned pipelines and the compact gray-glyph
// pipeline inside a frame pass requires zero group-0 rebinds. Deduplicated per-run style entries
// (`fill`, `clip`, `fade`, `gamma_and_pad`) live in a 4 KiB (`64 * 64 B`) dynamic uniform block
// at group 1 binding 0 — strictly under the 16 KiB WebGL2 / GLES 3.0 `MAX_UNIFORM_BLOCK_SIZE`
// floor and using zero vertex-stage storage buffers for full cross-backend parity (DX12, Metal,
// Vulkan, OpenGL/GLES3, WebGPU, and WebGL2).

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

@vertex
fn vs_glyph_compact(i: In) -> Out {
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

fn compact_clip_alpha(screen: vec2<f32>, clip: vec4<f32>, fade: vec4<u32>) -> f32 {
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
fn fs_glyph_compact(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let texel = vec2<i32>(i.rect_uv.zw + floor(screen - i.rect_uv.xy));
    let cov = textureLoad(atlas, texel, 0).r;
    var cov_g = cov;
    if (i.gamma != 1.0) {
        cov_g = pow(cov, i.gamma);
    }
    let col = i.fill * cov_g;
    let source = col * compact_clip_alpha(screen, i.clip, i.fade);
    if (g.flags.y > 0.5 && projection.z == 0.0) {
        return round(clamp(source, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0) / 255.0;
    }
    return source;
}

// Lazy single-source grayscale fallback for packed 3-texel LCD atlas runs when drawn onto a
// non-LCD target (for example after `set_format` or `add_format` without an intervening `prepare`).
@fragment
fn fs_glyph_compact_lcd_gray(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let p = floor(screen - i.rect_uv.xy);
    let t = vec2<i32>(i.rect_uv.zw) + vec2<i32>(i32(p.x) * 3, i32(p.y));
    let c = vec3<f32>(
        textureLoad(atlas, t, 0).r,
        textureLoad(atlas, t + vec2<i32>(1, 0), 0).r,
        textureLoad(atlas, t + vec2<i32>(2, 0), 0).r,
    );
    let cov = (c.x + c.y + c.z) / 3.0;
    var cov_g = cov;
    if (i.gamma != 1.0) {
        cov_g = pow(cov, i.gamma);
    }
    return (i.fill * cov_g) * compact_clip_alpha(screen, i.clip, i.fade);
}
