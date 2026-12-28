// Specialized vertex + fragment shader for clamped, premultiplied, linear-filtered sRGB
// `Kind::Image` instances with non-negative (circular or square) corners, no soft clip fade
// (`fade.xyz == 0`), and absent or non-negative circular clip radii (`fade.w`).
//
// Shares the uber pipeline layout (group 0) and vertex layout (`UBER_VERTEX_ATTRS`) so switching
// pipelines within a frame pass needs zero bind-group or vertex-buffer changes. Drops all other
// primitive kinds, `outline.wgsl`, continuous corners (`atan2`), wrap modulo (`%`), 4-tap
// straight-alpha `textureLoad`, Display P3 matrix conversion, and scroll-fade decoding to keep
// fragment VGPR count minimal and wave occupancy high on mobile TBDR GPUs (e.g. Adreno).
//
// Drawn as a 14-vertex triangle strip (`FAST_SHAPE_VERTICES`): an 8-triangle rim runs the full
// SDF/clip/spatial program, while a watertight 2-triangle interior core (where coverage is proven
// full) skips spatial-node loads, rounded-corner SDFs, and clip checks for single-tap images
// (opaque sRGB via `images_plain` and linear-blend via `images`) while keeping `shader.wgsl`'s
// exact `i.pos.xy`-derived UV arithmetic (0 LSB).

struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(2) var images: texture_2d<f32>;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(0) @binding(4) var image_sampler: sampler;
// Plain `Rgba8Unorm` alias of the image atlas (sRGB-encoded bytes; active when `g.pad.x > 0.5`).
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

@group(0) @binding(6) var images_plain: texture_2d<f32>;
@group(0) @binding(7) var<uniform> spatial: SpatialTable;

struct In {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) radii: vec4<f32>,
    @location(2) fill: vec4<f32>,
    @location(4) params: vec4<f32>,
    @location(5) uv: vec4<f32>,
    @location(6) clip: vec4<f32>,
    @location(7) fade: vec4<u32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    // `rect.xy` (origin) in `.xy` and `half.xy` (`rect.zw * 0.5`) in `.zw`.
    @location(0) @interpolate(flat) rect_half: vec4<f32>,
    // Corner radii already clamped to `min(half.x, half.y)`.
    @location(1) @interpolate(flat) radii: vec4<f32>,
    // Clamped texel-centre bounds `[lo.x + 0.5, lo.y + 0.5, hi.x + 0.5, hi.y + 0.5]`.
    @location(2) @interpolate(flat) uv_bounds: vec4<f32>,
    // Texel origin `lo_f` in `.xy` and source span `i.uv.zw` in `.zw`.
    @location(3) @interpolate(flat) uv_xform: vec4<f32>,
    @location(4) @interpolate(flat) clip: vec4<f32>,
    // Unpacked non-negative clip corner radii clamped to clip half-size (valid when `img_meta.y > 0.5`).
    @location(5) @interpolate(flat) clip_radii: vec4<f32>,
    // `.x` = `fill.a` (opacity), `.y` = `1.0` when `fade.w != 0u` (rounded clip active),
    // `.z` = `1.0` when `IMAGE_FLAG_OPAQUE` (bit 128) is set on `params.z`.
    @location(6) @interpolate(flat) img_meta: vec3<f32>,
    @location(7) @interpolate(flat) spatial_id: u32,
    // `.x` = `0.0` rim, `1.0` core (`images_plain`), `2.0` core (`images`); `.y` = `spatial_a`;
    // `.zw` = `sp_off`.
    @location(8) @interpolate(flat) core: vec4<f32>,
};

fn unpack_clip_radii_pos(w: u32) -> vec4<f32> {
    if (w == 0u) { return vec4<f32>(0.0); }
    if ((w & 0x60000000u) != 0x60000000u) {
        return vec4<f32>(bitcast<f32>(w));
    }
    let step = select(0.5, 2.0, (w & 0x10000000u) != 0u);
    return vec4<f32>(
        f32(w & 0x7fu),
        f32((w >> 7u) & 0x7fu),
        f32((w >> 14u) & 0x7fu),
        f32((w >> 21u) & 0x7fu),
    ) * step;
}

