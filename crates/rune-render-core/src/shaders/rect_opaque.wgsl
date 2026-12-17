// Ultra-tiny vertex + fragment shader for integer-aligned, fully opaque (`fill.a == 1.0`),
// unrounded (`radii == 0`), borderless (`border == 0`, `params.x == 0`), non-feathered
// (`params.z == 0`), plain (`uv == 0`), hard-clipped (`fade == 0`) `Kind::Rect` instances drawn
// with `blend: None` (write-only 4 B/px instead of 8 B/px RMW).
//
// Shares the uber pipeline layout (group 0) and vertex layout (`UBER_VERTEX_ATTRS`) so switching
// pipelines within a frame pass needs zero bind-group or vertex-buffer changes. Emits the exact
// integer intersection `rect ∩ clip` with zero ±1 px AA apron so every rasterized fragment has
// coverage 1.0 and clip alpha 1.0, matching `shader.wgsl`'s output (`i.fill`) bit-for-bit.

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
    @location(2) fill: vec4<f32>,
    @location(6) clip: vec4<f32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) fill: vec4<f32>,
};

@vertex
fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    var lo = max(i.rect.xy, i.clip.xy) - projection.xy;
    var hi = min(i.rect.xy + i.rect.zw, i.clip.zw) - projection.xy;
    lo = max(lo, vec2<f32>(0.0));
    hi = min(hi, ceil(size_px));
    if (i.clip.z <= i.clip.x || i.clip.w <= i.clip.y || hi.x <= lo.x || hi.y <= lo.y || size_px.x <= 0.0 || size_px.y <= 0.0) {
        hi = lo;
    }
    let local = select(lo, hi, corner > vec2<f32>(0.5));
    let safe_size = max(size_px, vec2<f32>(1.0));
    var o: Out;
    o.pos = vec4<f32>(local.x / safe_size.x * 2.0 - 1.0, 1.0 - local.y / safe_size.y * 2.0, 0.0, 1.0);
    o.fill = i.fill;
    return o;
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    return i.fill;
}
