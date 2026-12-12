struct BlurAtlasUniform {
    config: vec4<f32>,
};

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var linear_sampler: sampler;
@group(0) @binding(2) var<uniform> u: BlurAtlasUniform;

struct In {
    @builtin(vertex_index) vi: u32,
    @location(0) dst_rect: vec4<f32>,
    @location(1) src_rect: vec4<f32>,
    @location(2) taps0: vec4<f32>,
    @location(3) taps1: vec4<f32>,
    @location(4) taps2: vec4<f32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) dst_rect: vec4<f32>,
    @location(1) @interpolate(flat) src_rect: vec4<f32>,
    @location(2) @interpolate(flat) taps0: vec4<f32>,
    @location(3) @interpolate(flat) taps1: vec4<f32>,
    @location(4) @interpolate(flat) taps2: vec4<f32>,
};

@vertex
fn vs_blur_atlas(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    let p = i.dst_rect.xy + corner * i.dst_rect.zw;
    let ndc = vec2<f32>(p.x / u.config.x * 2.0 - 1.0, 1.0 - p.y / u.config.y * 2.0);
    var o: Out;
    o.pos = vec4<f32>(ndc, 0.0, 1.0);
    o.dst_rect = i.dst_rect;
    o.src_rect = i.src_rect;
    o.taps0 = i.taps0;
    o.taps1 = i.taps1;
    o.taps2 = i.taps2;
    return o;
}

fn load_tile_clamped(coord: vec2<i32>, src_origin: vec2<i32>, src_size: vec2<i32>) -> vec4<f32> {
    if (any(coord < vec2<i32>(0)) || any(coord >= src_size)) {
        return vec4<f32>(0.0);
    }
    return clamp(textureLoad(source, src_origin + coord, 0), vec4<f32>(0.0), vec4<f32>(1.0));
}

fn sample_tile(p: vec2<f32>, lo: vec2<f32>, size: vec2<f32>, inv_dim: vec2<f32>, additive: bool) -> vec4<f32> {
    let local = p - lo;
    if (additive) {
        let src_origin = vec2<i32>(lo + vec2<f32>(0.5));
        let src_size = vec2<i32>(size + vec2<f32>(0.5));
        let q = local - vec2<f32>(0.5);
        let base = vec2<i32>(floor(q));
        let frac = q - vec2<f32>(base);
        let a = load_tile_clamped(base, src_origin, src_size);
        let b = load_tile_clamped(base + vec2<i32>(1, 0), src_origin, src_size);
        let c = load_tile_clamped(base + vec2<i32>(0, 1), src_origin, src_size);
        let d = load_tile_clamped(base + vec2<i32>(1, 1), src_origin, src_size);
        return mix(mix(a, b, frac.x), mix(c, d, frac.x), frac.y);
    }
    let edge = clamp(local + vec2<f32>(0.5), vec2<f32>(0.0), vec2<f32>(1.0))
        * clamp(size + vec2<f32>(0.5) - local, vec2<f32>(0.0), vec2<f32>(1.0));
    let hi_center = max(size - vec2<f32>(0.5), vec2<f32>(0.5));
    let clamped = lo + clamp(local, vec2<f32>(0.5), hi_center);
    return textureSampleLevel(source, linear_sampler, clamped * inv_dim, 0.0) * (edge.x * edge.y);
}

