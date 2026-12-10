struct PassUniforms {
    v0: vec4<f32>,
    v1: vec4<f32>,
    v2: vec4<f32>,
    v3: vec4<f32>,
    u0: vec4<u32>,
};

@group(0) @binding(0) var<uniform> u: PassUniforms;
@group(0) @binding(1) var t_src: texture_2d<f32>;
@group(0) @binding(2) var s_lin: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex fn vs_main(@builtin(vertex_index) vi: u32) -> VsOut {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    var out: VsOut;
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

const LUMA_W: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);

fn safe_pow_pos(v: f32, e: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    if abs(e - 1.0) <= 1e-6 {
        return v;
    }
    return pow(v, e);
}

fn safe_pow_signed(v: f32, e: f32) -> f32 {
    let a = abs(v);
    if a <= 0.0 {
        return 0.0;
    }
    if abs(e - 1.0) <= 1e-6 {
        return v;
    }
    return select(1.0, -1.0, v < 0.0) * pow(a, e);
}

fn pcg_hash(v: u32) -> u32 {
    let state = v * 747796405u + 2891336453u;
    let word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

fn grain_sample(cell: vec2<u32>, seed: u32, channel: u32) -> f32 {
    let h1 = pcg_hash(cell.x ^ pcg_hash(cell.y ^ pcg_hash(seed + channel * 2654435761u)));
    let h2 = pcg_hash(h1 ^ 0x9E3779B9u);
    let u1 = f32(h1 & 0x00FFFFFFu) * (1.0 / 16777215.0);
    let u2 = f32(h2 & 0x00FFFFFFu) * (1.0 / 16777215.0);
    return (u1 + u2) - 1.0;
}

@fragment fn fs_blit(in: VsOut) -> @location(0) vec4<f32> {
    return textureSampleLevel(t_src, s_lin, in.uv, 0.0);
}

@fragment fn fs_primary(in: VsOut) -> @location(0) vec4<f32> {
    let src = textureSampleLevel(t_src, s_lin, in.uv, 0.0);
    let lift = u.v0.xyz;
    let exposure_scale = u.v0.w;
    let inv_gamma = u.v1.xyz;
    let contrast = u.v1.w;
    let gain = u.v2.xyz;
    let pivot = u.v2.w;
    let wb = u.v3.xyz;
    let sat = u.v3.w;

    var c = src.rgb * exposure_scale * wb;
    c = c * gain + lift * (vec3<f32>(1.0) - c);
    c = vec3<f32>(
        safe_pow_signed(c.r, inv_gamma.r),
        safe_pow_signed(c.g, inv_gamma.g),
        safe_pow_signed(c.b, inv_gamma.b),
    );
    if abs(contrast - 1.0) > 1e-6 {
        c = (c - vec3<f32>(pivot)) * contrast + vec3<f32>(pivot);
    }
    if abs(sat - 1.0) > 1e-6 {
        let luma = dot(c, LUMA_W);
        c = vec3<f32>(luma) + (c - vec3<f32>(luma)) * sat;
    }
    return vec4<f32>(c, src.a);
}

@fragment fn fs_cdl(in: VsOut) -> @location(0) vec4<f32> {
    let src = textureSampleLevel(t_src, s_lin, in.uv, 0.0);
    let slope = u.v0.xyz;
    let sat = u.v0.w;
    let offset = u.v1.xyz;
    let power = u.v2.xyz;

    var c = max(src.rgb * slope + offset, vec3<f32>(0.0));
    c = vec3<f32>(
        safe_pow_pos(c.r, power.r),
        safe_pow_pos(c.g, power.g),
        safe_pow_pos(c.b, power.b),
    );
    if abs(sat - 1.0) > 1e-6 {
        let luma = dot(c, LUMA_W);
        c = vec3<f32>(luma) + (c - vec3<f32>(luma)) * sat;
    }
    return vec4<f32>(c, src.a);
}

@fragment fn fs_grain(in: VsOut) -> @location(0) vec4<f32> {
    let src = textureSampleLevel(t_src, s_lin, in.uv, 0.0);
    let amount = u.v0.x;
    let inv_cell = u.v0.y;
    let roughness = u.v0.z;
    let seed = u.u0.x;
    let mono = u.u0.y != 0u;

    let px = floor(in.pos.xy);
    let cell = vec2<u32>(max(floor(px * inv_cell), vec2<f32>(0.0)));
    var noise: vec3<f32>;
    if mono {
        let g = grain_sample(cell, seed, 0u);
        noise = vec3<f32>(g, g, g);
    } else {
        noise = vec3<f32>(
            grain_sample(cell, seed, 0u),
            grain_sample(cell, seed, 1u),
            grain_sample(cell, seed, 2u),
        );
    }
    let luma = clamp(dot(src.rgb, LUMA_W), 0.0, 1.0);
    let midtone = 4.0 * luma * (1.0 - luma);
    let envelope = mix(midtone, 1.0, roughness);
    let strength = amount * 0.12 * envelope;
    return vec4<f32>(src.rgb + noise * strength, src.a);
}

@fragment fn fs_blur(in: VsOut) -> @location(0) vec4<f32> {
    let dir = u.v0.xy;
    let inv_two_sigma_sq = u.v0.z;
    let uv_min = u.v1.xy;
    let uv_max = u.v1.zw;
    let radius = i32(u.u0.x);

    var acc = vec4<f32>(0.0);
    var wsum = 0.0;
    for (var i: i32 = -radius; i <= radius; i = i + 1) {
        let fi = f32(i);
        let w = exp(-(fi * fi) * inv_two_sigma_sq);
        let sample_uv = clamp(in.uv + dir * fi, uv_min, uv_max);
        acc = acc + textureSampleLevel(t_src, s_lin, sample_uv, 0.0) * w;
        wsum = wsum + w;
    }
    return acc / max(wsum, 1e-6);
}