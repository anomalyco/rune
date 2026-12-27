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
    var lo = i.rect.xy;
    var hi = lo + i.rect.zw;
    // Clip the axis-aligned quad against `i.clip` (±1 px AA apron, `grow = 0.0`); `fs` derives coords from `i.pos.xy`.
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

fn load_atlas_clamped(coord: vec2<i32>, src_origin: vec2<i32>, src_size: vec2<i32>) -> vec4<f32> {
    if (any(coord < vec2<i32>(0)) || any(coord >= src_size)) {
        return vec4<f32>(0.0);
    }
    return clamp(textureLoad(images, src_origin + coord, 0), vec4<f32>(0.0), vec4<f32>(1.0));
}

fn sample_atlas_tile(p: vec2<f32>, lo: vec2<f32>, size: vec2<f32>, inv_dim: vec2<f32>, additive: bool) -> vec4<f32> {
    let local = p - lo;
    if (additive) {
        let src_origin = vec2<i32>(lo + vec2<f32>(0.5));
        let src_size = vec2<i32>(size + vec2<f32>(0.5));
        let q = local - vec2<f32>(0.5);
        let base = vec2<i32>(floor(q));
        let frac = q - vec2<f32>(base);
        let a = load_atlas_clamped(base, src_origin, src_size);
        let b = load_atlas_clamped(base + vec2<i32>(1, 0), src_origin, src_size);
        let c = load_atlas_clamped(base + vec2<i32>(0, 1), src_origin, src_size);
        let d = load_atlas_clamped(base + vec2<i32>(1, 1), src_origin, src_size);
        return mix(mix(a, b, frac.x), mix(c, d, frac.x), frac.y);
    }
    let edge = clamp(local + vec2<f32>(0.5), vec2<f32>(0.0), vec2<f32>(1.0))
        * clamp(size + vec2<f32>(0.5) - local, vec2<f32>(0.0), vec2<f32>(1.0));
    let hi_center = max(size - vec2<f32>(0.5), vec2<f32>(0.5));
    let clamped = lo + clamp(local, vec2<f32>(0.5), hi_center);
    return textureSampleLevel(images, image_sampler, clamped * inv_dim, 0.0) * (edge.x * edge.y);
}

fn sample_row3(c: vec2<f32>, lo: vec2<f32>, size: vec2<f32>, inv_dim: vec2<f32>, o1: f32, w0: f32, w1: f32, additive: bool) -> vec4<f32> {
    return sample_atlas_tile(c, lo, size, inv_dim, additive) * w0
        + (sample_atlas_tile(c + vec2<f32>(o1, 0.0), lo, size, inv_dim, additive)
            + sample_atlas_tile(c - vec2<f32>(o1, 0.0), lo, size, inv_dim, additive)) * w1;
}

fn sample_row5(c: vec2<f32>, lo: vec2<f32>, size: vec2<f32>, inv_dim: vec2<f32>, o1: f32, o2: f32, w0: f32, w1: f32, w2: f32, additive: bool) -> vec4<f32> {
    return sample_row3(c, lo, size, inv_dim, o1, w0, w1, additive)
        + (sample_atlas_tile(c + vec2<f32>(o2, 0.0), lo, size, inv_dim, additive)
            + sample_atlas_tile(c - vec2<f32>(o2, 0.0), lo, size, inv_dim, additive)) * w2;
}

