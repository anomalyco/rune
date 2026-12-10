struct PassUniforms {
    v0: vec4<f32>,
    v1: vec4<f32>,
    v2: vec4<f32>,
    v3: vec4<f32>,
    u0: vec4<u32>,
};

@group(0) @binding(0) var<uniform> u: PassUniforms;
@group(0) @binding(1) var t_ext: texture_external;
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

@fragment fn fs_external(in: VsOut) -> @location(0) vec4<f32> {
    return textureSampleBaseClampToEdge(t_ext, s_lin, in.uv);
}