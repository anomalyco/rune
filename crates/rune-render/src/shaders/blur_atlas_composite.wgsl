struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(2) var images: texture_2d<f32>;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(0) @binding(4) var image_sampler: sampler;

struct In {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) radii: vec4<f32>,
    @location(2) fill: vec4<f32>,
    @location(3) border: vec4<f32>,
    @location(4) params: vec4<f32>,
    @location(5) uv: vec4<f32>,
    @location(6) clip: vec4<f32>,
    @location(7) fade: vec4<u32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) rect: vec4<f32>,
    @location(1) @interpolate(flat) radii: vec4<f32>,
    @location(2) @interpolate(flat) fill: vec4<f32>,
    @location(3) @interpolate(flat) border: vec4<f32>,
    @location(4) @interpolate(flat) params: vec4<f32>,
    @location(5) @interpolate(flat) uv: vec4<f32>,
    @location(6) @interpolate(flat) clip: vec4<f32>,
    @location(7) @interpolate(flat) fade: vec4<u32>,
};

@vertex
fn vs_blur_atlas_composite(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    let screen = i.rect.xy + corner * i.rect.zw;
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = screen - projection.xy;
    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.rect = i.rect;
    o.radii = i.radii;
    o.fill = i.fill;
    o.border = i.border;
    o.params = i.params;
    o.uv = i.uv;
    o.clip = i.clip;
    o.fade = i.fade;
    return o;
}

fn blur_atlas_hole_alpha(p: vec2<f32>, h: vec4<f32>) -> f32 {
    if (h.w <= 0.0) { return 1.0; }
    return clamp((length(p - h.xy) - (h.z + h.w) * 0.5) / max(h.w - h.z, 1.0) + 0.5, 0.0, 1.0);
}

fn sample_atlas_tile(p: vec2<f32>, lo: vec2<f32>, size: vec2<f32>, inv_dim: vec2<f32>) -> vec4<f32> {
    let local = p - lo;
    let edge = clamp(local + vec2<f32>(0.5), vec2<f32>(0.0), vec2<f32>(1.0))
        * clamp(size + vec2<f32>(0.5) - local, vec2<f32>(0.0), vec2<f32>(1.0));
    let hi_center = max(size - vec2<f32>(0.5), vec2<f32>(0.5));
    let clamped = lo + clamp(local, vec2<f32>(0.5), hi_center);
    return textureSampleLevel(images, image_sampler, clamped * inv_dim, 0.0) * (edge.x * edge.y);
}

fn sample_row3(c: vec2<f32>, lo: vec2<f32>, size: vec2<f32>, inv_dim: vec2<f32>, o1: f32, w0: f32, w1: f32) -> vec4<f32> {
    return sample_atlas_tile(c, lo, size, inv_dim) * w0
        + (sample_atlas_tile(c + vec2<f32>(o1, 0.0), lo, size, inv_dim)
            + sample_atlas_tile(c - vec2<f32>(o1, 0.0), lo, size, inv_dim)) * w1;
}

fn sample_row5(c: vec2<f32>, lo: vec2<f32>, size: vec2<f32>, inv_dim: vec2<f32>, o1: f32, o2: f32, w0: f32, w1: f32, w2: f32) -> vec4<f32> {
    return sample_row3(c, lo, size, inv_dim, o1, w0, w1)
        + (sample_atlas_tile(c + vec2<f32>(o2, 0.0), lo, size, inv_dim)
            + sample_atlas_tile(c - vec2<f32>(o2, 0.0), lo, size, inv_dim)) * w2;
}

@fragment
fn fs_blur_atlas_composite(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let p = screen - i.rect.xy;
    if (any(p < vec2<f32>(0.0)) || any(p >= i.rect.zw)) {
        discard;
    }
    var color: vec4<f32>;
    if (i.params.z > 0.0) {
        let lo = i.uv.xy;
        let size = i.uv.zw;
        let inv_dim = vec2<f32>(1.0) / vec2<f32>(textureDimensions(images));
        let center = lo + p;
        let w0 = i.params.z;
        let o1 = i.border.x;
        let w1 = i.border.y;
        let o2 = i.border.z;
        let w2 = i.border.w;
        if (w2 <= 0.0) {
            color = sample_row3(center, lo, size, inv_dim, o1, w0, w1) * w0
                + (sample_row3(center + vec2<f32>(0.0, o1), lo, size, inv_dim, o1, w0, w1)
                    + sample_row3(center - vec2<f32>(0.0, o1), lo, size, inv_dim, o1, w0, w1)) * w1;
        } else {
            color = sample_row5(center, lo, size, inv_dim, o1, o2, w0, w1, w2) * w0
                + (sample_row5(center + vec2<f32>(0.0, o1), lo, size, inv_dim, o1, o2, w0, w1, w2)
                    + sample_row5(center - vec2<f32>(0.0, o1), lo, size, inv_dim, o1, o2, w0, w1, w2)) * w1
                + (sample_row5(center + vec2<f32>(0.0, o2), lo, size, inv_dim, o1, o2, w0, w1, w2)
                    + sample_row5(center - vec2<f32>(0.0, o2), lo, size, inv_dim, o1, o2, w0, w1, w2)) * w2;
        }
    } else {
        let texel = vec2<i32>(floor(p)) + vec2<i32>(i.uv.xy + vec2<f32>(0.5));
        color = textureLoad(images, texel, 0);
    }
    return color * i.fill.a * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw) * blur_atlas_hole_alpha(screen, i.radii);
}
