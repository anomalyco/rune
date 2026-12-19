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
struct SpatialNode {
    offset: vec2<f32>,
    opacity: f32,
    sp_meta: u32,
    clip: vec4<f32>,
    fade: vec4<u32>,
};

struct SpatialTable {
    nodes: array<SpatialNode, 256>,
};

@group(0) @binding(7) var<uniform> spatial: SpatialTable;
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
    @location(5) @interpolate(flat) spatial_id: u32,
};

@vertex
fn vs_glyph_compact(i: In) -> Out {
    let style_idx = i.style_index & 0xFFu;
    let raw_sid = (i.style_index >> 8u) & 0xFFFFu;
    let sid = select(0u, raw_sid, raw_sid < 256u);
    let style = style_block.styles[min(style_idx, 63u)];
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
    var sp_off = vec2<f32>(0.0);
    if (sid != 0u) {
        let sn = spatial.nodes[sid];
        sp_off = sn.offset;
        if (!(sn.opacity > 0.0)) {
            hi = lo;
        } else if (quad_finite) {
            let sn_clip_finite = all((bitcast<vec4<u32>>(sn.clip) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
            let sp_off_finite = all((bitcast<vec2<u32>>(sp_off) & vec2<u32>(0x7F800000u)) < vec2<u32>(0x71000000u));
            if (sn_clip_finite && sp_off_finite) {
                if (sn.clip.z <= sn.clip.x || sn.clip.w <= sn.clip.y) {
                    hi = lo;
                } else {
                    lo = max(lo, sn.clip.xy - sp_off - vec2<f32>(1.0));
                    hi = min(hi, sn.clip.zw - sp_off + vec2<f32>(1.0));
                    if (hi.x <= lo.x || hi.y <= lo.y) {
                        hi = lo;
                    }
                }
            }
        }
    }
    var screen = select(lo, hi, corner > vec2<f32>(0.5));
    if (sid != 0u) {
        screen = screen + sp_off;
    }
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = screen - projection.xy;

    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.rect_uv = vec4<f32>(i.rect.xy, vec2<f32>(i.uv_origin));
    o.fill = style.fill;
    o.clip = style.clip;
    o.gamma = style.gamma_and_pad.x;
    o.fade = style.fade;
    o.spatial_id = sid;
    return o;
}

fn eval_spatial(sid: u32, screen_win: vec2<f32>) -> vec3<f32> {
    var cur = min(sid, 255u);
    let sn0 = spatial.nodes[cur];
    let sp_off = sn0.offset;
    var spatial_a = sn0.opacity;
    if (!(spatial_a > 0.0)) {
        return vec3<f32>(sp_off, 0.0);
    }
    for (var depth = 0u; depth < 4u; depth = depth + 1u) {
        let sn = spatial.nodes[cur];
        if ((sn.sp_meta & 3u) != 0u || (sn.fade.x | sn.fade.y | sn.fade.z | sn.fade.w) != 0u) {
            spatial_a *= clip_alpha_stops(screen_win, sn.clip, sn.fade, g.flags.zw);
        } else if (sn.clip.z > sn.clip.x && sn.clip.w > sn.clip.y) {
            let hard = vec4<f32>(screen_win - sn.clip.xy, sn.clip.zw - screen_win);
            spatial_a *= clamp(hard.x + 0.5, 0.0, 1.0)
                * clamp(hard.y + 0.5, 0.0, 1.0)
                * clamp(hard.z + 0.5, 0.0, 1.0)
                * clamp(hard.w + 0.5, 0.0, 1.0);
        } else {
            return vec3<f32>(sp_off, 0.0);
        }
        if (!(spatial_a > 0.0)) {
            return vec3<f32>(sp_off, 0.0);
        }
        let parent = (sn.sp_meta >> 8u) & 0xFFu;
        if (parent == 0u) {
            break;
        }
        cur = parent;
    }
    return vec3<f32>(sp_off, spatial_a);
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
    let screen_win = i.pos.xy + projection.xy;
    var screen = screen_win;
    var spatial_a = 1.0;
    if (i.spatial_id != 0u) {
        let sp = eval_spatial(i.spatial_id, screen_win);
        spatial_a = sp.z;
        if (!(spatial_a > 0.0)) {
            return vec4<f32>(0.0);
        }
        screen = screen_win - sp.xy;
    }
    let texel = vec2<i32>(i.rect_uv.zw + floor(screen - i.rect_uv.xy));
    let cov = textureLoad(atlas, texel, 0).r;
    var cov_g = cov;
    if (i.gamma != 1.0) {
        cov_g = pow(cov, i.gamma);
    }
    let col = i.fill * cov_g;
    let source = col * compact_clip_alpha(screen, i.clip, i.fade) * spatial_a;
    if (g.flags.y > 0.5 && projection.z == 0.0) {
        return round(clamp(source, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0) / 255.0;
    }
    return source;
}

// Lazy single-source grayscale fallback for packed 3-texel LCD atlas runs when drawn onto a
// non-LCD target (for example after `set_format` or `add_format` without an intervening `prepare`).
@fragment
fn fs_glyph_compact_lcd_gray(i: Out) -> @location(0) vec4<f32> {
    let screen_win = i.pos.xy + projection.xy;
    var screen = screen_win;
    var spatial_a = 1.0;
    if (i.spatial_id != 0u) {
        let sp = eval_spatial(i.spatial_id, screen_win);
        spatial_a = sp.z;
        if (!(spatial_a > 0.0)) {
            return vec4<f32>(0.0);
        }
        screen = screen_win - sp.xy;
    }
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
    return (i.fill * cov_g) * compact_clip_alpha(screen, i.clip, i.fade) * spatial_a;
}
