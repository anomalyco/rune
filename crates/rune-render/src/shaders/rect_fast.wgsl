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

struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;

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
};

@vertex
fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    let grow = 1.0 + i.params.z * 2.0;
    var lo = i.rect.xy - vec2<f32>(grow);
    var hi = lo + (i.rect.zw + vec2<f32>(2.0 * grow));
    if (i.uv.z < 0.0) {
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

    let half = i.rect.zw * 0.5;
    let shrink = select(0.0, 1.0, any(i.radii != vec4<f32>(0.0)));
    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.center_half = vec4<f32>(i.rect.xy + half, half);
    o.radii = min(i.radii, vec4<f32>(min(half.x, half.y)));
    o.fill = i.fill;
    o.border = i.border;
    o.params = vec4<f32>(i.params.x, shrink, max(i.params.z, 0.5) * 2.0, clamp(i.params.w, 1e-6, 1.0));
    o.clip = i.clip;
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