@fragment
fn fs_blur_atlas_composite(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let p = screen - i.rect.xy;
    if (any(p < vec2<f32>(0.0)) || any(p >= i.rect.zw)) {
        discard;
    }
    let mask = i.fill.a * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw) * blur_atlas_hole_alpha(screen, i.radii);
    if (mask <= 0.0) {
        discard;
    }
    let lo = i.uv.xy;
    let size = i.uv.zw;
    let mode = u32(i.params.w + 0.5);
    let src_local = p * (size / i.rect.zw);
    let center = lo + src_local;
    let inv_dim = vec2<f32>(1.0) / vec2<f32>(textureDimensions(images));
    var color: vec4<f32>;
    if (mode == 1u) {
        let additive = (u32(max(i.params.x, 0.0) + 0.5) & 1u) != 0u;
        let w0 = i.params.z;
        let o1 = i.border.x;
        let w1 = i.border.y;
        let o2 = i.border.z;
        let w2 = i.border.w;
        if (w2 <= 0.0) {
            color = sample_row3(center, lo, size, inv_dim, o1, w0, w1, additive) * w0
                + (sample_row3(center + vec2<f32>(0.0, o1), lo, size, inv_dim, o1, w0, w1, additive)
                    + sample_row3(center - vec2<f32>(0.0, o1), lo, size, inv_dim, o1, w0, w1, additive)) * w1;
        } else {
            color = sample_row5(center, lo, size, inv_dim, o1, o2, w0, w1, w2, additive) * w0
                + (sample_row5(center + vec2<f32>(0.0, o1), lo, size, inv_dim, o1, o2, w0, w1, w2, additive)
                    + sample_row5(center - vec2<f32>(0.0, o1), lo, size, inv_dim, o1, o2, w0, w1, w2, additive)) * w1
                + (sample_row5(center + vec2<f32>(0.0, o2), lo, size, inv_dim, o1, o2, w0, w1, w2, additive)
                    + sample_row5(center - vec2<f32>(0.0, o2), lo, size, inv_dim, o1, o2, w0, w1, w2, additive)) * w2;
        }
    } else if (mode == 2u) {
        let w0 = i.params.z;
        let o1 = i.border.x;
        let w1 = i.border.y;
        let o2 = i.border.z;
        let w2 = i.border.w;
        let o3 = i.fill.x;
        let w3 = i.fill.y;
        let o4 = i.fill.z;
        let w4 = i.params.y;
        let w5 = max(0.0, 0.5 * (1.0 - w0) - (w1 + w2 + w3 + w4));
        color = sample_atlas_tile(center, lo, size, inv_dim, false) * w0;
        if (w1 > 0.0) {
            let off = vec2<f32>(0.0, o1);
            color = color + (sample_atlas_tile(center + off, lo, size, inv_dim, false)
                + sample_atlas_tile(center - off, lo, size, inv_dim, false)) * w1;
        }
        if (w2 > 0.0) {
            let off = vec2<f32>(0.0, o2);
            color = color + (sample_atlas_tile(center + off, lo, size, inv_dim, false)
                + sample_atlas_tile(center - off, lo, size, inv_dim, false)) * w2;
        }
        if (w3 > 0.0) {
            let off = vec2<f32>(0.0, o3);
            color = color + (sample_atlas_tile(center + off, lo, size, inv_dim, false)
                + sample_atlas_tile(center - off, lo, size, inv_dim, false)) * w3;
        }
        if (w4 > 0.0) {
            let off = vec2<f32>(0.0, o4);
            color = color + (sample_atlas_tile(center + off, lo, size, inv_dim, false)
                + sample_atlas_tile(center - off, lo, size, inv_dim, false)) * w4;
        }
        if (w5 > 1e-6) {
            let off = vec2<f32>(0.0, 9.0);
            color = color + (sample_atlas_tile(center + off, lo, size, inv_dim, false)
                + sample_atlas_tile(center - off, lo, size, inv_dim, false)) * w5;
        }
    } else if (mode == 3u) {
        color = sample_atlas_tile(center, lo, size, inv_dim, false);
    } else if (mode == 4u) {
        let inv_2sigma2 = i.border.x;
        let inv_norm = i.border.y;
        let radius = min(i32(i.border.z + 0.5), 48);
        color = sample_atlas_tile(center, lo, size, inv_dim, false) * inv_norm;
        var y: i32 = 1;
        loop {
            if (y > radius) {
                break;
            }
            let yf = f32(y);
            let a = exp(yf * yf * inv_2sigma2);
            var b: f32 = 0.0;
            if (y < radius) {
                let y1 = yf + 1.0;
                b = exp(y1 * y1 * inv_2sigma2);
            }
            let w = a + b;
            if (w > 0.0) {
                let off = vec2<f32>(0.0, yf + b / w);
                let tap_w = w * inv_norm;
                color = color + (sample_atlas_tile(center + off, lo, size, inv_dim, false)
                    + sample_atlas_tile(center - off, lo, size, inv_dim, false)) * tap_w;
            }
            y = y + 2;
        }
    } else {
        let one_to_one = all(size == i.rect.zw) && all(fract(i.rect.xy) == vec2<f32>(0.0));
        if (one_to_one) {
            let texel = vec2<i32>(floor(p)) + vec2<i32>(lo + vec2<f32>(0.5));
            color = textureLoad(images, texel, 0);
        } else {
            color = sample_atlas_tile(center, lo, size, inv_dim, false);
        }
    }
    let out_c = color * mask;
    if (dither_target_on(g.pad.y, projection.z)) {
        return dither_layer(out_c, 8192u, p, g.flags.x > 0.5);
    }
    return out_c;
}