// Inset from a box's sides (`size`, non-negative corner radii `r`) so every pixel inside has
// signed distance `<= -m`. `1 - 1/sqrt(2)` is rounded up to `0.293` to stay conservative in f32.
fn core_inset(size: vec2<f32>, r: vec4<f32>, m: f32) -> f32 {
    let rc = min(max(max(r.x, r.y), max(r.z, r.w)), min(size.x, size.y) * 0.5);
    return m + max(rc - m, 0.0) * 0.293;
}

// Intersects `core` (`x0, y0, x1, y1`) with `clip` inset by `m` on every side.
fn core_within(core: vec4<f32>, clip: vec4<f32>, m: f32) -> vec4<f32> {
    let c = clamp(clip, vec4<f32>(-1.0e6), vec4<f32>(1.0e6));
    return vec4<f32>(max(core.xy, c.xy + vec2<f32>(m)), min(core.zw, c.zw - vec2<f32>(m)));
}

// 14-vertex triangle strip covering `lo..hi` as an 8-triangle rim (`vi` 0..9), 2 degenerate bridge
// triangles (`(8,9,10)` and `(9,10,11)`), and a 2-triangle core (`vi` 10..13) sharing exact inner
// corner vertices so rim and core are watertight regardless of provoking-vertex convention.
// When `has_core` is false, `vi` 0..3 emit the plain quad and `vi` 4..13 collapse to `hi`.
fn core_vertex(vi: u32, lo: vec2<f32>, hi: vec2<f32>, core: vec4<f32>, has_core: bool) -> vec2<f32> {
    if (!has_core) {
        let k = min(vi, 3u);
        return vec2<f32>(select(lo.x, hi.x, (k & 1u) != 0u), select(lo.y, hi.y, k > 1u));
    }
    if (vi >= 10u) {
        let k = vi - 10u;
        return vec2<f32>(select(core.x, core.z, (k & 1u) != 0u), select(core.y, core.w, k > 1u));
    }
    let k = (vi >> 1u) & 3u;
    let right = k == 1u || k == 2u;
    let low = k >= 2u;
    if ((vi & 1u) != 0u) {
        return vec2<f32>(select(core.x, core.z, right), select(core.y, core.w, low));
    }
    return vec2<f32>(select(lo.x, hi.x, right), select(lo.y, hi.y, low));
}

