//! Regression tests for WGSL texture builtin return types (`#8350`, `#8351`), HLSL typed/array
//! texture lowering, and typed SPIR-V `textureLoad` / `textureGather` emission.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::wgsl::tests::{verify_hlsl_with_fxc, verify_spirv_with_spirv_val};
use crate::wgsl::{
    HlslOptions, MslOptions, SpvOptions, compile_to_hlsl, compile_to_msl, compile_to_spv,
    parse_and_validate,
};

const OP_TYPE_INT: u16 = 21;
const OP_TYPE_VECTOR: u16 = 23;
const OP_TYPE_IMAGE: u16 = 25;
const OP_IMAGE_FETCH: u16 = 95;
const OP_IMAGE_GATHER: u16 = 96;

/// Verifies `target_op` (`OpImageFetch` / `OpImageGather`) returns `vec4` of a 32-bit integer
/// with `expected_signedness` (`0` = `u32`, `1` = `i32`), matching an emitted `OpTypeImage`.
fn assert_spv_image_int_result(words: &[u32], target_op: u16, expected_signedness: u32) {
    assert!(words.len() >= 5, "SPIR-V stream too short");
    let mut ints: HashMap<u32, (u32, u32)> = HashMap::new();
    let mut vecs: HashMap<u32, (u32, u32)> = HashMap::new();
    let mut img_elems: Vec<u32> = Vec::new();
    let mut op_res_tys: Vec<u32> = Vec::new();
    let mut i = 5;
    while i < words.len() {
        let count = (words[i] >> 16) as usize;
        let op = (words[i] & 0xffff) as u16;
        assert!(count >= 1 && i + count <= words.len(), "malformed SPIR-V instruction at {i}");
        match op {
            OP_TYPE_INT if count >= 4 => {
                ints.insert(words[i + 1], (words[i + 2], words[i + 3]));
            }
            OP_TYPE_VECTOR if count >= 4 => {
                vecs.insert(words[i + 1], (words[i + 2], words[i + 3]));
            }
            OP_TYPE_IMAGE if count >= 3 => {
                img_elems.push(words[i + 2]);
            }
            _ if op == target_op && count >= 3 => {
                op_res_tys.push(words[i + 1]);
            }
            _ => {}
        }
        i += count;
    }
    assert!(
        img_elems.iter().any(|id| ints.get(id) == Some(&(32, expected_signedness))),
        "expected OpTypeImage with 32-bit int signedness {expected_signedness}"
    );
    assert!(!op_res_tys.is_empty(), "expected opcode {target_op} in SPIR-V");
    for res_ty in op_res_tys {
        let &(elem, width) = vecs.get(&res_ty).expect("result type must be OpTypeVector");
        assert_eq!(width, 4);
        assert_eq!(ints.get(&elem), Some(&(32, expected_signedness)));
    }
}

