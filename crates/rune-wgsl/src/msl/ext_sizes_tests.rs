//! Unit tests for MSL untyped `vecN` scalar inference, `texture_external` and
//! `textureSampleBaseClampToEdge` lowering, `@interpolate` sampling / `@invariant`,
//! `_mslBufferSizes` / `arrayLength`, and compute `var<workgroup>` sizing and zero-init.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;

use crate::tests::verify_msl_with_xcrun;
use crate::{MslBindTarget, MslOptions, compile_to_msl};

#[test]
fn untyped_vec_constructors_infer_concrete_and_contextual_scalars() {
    let src = r#"
enable f16;

struct W {
    size: vec2<f32>,
    pad: f32,
    radius: f32,
};
@group(0) @binding(0) var<uniform> w: W;
@group(0) @binding(1) var tex: texture_2d<f32>;

fn blur(p: vec2<f32>, axis: vec2<i32>) -> vec4<f32> {
    let c = vec2<i32>(p);
    let q = c + axis;
    if (all(q >= vec2(0))) {
        return textureLoad(tex, q, 0);
    }
    return vec4(0.0);
}

fn bounded_load(p: vec2<i32>) -> vec4<f32> {
    if (any(p < vec2(0))) {
        return vec4(0.0);
    }
    return textureLoad(tex, p, 0);
}

@fragment
fn fs_main(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let axis = vec2(1, 0);
    let i_cmp = all(vec2<i32>(1, 2) >= axis);
    let x: i32 = 2i;
    let y: i32 = 3i;
    let loaded = bounded_load(vec2(x, y));
    let u_mix = vec2(1u, 2);
    let f_mix = vec2(0, 1.0);
    let f_lit = vec2(0.0);
    let h_mix = vec2(1.0h, 2);
    let b_lit = vec2(true, false);
    let vf: vec2<f32> = vec2(0);
    let vu: vec2<u32> = vec2(0);
    let vi: vec2<i32> = vec2(0);
    let f_add = p.xy + vec2(0);
    let nested = vec4(vec2(1, 2), 0.0, 1.0);
    let r = min(w.radius, min(w.size.x, w.size.y));
    let q = abs(p.xy - w.size * 0.5) + vec2(r);
    let ang = atan2(vec2(1, 1), vec2f(0.5, 0.5));
    let bx = blur(p.xy, vec2(1, 0));
    let by = blur(p.xy, vec2(0, 1));
    let ok = select(0.0, 1.0, i_cmp && b_lit.x && u_mix.x > 0u && vu.x == 0u && vi.x == 0i);
    return loaded + bx + by + nested + vec4<f32>(
        f_mix.x + f_lit.x + vf.x + f_add.x + q.x + ang.x + f32(h_mix.x),
        ok,
        0.0,
        1.0,
    );
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile untyped vec MSL");
    for expected in [
        "(q >= int2(0))",
        "(p < int2(0))",
        "const auto axis = int2(1, 0);",
        "bounded_load(int2(x, y),",
        "uint2(1u, 2)",
        "float2(0, 1.0f)",
        "float2(0.0f)",
        "half2(1.0h, 2)",
        "bool2(true, false)",
        "const float2 vf = float2(0);",
        "const uint2 vu = uint2(0);",
        "const int2 vi = int2(0);",
        "(p.xy + float2(0))",
        "float4(float2(1, 2), 0.0f, 1.0f)",
        "+ float2(r))",
        "atan2(float2(1, 1), float2(0.5f, 0.5f))",
        "blur(p.xy, int2(1, 0),",
        "blur(p.xy, int2(0, 1),",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    assert!(!out.source.contains("q >= float2(0)"), "MSL:\n{}", out.source);
    assert!(!out.source.contains("p < float2(0)"), "MSL:\n{}", out.source);
    assert!(!out.source.contains("float2(x, y)"), "MSL:\n{}", out.source);
    verify_msl_with_xcrun("ext_sizes_untyped_vec", &out.source);
}

#[test]
fn external_texture_and_sample2d_clamp_to_edge_lower_and_expand_params() {
    let src = r#"
@group(0) @binding(0) var<uniform> u: vec4<f32>;
@group(0) @binding(1) var ext: texture_external;
@group(0) @binding(2) var tex2d: texture_2d<f32>;
@group(0) @binding(3) var smp: sampler;

fn read_ext(uv: vec2<f32>) -> vec4<f32> {
    let dims = textureDimensions(ext);
    let s = textureSampleBaseClampToEdge(ext, smp, uv);
    let lu = textureLoad(ext, min(vec2<u32>(0u, 0u), dims - vec2<u32>(1u, 1u)));
    let li = textureLoad(ext, vec2(0, 0));
    let s2 = textureSampleBaseClampToEdge(tex2d, smp, uv);
    return s + lu + li + s2;
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(i), 0.0, 0.0, 1.0);
}

@fragment
fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let ext_p0 = 1.0;
    return read_ext(pos.xy) + u * ext_p0;
}
"#;
    // Explicit external_texture mapping: unmapped tex2d and u skip reserved planes/params.
    let explicit_opts = MslOptions {
        binding_map: BTreeMap::from([(
            (0, 1),
            MslBindTarget { external_texture: Some(([2, 3, 4], 5)), ..Default::default() },
        )]),
        entry_point: Some("fs".to_owned()),
        ..Default::default()
    };
    let explicit = compile_to_msl(src, &explicit_opts).expect("compile explicit ext tex MSL");
    for expected in [
        "struct _RuneExtTexTransfer { float a; float b; float g; float k; };",
        "struct _RuneExtTexParams {",
        "float4x4 yuv_conversion_matrix;",
        "float3x3 gamut_conversion_matrix;",
        "float3x2 sample_transform;",
        "float3x2 load_transform;",
        "uint2 size;",
        "uint num_planes;",
        "uint _pad;",
        "texture2d<float> ext_p0_1 [[texture(2)]]",
        "texture2d<float> ext_p1 [[texture(3)]]",
        "texture2d<float> ext_p2 [[texture(4)]]",
        "constant _RuneExtTexParams& ext_params [[buffer(5)]]",
        "texture2d<float> tex2d [[texture(0)]]",
        "constant float4& u [[buffer(0)]]",
        "_rune_ext_dims(ext_p0_1, ext_params)",
        "_rune_ext_sample_clamp_to_edge(ext_p0_1, ext_p1, ext_p2, ext_params, smp, uv)",
        "_rune_ext_load(ext_p0_1, ext_p1, ext_p2, ext_params, int2(0, 0))",
        "_rune_sample2d_clamp_to_edge(tex2d, smp, uv)",
        "read_ext(pos.xy, ext_p0_1, ext_p1, ext_p2, ext_params, tex2d, smp)",
        "const auto ext_p0 = 1.0f;",
    ] {
        assert!(
            explicit.source.contains(expected),
            "missing `{expected}` in explicit MSL:\n{}",
            explicit.source
        );
    }
    assert!(explicit.sized_bindings.is_empty());
    assert!(explicit.workgroup_memory.is_empty());
    verify_msl_with_xcrun("ext_sizes_ext_tex_explicit", &explicit.source);

    // Unmapped external_texture skips already-occupied texture(1) and buffer(0).
    let auto_opts = MslOptions {
        binding_map: BTreeMap::from([
            ((0, 0), MslBindTarget { buffer: Some(0), ..Default::default() }),
            ((0, 2), MslBindTarget { texture: Some(1), ..Default::default() }),
        ]),
        entry_point: Some("fs".to_owned()),
        ..Default::default()
    };
    let auto_out = compile_to_msl(src, &auto_opts).expect("compile auto ext tex MSL");
    assert!(auto_out.source.contains("ext_p0_1 [[texture(0)]]"), "MSL:\n{}", auto_out.source);
    assert!(auto_out.source.contains("ext_p1 [[texture(2)]]"), "MSL:\n{}", auto_out.source);
    assert!(auto_out.source.contains("ext_p2 [[texture(3)]]"), "MSL:\n{}", auto_out.source);
    assert!(auto_out.source.contains("ext_params [[buffer(1)]]"), "MSL:\n{}", auto_out.source);
    verify_msl_with_xcrun("ext_sizes_ext_tex_auto", &auto_out.source);

    // Vertex entry point does not touch ext or tex2d, so helper structs/functions are omitted.
    let vs = compile_to_msl(src, &MslOptions { entry_point: Some("vs".to_owned()), ..Default::default() })
        .expect("compile vs");
    assert!(!vs.source.contains("_RuneExtTexParams"), "MSL:\n{}", vs.source);
    assert!(!vs.source.contains("_rune_sample2d_clamp_to_edge"), "MSL:\n{}", vs.source);
    verify_msl_with_xcrun("ext_sizes_ext_tex_vs", &vs.source);
}