@vertex
fn vs(i: In) -> Out {
    var lo = i.rect.xy - vec2<f32>(1.0);
    var hi = lo + (i.rect.zw + vec2<f32>(2.0));
    // Clip the axis-aligned quad against `i.clip` (±1 px AA apron); `fs` derives UVs from `i.pos.xy`.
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
    var sp_a = 1.0;
    var sp_clip = vec4<f32>(-1.0e6, -1.0e6, 1.0e6, 1.0e6);
    var sp_core_ok = true;
    if (sid != 0u) {
        let sn = spatial.nodes[sid];
        sp_off = sn.offset;
        sp_a = sn.opacity;
        sp_clip = sn.clip;
        sp_core_ok = false;
        if (!(sn.opacity > 0.0)) {
            hi = lo;
        } else if (quad_finite) {
            let sn_clip_finite = all((bitcast<vec4<u32>>(sn.clip) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
            let sp_off_finite = all((bitcast<vec2<u32>>(sp_off) & vec2<u32>(0x7F800000u)) < vec2<u32>(0x71000000u));
            if (sn_clip_finite && sp_off_finite) {
                sp_core_ok = all(abs(sp_off) < vec2<f32>(1.0e5));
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

    var clip_r = vec4<f32>(0.0);
    var has_clip_r = 0.0;
    if (i.fade.w != 0u) {
        let ch = max((i.clip.zw - i.clip.xy) * 0.5, vec2<f32>(0.0));
        clip_r = min(unpack_clip_radii_pos(i.fade.w), vec4<f32>(min(ch.x, ch.y)));
        has_clip_r = 1.0;
    }

    let is_opaque = select(0.0, 1.0, (u32(max(i.params.z, 0.0) + 0.5) & 128u) != 0u);
    var core_mode = 0.0;
    if (g.flags.x > 0.5) {
        if (is_opaque > 0.5 && g.pad.x > 0.5) {
            core_mode = 1.0;
        }
    } else {
        core_mode = 2.0;
    }
    let radii_ok = all(i.radii >= vec4<f32>(0.0))
        && all((bitcast<vec4<u32>>(i.radii) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
    let clip_r_ok = all(clip_r >= vec4<f32>(0.0))
        && all((bitcast<vec4<u32>>(clip_r) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
    var core = vec4<f32>(0.0);
    var has_core = false;
    if (core_mode > 0.0 && quad_finite && clip_finite && sp_core_ok && radii_ok && clip_r_ok
        && hi.x > lo.x && hi.y > lo.y
        && all(abs(vec4<f32>(lo, hi)) < vec4<f32>(1.0e5))
        && all(abs(i.rect.xy) < vec2<f32>(1.0e5))
        && all(i.rect.zw < vec2<f32>(1.0e5))
        && all(abs(projection.xy) < vec2<f32>(1.0e5)))
    {
        let e = core_inset(i.rect.zw, i.radii, 1.0);
        core = vec4<f32>(i.rect.xy + vec2<f32>(e), i.rect.xy + i.rect.zw - vec2<f32>(e));
        let clip_e = select(1.0, core_inset(max(i.clip.zw - i.clip.xy, vec2<f32>(0.0)), clip_r, 1.0), has_clip_r > 0.5);
        core = core_within(core, i.clip, clip_e);
        if (sid != 0u) {
            core = core_within(core, sp_clip - sp_off.xyxy, 1.0);
        }
        core = vec4<f32>(max(core.xy, lo), min(core.zw, hi));
        has_core = (core.z - core.x) >= 4.0 && (core.w - core.y) >= 4.0;
    }

    var screen = core_vertex(i.vi, lo, hi, core, has_core);
    if (sid != 0u) {
        screen = screen + sp_off;
    }
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = screen - projection.xy;

    let half = i.rect.zw * 0.5;
    let lo_i = vec2<i32>(i.uv.xy);
    let hi_i = max(lo_i + vec2<i32>(i.uv.zw) - vec2<i32>(1), lo_i);
    let lo_f = vec2<f32>(lo_i);
    let hi_f = vec2<f32>(hi_i);

    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.rect_half = vec4<f32>(i.rect.xy, half);
    o.radii = min(i.radii, vec4<f32>(min(half.x, half.y)));
    o.uv_bounds = vec4<f32>(lo_f + vec2<f32>(0.5), hi_f + vec2<f32>(0.5));
    o.uv_xform = vec4<f32>(lo_f, i.uv.zw);
    o.clip = i.clip;
    o.clip_radii = clip_r;
    o.img_meta = vec3<f32>(i.fill.a, has_clip_r, is_opaque);
    o.spatial_id = sid;
    o.core = vec4<f32>(select(0.0, core_mode, has_core && i.vi >= 10u), sp_a, sp_off);
    return o;
}

fn sd_rounded_clamped(p: vec2<f32>, half: vec2<f32>, radii: vec4<f32>) -> f32 {
    var r = radii.x;
    if (p.x > 0.0) {
        r = select(radii.y, radii.z, p.y > 0.0);
    } else {
        r = select(radii.x, radii.w, p.y > 0.0);
    }
    let q = abs(p) - half + vec2<f32>(r);
    if (q.x <= 0.0 && q.y <= 0.0) {
        return max(q.x, q.y) - r;
    }
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0))) - r;
}

fn srgb_encode(x: vec3<f32>) -> vec3<f32> {
    let v = clamp(x, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(1.055 * pow(v, vec3<f32>(1.0 / 2.4)) - 0.055, v * 12.92, v <= vec3<f32>(0.0031308));
}

fn image_texel_srgb(t: vec2<i32>) -> vec4<f32> {
    if (g.pad.x > 0.5) {
        let e = textureLoad(images_plain, t, 0);
        if (e.a <= 0.0) {
            return vec4<f32>(0.0);
        }
        if (e.a >= 1.0) {
            return e;
        }
    }
    let c = textureLoad(images, t, 0);
    if (c.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    let lin = select(c.rgb / c.a, c.rgb, c.a >= 1.0);
    return vec4<f32>(srgb_encode(lin) * c.a, c.a);
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    if (i.core.x > 0.5) {
        let screen = (i.pos.xy + projection.xy) - i.core.zw;
        let uv_pos = (screen - i.rect_half.xy) * i.uv_xform.zw / (i.rect_half.zw * 2.0);
        let tex_dim = vec2<f32>(textureDimensions(images, 0));
        let sample_uv = clamp(i.uv_xform.xy + uv_pos, i.uv_bounds.xy, i.uv_bounds.zw) / tex_dim;
        var col: vec4<f32>;
        if (i.core.x > 1.5) {
            col = textureSampleLevel(images, image_sampler, sample_uv, 0.0);
        } else {
            col = textureSampleLevel(images_plain, image_sampler, sample_uv, 0.0);
        }
        return (col * i.img_meta.x) * i.core.y;
    }
    let screen_win = i.pos.xy + projection.xy;
    var screen = screen_win;
    var spatial_a = 1.0;
    if (i.spatial_id != 0u) {
        let sn = spatial.nodes[min(i.spatial_id, 255u)];
        spatial_a = sn.opacity;
        if (!(spatial_a > 0.0) || !(sn.clip.z > sn.clip.x && sn.clip.w > sn.clip.y)) {
            return vec4<f32>(0.0);
        }
        let sh = vec4<f32>(screen_win - sn.clip.xy, sn.clip.zw - screen_win);
        spatial_a *= clamp(sh.x + 0.5, 0.0, 1.0)
            * clamp(sh.y + 0.5, 0.0, 1.0)
            * clamp(sh.z + 0.5, 0.0, 1.0)
            * clamp(sh.w + 0.5, 0.0, 1.0);
        if (!(spatial_a > 0.0)) {
            return vec4<f32>(0.0);
        }
        screen = screen_win - sn.offset;
    }
    let d = sd_rounded_clamped(screen - (i.rect_half.xy + i.rect_half.zw), i.rect_half.zw, i.radii);
    let cov = clamp(0.5 - d, 0.0, 1.0);
    if (cov <= 0.0 || !(i.clip.z > i.clip.x && i.clip.w > i.clip.y)) {
        return vec4<f32>(0.0);
    }
    let hard = clamp(vec4<f32>(screen - i.clip.xy, i.clip.zw - screen) + vec4<f32>(0.5), vec4<f32>(0.0), vec4<f32>(1.0));
    var alpha = (hard.x * hard.y) * (hard.z * hard.w);
    if (i.img_meta.y > 0.5) {
        let ch = (i.clip.zw - i.clip.xy) * 0.5;
        alpha *= clamp(0.5 - sd_rounded_clamped(screen - i.clip.xy - ch, ch, i.clip_radii), 0.0, 1.0);
    }
    if (alpha <= 0.0) {
        return vec4<f32>(0.0);
    }
    // Match `shader.wgsl`'s `(screen - rect.xy) * uv.zw / rect.zw` operation order bit-for-bit.
    let uv_pos = (screen - i.rect_half.xy) * i.uv_xform.zw / (i.rect_half.zw * 2.0);
    var col: vec4<f32>;
    if (g.flags.x > 0.5) {
        if (i.img_meta.z > 0.5 && g.pad.x > 0.5) {
            // Verified opaque premultiplied sRGB image: 1 hardware bilinear tap via `images_plain`.
            let tex_dim = vec2<f32>(textureDimensions(images, 0));
            let sample_uv = clamp(i.uv_xform.xy + uv_pos, i.uv_bounds.xy, i.uv_bounds.zw) / tex_dim;
            col = textureSampleLevel(images_plain, image_sampler, sample_uv, 0.0);
        } else {
            // Translucent premultiplied sRGB (or backend without plain alias): 4-tap premul sRGB.
            let lo = vec2<i32>(i.uv_xform.xy);
            let hi = vec2<i32>(i.uv_bounds.zw - vec2<f32>(0.5));
            let local = uv_pos - vec2<f32>(0.5);
            let base = floor(local);
            let f = local - base;
            let t0 = clamp(lo + vec2<i32>(base), lo, hi);
            let t1 = clamp(lo + vec2<i32>(base) + vec2<i32>(1, 1), lo, hi);
            col = mix(
                mix(image_texel_srgb(t0), image_texel_srgb(vec2<i32>(t1.x, t0.y)), f.x),
                mix(image_texel_srgb(vec2<i32>(t0.x, t1.y)), image_texel_srgb(t1), f.x),
                f.y,
            );
        }
    } else {
        let tex_dim = vec2<f32>(textureDimensions(images, 0));
        let sample_uv = clamp(i.uv_xform.xy + uv_pos, i.uv_bounds.xy, i.uv_bounds.zw) / tex_dim;
        col = textureSampleLevel(images, image_sampler, sample_uv, 0.0);
    }
    return ((col * (i.img_meta.x * cov)) * alpha) * spatial_a;
}