#[test]
fn issue_8350_depth_compare_level_returns_f32_and_lowers_array_hlsl() {
    let src = r#"
@group(0) @binding(0) var t : texture_depth_2d_array;
@group(0) @binding(1) var s : sampler_comparison;
fn shadow(uv : vec2<f32>) -> f32 { return textureSampleCompareLevel(t, s, uv, 0, 0.5); }
@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(shadow(vec2<f32>(0.5))); }
"#;
    parse_and_validate(src).expect("#8350 repro must validate");
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("#8350 HLSL");
    assert!(hlsl.source.contains("Texture2DArray<float>"), "HLSL:\n{}", hlsl.source);
    assert!(
        hlsl.source.contains("SampleCmpLevelZero(s, float3(uv, (float)(0)), 0.5)"),
        "HLSL:\n{}",
        hlsl.source
    );
    verify_hlsl_with_fxc("issue_8350_depth_compare_level", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn issue_8351_texture_load_u32_validates_and_lowers_all_backends() {
    let src = r#"
@group(0) @binding(0) var t : texture_2d<u32>;
fn first(v : vec4<u32>) -> u32 { return v.x; }
@fragment fn fs(@builtin(position) p : vec4<f32>) -> @location(0) vec4<f32> {
    let v = textureLoad(t, vec2<i32>(p.xy), 0);
    return vec4<f32>(f32(first(v)));
}
"#;
    parse_and_validate(src).expect("#8351 repro must validate");
    let msl = compile_to_msl(src, &MslOptions::default()).expect("#8351 MSL");
    assert!(msl.source.contains("texture2d<uint>"), "MSL:\n{}", msl.source);

    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("#8351 HLSL");
    assert!(hlsl.source.contains("Texture2D<uint4>"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const uint4"), "HLSL:\n{}", hlsl.source);
    verify_hlsl_with_fxc("issue_8351_texture_load_u32", &hlsl.source, &hlsl.entry_points);

    let spv = compile_to_spv(src, &SpvOptions::default()).expect("#8351 SPIR-V");
    assert_spv_image_int_result(&spv, OP_IMAGE_FETCH, 0);
    verify_spirv_with_spirv_val("issue_8351_texture_load_u32", &spv);
}

#[test]
fn texture_builtin_return_type_mismatches_are_rejected() {
    let cases = [
        (
            "textureSampleCompare_as_vec4",
            "let bad: vec4<f32> = textureSampleCompare(depth_tex, cmp_smp, uv, 0.5);",
        ),
        (
            "textureSampleCompareLevel_as_vec4",
            "let bad: vec4<f32> = textureSampleCompareLevel(depth_tex, cmp_smp, uv, 0.5);",
        ),
        (
            "textureLoad_u32_as_vec4f",
            "let bad: vec4<f32> = textureLoad(tex_u32, vec2<i32>(0, 0), 0);",
        ),
        (
            "textureLoad_i32_as_vec4f",
            "let bad: vec4<f32> = textureLoad(tex_i32, vec2<i32>(0, 0), 0);",
        ),
        (
            "textureLoad_depth_as_vec4f",
            "let bad: vec4<f32> = textureLoad(depth_tex, vec2<i32>(0, 0), 0);",
        ),
        (
            "textureLoad_storage_u32_as_vec4f",
            "let bad: vec4<f32> = textureLoad(storage_u32, vec2<i32>(0, 0));",
        ),
        (
            "textureGather_u32_as_vec4f",
            "let bad: vec4<f32> = textureGather(0, tex_u32, smp, uv);",
        ),
        (
            "textureGatherCompare_as_f32",
            "let bad: f32 = textureGatherCompare(depth_tex, cmp_smp, uv, 0.5);",
        ),
    ];
    for (label, stmt) in cases {
        let src = format!(
            r#"
@group(0) @binding(0) var depth_tex: texture_depth_2d;
@group(0) @binding(1) var tex_u32: texture_2d<u32>;
@group(0) @binding(2) var tex_i32: texture_2d<i32>;
@group(0) @binding(3) var storage_u32: texture_storage_2d<r32uint, read>;
@group(0) @binding(4) var smp: sampler;
@group(0) @binding(5) var cmp_smp: sampler_comparison;
@fragment fn fs() -> @location(0) vec4<f32> {{
    let uv = vec2<f32>(0.5, 0.5);
    {stmt}
    _ = bad;
    return vec4<f32>(0.0);
}}
"#
        );
        let err = parse_and_validate(&src)
            .expect_err(&format!("expected type mismatch error for {label}"));
        assert!(
            err.message.contains("initializer type mismatch"),
            "unexpected error for {label}: {err}"
        );
    }
}

#[test]
fn texture_load_and_array_sampling_lower_typed_hlsl_and_pass_fxc() {
    let src = r#"
@group(0) @binding(0) var ti: texture_2d<i32>;
@group(0) @binding(1) var tf: texture_2d<f32>;
@group(0) @binding(2) var ta_u: texture_2d_array<u32>;
@group(0) @binding(3) var ta_f: texture_2d_array<f32>;
@group(0) @binding(4) var d2: texture_depth_2d;
@group(0) @binding(5) var da: texture_depth_2d_array;
@group(0) @binding(6) var smp: sampler;
@group(0) @binding(7) var cmp: sampler_comparison;

fn load_arr_param(t: texture_2d_array<u32>, c: vec2<i32>, layer: i32) -> u32 {
    let v = textureLoad(t, c, layer, 0);
    return v.x;
}

@fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let c = vec2<i32>(1, 2);
    let vi: vec4<i32> = textureLoad(ti, c, 0);
    let vf: vec4<f32> = textureLoad(tf, c, 0);
    let vu = textureLoad(ta_u, c, 1, 0);
    let vp = load_arr_param(ta_u, c, 0);
    let dz = textureLoad(d2, c, 0);
    let s0 = textureSample(ta_f, smp, uv, 1, vec2<i32>(1, -1));
    let s1 = textureSampleBias(ta_f, smp, uv, 0, 0.25);
    let s2 = textureSampleLevel(ta_f, smp, uv, 1, 0.0, vec2<i32>(-1, 0));
    let s3 = textureSampleGrad(ta_f, smp, uv, 0, vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0));
    let c0 = textureSampleCompare(d2, cmp, uv, 0.5);
    let c1 = textureSampleCompare(da, cmp, uv, 1, 0.5, vec2<i32>(1, 0));
    let sum = vf + s0 + s1 + s2 + s3;
    return vec4<f32>(sum.x + f32(vi.x) + f32(vu.y + vp), dz, c0, c1);
}
"#;
    parse_and_validate(src).expect("typed textureLoad/array sample shader must validate");
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile HLSL");
    for needle in [
        "Texture2D<int4> ti",
        "Texture2DArray<uint4> ta_u",
        "Texture2DArray<float4> ta_f",
        "Texture2D<float> d2",
        "Texture2DArray<float> da",
        "const uint4 vu = ta_u.Load(int4(c, (int)(1), (int)(0)));",
        "const uint4 v = t.Load(int4(c, (int)(layer), (int)(0)));",
        "const float dz = d2.Load(int3(c, (int)(0)));",
        "ta_f.Sample(smp, float3(uv, (float)(1)), int2(1, (-1)))",
        "ta_f.SampleBias(smp, float3(uv, (float)(0)), 0.25)",
        "ta_f.SampleLevel(smp, float3(uv, (float)(1)), 0.0, int2((-1), 0))",
        "ta_f.SampleGrad(smp, float3(uv, (float)(0)), float2(1.0, 0.0), float2(0.0, 1.0))",
        "d2.SampleCmp(cmp, uv, 0.5)",
        "da.SampleCmp(cmp, float3(uv, (float)(1)), 0.5, int2(1, 0))",
    ] {
        assert!(hlsl.source.contains(needle), "missing `{needle}` in HLSL:\n{}", hlsl.source);
    }
    verify_hlsl_with_fxc("texture_load_and_array_sampling", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn storage_gather_cube_and_spirv_typed_textures() {
    let storage_and_cube = r#"
@group(0) @binding(0) var su: texture_storage_2d<r32uint, read>;
@group(0) @binding(1) var si: texture_storage_2d<r32sint, read>;
@group(0) @binding(2) var sf: texture_storage_2d<rgba8unorm, read>;
@group(0) @binding(3) var tc: texture_cube<f32>;
@group(0) @binding(4) var tca: texture_cube_array<f32>;
@group(0) @binding(5) var dc: texture_depth_cube;
@group(0) @binding(6) var tu: texture_2d<u32>;
@group(0) @binding(7) var tau: texture_2d_array<u32>;
@group(0) @binding(8) var d2: texture_depth_2d;
@group(0) @binding(9) var smp: sampler;
@group(0) @binding(10) var cmp: sampler_comparison;

@fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let c = vec2<i32>(0, 0);
    let lu: vec4<u32> = textureLoad(su, c);
    let li: vec4<i32> = textureLoad(si, c);
    let lf: vec4<f32> = textureLoad(sf, c);
    let lu_inf = textureLoad(su, c);
    let gu = textureGather(0, tu, smp, uv);
    let gau: vec4<u32> = textureGather(1, tau, smp, uv, 0);
    let gc: vec4<f32> = textureGather(0, tc, smp, vec3<f32>(uv, 1.0));
    let gd = textureGather(d2, smp, uv);
    let gdc: vec4<f32> = textureGatherCompare(d2, cmp, uv, 0.5);
    let sc = textureSample(tca, smp, vec3<f32>(uv, 1.0), 0);
    let sd = textureSampleCompare(dc, cmp, vec3<f32>(uv, 1.0), 0.5);
    return vec4<f32>(f32(lu.x + lu_inf.x + gu.x + gau.x), f32(li.x) + lf.x, gc.x + gd.x + gdc.x, sc.x + sd);
}
"#;
    parse_and_validate(storage_and_cube).expect("storage/gather/cube shader must validate");
    let hlsl = compile_to_hlsl(storage_and_cube, &HlslOptions::default()).expect("compile HLSL");
    for needle in [
        "RWTexture2D<uint4> su",
        "RWTexture2D<int4> si",
        "RWTexture2D<float4> sf",
        "TextureCube<float4> tc",
        "TextureCubeArray<float4> tca",
        "TextureCube<float> dc",
        "const uint4 lu_inf =",
        "const uint4 gu =",
        "const float4 gd =",
    ] {
        assert!(hlsl.source.contains(needle), "missing `{needle}` in HLSL:\n{}", hlsl.source);
    }

    let spv_i32_and_gather = r#"
@group(0) @binding(0) var ti: texture_2d<i32>;
@group(0) @binding(1) var smp: sampler;
@fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let a: vec4<i32> = textureLoad(ti, vec2<i32>(0, 0), 0);
    let b: vec4<i32> = textureGather(0, ti, smp, uv);
    return vec4<f32>(f32(a.x + b.y));
}
"#;
    let spv = compile_to_spv(spv_i32_and_gather, &SpvOptions::default()).expect("i32 SPIR-V");
    assert_spv_image_int_result(&spv, OP_IMAGE_FETCH, 1);
    assert_spv_image_int_result(&spv, OP_IMAGE_GATHER, 1);
    verify_spirv_with_spirv_val("spv_i32_load_and_gather", &spv);
}

#[test]
fn dx12_sampler_heap_emits_comparison_heap_and_passes_fxc() {
    let src = r#"
@group(0) @binding(0) var t_col: texture_2d<f32>;
@group(0) @binding(1) var t_dep: texture_depth_2d_array;
@group(0) @binding(2) var s_reg: sampler;
@group(0) @binding(3) var s_cmp: sampler_comparison;

fn shadow(uv: vec2<f32>) -> f32 {
    return textureSampleCompareLevel(t_dep, s_cmp, uv, 0, 0.5);
}

@fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let c = textureSample(t_col, s_reg, uv);
    let g = textureGatherCompare(t_dep, s_cmp, uv, 1, 0.5);
    return vec4<f32>(c.rgb * shadow(uv), g.x);
}
"#;
    let mut opts = HlslOptions::default();
    opts.resource_map.insert((0, 0), (0, 0));
    opts.resource_map.insert((0, 1), (0, 1));
    opts.sampler_index_buffers.insert(0, (0, 2));
    let hlsl = compile_to_hlsl(src, &opts).expect("compile DX12 heap comparison sampler HLSL");
    for needle in [
        "SamplerState _SamplerHeap[2048] : register(s0, space0);",
        "SamplerComparisonState _SamplerCmpHeap[2048] : register(s2048, space0);",
        "#define s_reg _SamplerHeap[_SamplerIdx_0[0]]",
        "#define s_cmp _SamplerCmpHeap[_SamplerIdx_0[1]]",
    ] {
        assert!(hlsl.source.contains(needle), "missing `{needle}` in HLSL:\n{}", hlsl.source);
    }
    verify_hlsl_with_fxc("dx12_sampler_heap_comparison", &hlsl.source, &hlsl.entry_points);

    let reg_only = r#"
@group(0) @binding(0) var t_col: texture_2d<f32>;
@group(0) @binding(1) var s_reg: sampler;
@fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return textureSample(t_col, s_reg, uv);
}
"#;
    let mut reg_opts = HlslOptions::default();
    reg_opts.resource_map.insert((0, 0), (0, 0));
    reg_opts.sampler_index_buffers.insert(0, (0, 1));
    let reg_hlsl = compile_to_hlsl(reg_only, &reg_opts).expect("compile regular heap HLSL");
    assert!(
        !reg_hlsl.source.contains("_SamplerCmpHeap"),
        "unexpected _SamplerCmpHeap without comparison sampler:\n{}",
        reg_hlsl.source
    );
}

