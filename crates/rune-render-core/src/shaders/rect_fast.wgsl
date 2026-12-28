// Dedicated vertex + fragment shader for plain solid and circular-rounded `Kind::Rect` instances
// (with optional uniform border, optional feather `params.z`, and banded border rings `uv.z < 0`),
// excluding slanted rects, continuous superellipse corners (`radii < 0`), per-side border widths,
// soft clip fades, and rounded clip masks (`fade != 0`).
//
// Shares the uber pipeline layout (group 0) and vertex layout (`UBER_VERTEX_ATTRS`) so switching
// pipelines within a frame pass needs zero bind-group or vertex-buffer changes. Drops `sd_slanted`,
// `sd_continuous` (`atan2`), per-side inner SDF, `clip_alpha_stops` loops, `unpack_f16x2`, and all
// other primitive kinds while matching `shader.wgsl` (including `border_over` and direct-byte
// `flat_fill` rounding) bit-for-bit.
//
// Drawn as a 14-vertex triangle strip (`FAST_SHAPE_VERTICES`): an 8-triangle rim runs the full
// SDF/border/clip program, while a watertight 2-triangle interior core (where coverage is proven
// full) returns `i.fill` directly — or collapses to zero area for hollow border-only boxes.

struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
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
    @location(1) radii: vec4<f32>,
    @location(2) fill: vec4<f32>,
    @location(3) border: vec4<f32>,
    @location(4) params: vec4<f32>,
    @location(5) uv: vec4<f32>,
    @location(6) clip: vec4<f32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    // `center` (`rect.xy + half`) in `.xy` and `half` (`rect.zw * 0.5`) in `.zw`.
    @location(0) @interpolate(flat) center_half: vec4<f32>,
    // Non-negative circular corner radii clamped to `min(half.x, half.y)`.
    @location(1) @interpolate(flat) radii: vec4<f32>,
    @location(2) @interpolate(flat) fill: vec4<f32>,
    @location(3) @interpolate(flat) border: vec4<f32>,
    // `.x` = `bw`, `.y` = `1.0` when `any(i.radii != 0)` before clamping (`border_over` `shrink`),
    // `.z` = `max(params.z, 0.5) * 2.0` (`soft * 2.0`), `.w` = `clamp(params.w, 1e-6, 1.0)`.
    @location(4) @interpolate(flat) params: vec4<f32>,
    @location(5) @interpolate(flat) clip: vec4<f32>,
    // `1.0` on interior core triangles (full coverage, `fill` already rounded when `flat_fill`).
    @location(6) @interpolate(flat) core: f32,
};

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
    let pb = bitcast<u32>(i.params.y);
    let has_sp = (pb & 0xFFF00000u) == 0x4B200000u && (pb & 0x000FFFF0u) != 0u;
    let raw_sid = (pb >> 4u) & 0xFFFFu;
    let sid = select(0u, raw_sid, has_sp && raw_sid < 256u);
    var rect_xy = i.rect.xy;
    var eff_clip = i.clip;
    if (sid != 0u) {
        let sn = spatial.nodes[sid];
        rect_xy = rect_xy + sn.offset;
        let shifted_clip = vec4<f32>(
            select(i.clip.x, i.clip.x + sn.offset.x, abs(i.clip.x) < 1.0e6),
            select(i.clip.y, i.clip.y + sn.offset.y, abs(i.clip.y) < 1.0e6),
            select(i.clip.z, i.clip.z + sn.offset.x, abs(i.clip.z) < 1.0e6),
            select(i.clip.w, i.clip.w + sn.offset.y, abs(i.clip.w) < 1.0e6),
        );
        eff_clip = vec4<f32>(max(shifted_clip.xy, sn.clip.xy), min(shifted_clip.zw, sn.clip.zw));
        if (!(sn.opacity > 0.0)) {
            eff_clip = vec4<f32>(0.0);
        }
    }
    let grow = 1.0 + i.params.z * 2.0;
    var lo = rect_xy - vec2<f32>(grow);
    var hi = lo + (i.rect.zw + vec2<f32>(2.0 * grow));
    if (i.uv.z < 0.0) {
        lo = max(lo, rect_xy + i.uv.xy);
        hi = max(min(hi, rect_xy + vec2<f32>(-i.uv.z, i.uv.w)), lo);
    }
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
    let params_finite = all((bitcast<vec2<u32>>(vec2<f32>(i.params.x, i.params.z)) & vec2<u32>(0x7F800000u)) < vec2<u32>(0x71000000u));
    let radii_ok = all(i.radii >= vec4<f32>(0.0))
        && all((bitcast<vec4<u32>>(i.radii) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
    var core = vec4<f32>(0.0);
    var has_core = false;
    if (quad_finite && clip_finite && params_finite && radii_ok
        && hi.x > lo.x && hi.y > lo.y && i.uv.z >= 0.0
        && all(abs(vec4<f32>(lo, hi)) < vec4<f32>(1.0e5))
        && all(abs(rect_xy) < vec2<f32>(1.0e5))
        && all(i.rect.zw < vec2<f32>(1.0e5))
        && all(abs(projection.xy) < vec2<f32>(1.0e5)))
    {
        let m = max(i.params.x, 0.0) + max(i.params.z, 0.5) + 0.5;
        let e = core_inset(i.rect.zw, i.radii, m);
        core = core_within(vec4<f32>(rect_xy + vec2<f32>(e), rect_xy + i.rect.zw - vec2<f32>(e)), eff_clip, 1.0);
        core = vec4<f32>(max(core.xy, lo), min(core.zw, hi));
        has_core = (core.z - core.x) >= 4.0 && (core.w - core.y) >= 4.0;
    }
    var screen = core_vertex(i.vi, lo, hi, core, has_core);
    let in_core = has_core && i.vi >= 10u;
    if (in_core && all(i.fill == vec4<f32>(0.0))) {
        screen = core.xy;
    }
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = screen - projection.xy;

    let half = i.rect.zw * 0.5;
    let shrink = select(0.0, 1.0, any(i.radii != vec4<f32>(0.0)));
    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.center_half = vec4<f32>(rect_xy + half, half);
    o.radii = min(i.radii, vec4<f32>(min(half.x, half.y)));
    o.fill = i.fill;
    if (in_core && g.flags.y > 0.5 && projection.z == 0.0 && i.params.x == 0.0 && i.fill.a > 0.0 && i.fill.a < 1.0) {
        o.fill = round(clamp(i.fill, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0) / 255.0;
    }
    o.border = i.border;
    o.params = vec4<f32>(i.params.x, shrink, max(i.params.z, 0.5) * 2.0, clamp(i.params.w, 1e-6, 1.0));
    o.clip = eff_clip;
    o.core = select(0.0, 1.0, in_core);
    return o;
}

fn sd_rounded_fast(p: vec2<f32>, half: vec2<f32>, radii: vec4<f32>) -> f32 {
    var r = radii.x;
    if (p.x > 0.0) {
        r = select(radii.y, radii.z, p.y > 0.0);
    } else {
        r = select(radii.x, radii.w, p.y > 0.0);
    }
    let q = abs(p) - half + vec2<f32>(r);
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0))) - r;
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    if (i.core > 0.5) {
        return i.fill;
    }
    let screen = i.pos.xy + projection.xy;
    var clip_a = 0.0;
    if (i.clip.z > i.clip.x && i.clip.w > i.clip.y) {
        let hard = vec4<f32>(screen - i.clip.xy, i.clip.zw - screen);
        clip_a = clamp(hard.x + 0.5, 0.0, 1.0)
            * clamp(hard.y + 0.5, 0.0, 1.0)
            * clamp(hard.z + 0.5, 0.0, 1.0)
            * clamp(hard.w + 0.5, 0.0, 1.0);
    }
    if (clip_a <= 0.0) {
        return vec4<f32>(0.0);
    }
    let d = sd_rounded_fast(screen - i.center_half.xy, i.center_half.zw, i.radii);
    let soft2 = i.params.z;
    let bw = i.params.x;
    var col: vec4<f32>;
    if (bw > 0.0) {
        let cov = clamp(0.5 - d / soft2, 0.0, 1.0);
        let ring = max(cov - clamp(0.5 - (d + bw) / soft2, 0.0, 1.0), 0.0);
        let hide = clamp(i.border.a / i.params.w, 0.0, 1.0);
        let under = clamp(0.5 - (d + select(0.0, bw * 0.5, i.params.y > 0.5 && hide > 0.999)) / soft2, 0.0, 1.0);
        col = i.border * ring + i.fill * (under * (1.0 - hide * ring));
    } else {
        col = i.fill * clamp(0.5 - d / soft2, 0.0, 1.0);
    }
    let source = col * clip_a;
    if (g.flags.y > 0.5 && projection.z == 0.0 && bw == 0.0 && i.fill.a > 0.0 && i.fill.a < 1.0) {
        return round(clamp(source, vec4<f32>(0.0), vec4<f32>(1.0)) * 255.0) / 255.0;
    }
    return source;
}