#[test]
fn interpolation_sampling_and_invariant_attributes() {
    let src = r#"
struct VsOut {
    @invariant @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(linear) lin: vec2<f32>,
    @location(1) @interpolate(linear, center) lin_c: vec2<f32>,
    @location(2) @interpolate(linear, centroid) lin_ct: vec2<f32>,
    @location(3) @interpolate(linear, sample) lin_s: vec2<f32>,
    @location(4) @interpolate(perspective, centroid) persp_ct: vec2<f32>,
    @location(5) @interpolate(perspective, sample) persp_s: vec2<f32>,
    @location(6) @interpolate(perspective, center) persp_c: vec2<f32>,
    @location(7) @interpolate(flat) id: u32,
};

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VsOut {
    let z = vec2<f32>(0.0, 0.0);
    return VsOut(vec4<f32>(0.0, 0.0, 0.0, 1.0), z, z, z, z, z, z, z, i);
}

@fragment
fn fs(in: VsOut) -> @location(0) vec4<f32> {
    return vec4<f32>(
        in.lin.x + in.lin_c.x + in.lin_ct.x + in.lin_s.x,
        in.persp_ct.x + in.persp_s.x + in.persp_c.x,
        f32(in.id),
        in.pos.w,
    );
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile interp MSL");
    for expected in [
        "float4 pos [[position]] [[invariant]];",
        "float2 lin [[user(locn0)]] [[center_no_perspective]];",
        "float2 lin_c [[user(locn1)]] [[center_no_perspective]];",
        "float2 lin_ct [[user(locn2)]] [[centroid_no_perspective]];",
        "float2 lin_s [[user(locn3)]] [[sample_no_perspective]];",
        "float2 persp_ct [[user(locn4)]] [[centroid_perspective]];",
        "float2 persp_s [[user(locn5)]] [[sample_perspective]];",
        "float2 persp_c [[user(locn6)]];",
        "uint id [[user(locn7)]] [[flat]];",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    verify_msl_with_xcrun("ext_sizes_interp_invariant", &out.source);
}

#[test]
fn array_length_sizes_buffer_and_workgroup_memory() {
    let src = r#"
const MAX_LOCAL: u32 = 256u;

struct Buf {
    count: u32,
    tail: array<vec4<f32>>,
};

@group(0) @binding(0) var<storage, read> items: array<u32>;
@group(0) @binding(1) var<storage, read> buf: Buf;
@group(0) @binding(2) var<storage, read_write> out_buf: array<u32>;

var<workgroup> local_ids: array<u32, MAX_LOCAL>;
var<workgroup> local_n: atomic<u32>;

fn leaf_len() -> u32 {
    return arrayLength(&items);
}

fn mid_len() -> u32 {
    return leaf_len() + arrayLength(&buf.tail);
}

fn no_len() -> u32 {
    return items[0u];
}

@compute @workgroup_size(16, 16)
fn cs(@builtin(local_invocation_index) li: u32) {
    let n = min(mid_len(), no_len());
    local_ids[li] = n + buf.count;
    atomicAdd(&local_n, 1u);
    workgroupBarrier();
    if (li == 0u) {
        out_buf[0u] = atomicLoad(&local_n) + local_ids[0u] + u32(buf.tail[0u].x);
    }
}

@fragment
fn fs_plain() -> @location(0) vec4<f32> {
    return vec4<f32>(f32(items[0u]), 0.0, 0.0, 1.0);
}
"#;
    let opts = MslOptions {
        entry_point: Some("cs".to_owned()),
        sizes_buffer: Some(10),
        ..Default::default()
    };
    let out = compile_to_msl(src, &opts).expect("compile arrayLength + workgroup MSL");
    assert_eq!(out.sized_bindings, vec![(0, 0), (0, 1), (0, 2)]);
    assert_eq!(out.workgroup_memory, vec![1024, 4]);
    for expected in [
        "struct _mslBufferSizes {\n    uint size0;\n    uint size1;\n    uint size2;\n};",
        "uint count;\n    uint8_t _pad_0[12];\n    float4 tail[1];\n};",
        "uint leaf_len(const device uint* items, constant _mslBufferSizes& _buffer_sizes)",
        "uint mid_len(const device uint* items, const device Buf& buf, constant _mslBufferSizes& _buffer_sizes)",
        "uint no_len(const device uint* items)",
        "constant _mslBufferSizes& _buffer_sizes [[buffer(10)]]",
        "threadgroup metal::array<uint, 256>* _tg_local_ids [[threadgroup(0)]]",
        "threadgroup atomic_uint* _tg_local_n [[threadgroup(1)]]",
        "threadgroup metal::array<uint, 256>& local_ids = *_tg_local_ids;",
        "threadgroup atomic_uint& local_n = *_tg_local_n;",
        "uint(_buffer_sizes.size0 / sizeof(uint))",
        "uint((_buffer_sizes.size1 - 16u) / sizeof(float4))",
        "leaf_len(items, _buffer_sizes)",
        "mid_len(items, buf, _buffer_sizes)",
        "if (li == 0u) {",
        "for (uint _rune_zi_0 = 0u; _rune_zi_0 < 256u; _rune_zi_0++) {",
        "local_ids[_rune_zi_0] = 0u;",
        "atomic_store_explicit(&(local_n), 0u, memory_order_relaxed);",
        "threadgroup_barrier(mem_flags::mem_threadgroup);",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    assert_eq!(
        out.source.matches("[[thread_index_in_threadgroup]]").count(),
        1,
        "must reuse existing local_invocation_index:\n{}",
        out.source
    );
    verify_msl_with_xcrun("ext_sizes_array_length_wg", &out.source);

    // Fragment entry point drops workgroup_memory and records only reachable sized bindings.
    let fs = compile_to_msl(
        src,
        &MslOptions { entry_point: Some("fs_plain".to_owned()), ..Default::default() },
    )
    .expect("compile fs_plain");
    assert_eq!(fs.sized_bindings, vec![(0, 0)]);
    assert!(fs.workgroup_memory.is_empty());
    verify_msl_with_xcrun("ext_sizes_fs_sized", &fs.source);

    // Colliding explicit sizes_buffer errors cleanly.
    let err = compile_to_msl(
        src,
        &MslOptions {
            binding_map: BTreeMap::from([(
                (0, 0),
                MslBindTarget { buffer: Some(0), ..Default::default() },
            )]),
            sizes_buffer: Some(0),
            entry_point: Some("cs".to_owned()),
            ..Default::default()
        },
    )
    .expect_err("colliding sizes_buffer must error");
    assert!(err.message.contains("buffer(0)"), "unexpected error: {}", err.message);

    // Compute shader without explicit local_invocation_index synthesizes one for zero-init.
    let no_li_src = r#"
var<workgroup> wg: array<u32, 4>;
@compute @workgroup_size(4)
fn cs_no_li() {
    wg[0u] = 1u;
}
"#;
    let no_li = compile_to_msl(no_li_src, &MslOptions::default()).expect("compile cs_no_li");
    assert_eq!(no_li.workgroup_memory, vec![16]);
    assert!(no_li.source.contains("uint _rune_local_idx [[thread_index_in_threadgroup]]"), "MSL:\n{}", no_li.source);
    assert!(no_li.source.contains("if (_rune_local_idx == 0u) {"), "MSL:\n{}", no_li.source);
    verify_msl_with_xcrun("ext_sizes_wg_synth_li", &no_li.source);
}

#[test]
fn synthesized_ext_tex_and_sizes_names_avoid_user_collisions() {
    let src = r#"
alias _RuneExtTexParams = u32;
alias _mslBufferSizes = u32;
@group(0) @binding(0) var ext: texture_external;
@group(0) @binding(1) var<storage, read_write> data: array<u32>;

@compute @workgroup_size(1)
fn cs() {
    let _rune_ext_dims: _RuneExtTexParams = 1u;
    let _buffer_sizes: _mslBufferSizes = 2u;
    data[0u] = textureDimensions(ext).x + arrayLength(&data) + _rune_ext_dims + _buffer_sizes;
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile collision MSL");
    assert!(out.source.contains("struct _RuneExtTexParams_1 {"), "MSL:\n{}", out.source);
    assert!(out.source.contains("inline uint2 _rune_ext_dims_1("), "MSL:\n{}", out.source);
    assert!(out.source.contains("struct _mslBufferSizes_1 {"), "MSL:\n{}", out.source);
    assert!(out.source.contains("constant _mslBufferSizes_1& _buffer_sizes_1 [[buffer("), "MSL:\n{}", out.source);
    verify_msl_with_xcrun("ext_sizes_collisions", &out.source);
}

#[test]
fn workgroup_threadgroup_abi_avoids_name_collisions() {
    let src = r#"
var<workgroup> wg: array<u32, 4>;
var<workgroup> flag: atomic<u32>;
@compute @workgroup_size(4)
fn cs(@builtin(local_invocation_index) li: u32) {
    let _tg_wg = 1u;
    wg[li] = _tg_wg;
    atomicAdd(&flag, _tg_wg);
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile workgroup ABI");
    for expected in [
        "threadgroup metal::array<uint, 4>* _tg_wg_1 [[threadgroup(0)]]",
        "threadgroup atomic_uint* _tg_flag [[threadgroup(1)]]",
        "threadgroup metal::array<uint, 4>& wg = *_tg_wg_1;",
        "threadgroup atomic_uint& flag = *_tg_flag;",
        "const auto _tg_wg = 1u;",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    verify_msl_with_xcrun("ext_sizes_wg_abi", &out.source);
}

#[test]
fn wrapper_sampling_and_vertex_out_only_invariant() {
    let src = r#"
struct FsOnly {
    @invariant @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(linear, sample) uv: vec2<f32>,
};
struct Shared {
    @invariant @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(linear, centroid) uv: vec2<f32>,
};
@vertex fn vs_bare() -> @invariant @builtin(position) vec4<f32> {
    return vec4<f32>(0.0, 0.0, 0.0, 1.0);
}
@fragment fn fs_bare(
    @invariant @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(linear, centroid) a: vec2<f32>,
    @location(1) @interpolate(perspective, sample) b: f32,
) -> @location(0) vec4<f32> {
    return vec4<f32>(a.x, b, pos.x, 1.0);
}
@fragment fn fs_only(in: FsOnly) -> @location(0) vec4<f32> {
    return vec4<f32>(in.uv, in.pos.z, 1.0);
}
@vertex fn vs_shared() -> Shared {
    return Shared(vec4<f32>(0.0, 0.0, 0.0, 1.0), vec2<f32>(0.0, 0.0));
}
@fragment fn fs_shared(in: Shared) -> @location(0) vec4<f32> {
    return vec4<f32>(in.uv, in.pos.z, 1.0);
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile wrapper interp MSL");
    for expected in [
        "struct _RuneVsOut_vs_bare { float4 _pos [[position]] [[invariant]]; };",
        "float2 _f0 [[user(locn0)]] [[centroid_no_perspective]];",
        "float _f1 [[user(locn1)]] [[sample_perspective]];",
        "float4 pos [[position]])",
        "struct FsOnly {\n    float4 pos [[position]];\n    float2 uv [[user(locn0)]] [[sample_no_perspective]];\n};",
        "struct _RuneVsOut_vs_shared {\n    float4 pos [[position]] [[invariant]];\n    float2 uv [[user(locn0)]] [[centroid_no_perspective]];\n};",
        "struct _RuneStageIn_fs_shared {\n    float2 _f0 [[user(locn0)]] [[centroid_no_perspective]];\n};",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    assert_eq!(out.source.matches("[[invariant]]").count(), 2, "MSL:\n{}", out.source);
    verify_msl_with_xcrun("ext_sizes_wrapper_invariant", &out.source);
}

#[test]
fn external_texture_helper_param_expansion_and_collisions() {
    let src = r#"
alias VideoTex = texture_external;
@group(0) @binding(0) var ext: texture_external;
@group(0) @binding(1) var smp: sampler;
@group(0) @binding(2) var<uniform> ext_p0: vec4<f32>;

fn leaf(t: VideoTex, t_p0: f32, uv: vec2<f32>) -> vec4<f32> {
    return textureSampleBaseClampToEdge(t, smp, uv) + vec4<f32>(t_p0 + f32(textureDimensions(t).x));
}

fn relay(v: texture_external, uv: vec2<f32>) -> vec4<f32> {
    return leaf(v, 1.0, uv) + textureLoad(v, vec2(0, 0));
}

@fragment fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    return relay(ext, p.xy) + ext_p0;
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile ext tex param MSL");
    for expected in [
        "float4 leaf(texture2d<float> t_p0_1, texture2d<float> t_p1, texture2d<float> t_p2, constant _RuneExtTexParams& t_params, float t_p0, float2 uv, sampler smp)",
        "_rune_ext_sample_clamp_to_edge(t_p0_1, t_p1, t_p2, t_params, smp, uv)",
        "_rune_ext_dims(t_p0_1, t_params)",
        "leaf(v_p0, v_p1, v_p2, v_params, 1.0f, uv, smp)",
        "_rune_ext_load(v_p0, v_p1, v_p2, v_params, int2(0, 0))",
        "relay(ext_p0_1, ext_p1, ext_p2, ext_params, p.xy, smp)",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    verify_msl_with_xcrun("ext_sizes_ext_tex_helper_param", &out.source);
}

#[test]
fn texture_sample_grad_and_store_infer_untyped_vec_scalars() {
    let src = r#"
@group(0) @binding(0) var t2: texture_2d<f32>;
@group(0) @binding(1) var ta: texture_2d_array<f32>;
@group(0) @binding(2) var smp: sampler;
@group(0) @binding(3) var sf: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(4) var su: texture_storage_2d<r32uint, write>;
@group(0) @binding(5) var si: texture_storage_2d<r32sint, write>;
@group(0) @binding(6) var sfa: texture_storage_2d_array<rgba8unorm, write>;

@compute @workgroup_size(1) fn cs() {
    let g2 = textureSampleGrad(t2, smp, vec2(0), vec2(0), vec2(0), vec2(1, -1));
    let ga = textureSampleGrad(ta, smp, vec2(0), 0, vec2(0), vec2(0));
    textureStore(sf, vec2(0), vec4(1, 0, 0, 1));
    textureStore(su, vec2(0), vec4(1));
    textureStore(si, vec2(0), vec4(2));
    textureStore(sfa, vec2(0), 0u, vec4(0));
    _ = g2 + ga;
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile grad/store MSL");
    for expected in [
        "t2.sample(smp, float2(0), gradient2d(float2(0), float2(0)), int2(1, (-1)))",
        "ta.sample(smp, float2(0), uint(0), gradient2d(float2(0), float2(0)))",
        "sf.write(float4(1, 0, 0, 1), uint2(int2(0)))",
        "su.write(uint4(1), uint2(int2(0)))",
        "si.write(int4(2), uint2(int2(0)))",
        "sfa.write(float4(0), uint2(int2(0)), uint(0u))",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    verify_msl_with_xcrun("ext_sizes_grad_store", &out.source);
}

#[test]
fn array_length_resolves_scoped_and_chained_pointer_aliases() {
    let src = r#"
struct Buf {
    count: u32,
    tail: array<vec4<f32>>,
};
@group(0) @binding(0) var<storage, read> items: array<u32>;
@group(0) @binding(1) var<storage, read> buf: Buf;
@group(0) @binding(2) var<storage, read_write> out: array<u32>;

@compute @workgroup_size(1) fn cs() {
    let p = &items;
    let q = p;
    let pt = &buf.tail;
    var total = arrayLength(q) + arrayLength(pt);
    {
        let p = &buf.tail;
        total += arrayLength(p);
    }
    out[0u] = total + arrayLength(p);
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile ptr alias MSL");
    assert_eq!(out.source.matches("uint(_buffer_sizes.size0 / sizeof(uint))").count(), 2, "MSL:\n{}", out.source);
    assert_eq!(out.source.matches("uint((_buffer_sizes.size1 - 16u) / sizeof(float4))").count(), 2, "MSL:\n{}", out.source);
    assert!(!out.source.contains("arrayLength"), "MSL:\n{}", out.source);
    verify_msl_with_xcrun("ext_sizes_rta_ptr_aliases", &out.source);
}

#[test]
fn issue_9173_loop_continuing_hoists_inferred_and_nested_arrays() {
    let src = r#"
const LEN: u32 = 2u;
fn sum_arrays() -> u32 {
    var i: u32 = 0u;
    var acc: u32 = 0u;
    loop {
        let explicit_a = array<u32, 2>(1u, 2u);
        let inferred_a = array(3u, 4u);
        let nested_a = array(array(1u, 2u), array(3u, 4u));
        let zero_a = array<u32, LEN>();
        if (i == 1u) { continue; }
        acc += i;
        continuing {
            i += explicit_a[0u];
            acc += inferred_a[1u] + nested_a[1u][0u] + zero_a[0u];
            break if i >= 2u;
        }
    }
    return acc;
}
@fragment fn fs_main() -> @location(0) vec4<f32> {
    return vec4<f32>(f32(sum_arrays()), 0.0, 0.0, 1.0);
}
"#;
    let opts = MslOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() };
    let out = compile_to_msl(src, &opts).expect("compile hoisted inferred arrays MSL");
    let do_pos = out.source.find("do {").expect("missing do {");
    for decl in [
        "metal::array<uint, 2> explicit_a = {};",
        "metal::array<uint, 2> inferred_a = {};",
        "metal::array<metal::array<uint, 2>, 2> nested_a = {};",
        "metal::array<uint, 2> zero_a = {};",
    ] {
        let pos = out.source.find(decl).unwrap_or_else(|| panic!("missing `{decl}`:\n{}", out.source));
        assert!(pos < do_pos, "`{decl}` must hoist above do block:\n{}", out.source);
    }
    for assign in [
        "explicit_a = metal::array<uint, 2>{1u, 2u};",
        "inferred_a = metal::array<uint, 2>{3u, 4u};",
        "nested_a = metal::array<metal::array<uint, 2>, 2>{metal::array<uint, 2>{1u, 2u}, metal::array<uint, 2>{3u, 4u}};",
        "zero_a = metal::array<uint, 2>{};",
    ] {
        assert!(out.source.contains(assign), "missing `{assign}`:\n{}", out.source);
    }
    verify_msl_with_xcrun("issue_9173_hoisted_inferred_arrays", &out.source);
}

#[test]
fn deeply_nested_builtin_calls_compile_without_exponential_blowup() {
    let n = 45;
    for (open, close) in [
        ("abs(", ")"),
        ("sign(", ")"),
        ("min(", ", 1.0)"),
        ("max(", ", 0.0)"),
        ("clamp(", ", 0.0, 1.0)"),
        ("sin(", ")"),
    ] {
        let expr = format!("{}a{}", open.repeat(n), close.repeat(n));
        let wgsl = format!(
            "@compute @workgroup_size(1) fn main() {{ let a: f32 = 1.0; let b = {expr}; _ = b; }}"
        );
        let out = compile_to_msl(&wgsl, &MslOptions::default())
            .expect("nested builtin call should compile");
        assert!(!out.source.is_empty());
    }
}

#[test]
fn workgroup_zero_init_rejects_exponential_struct_dag() {
    let mut wgsl = String::from("struct S0 { x: u32 }\n");
    for i in 1..=28 {
        let p = i - 1;
        wgsl.push_str(&format!("struct S{i} {{ a: S{p}, b: S{p} }}\n"));
    }
    let big = format!(
        "{wgsl}var<workgroup> w: S28;\n@compute @workgroup_size(1) fn main() {{ _ = w.a; }}\n"
    );
    assert!(compile_to_msl(&big, &MslOptions::default()).is_err());

    let small = format!(
        "{wgsl}var<workgroup> w: S3;\n@compute @workgroup_size(1) fn main() {{ _ = w.a; }}\n"
    );
    assert!(compile_to_msl(&small, &MslOptions::default()).is_ok());
}

#[test]
fn pack_and_unpack_2x16_4x8_builtins_emit_native_msl_intrinsics() {
    let src = r#"
@group(0) @binding(0) var<storage, read_write> out_buf: array<vec4<f32>>;

@compute @workgroup_size(1)
fn main() {
    let v2 = vec2<f32>(0.5, -1.0);
    let v4 = vec4<f32>(0.25, 0.5, -0.75, 1.0);
    let pf = pack2x16float(v2);
    let uf = unpack2x16float(pf);
    let pu = pack2x16unorm(v2);
    let uu = unpack2x16unorm(pu);
    let ps = pack2x16snorm(v2);
    let us = unpack2x16snorm(ps);
    let p4u = pack4x8unorm(v4);
    let u4u = unpack4x8unorm(p4u);
    let p4s = pack4x8snorm(v4);
    let u4s = unpack4x8snorm(p4s);
    let inferred_u = vec2(pf, 0);
    let inferred_f2 = vec4(uf, 0, 1);
    let inferred_f4 = u4u + vec4(0);
    let arg_f2 = pack2x16unorm(vec2(0, 1));
    let arg_f4 = pack4x8snorm(vec4(0, 1, -1, 0));
    let abs_u = unpack2x16float(0xbc003800);
    let abs_u4 = unpack4x8unorm(0xffffffff);
    let outer_i: i32 = i32(pack2x16float(vec2(0, 1)));
    let pack_float_to_unorm2x16 = vec2<f32>(0.25, 0.75);
    let unshadowed = pack2x16unorm(pack_float_to_unorm2x16);
    out_buf[0u] = inferred_f2 + inferred_f4 + u4s + vec4<f32>(
        uu.x + us.y + abs_u.x + abs_u4.w,
        f32(inferred_u.x + arg_f2 + arg_f4 + unshadowed) + f32(outer_i),
        0.0,
        1.0,
    );
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile pack/unpack MSL");
    for forbidden in [
        "pack2x16float",
        "unpack2x16float",
        "pack2x16unorm",
        "unpack2x16unorm",
        "pack2x16snorm",
        "unpack2x16snorm",
        "pack4x8unorm",
        "unpack4x8unorm",
        "pack4x8snorm",
        "unpack4x8snorm",
    ] {
        assert!(
            !out.source.contains(forbidden),
            "untranslated WGSL builtin `{forbidden}` in MSL:\n{}",
            out.source
        );
    }
    for expected in [
        "const auto pf = as_type<uint>(half2(v2));",
        "const auto uf = float2(as_type<half2>(pf));",
        "const auto pu = metal::pack_float_to_unorm2x16(v2);",
        "const auto uu = metal::unpack_unorm2x16_to_float(pu);",
        "const auto ps = metal::pack_float_to_snorm2x16(v2);",
        "const auto us = metal::unpack_snorm2x16_to_float(ps);",
        "const auto p4u = metal::pack_float_to_unorm4x8(v4);",
        "const auto u4u = metal::unpack_unorm4x8_to_float(p4u);",
        "const auto p4s = metal::pack_float_to_snorm4x8(v4);",
        "const auto u4s = metal::unpack_snorm4x8_to_float(p4s);",
        "const auto inferred_u = uint2(pf, 0);",
        "const auto inferred_f2 = float4(uf, 0, 1);",
        "const auto inferred_f4 = (u4u + float4(0));",
        "const auto arg_f2 = metal::pack_float_to_unorm2x16(float2(0, 1));",
        "const auto arg_f4 = metal::pack_float_to_snorm4x8(float4(0, 1, (-1), 0));",
        "const auto abs_u = float2(as_type<half2>(uint(3154130944)));",
        "const auto abs_u4 = metal::unpack_unorm4x8_to_float(uint(4294967295));",
        "const int outer_i = int(as_type<uint>(half2(float2(0, 1))));",
        "const auto unshadowed = metal::pack_float_to_unorm2x16(pack_float_to_unorm2x16);",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    verify_msl_with_xcrun("issue_13285_pack_unpack", &out.source);
}

#[test]
fn user_declarations_shadow_pack_and_unpack_builtins() {
    let src = r#"
fn pack2x16float(x: f32) -> f32 { return x; }
struct unpack2x16float { x: u32 }
alias pack4x8unorm = u32;

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    let a = pack2x16float(1.5);
    let s = unpack2x16float(7u);
    let c = pack4x8unorm(9u);
    let v = vec2(a, 0);
    return vec4<f32>(v.x, v.y, f32(s.x + c), 1.0);
}
"#;
    let out = compile_to_msl(src, &MslOptions::default()).expect("compile shadowed pack builtins");
    for forbidden in ["as_type<uint>(half2(", "float2(as_type<half2>(", "pack_float_to_unorm4x8"] {
        assert!(
            !out.source.contains(forbidden),
            "shadowed pack/unpack builtin must not emit `{forbidden}`:\n{}",
            out.source
        );
    }
    for expected in [
        "const auto a = pack2x16float(1.5f);",
        "const auto s = unpack2x16float{7u};",
        "const auto c = uint(9u);",
        "const auto v = float2(a, 0);",
    ] {
        assert!(out.source.contains(expected), "missing `{expected}` in MSL:\n{}", out.source);
    }
    verify_msl_with_xcrun("issue_13285_shadowed_pack_unpack", &out.source);
}