#[test]
fn texture_gather_cube_array_and_3d_load_pass_fxc() {
    let src = r#"
const CH_B: u32 = 2u;

@group(0) @binding(0) var t2u: texture_2d<u32>;
@group(0) @binding(1) var t2i: texture_2d<i32>;
@group(0) @binding(2) var t2a: texture_2d_array<f32>;
@group(0) @binding(3) var tc: texture_cube<f32>;
@group(0) @binding(4) var tca: texture_cube_array<f32>;
@group(0) @binding(5) var t3: texture_3d<f32>;
@group(0) @binding(6) var d2: texture_depth_2d;
@group(0) @binding(7) var da: texture_depth_2d_array;
@group(0) @binding(8) var dc: texture_depth_cube;
@group(0) @binding(9) var smp: sampler;
@group(0) @binding(10) var cmp: sampler_comparison;

@fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let dir = vec3<f32>(uv, 1.0);
    let g0 = textureGather(0, t2u, smp, uv);
    let g1 = textureGather(1u, t2i, smp, uv, vec2<i32>(1, -1));
    let g2 = textureGather(CH_B, t2a, smp, uv, 1, vec2<i32>(-1, 0));
    let g3 = textureGather(3, tc, smp, dir);
    let g4 = textureGather(0, tca, smp, dir, 2);
    let gd2 = textureGather(d2, smp, uv);
    let gda = textureGather(da, smp, uv, 1);
    let gdc = textureGather(dc, smp, dir);
    let c2 = textureGatherCompare(d2, cmp, uv, 0.5, vec2<i32>(1, 0));
    let ca = textureGatherCompare(da, cmp, uv, 1, 0.5);
    let cc = textureGatherCompare(dc, cmp, dir, 0.5);
    let s0 = textureSample(tca, smp, dir, 1);
    let s1 = textureSampleLevel(tca, smp, dir, 1, 0.0);
    let v3 = textureLoad(t3, vec3<i32>(1, 2, 3), 0);
    return vec4<f32>(
        f32(g0.x) + f32(g1.y) + g2.z + g3.w,
        g4.x + gd2.y + gda.z + gdc.w,
        c2.x + ca.y + cc.z + s0.w,
        s1.x + v3.y
    );
}
"#;
    parse_and_validate(src).expect("gather/cube_array/3d shader must validate");
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile HLSL");
    for needle in [
        "const uint4 g0 = t2u.GatherRed(smp, uv);",
        "const int4 g1 = t2i.GatherGreen(smp, uv, int2(1, (-1)));",
        "t2a.GatherBlue(smp, float3(uv, (float)(1)), int2((-1), 0))",
        "tc.GatherAlpha(smp, dir)",
        "tca.GatherRed(smp, float4(dir, (float)(2)))",
        "const float4 gd2 = d2.GatherRed(smp, uv);",
        "da.GatherRed(smp, float3(uv, (float)(1)))",
        "dc.GatherRed(smp, dir)",
        "d2.GatherCmpRed(cmp, uv, 0.5, int2(1, 0))",
        "da.GatherCmpRed(cmp, float3(uv, (float)(1)), 0.5)",
        "dc.GatherCmpRed(cmp, dir, 0.5)",
        "tca.Sample(smp, float4(dir, (float)(1)))",
        "tca.SampleLevel(smp, float4(dir, (float)(1)), 0.0)",
        "t3.Load(int4(int3(1, 2, 3), (int)(0)))",
    ] {
        assert!(hlsl.source.contains(needle), "missing `{needle}` in HLSL:\n{}", hlsl.source);
    }
    verify_hlsl_with_fxc("texture_gather_cube_array_and_3d_load", &hlsl.source, &hlsl.entry_points);

    let bad_comp = r#"
