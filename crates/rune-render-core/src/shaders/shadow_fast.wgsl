// Dedicated vertex + fragment shader for plain, hard-clipped (`fade == [0; 4]`) analytic Gaussian
// rounded-rect `Kind::Shadow` instances (including banded windows `uv.z < 0`), excluding soft clip
// fades, rounded clip masks (`fade != [0; 4]`), and interior holes (`uv.z > 0`).
// Shares `WindfoilGroup0` (group 0) and `UBER_VERTEX_ATTRS` (128 B `Instance`) with `rect_fast.wgsl`
// and matches `shader.wgsl` (kind 1, Evan Wallace shadow math, premultiplied output) verbatim.

struct Globals { viewport: vec2<f32>, pad: vec2<f32>, flags: vec4<f32> };
@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;

struct In {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) radii: vec4<f32>,
    @location(2) fill: vec4<f32>,
    @location(4) params: vec4<f32>,
    @location(5) uv: vec4<f32>,
    @location(6) clip: vec4<f32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) center_half: vec4<f32>,
    @location(1) @interpolate(flat) radii: vec4<f32>,
    @location(2) @interpolate(flat) fill: vec4<f32>,
    @location(3) @interpolate(flat) clip: vec4<f32>,
    @location(4) @interpolate(flat) sigma: f32,
};

@vertex fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    let grow = i.params.z * 3.0 + 1.0;
    var lo = i.rect.xy - vec2<f32>(grow);
    var hi = lo + (i.rect.zw + vec2<f32>(2.0 * grow));
    if (i.uv.z < 0.0) {
        lo = max(lo, i.rect.xy + i.uv.xy);
        hi = max(min(hi, i.rect.xy + vec2<f32>(-i.uv.z, i.uv.w)), lo);
    }
    let clip_finite = all((bitcast<vec4<u32>>(i.clip) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
    let quad_finite = all((bitcast<vec4<u32>>(vec4<f32>(lo, hi)) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x7F800000u));
    if (clip_finite && quad_finite) {
        if (i.clip.z <= i.clip.x || i.clip.w <= i.clip.y) { hi = lo; } else {
            lo = max(lo, i.clip.xy - vec2<f32>(1.0)); hi = min(hi, i.clip.zw + vec2<f32>(1.0));
            if (hi.x <= lo.x || hi.y <= lo.y) { hi = lo; }
        }
    }
    let screen = select(lo, hi, corner > vec2<f32>(0.5));
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = screen - projection.xy;
    let half = i.rect.zw * 0.5;
    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.center_half = vec4<f32>(i.rect.xy + half, half);
    o.radii = min(abs(select(i.radii, i.radii.xxxx, i.uv.z > 0.0)), vec4<f32>(min(half.x, half.y)));
    o.fill = i.fill; o.clip = i.clip; o.sigma = max(i.params.z, 0.01);
    return o;
}

// Evan Wallace's analytic rounded-box shadow (as in GPUI): exact along x, 4 samples along y.
const SHADOW_INSIDE: f32 = 0.99863125;
fn gaussian(x: f32, sigma: f32) -> f32 { return exp(-(x * x) / (2.0 * sigma * sigma)) / (sqrt(2.0 * 3.14159265) * sigma); }
fn erf2(x: vec2<f32>) -> vec2<f32> {
    let s = sign(x); let a = abs(x);
    var r = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    r = r * r; return s - s / (r * r);
}
fn shadow_x(x: f32, y: f32, sigma: f32, radii: vec4<f32>, half: vec2<f32>) -> f32 {
    let corner = select(radii.xy, radii.wz, y > 0.0);
    let delta = min(vec2<f32>(half.y) - corner - vec2<f32>(abs(y)), vec2<f32>(0.0));
    let curved = vec2<f32>(half.x) - corner + sqrt(max(vec2<f32>(0.0), corner * corner - delta * delta));
    let integral = 0.5 + 0.5 * erf2((x + vec2<f32>(-curved.y, curved.x)) * (sqrt(0.5) / sigma));
    return integral.y - integral.x;
}
fn shadow(p: vec2<f32>, half: vec2<f32>, sigma: f32, radii: vec4<f32>) -> f32 {
    let corner = max(max(radii.x, radii.y), max(radii.z, radii.w));
    let q = abs(p) - half + vec2<f32>(corner);
    let d = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - corner;
    if (d <= -6.0 * sigma) { return SHADOW_INSIDE; }
    let lo = p.y - half.y; let hi = p.y + half.y;
    let start = clamp(-3.0 * sigma, lo, hi); let end = clamp(3.0 * sigma, lo, hi);
    let step = (end - start) / 4.0; var y = start + step * 0.5; var v = 0.0;
    for (var i = 0; i < 4; i = i + 1) {
        v = v + shadow_x(p.x, p.y - y, sigma, radii, half) * gaussian(y, sigma) * step;
        y = y + step;
    }
    return v;
}

@fragment fn fs(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    if (!(i.clip.z > i.clip.x && i.clip.w > i.clip.y)) { return vec4<f32>(0.0); }
    let hard = vec4<f32>(screen - i.clip.xy, i.clip.zw - screen);
    let clip_a = clamp(hard.x + 0.5, 0.0, 1.0) * clamp(hard.y + 0.5, 0.0, 1.0)
        * clamp(hard.z + 0.5, 0.0, 1.0) * clamp(hard.w + 0.5, 0.0, 1.0);
    if (clip_a <= 0.0) { return vec4<f32>(0.0); }
    return (i.fill * shadow(screen - i.center_half.xy, i.center_half.zw, i.sigma, i.radii)) * clip_a;
}
