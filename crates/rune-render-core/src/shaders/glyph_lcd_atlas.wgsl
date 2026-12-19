// Specialized outline-free dual-source LCD atlas glyph shader for the wide `128 B` stream.
//
// Assembled by `uber_wgsl::glyph_lcd_atlas()` with `enable dual_source_blending;` and `clip.wgsl`
// prepended ahead of this body. Shares the uber pipeline's group 0 bind layout and `128 B`
// `Instance` vertex layout (`UBER_VERTEX_ATTRS`), so switching between uber/pinned pipelines and
// this LCD atlas pipeline inside a frame pass needs zero bind-group or vertex-buffer changes.
// Drops `outline.wgsl` curve loops and all non-glyph primitive kinds for short ClearType runs,
// retained-pose scrolls, and compact-build fallback frames.

struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var atlas: texture_2d<f32>;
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

@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(0) @binding(7) var<uniform> spatial: SpatialTable;

struct In {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(2) fill: vec4<f32>,
    @location(4) params: vec4<f32>,
    @location(5) uv: vec4<f32>,
    @location(6) clip: vec4<f32>,
    @location(7) fade: vec4<u32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    // `rect.xy` in `.xy` and atlas texel origin `uv.xy` in `.zw`.
    @location(0) @interpolate(flat) rect_uv: vec4<f32>,
    @location(1) @interpolate(flat) fill: vec4<f32>,
    @location(2) @interpolate(flat) clip: vec4<f32>,
    @location(3) @interpolate(flat) gamma: f32,
    @location(4) @interpolate(flat) fade: vec4<u32>,
    @location(5) @interpolate(flat) spatial_id: u32,
};

struct DualOut {
    @location(0) @blend_src(0) color: vec4<f32>,
    @location(0) @blend_src(1) blend: vec4<f32>,
};

@vertex
fn vs_glyph_lcd_atlas(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    var lo = i.rect.xy;
    var hi = lo + i.rect.zw;
    // Match `shader.wgsl`'s `base_vs` axis-aligned clip clamp (±1 px AA apron, `grow = 0.0`).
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
    let pb = bitcast<u32>(i.params.y);
    let has_sp = (pb & 0xFFF00000u) == 0x4B200000u && (pb & 0x000FFFF0u) != 0u;
    let raw_sid = (pb >> 4u) & 0xFFFFu;
    let sid = select(0u, raw_sid, has_sp && raw_sid < 256u);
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
    o.rect_uv = vec4<f32>(i.rect.xy, i.uv.xy);
    o.fill = i.fill;
    o.clip = i.clip;
    o.gamma = i.params.w;
    o.fade = i.fade;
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

fn lcd_atlas_clip_alpha(screen: vec2<f32>, clip: vec4<f32>, fade: vec4<u32>) -> f32 {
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
fn fs_glyph_lcd_atlas(i: Out) -> DualOut {
    let screen_win = i.pos.xy + projection.xy;
    var screen = screen_win;
    var spatial_a = 1.0;
    if (i.spatial_id != 0u) {
        let sp = eval_spatial(i.spatial_id, screen_win);
        spatial_a = sp.z;
        if (!(spatial_a > 0.0)) {
            return DualOut(vec4<f32>(0.0), vec4<f32>(0.0));
        }
        screen = screen_win - sp.xy;
    }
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
    let c = col * lcd_atlas_clip_alpha(screen, i.clip, i.fade) * spatial_a;
    let k = cov_g / mean;
    return DualOut(vec4<f32>(c.rgb * k, c.a), vec4<f32>(c.a * k, c.a));
}