@group(0) @binding(0) var t: texture_2d<f32>;
@group(0) @binding(1) var s: sampler;
@fragment fn fs() -> @location(0) vec4<f32> {
    return textureGather(4, t, s, vec2<f32>(0.5, 0.5));
}
"#;
    if let Ok(bad_hlsl) = compile_to_hlsl(bad_comp, &HlslOptions::default()) {
        assert!(!bad_hlsl.source.contains("GatherRed"), "out-of-range channel must not map to GatherRed:\n{}", bad_hlsl.source);
    }
}

#[test]
fn multisampled_2d_hlsl_and_spirv() {
    let hlsl_src = r#"
alias MsU32 = texture_multisampled_2d<u32>;
@group(0) @binding(0) var ms_f: texture_multisampled_2d<f32>;
@group(0) @binding(1) var ms_u: MsU32;

fn read_ms(t: texture_multisampled_2d<u32>, c: vec2<i32>, s: i32) -> u32 {
    let v = textureLoad(t, c, s);
    return v.x;
}

@fragment fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let c = vec2<i32>(p.xy);
    let vf = textureLoad(ms_f, c, 0);
    let vu = read_ms(ms_u, c, 1);
    return vec4<f32>(vf.rgb, f32(vu));
}
"#;
    parse_and_validate(hlsl_src).expect("multisampled 2D shader must validate");
    let hlsl = compile_to_hlsl(hlsl_src, &HlslOptions::default()).expect("compile MS HLSL");
    for needle in [
        "Texture2DMS<float4> ms_f",
        "Texture2DMS<uint4> ms_u",
        "uint read_ms(Texture2DMS<uint4> t",
        "const uint4 v = t.Load(int2(c), (int)(s));",
        "const float4 vf = ms_f.Load(int2(c), (int)(0));",
    ] {
        assert!(hlsl.source.contains(needle), "missing `{needle}` in HLSL:\n{}", hlsl.source);
    }
    verify_hlsl_with_fxc("multisampled_2d_load", &hlsl.source, &hlsl.entry_points);

    let spv_src = r#"
