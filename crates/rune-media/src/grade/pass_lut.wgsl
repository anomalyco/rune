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
@group(0) @binding(3) var t_lut: texture_3d<f32>;
@group(0) @binding(4) var s_lut: sampler;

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

fn normalize_domain(rgb: vec3<f32>) -> vec3<f32> {
    let dmin = u.v0.xyz;
    let inv_span = u.v1.xyz;
    return clamp((rgb - dmin) * inv_span, vec3<f32>(0.0), vec3<f32>(1.0));
}

@fragment fn fs_lut_trilinear(in: VsOut) -> @location(0) vec4<f32> {
    let src = textureSampleLevel(t_src, s_lin, in.uv, 0.0);
    let intensity = u.v0.w;
    let n = u.v1.w;
    let norm = normalize_domain(src.rgb);
    let uvw = (norm * (n - 1.0) + vec3<f32>(0.5)) / n;
    let graded = textureSampleLevel(t_lut, s_lut, uvw, 0.0).rgb;
    return vec4<f32>(mix(src.rgb, graded, intensity), src.a);
}

fn load_lut(r: i32, g: i32, b: i32) -> vec3<f32> {
    return textureLoad(t_lut, vec3<i32>(r, g, b), 0).rgb;
}

@fragment fn fs_lut_tetrahedral(in: VsOut) -> @location(0) vec4<f32> {
    let src = textureSampleLevel(t_src, s_lin, in.uv, 0.0);
    let intensity = u.v0.w;
    let max_idx = i32(u.u0.x) - 1;
    let norm = normalize_domain(src.rgb);
    let scaled = norm * f32(max_idx);
    let lo = clamp(vec3<i32>(floor(scaled)), vec3<i32>(0), vec3<i32>(max_idx));
    let hi = min(lo + vec3<i32>(1), vec3<i32>(max_idx));
    let f = scaled - vec3<f32>(lo);

    let c000 = load_lut(lo.r, lo.g, lo.b);
    let c111 = load_lut(hi.r, hi.g, hi.b);
    var graded: vec3<f32>;

    if f.r >= f.g {
        if f.g >= f.b {
            let c100 = load_lut(hi.r, lo.g, lo.b);
            let c110 = load_lut(hi.r, hi.g, lo.b);
            graded = c000 + f.r * (c100 - c000) + f.g * (c110 - c100) + f.b * (c111 - c110);
        } else if f.r >= f.b {
            let c100 = load_lut(hi.r, lo.g, lo.b);
            let c101 = load_lut(hi.r, lo.g, hi.b);
            graded = c000 + f.r * (c100 - c000) + f.b * (c101 - c100) + f.g * (c111 - c101);
        } else {
            let c001 = load_lut(lo.r, lo.g, hi.b);
            let c101 = load_lut(hi.r, lo.g, hi.b);
            graded = c000 + f.b * (c001 - c000) + f.r * (c101 - c001) + f.g * (c111 - c101);
        }
    } else {
        if f.b > f.g {
            let c001 = load_lut(lo.r, lo.g, hi.b);
            let c011 = load_lut(lo.r, hi.g, hi.b);
            graded = c000 + f.b * (c001 - c000) + f.g * (c011 - c001) + f.r * (c111 - c011);
        } else if f.b > f.r {
            let c010 = load_lut(lo.r, hi.g, lo.b);
            let c011 = load_lut(lo.r, hi.g, hi.b);
            graded = c000 + f.g * (c010 - c000) + f.b * (c011 - c010) + f.r * (c111 - c011);
        } else {
            let c010 = load_lut(lo.r, hi.g, lo.b);
            let c110 = load_lut(hi.r, hi.g, lo.b);
            graded = c000 + f.g * (c010 - c000) + f.r * (c110 - c010) + f.b * (c111 - c110);
        }
    }
    return vec4<f32>(mix(src.rgb, graded, intensity), src.a);
}