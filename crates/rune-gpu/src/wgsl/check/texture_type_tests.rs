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
#[test]
fn issue_8354_depth_multisampled_2d_and_frag_depth_hlsl_and_spirv() {
    let hlsl_src = r#"
alias DepthMs = texture_depth_multisampled_2d;
@group(0) @binding(0) var d_ms: texture_depth_multisampled_2d;
@group(0) @binding(1) var d_alias: DepthMs;
@group(0) @binding(2) var d_ca: texture_depth_cube_array;

struct FragOut {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
    @builtin(sample_mask) mask: u32,
};

fn read_depth_ms(t: texture_depth_multisampled_2d, c: vec2<i32>, s: i32) -> f32 {
    let d = textureLoad(t, c, s);
    return d;
}

@fragment fn fs(
    @builtin(position) p: vec4<f32>,
    @builtin(sample_index) si: u32,
) -> FragOut {
    let c = vec2<i32>(p.xy);
    let d0: f32 = textureLoad(d_ms, c, 0);
    let d1 = read_depth_ms(d_alias, c, i32(si));
    let n: u32 = textureNumSamples(d_ms);
    let dims: vec2<u32> = textureDimensions(d_ms);
    let ca_dims: vec2<u32> = textureDimensions(d_ca);
    var o: FragOut;
    o.color = vec4<f32>(d0, d1, f32(n), f32(dims.x + ca_dims.x));
    o.depth = d0 * 0.5 + d1 * 0.5;
    o.mask = 1u;
    return o;
}

@fragment fn fs_depth(@builtin(position) p: vec4<f32>) -> @builtin(frag_depth) f32 {
    return textureLoad(d_ms, vec2<i32>(p.xy), 0);
}
"#;
    parse_and_validate(hlsl_src).expect("#8354 HLSL shader must validate");
    let hlsl = compile_to_hlsl(hlsl_src, &HlslOptions::default()).expect("#8354 HLSL compile");
    for needle in [
        "Texture2DMS<float> d_ms",
        "Texture2DMS<float> d_alias",
        "TextureCubeArray<float> d_ca",
        "float depth : SV_Depth;",
        "uint mask : SV_Coverage;",
        "uint si : SV_SampleIndex",
        "float read_depth_ms(Texture2DMS<float> t, int2 c, int s)",
        "const float d = t.Load(int2(c), (int)(s));",
        "const float d0 = d_ms.Load(int2(c), (int)(0));",
        "uint _rune_tex_num_samples(Texture2DMS<float> t)",
        "_rune_tex_num_samples(d_ms)",
        "_rune_tex_dims_2d(d_ms)",
        ") : SV_Depth {",
    ] {
        assert!(hlsl.source.contains(needle), "missing `{needle}` in HLSL:\n{}", hlsl.source);
    }
    verify_hlsl_with_fxc("issue_8354_depth_ms_2d", &hlsl.source, &hlsl.entry_points);

    let spv_src = r#"
alias DepthMs = texture_depth_multisampled_2d;
@group(0) @binding(0) var d_ms: DepthMs;
@group(0) @binding(1) var d_2d: texture_depth_2d;
@group(0) @binding(2) var d_arr: texture_depth_2d_array;

struct FragOut {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

fn read_depth_ms(t: texture_depth_multisampled_2d, c: vec2<i32>, s: i32) -> f32 {
    return textureLoad(t, c, s);
}

fn read_depth_arr(t: texture_depth_2d_array, c: vec2<i32>, layer: i32) -> f32 {
    return textureLoad(t, c, layer, 0);
}

@fragment fn fs(@builtin(position) p: vec4<f32>) -> FragOut {
    let c = vec2<i32>(p.xy);
    let d0: f32 = read_depth_ms(d_ms, c, 0);
    let d1: f32 = textureLoad(d_2d, c, 0);
    let d2: f32 = read_depth_arr(d_arr, c, 1);
    let n: u32 = textureNumSamples(d_ms);
    let dims: vec2<u32> = textureDimensions(d_ms);
    let adims: vec2<u32> = textureDimensions(d_arr, 0);
    var o: FragOut;
    o.color = vec4<f32>(d1, d2, f32(n), f32(dims.x + adims.x));
    o.depth = d0;
    return o;
}
"#;
    let spv = compile_to_spv(spv_src, &SpvOptions::default()).expect("#8354 SPIR-V compile");
    let mut f32_ids: Vec<u32> = Vec::new();
    let mut u32_ids: Vec<u32> = Vec::new();
    let mut vecs: HashMap<u32, (u32, u32)> = HashMap::new();
    let mut fetches: Vec<(u32, u32, u32)> = Vec::new();
    let mut extracts: Vec<(u32, u32, u32)> = Vec::new();
    let (mut saw_depth_ms, mut saw_depth_2d, mut saw_depth_arr) = (false, false, false);
    let (mut saw_query_cap, mut saw_query_size, mut saw_query_samples) = (false, false, false);
    let (mut saw_frag_depth_bi, mut saw_depth_replacing) = (false, false);
    let mut i = 5;
    while i < spv.len() {
        let count = (spv[i] >> 16) as usize;
        let op = (spv[i] & 0xffff) as u16;
        assert!(count >= 1 && i + count <= spv.len(), "malformed SPIR-V instruction at {i}");
        match op {
            16 if count >= 3 && spv[i + 2] == 12 => saw_depth_replacing = true, // OpExecutionMode DepthReplacing
            17 if count >= 2 && spv[i + 1] == 50 => saw_query_cap = true, // OpCapability ImageQuery
            OP_TYPE_INT if count >= 4 && spv[i + 2] == 32 && spv[i + 3] == 0 => {
                u32_ids.push(spv[i + 1]);
            }
            22 if count >= 3 && spv[i + 2] == 32 => f32_ids.push(spv[i + 1]), // OpTypeFloat 32
            OP_TYPE_VECTOR if count >= 4 => {
                vecs.insert(spv[i + 1], (spv[i + 2], spv[i + 3]));
            }
            OP_TYPE_IMAGE if count >= 9 && spv[i + 3] == 1 && spv[i + 4] == 1 && spv[i + 7] == 1 && spv[i + 8] == 0 => {
                assert!(f32_ids.contains(&spv[i + 2]), "depth image sampled type must be f32");
                match (spv[i + 5], spv[i + 6]) {
                    (0, 1) => saw_depth_ms = true,
                    (0, 0) => saw_depth_2d = true,
                    (1, 0) => saw_depth_arr = true,
                    _ => {}
                }
            }
            71 if count >= 4 && spv[i + 2] == 11 && spv[i + 3] == 22 => saw_frag_depth_bi = true, // BuiltIn FragDepth
            81 if count >= 5 => extracts.push((spv[i + 1], spv[i + 3], spv[i + 4])), // OpCompositeExtract
            OP_IMAGE_FETCH if count >= 6 => fetches.push((spv[i + 1], spv[i + 2], spv[i + 5])),
            104 if count >= 4 => saw_query_size = true, // OpImageQuerySize
            107 if count >= 4 => {
                assert!(u32_ids.contains(&spv[i + 1]), "OpImageQuerySamples result must be u32");
                saw_query_samples = true;
            }
            _ => {}
        }
        i += count;
    }
    assert!(saw_depth_ms, "expected depth OpTypeImage (Depth=1, Arrayed=0, MS=1)");
    assert!(saw_depth_2d, "expected depth OpTypeImage (Depth=1, Arrayed=0, MS=0)");
    assert!(saw_depth_arr, "expected depth OpTypeImage (Depth=1, Arrayed=1, MS=0)");
    assert!(saw_query_cap && saw_query_size && saw_query_samples, "expected ImageQuery, OpImageQuerySize, OpImageQuerySamples");
    assert!(saw_frag_depth_bi && saw_depth_replacing, "expected BuiltIn FragDepth and DepthReplacing");
    assert_eq!(fetches.len(), 3, "expected 3 depth OpImageFetch instructions");
    let mut saw_sample_mask = false;
    let mut saw_lod_mask = false;
    for (res_ty, res_id, mask) in fetches {
        let &(elem, width) = vecs.get(&res_ty).expect("depth OpImageFetch must return vec4<f32>");
        assert_eq!(width, 4);
        assert!(f32_ids.contains(&elem));
        if mask == 0x40 { saw_sample_mask = true; }
        if mask == 0x02 { saw_lod_mask = true; }
        assert!(
            extracts.iter().any(|&(et, cid, idx)| cid == res_id && idx == 0 && f32_ids.contains(&et)),
            "depth OpImageFetch must be followed by OpCompositeExtract component 0 -> f32"
        );
    }
    assert!(saw_sample_mask && saw_lod_mask, "expected both Sample (0x40) and Lod (0x02) fetches");
    verify_spirv_with_spirv_val("issue_8354_depth_ms_2d", &spv);

    let single_src = r#"
@group(0) @binding(0) var d_ms: texture_depth_multisampled_2d;
@fragment fn fs_depth(@builtin(position) p: vec4<f32>) -> @builtin(frag_depth) f32 {
    return textureLoad(d_ms, vec2<i32>(p.xy), 0);
}
"#;
    let single_spv = compile_to_spv(single_src, &SpvOptions::default()).expect("single frag_depth SPIR-V");
    let has_exec_mode = |words: &[u32], mode: u32| {
        let mut idx = 5;
        while idx < words.len() {
            let count = (words[idx] >> 16) as usize;
            if (words[idx] & 0xffff) as u16 == 16 && count >= 3 && words[idx + 2] == mode {
                return true;
            }
            idx += count;
        }
        false
    };
    assert!(has_exec_mode(&single_spv, 12), "standalone frag_depth must emit DepthReplacing");
    verify_spirv_with_spirv_val("issue_8354_standalone_frag_depth", &single_spv);

    let plain_spv = compile_to_spv(
        "@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }",
        &SpvOptions::default(),
    )
    .expect("plain fragment SPIR-V");
    assert!(!has_exec_mode(&plain_spv, 12), "fragment without frag_depth must not emit DepthReplacing");
}

#[test]
fn depth_multisampled_2d_rejects_sampling_mip_dims_and_type_confusion() {
    let preamble = r#"
alias DepthMs = texture_depth_multisampled_2d;
alias ColorMs = texture_multisampled_2d<f32>;
@group(0) @binding(0) var d_ms: DepthMs;
@group(0) @binding(1) var d_2d: texture_depth_2d;
@group(0) @binding(2) var c_ms: ColorMs;
@group(0) @binding(3) var c_2d: texture_2d<f32>;
@group(0) @binding(4) var smp: sampler;
@group(0) @binding(5) var cmp: sampler_comparison;
fn take_d2(t: texture_depth_2d) -> f32 { return textureLoad(t, vec2<i32>(0, 0), 0); }
fn take_dms(t: texture_depth_multisampled_2d) -> f32 { return textureLoad(t, vec2<i32>(0, 0), 0); }
fn take_c2(t: texture_2d<f32>) -> vec4<f32> { return textureLoad(t, vec2<i32>(0, 0), 0); }
fn take_cms(t: texture_multisampled_2d<f32>) -> vec4<f32> { return textureLoad(t, vec2<i32>(0, 0), 0); }
"#;
    let control = format!(
        "{preamble}@fragment fn fs() -> @location(0) vec4<f32> {{\n\
         let d: f32 = textureLoad(d_ms, vec2<i32>(0, 0), 0);\n\
         let c: vec4<f32> = textureLoad(c_ms, vec2<i32>(0, 0), 0);\n\
         let n: u32 = textureNumSamples(d_ms) + textureNumSamples(c_ms);\n\
         let sz: vec2<u32> = textureDimensions(d_ms) + textureDimensions(c_ms);\n\
         let ok = take_dms(d_ms) + take_d2(d_2d) + d + c.x + f32(n + sz.x) + take_cms(c_ms).x + take_c2(c_2d).x;\n\
         return vec4<f32>(ok);\n}}"
    );
    parse_and_validate(&control).expect("control MS shader must validate");

    let cases = [
        ("sample_dms", "let bad = textureSample(d_ms, smp, uv);", "multisampled"),
        ("sample_bias_cms", "let bad = textureSampleBias(c_ms, smp, uv, 0.0);", "multisampled"),
        ("sample_level_dms", "let bad = textureSampleLevel(d_ms, smp, uv, 0);", "multisampled"),
        ("sample_grad_cms", "let bad = textureSampleGrad(c_ms, smp, uv, uv, uv);", "multisampled"),
        ("sample_cmp_dms", "let bad = textureSampleCompare(d_ms, cmp, uv, 0.5);", "multisampled"),
        ("sample_cmp_level_dms", "let bad = textureSampleCompareLevel(d_ms, cmp, uv, 0.5);", "multisampled"),
        ("sample_clamp_cms", "let bad = textureSampleBaseClampToEdge(c_ms, smp, uv);", "multisampled"),
        ("gather_cmp_dms", "let bad = textureGatherCompare(d_ms, cmp, uv, 0.5);", "multisampled"),
        ("gather_dms", "let bad = textureGather(d_ms, smp, uv);", "multisampled"),
        ("gather_cms", "let bad = textureGather(0, c_ms, smp, uv);", "multisampled"),
        ("dims_dms_level", "let bad = textureDimensions(d_ms, 0);", "multisampled"),
        ("dims_cms_level", "let bad = textureDimensions(c_ms, 0);", "multisampled"),
        ("num_samples_d2", "let bad = textureNumSamples(d_2d);", "multisampled"),
        ("num_samples_c2", "let bad = textureNumSamples(c_2d);", "multisampled"),
        ("num_samples_arity_0", "let bad = textureNumSamples();", "expects 1 argument"),
        ("num_samples_arity_2", "let bad = textureNumSamples(d_ms, 0);", "expects 1 argument"),
        ("pass_dms_to_d2", "let bad = take_d2(d_ms);", "type mismatch"),
        ("pass_d2_to_dms", "let bad = take_dms(d_2d);", "type mismatch"),
        ("pass_cms_to_c2", "let bad = take_c2(c_ms);", "type mismatch"),
        ("pass_c2_to_cms", "let bad = take_cms(c_2d);", "type mismatch"),
        ("pass_dms_to_cms", "let bad = take_cms(d_ms);", "type mismatch"),
        ("load_dms_as_vec4", "let bad: vec4<f32> = textureLoad(d_ms, vec2<i32>(0, 0), 0);", "initializer type mismatch"),
    ];
    for (label, stmt, expected) in cases {
        let src = format!(
            "{preamble}@fragment fn fs() -> @location(0) vec4<f32> {{\n\
             let uv = vec2<f32>(0.5, 0.5);\n{stmt}\n_ = bad;\nreturn vec4<f32>(0.0);\n}}"
        );
        let err = parse_and_validate(&src).expect_err(&format!("{label} must be rejected"));
        assert!(err.message.contains(expected), "{label}: expected `{expected}` in: {err}");
    }

    let param_sample = format!(
        "{preamble}fn bad_sample(t: texture_depth_multisampled_2d) -> f32 {{\n\
         return textureSample(t, smp, vec2<f32>(0.5, 0.5));\n}}\n\
         @fragment fn fs() -> @location(0) vec4<f32> {{ return vec4<f32>(bad_sample(d_ms)); }}"
    );
    let err = parse_and_validate(&param_sample).expect_err("sampling MS helper param must fail");
    assert!(err.message.contains("multisampled"), "unexpected error: {err}");
}

#[test]
fn let_alias_preserves_ms_and_arrayed_depth_in_spirv() {
    let src = r#"
@group(0) @binding(0) var d_ms: texture_depth_multisampled_2d;
@group(0) @binding(1) var c_ms: texture_multisampled_2d<f32>;
@group(0) @binding(2) var d_arr: texture_depth_2d_array;
fn read_ms(p: texture_depth_multisampled_2d) -> f32 {
    let a = p;
    return textureLoad(a, vec2<i32>(0, 0), 0);
}
@fragment fn fs() -> @location(0) vec4<f32> {
    let t = d_ms;
    let t2 = t;
    let n: u32 = textureNumSamples(t2);
    let v: f32 = textureLoad(t2, vec2<i32>(0, 0), 0);
    let h: f32 = read_ms(t2);
    let cm = c_ms;
    let cn: u32 = textureNumSamples(cm);
    let cv: vec4<f32> = textureLoad(cm, vec2<i32>(0, 0), 0);
    let da = d_arr;
    let dv: f32 = textureLoad(da, vec2<i32>(0, 0), 1, 0);
    return vec4<f32>(v + h, cv.x, dv, f32(n + cn));
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("let-aliased MS/arrayed depth SPIR-V");
    let (mut query_samples, mut sample_fetches, mut lod_fetches) = (0usize, 0usize, 0usize);
    let mut i = 5;
    while i < spv.len() {
        let count = (spv[i] >> 16) as usize;
        match (spv[i] & 0xffff) as u16 {
            OP_IMAGE_FETCH if count >= 6 && spv[i + 5] == 0x40 => sample_fetches += 1,
            OP_IMAGE_FETCH if count >= 6 && spv[i + 5] == 0x02 => lod_fetches += 1,
            107 if count >= 4 => query_samples += 1, // OpImageQuerySamples
            _ => {}
        }
        i += count;
    }
    assert_eq!((query_samples, sample_fetches, lod_fetches), (2, 3, 1));
    verify_spirv_with_spirv_val("issue_8354_let_alias_ms_depth", &spv);
}

#[test]
fn depth_2d_and_array_sampling_emit_matching_depth_sampled_image() {
    let src = r#"
@group(0) @binding(0) var d_2d: texture_depth_2d;
@group(0) @binding(1) var d_arr: texture_depth_2d_array;
@group(0) @binding(2) var smp: sampler;
@fragment fn fs() -> @location(0) vec4<f32> {
    let uv = vec2<f32>(0.25, 0.75);
    let a: f32 = textureSample(d_2d, smp, uv);
    let b: f32 = textureSampleLevel(d_2d, smp, uv, 0);
    let da = d_arr;
    let c: f32 = textureSample(da, smp, uv, 1);
    let d: f32 = textureSampleLevel(da, smp, uv, 1, 0);
    return vec4<f32>(a, b, c, d);
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("depth sampling SPIR-V");
    let mut img_tys: HashMap<u32, (u32, u32, u32)> = HashMap::new();
    let mut si_tys: HashMap<u32, u32> = HashMap::new();
    let mut load_tys: HashMap<u32, u32> = HashMap::new();
    let (mut saw_2d, mut saw_arr) = (0usize, 0usize);
    let mut i = 5;
    while i < spv.len() {
        let count = (spv[i] >> 16) as usize;
        match (spv[i] & 0xffff) as u16 {
            OP_TYPE_IMAGE if count >= 9 => {
                img_tys.insert(spv[i + 1], (spv[i + 4], spv[i + 5], spv[i + 6]));
            }
            27 if count >= 3 => { si_tys.insert(spv[i + 1], spv[i + 2]); } // OpTypeSampledImage
            61 if count >= 4 => { load_tys.insert(spv[i + 2], spv[i + 1]); } // OpLoad
            86 if count >= 5 => { // OpSampledImage
                let expected = si_tys[&spv[i + 1]];
                assert_eq!(expected, load_tys[&spv[i + 3]], "OpTypeSampledImage must match loaded image type");
                let (depth, arrayed, ms) = img_tys[&expected];
                assert_eq!((depth, ms), (1, 0), "sampled depth image must have Depth=1, MS=0");
                if arrayed == 0 { saw_2d += 1; } else if arrayed == 1 { saw_arr += 1; }
            }
            _ => {}
        }
        i += count;
    }
    assert_eq!((saw_2d, saw_arr), (2, 2));
    verify_spirv_with_spirv_val("issue_8354_depth_sampling", &spv);
}

#[test]
fn frag_depth_rejects_wrong_stage_input_and_type() {
    let cases = [
        ("vertex_ret", "@vertex fn vs() -> @builtin(frag_depth) f32 { return 0.5; }", "fragment outputs"),
        ("vertex_struct", "struct O { @builtin(frag_depth) d: f32, }; @vertex fn vs() -> O { var o: O; o.d = 0.5; return o; }", "fragment outputs"),
        ("compute_in", "@compute @workgroup_size(1) fn cs(@builtin(frag_depth) d: f32) { _ = d; }", "fragment outputs"),
        ("compute_ret", "@compute @workgroup_size(1) fn cs() -> @builtin(frag_depth) f32 { return 0.5; }", "fragment outputs"),
        ("helper_ret", "fn h() -> @builtin(frag_depth) f32 { return 0.5; } @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(h()); }", "fragment outputs"),
        ("frag_in", "@fragment fn fs(@builtin(frag_depth) d: f32) -> @location(0) vec4<f32> { return vec4<f32>(d); }", "fragment outputs"),
        ("frag_in_struct", "struct I { @builtin(frag_depth) d: f32, }; @fragment fn fs(i: I) -> @location(0) vec4<f32> { return vec4<f32>(i.d); }", "fragment outputs"),
        ("ret_i32", "@fragment fn fs() -> @builtin(frag_depth) i32 { return 1; }", "requires type f32"),
        ("ret_vec4", "@fragment fn fs() -> @builtin(frag_depth) vec4<f32> { return vec4<f32>(0.5); }", "requires type f32"),
        ("struct_i32", "struct O { @builtin(frag_depth) d: i32, }; @fragment fn fs() -> O { var o: O; o.d = 1; return o; }", "requires type f32"),
        ("struct_vec4", "struct O { @builtin(frag_depth) d: vec4<f32>, }; @fragment fn fs() -> O { var o: O; o.d = vec4<f32>(0.5); return o; }", "requires type f32"),
    ];
    for (label, src, expected) in cases {
        let err = parse_and_validate(src).expect_err(&format!("{label} must be rejected"));
        assert!(err.message.contains(expected), "{label}: expected `{expected}` in: {err}");
    }
    parse_and_validate(
        "struct O { @builtin(frag_depth) d: f32, }; fn make() -> O { var o: O; o.d = 0.5; return o; } @fragment fn fs() -> O { return make(); }",
    )
    .expect("helper returning frag_depth output struct must remain valid");
}
