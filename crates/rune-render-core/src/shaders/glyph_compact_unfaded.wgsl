// Standalone SIMD32-friendly 24 B compact gray-glyph vertex + fragment shader for plain
// rectangular-clip runs (`fade == [0; 4]` on every glyph in the run).
//
// Omits `clip.wgsl` (`clip_alpha_stops`) and `@location(4) fade` so DX12 FXC compiles to a tiny
// fragment shader (~2 KB DXBC, ~30 instructions, 2-3 temp registers -> SIMD32 on Intel HD 630 &
// Iris Xe) while remaining 0-LSB bit-identical to `glyph_compact.wgsl`'s `fade == [0; 4]` fast
// path. Shares the exact same group 0 uber bind layout, group 1 dynamic 4 KiB `CompactStyleBlock`
// uniform, and `24 B` `CompactGlyphInstance` vertex buffer as `glyph_compact.wgsl`.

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
};

@vertex
fn vs_glyph_compact_unfaded(i: In) -> Out {
    let style_idx = i.style_index & 0xFFu;
    let raw_sid = (i.style_index >> 8u) & 0xFFFFu;
    let sid = select(0u, raw_sid, raw_sid < 256u);
    let style = style_block.styles[min(style_idx, 63u)];
    var rect_xy = i.rect.xy;
    var eff_clip = style.clip;
    if (sid != 0u) {
        let sn = spatial.nodes[sid];
        rect_xy = rect_xy + sn.offset;
        let shifted_clip = vec4<f32>(
            select(style.clip.x, style.clip.x + sn.offset.x, abs(style.clip.x) < 1.0e6),
            select(style.clip.y, style.clip.y + sn.offset.y, abs(style.clip.y) < 1.0e6),
            select(style.clip.z, style.clip.z + sn.offset.x, abs(style.clip.z) < 1.0e6),
            select(style.clip.w, style.clip.w + sn.offset.y, abs(style.clip.w) < 1.0e6),
        );
        eff_clip = vec4<f32>(max(shifted_clip.xy, sn.clip.xy), min(shifted_clip.zw, sn.clip.zw));
        if (!(sn.opacity > 0.0)) {
            eff_clip = vec4<f32>(0.0);
        }
    }
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    var lo = rect_xy;
    var hi = lo + i.rect.zw;
    // Match `shader.wgsl`'s `base_vs` axis-aligned clip clamp (±1 px AA apron).
    let clip_finite = all((bitcast<vec4<u32>>(eff_clip) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
    let quad_finite = all((bitcast<vec4<u32>>(vec4<f32>(lo, hi)) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x7F800000u));
    if (clip_finite && quad_finite) {
        if (eff_clip.z <= eff_clip.x || eff_clip.w <= eff_clip.y) {
            hi = lo;
        } else {
            lo = max(lo, eff_clip.xy - vec2<f32>(1.0));
            hi = min(hi, eff_clip.zw + vec2<f32>(1.0));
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
    o.rect_uv = vec4<f32>(rect_xy, vec2<f32>(i.uv_origin));
    o.fill = style.fill;
    o.clip = eff_clip;
    o.gamma = style.gamma_and_pad.x;
    return o;
}

fn compact_hard_clip_alpha(screen: vec2<f32>, clip: vec4<f32>) -> f32 {
    if (clip.z > clip.x && clip.w > clip.y) {
        let hard = vec4<f32>(screen - clip.xy, clip.zw - screen);
        return clamp(hard.x + 0.5, 0.0, 1.0)
            * clamp(hard.y + 0.5, 0.0, 1.0)
            * clamp(hard.z + 0.5, 0.0, 1.0)
            * clamp(hard.w + 0.5, 0.0, 1.0);
    }
    return 0.0;
}

@fragment
fn fs_glyph_compact_unfaded(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let texel = vec2<i32>(i.rect_uv.zw + floor(screen - i.rect_uv.xy));
    let cov = textureLoad(atlas, texel, 0).r;
    var cov_g = cov;
    if (i.gamma != 1.0) {
        cov_g = pow(cov, i.gamma);
    }
    let col = i.fill * cov_g;
    let source = col * compact_hard_clip_alpha(screen, i.clip);
    if (g.flags.y > 0.5 && projection.z == 0.0) {
        return round(clamp(source, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0) / 255.0;
    }
    return source;
}