@fragment
fn fs_blur_atlas(i: Out) -> @location(0) vec4<f32> {
    let mode = u32(u.config.z + 0.5);
    if (mode == 2u) {
        let additive = i.taps2.w > 0.5;
        let scale = i.src_rect.zw / i.dst_rect.zw;
        let dst_local = i.pos.xy - i.dst_rect.xy;
        let lo = (dst_local - vec2<f32>(0.5)) * scale;
        let hi = (dst_local + vec2<f32>(0.5)) * scale;
        let src_origin = vec2<i32>(i.src_rect.xy + vec2<f32>(0.5));
        let src_size = vec2<i32>(i.src_rect.zw + vec2<f32>(0.5));
        let x0 = max(0, i32(floor(lo.x)));
        let x1 = min(src_size.x, i32(ceil(hi.x)));
        let y0 = max(0, i32(floor(lo.y)));
        let y1 = min(src_size.y, i32(ceil(hi.y)));
        var sum = vec4<f32>(0.0);
        for (var y = y0; y < y1; y = y + 1) {
            let wy = max(0.0, min(hi.y, f32(y + 1)) - max(lo.y, f32(y)));
            for (var x = x0; x < x1; x = x + 1) {
                let wx = max(0.0, min(hi.x, f32(x + 1)) - max(lo.x, f32(x)));
                var tex = textureLoad(source, src_origin + vec2<i32>(x, y), 0);
                if (additive) {
                    tex = clamp(tex, vec4<f32>(0.0), vec4<f32>(1.0));
                }
                sum = sum + tex * (wx * wy);
            }
        }
        return sum / (scale.x * scale.y);
    }
    let inv_dim = vec2<f32>(1.0) / vec2<f32>(textureDimensions(source));
    if (mode == 3u) {
        let dst_local = i.pos.xy - i.dst_rect.xy;
        let src_p = i.src_rect.xy + dst_local * (i.src_rect.zw / i.dst_rect.zw);
        return sample_tile(src_p, i.src_rect.xy, i.src_rect.zw, inv_dim, false);
    }
    let additive = abs(i.taps2.w) >= 50.0;
    let raw_meta = select(i.taps2.w, i.taps2.w - sign(i.taps2.w) * 100.0, additive);
    let lo = i.src_rect.xy;
    let size = i.src_rect.zw;
    let axis = select(vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0), mode == 1u);
    let p = lo + (i.pos.xy - i.dst_rect.xy);
    if (raw_meta < 0.0) {
        let inv_2sigma2 = i.taps0.x;
        let inv_norm = i.taps0.y;
        let radius = min(i32(i.taps0.z + 0.5), 48);
        var color = sample_tile(p, lo, size, inv_dim, additive) * inv_norm;
        var x: i32 = 1;
        loop {
            if (x > radius) {
                break;
            }
            let xf = f32(x);
            let a = exp(xf * xf * inv_2sigma2);
            var b: f32 = 0.0;
            if (x < radius) {
                let x1 = xf + 1.0;
                b = exp(x1 * x1 * inv_2sigma2);
            }
            let w = a + b;
            if (w > 0.0) {
                let off = axis * (xf + b / w);
                let tap_w = w * inv_norm;
                color = color
                    + (sample_tile(p + off, lo, size, inv_dim, additive)
                        + sample_tile(p - off, lo, size, inv_dim, additive))
                        * tap_w;
            }
            x = x + 2;
        }
        return color;
    }
    let pairs = u32(raw_meta + 0.5);
    var color = sample_tile(p, lo, size, inv_dim, additive) * i.taps0.x;
    if (pairs >= 1u) {
        let off = axis * i.taps0.y;
        color = color
            + (sample_tile(p + off, lo, size, inv_dim, additive)
                + sample_tile(p - off, lo, size, inv_dim, additive))
                * i.taps0.z;
    }
    if (pairs >= 2u) {
        let off = axis * i.taps0.w;
        color = color
            + (sample_tile(p + off, lo, size, inv_dim, additive)
                + sample_tile(p - off, lo, size, inv_dim, additive))
                * i.taps1.x;
    }
    if (pairs >= 3u) {
        let off = axis * i.taps1.y;
        color = color
            + (sample_tile(p + off, lo, size, inv_dim, additive)
                + sample_tile(p - off, lo, size, inv_dim, additive))
                * i.taps1.z;
    }
    if (pairs >= 4u) {
        let off = axis * i.taps1.w;
        color = color
            + (sample_tile(p + off, lo, size, inv_dim, additive)
                + sample_tile(p - off, lo, size, inv_dim, additive))
                * i.taps2.x;
    }
    if (pairs >= 5u) {
        let off = axis * i.taps2.y;
        color = color
            + (sample_tile(p + off, lo, size, inv_dim, additive)
                + sample_tile(p - off, lo, size, inv_dim, additive))
                * i.taps2.z;
    }
    return color;
}
