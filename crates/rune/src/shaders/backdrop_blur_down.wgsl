// Region-bounded backdrop blur downsample (Jimenez 13-tap, CoD:AW 2014): portable compute
// counterpart to `backdrop_blur.wgsl::fs_down`. Samples a filterable input texture (never a
// read-only BGRA8 storage texture) and writes a legal write-only RGBA offscreen mip
// view (`rgba16float` or `rgba8unorm`, substituted by `backdrop_blur::compute`). Every tap is
// clamped to `u.region` and every write is guarded by `u.scissor` and `textureDimensions(dst)`.
// No cross-workgroup barriers are assumed: the host encodes one compute pass per mip level so
// subresource transitions are explicit on every backend including WebGPU.
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;
@group(0) @binding(2) var dst: texture_storage_2d<rgba16float, write>;

struct DownLevel {
    // x: share of the coarser level in an up pass (unused during downsample; matches `Level`).
    w: vec4<f32>,
    // The region's bounds in the source's uv: min xy, max xy.
    region: vec4<f32>,
    // Source uv from target uv: uv * xy + zw.
    map: vec4<f32>,
    // Window origin xy and extent zw in device pixels (matches `Level`).
    place: vec4<f32>,
    // Region-bounded destination rect in mip texels: [x, y, width, height].
    scissor: vec4<u32>,
};
@group(0) @binding(3) var<uniform> u: DownLevel;

fn s(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(src, smp, clamp(uv, u.region.xy, u.region.zw), 0.0);
}

@compute @workgroup_size(8, 8, 1)
fn cs_down(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= u.scissor.z || gid.y >= u.scissor.w) {
        return;
    }
    let dst_dim = textureDimensions(dst);
    let px = u.scissor.x + gid.x;
    let py = u.scissor.y + gid.y;
    if (px >= dst_dim.x || py >= dst_dim.y) {
        return;
    }
    let t = 1.0 / vec2<f32>(textureDimensions(src, 0));
    let dst_uv = (vec2<f32>(f32(px), f32(py)) + vec2<f32>(0.5)) / vec2<f32>(dst_dim);
    let uv = dst_uv * u.map.xy + u.map.zw;
    let a = s(uv + t * vec2<f32>(-2.0, -2.0));
    let b = s(uv + t * vec2<f32>(0.0, -2.0));
    let c = s(uv + t * vec2<f32>(2.0, -2.0));
    let d = s(uv + t * vec2<f32>(-1.0, -1.0));
    let e = s(uv + t * vec2<f32>(1.0, -1.0));
    let f = s(uv + t * vec2<f32>(-2.0, 0.0));
    let g = s(uv);
    let h = s(uv + t * vec2<f32>(2.0, 0.0));
    let i = s(uv + t * vec2<f32>(-1.0, 1.0));
    let j = s(uv + t * vec2<f32>(1.0, 1.0));
    let k = s(uv + t * vec2<f32>(-2.0, 2.0));
    let l = s(uv + t * vec2<f32>(0.0, 2.0));
    let m = s(uv + t * vec2<f32>(2.0, 2.0));
    let col = (d + e + i + j) * 0.125 + (a + b + g + f) * 0.03125 + (b + c + h + g) * 0.03125
            + (f + g + l + k) * 0.03125 + (g + h + m + l) * 0.03125;
    textureStore(dst, vec2<i32>(i32(px), i32(py)), col);
}