@group(0) @binding(0) var ms_u: texture_multisampled_2d<u32>;
fn read_ms(t: texture_multisampled_2d<u32>, c: vec2<i32>, s: i32) -> u32 {
    return textureLoad(t, c, s).x;
}
@fragment fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = textureDimensions(ms_u);
    let c = vec2<i32>(p.xy);
    let v = read_ms(ms_u, c, 1) + textureLoad(ms_u, c, 0).y + dims.x;
    return vec4<f32>(f32(v));
}
"#;
    let spv = compile_to_spv(spv_src, &SpvOptions::default()).expect("compile MS SPIR-V");
    assert_spv_image_int_result(&spv, OP_IMAGE_FETCH, 0);
    let mut saw_ms_image = false;
    let mut saw_sample_fetch = false;
    let mut saw_query_size = false;
    let mut i = 5;
    while i < spv.len() {
        let count = (spv[i] >> 16) as usize;
        let op = (spv[i] & 0xffff) as u16;
        match op {
            OP_TYPE_IMAGE if count >= 7 && spv[i + 6] == 1 => saw_ms_image = true,
            OP_IMAGE_FETCH if count >= 6 => {
                assert_eq!(spv[i + 5], 0x40, "MS OpImageFetch must use Sample mask 0x40");
                saw_sample_fetch = true;
            }
            104 => saw_query_size = true, // OpImageQuerySize
            _ => {}
        }
        i += count;
    }
    assert!(saw_ms_image, "expected OpTypeImage with MS=1");
    assert!(saw_sample_fetch, "expected OpImageFetch with Sample operand");
    assert!(saw_query_size, "expected OpImageQuerySize for MS texture");
    verify_spirv_with_spirv_val("multisampled_2d_load", &spv);
}
