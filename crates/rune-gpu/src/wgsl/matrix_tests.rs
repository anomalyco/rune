//! Matrix representation, lowering, layout, validation, and cross-backend tests for `#8166`.

#![forbid(unsafe_code)]

use super::spv::{
    DEC_COL_MAJOR, DEC_MATRIX_STRIDE, GLSL_DETERMINANT, OP_EXT_INST, OP_MATRIX_TIMES_MATRIX,
    OP_MATRIX_TIMES_SCALAR, OP_MATRIX_TIMES_VECTOR, OP_MEMBER_DECORATE, OP_TRANSPOSE,
    OP_TYPE_MATRIX, OP_VECTOR_TIMES_MATRIX, SPIRV_MAGIC, SPIRV_VERSION_1_3,
};
use super::tests::{verify_hlsl_with_fxc, verify_msl_with_xcrun, verify_spirv_with_spirv_val};
use super::{
    HlslOptions, MslOptions, SpvOptions, WgslStage, compile_to_hlsl, compile_to_msl,
    compile_to_spv, parse_and_validate,
};

#[derive(Default)]
struct SpvMatrixSummary {
    opcodes: Vec<u16>,
    ext_ops: Vec<u32>,
    has_col_major: bool,
    matrix_strides: Vec<u32>,
}

fn summarize_spv(words: &[u32]) -> SpvMatrixSummary {
    assert!(words.len() >= 10, "SPIR-V too short: {} words", words.len());
    assert_eq!(words[0], SPIRV_MAGIC);
    assert_eq!(words[1], SPIRV_VERSION_1_3);
    let mut out = SpvMatrixSummary::default();
    let mut idx = 5usize;
    while idx < words.len() {
        let header = words[idx];
        let op = (header & 0xFFFF) as u16;
        let wc = (header >> 16) as usize;
        assert!(wc >= 1 && idx + wc <= words.len(), "malformed SPIR-V word at {idx}");
        let inst = &words[idx..idx + wc];
        out.opcodes.push(op);
        if op == OP_EXT_INST && wc >= 5 {
            out.ext_ops.push(inst[4]);
        }
        if op == OP_MEMBER_DECORATE && wc >= 4 {
            if inst[3] == DEC_COL_MAJOR {
                out.has_col_major = true;
            } else if inst[3] == DEC_MATRIX_STRIDE && wc >= 5 {
                out.matrix_strides.push(inst[4]);
            }
        }
        idx += wc;
    }
    out
}

#[test]
fn issue_8166_mvp_mat4x4_times_vec4_hlsl_and_fxc() {
    let src = r#"
struct Uniforms { mvp: mat4x4<f32> }
@group(0) @binding(0) var<uniform> u: Uniforms;

@vertex fn vs_main(@location(0) p: vec3<f32>) -> @builtin(position) vec4<f32> {
    let clip = u.mvp * vec4<f32>(p, 1.0);
    return clip;
}

@fragment fn fs_main() -> @location(0) vec4<f32> {
    return vec4<f32>(1.0, 0.0, 0.0, 1.0);
}
"#;
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile #8166 to HLSL");
    assert!(
        hlsl.source.starts_with("#pragma pack_matrix(row_major)\n"),
        "expected row_major pack pragma at top of HLSL:\n{}",
        hlsl.source
    );
    assert!(
        hlsl.source.contains("const float4 clip = mul(float4(p, 1.0), u.mvp);"),
        "expected reversed mul() and float4 type in HLSL:\n{}",
        hlsl.source
    );
    assert!(hlsl.entry_points.contains(&("vs_main".to_owned(), WgslStage::Vertex, "vs_5_1")));
    assert!(hlsl.entry_points.contains(&("fs_main".to_owned(), WgslStage::Fragment, "ps_5_1")));
    verify_hlsl_with_fxc("issue_8166_mvp", &hlsl.source, &hlsl.entry_points);

    let msl = compile_to_msl(src, &MslOptions::default()).expect("compile #8166 to MSL");
    verify_msl_with_xcrun("issue_8166_mvp", &msl.source);

    let spv = compile_to_spv(src, &SpvOptions::default()).expect("compile #8166 to SPIR-V");
    let sum = summarize_spv(&spv);
    assert!(sum.opcodes.contains(&OP_TYPE_MATRIX));
    assert!(sum.opcodes.contains(&OP_MATRIX_TIMES_VECTOR));
    assert!(sum.has_col_major);
    assert!(sum.matrix_strides.contains(&16));
    verify_spirv_with_spirv_val("issue_8166_mvp", &spv);
}

#[test]
fn all_nine_matrix_shapes_and_ops_across_hlsl_msl_and_spirv() {
    let src = r#"
alias M32 = mat3x2f;
const ROT = mat2x2f(0.0, 1.0, -1.0, 0.0);

struct Mats34 {
    m23: mat2x3<f32>,
    m24: mat2x4f,
    m33: mat3x3<f32>,
    m34: mat3x4f,
    m43: mat4x3<f32>,
    m44: mat4x4f,
}

struct Mats2 {
    m22: mat2x2<f32>,
    m32: M32,
    m42: mat4x2f,
}

@group(0) @binding(0) var<uniform> u: Mats34;
@group(0) @binding(1) var<storage, read> s2: array<Mats2>;
@group(0) @binding(2) var<storage, read_write> mats: array<mat4x4<f32>>;
@group(0) @binding(3) var<storage, read_write> results: array<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let v2 = vec2f(1.0, 2.0);
    let v3 = vec3f(1.0, 2.0, 3.0);
    let v4 = vec4f(1.0, 2.0, 3.0, 4.0);

    let m22 = s2[0u].m22;
    let m32 = s2[0u].m32;
    let m42 = s2[0u].m42;

    let mv22 = m22 * v2;
    let mv23 = u.m23 * v2;
    let mv24 = u.m24 * v2;
    let mv32 = m32 * v3;
    let mv33 = u.m33 * v3;
    let mv34 = u.m34 * v3;
    let mv42 = m42 * v4;
    let mv43 = u.m43 * v4;
    let mv44 = u.m44 * v4;

    let vm22 = v2 * m22;
    let vm23 = v3 * u.m23;
    let vm24 = v4 * u.m24;
    let vm32 = v2 * m32;
    let vm33 = v3 * u.m33;
    let vm34 = v4 * u.m34;
    let vm42 = v2 * m42;
    let vm43 = v3 * u.m43;
    let vm44 = v4 * u.m44;

    let mm_24 = u.m34 * u.m23;
    let mm_44 = u.m24 * m42;
    let mm_23 = u.m43 * u.m24;
    let mm_42 = m32 * u.m43;
    let mm_33 = u.m33 * u.m33;
    let mm_22 = m42 * u.m24;

    let sc_l = 2.0 * u.m33;
    let sc_r = u.m33 * 0.5;
    let added = sc_l + sc_r;
    let subbed = added - u.m33;
    let neg = -m22;

    var acc_v = v4;
    acc_v *= u.m44;
    for (var i = 0u; i < 1u; acc_v *= u.m44) {
        i += 1u;
    }
    var acc_m = mm_44;
    acc_m *= u.m44;
    var scaled = m32;
    scaled *= 2.0;
    mats[0u] *= u.m44;

    let col = u.m43[2u];
    let elem = u.m43[2u][1u];
    let tr_42 = transpose(u.m24);
    let tr_33 = transpose(u.m33);
    let det = determinant(m22) + determinant(tr_33) + determinant(acc_m);

    let z22 = mat2x2f();
    let z34 = mat3x4<f32>();
    let z44 = mat4x4f();
    let z32 = M32();
    let c23 = mat2x3f(vec3f(1.0, 0.0, 0.0), vec3f(0.0, 1.0, 0.0));
    let rot_v = ROT * v2;
    let arr = array<mat2x2f, 2>(m22, ROT);
    let arr_v = arr[1u] * v2;

    results[0u] = mv22.x + mv23.y + mv24.z + mv32.x + mv33.y + mv34.w + mv42.x + mv43.z + mv44.w
        + vm22.x + vm23.y + vm24.x + vm32.z + vm33.x + vm34.y + vm42.w + vm43.z + vm44.x
        + mm_24[1u][2u] + mm_23[0u][1u] + mm_42[2u][0u] + mm_33[1u][1u] + mm_22[0u][0u]
        + subbed[0u][0u] + neg[1u][1u] + acc_v.w + scaled[0u][1u] + col.x + elem
        + tr_42[3u][1u] + det + z22[0u][0u] + z34[0u][0u] + z44[0u][0u] + z32[0u][0u]
        + c23[1u][1u] + rot_v.x + arr_v.y;
}
"#;
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile exhaustive HLSL");
    assert!(hlsl.source.contains("static const float2x2 ROT = float2x2("), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float4 mv34 = mul(v3, u.m34);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float3 vm34 = mul(u.m34, v4);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float2x4 mm_24 = mul(u.m23, u.m34);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float3x3 sc_l = (2.0 * u.m33);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float3x3 sc_r = (u.m33 * 0.5);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("acc_v = mul(u.m44, acc_v);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("acc_m = mul(u.m44, acc_m);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("scaled *= 2.0;"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float4x2 tr_42 = transpose(u.m24);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float2x2 z22 = ((float2x2)0);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float3x4 z34 = ((float3x4)0);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float3x2 z32 = ((float3x2)0);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float2 rot_v = mul(v2, ROT);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float2 arr_v = mul(v2, arr[1u]);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("_rune_store_mat4x4(mats,"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("s2.Load2("), "HLSL:\n{}", hlsl.source);
    verify_hlsl_with_fxc("matrix_exhaustive", &hlsl.source, &hlsl.entry_points);

    let msl = compile_to_msl(src, &MslOptions::default()).expect("compile exhaustive MSL");
    assert!(msl.source.contains("float3x2 m32;"), "MSL:\n{}", msl.source);
    assert!(msl.source.contains("float3x4()"), "MSL:\n{}", msl.source);
    assert!(msl.source.contains("float2x3("), "MSL:\n{}", msl.source);
    verify_msl_with_xcrun("matrix_exhaustive", &msl.source);

    let spv = compile_to_spv(src, &SpvOptions::default()).expect("compile exhaustive SPIR-V");
    let sum = summarize_spv(&spv);
    for op in [
        OP_TYPE_MATRIX,
        OP_MATRIX_TIMES_VECTOR,
        OP_VECTOR_TIMES_MATRIX,
        OP_MATRIX_TIMES_MATRIX,
        OP_MATRIX_TIMES_SCALAR,
        OP_TRANSPOSE,
    ] {
        assert!(sum.opcodes.contains(&op), "SPIR-V missing opcode {op}");
    }
    assert!(sum.ext_ops.contains(&GLSL_DETERMINANT), "SPIR-V missing GLSL Determinant");
    assert!(sum.has_col_major, "SPIR-V missing ColMajor decoration");
    assert!(sum.matrix_strides.contains(&8), "SPIR-V missing MatrixStride 8 for matCx2");
    assert!(sum.matrix_strides.contains(&16), "SPIR-V missing MatrixStride 16 for matCx3/4");
    verify_spirv_with_spirv_val("matrix_exhaustive", &spv);
}

#[test]
fn hlsl_uniform_mat_cx2_split_mat_cx3_padding_and_f16_aliases() {
    let src = r#"
struct UPad {
    m43: mat4x3<f32>,
    canary43: f32,
    m32: mat3x2<f32>,
    canary32: vec2<f32>,
}
@group(0) @binding(0) var<uniform> u: UPad;
@group(0) @binding(1) var<uniform> u_bare32: mat3x2f;
@group(0) @binding(2) var<storage, read_write> results: array<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let a = u.m32 * vec3f(1.0, 2.0, 3.0);
    let b = u_bare32 * vec3f(1.0, 2.0, 3.0);
    let c = u.m43 * vec4f(1.0, 2.0, 3.0, 4.0);
    results[0u] = a.x + b.y + c.z + u.canary43 + u.canary32.x;
}
"#;
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile uniform pad HLSL");
    assert!(hlsl.source.contains("float2 m32_col0;"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("float2 m32_col2;"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("float3x2 _rune_mat_UPad_m32(UPad _s)"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("#define u_bare32 float3x2("), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("uint _pad_0;\n    float canary43;"), "HLSL:\n{}", hlsl.source);
    verify_hlsl_with_fxc("matrix_uniform_pad", &hlsl.source, &hlsl.entry_points);

    let msl = compile_to_msl(src, &MslOptions::default()).expect("compile uniform pad MSL");
    verify_msl_with_xcrun("matrix_uniform_pad", &msl.source);

    let spv = compile_to_spv(src, &SpvOptions::default()).expect("compile uniform pad SPIR-V");
    let sum = summarize_spv(&spv);
    assert!(sum.opcodes.contains(&OP_TYPE_MATRIX));
    assert!(sum.matrix_strides.contains(&16), "expected MatrixStride 16 for uniform mat4x3");
    assert!(!sum.matrix_strides.contains(&8), "uniform mat3x2 must be split for std140 validity");
    verify_spirv_with_spirv_val("matrix_uniform_pad", &spv);

    let f16_src = r#"
enable f16;
@compute @workgroup_size(1)
fn cs_main() {
    let a: mat2x2h = mat2x2h();
    let b: mat2x3h = mat2x3h();
    let c: mat2x4h = mat2x4h();
    let d: mat3x2h = mat3x2h();
    let e: mat3x3h = mat3x3h();
    let f: mat3x4h = mat3x4h();
    let g: mat4x2h = mat4x2h();
    let h: mat4x3h = mat4x3h();
    let i: mat4x4h = mat4x4h();
    let p = f * vec3h(1.0h, 0.0h, 0.0h);
    let _x = a[0u][0u] + b[0u][0u] + c[0u][0u] + d[0u][0u] + e[0u][0u]
        + g[0u][0u] + h[0u][0u] + i[0u][0u] + p.x;
}
"#;
    let f16_hlsl = compile_to_hlsl(f16_src, &HlslOptions::default()).expect("f16 mats HLSL");
    assert!(f16_hlsl.source.contains("const half3x4 f = ((half3x4)0);"), "HLSL:\n{}", f16_hlsl.source);
    assert!(f16_hlsl.source.contains("const half4 p = mul("), "HLSL:\n{}", f16_hlsl.source);
    let f16_msl = compile_to_msl(f16_src, &MslOptions::default()).expect("f16 mats MSL");
    assert!(f16_msl.source.contains("half3x4 f = half3x4();"), "MSL:\n{}", f16_msl.source);
    let f16_spv = compile_to_spv(f16_src, &SpvOptions::default()).expect("f16 mats SPIR-V");
    assert!(summarize_spv(&f16_spv).opcodes.contains(&OP_TYPE_MATRIX));
}

#[test]
fn validator_rejects_mismatched_matrix_dimensions() {
    let bad_cases = [
        ("mat4x4 * vec3", "let a = mat4x4f(); let b = a * vec3f(1.0);"),
        ("vec3 * mat4x4", "let a = mat4x4f(); let b = vec3f(1.0) * a;"),
        ("mat3x4 * mat4x2", "let a = mat3x4f(); let b = mat4x2f(); let c = a * b;"),
        ("vec4 *= mat3x4", "var v = vec4f(1.0); v *= mat3x4f();"),
        ("mat2x3 + mat3x2", "let a = mat2x3f(); let b = mat3x2f(); let c = a + b;"),
        ("determinant(mat2x3)", "let d = determinant(mat2x3f());"),
        ("determinant(mat4x3)", "let d = determinant(mat4x3f());"),
        ("determinant(vec4)", "let d = determinant(vec4f(1.0));"),
        ("determinant(f32)", "let d = determinant(1.0);"),
        ("transpose(vec3)", "let t = transpose(vec3f(1.0));"),
        ("transpose(f32)", "let t = transpose(1.0);"),
        ("mat4x4<i32>", "let m: mat4x4<i32> = mat4x4<i32>();"),
        ("mat2x2<u32>", "let m: mat2x2<u32> = mat2x2<u32>();"),
        ("mat3x3<bool>", "let m: mat3x3<bool> = mat3x3<bool>();"),
        ("mat2x2(1i,...)", "let m = mat2x2(1i, 0i, 0i, 1i);"),
        ("mat4x4 * i32 var", "let k: i32 = 2; let b = mat4x4f() * k;"),
        ("mat4x4 * 2i", "let b = mat4x4f() * 2i;"),
        ("mat4x4 * 2u", "let b = mat4x4f() * 2u;"),
        ("mat4x4 * vec4<i32>", "let b = mat4x4f() * vec4i(1);"),
        ("vec4<i32> * mat4x4", "let b = vec4i(1) * mat4x4f();"),
        ("mat4x4f + mat4x4h", "let b = mat4x4f() + mat4x4h();"),
        ("mat4x4f * mat4x4h", "let b = mat4x4f() * mat4x4h();"),
        ("mat4x4f * 2.0h", "let b = mat4x4f() * 2.0h;"),
        ("mat4x4h * 2.0f", "let b = mat4x4h() * 2.0f;"),
        ("mat4x4f * vec4h", "let b = mat4x4f() * vec4h(1.0h);"),
    ];
    for (label, body) in bad_cases {
        let src = format!("enable f16; @compute @workgroup_size(1) fn f() {{ {body} }}");
        assert!(parse_and_validate(&src).is_err(), "expected validation error for `{label}`");
    }
}

#[test]
fn hlsl_vector_returning_builtins_lower_matrix_mul() {
    let fxc_src = r#"
struct U { m33: mat3x3<f32>, a: vec3<f32>, _p0: f32, b: vec3<f32>, flag: u32 }
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var<storage, read_write> results: array<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let c = u.m33 * cross(u.a, u.b);
    let r = u.m33 * reflect(u.a, u.b);
    let rf = u.m33 * refract(u.a, u.b, 0.5);
    let sm = u.m33 * smoothstep(0.0, 1.0, u.a);
    let st = u.m33 * step(0.5, u.a);
    let mx = u.m33 * mix(u.a, u.b, 0.5);
    let nr = u.m33 * normalize(u.a);
    let sl = u.m33 * select(u.a, u.b, u.flag > 0u);
    results[0u] = c.x + r.y + rf.z + sm.x + st.y + mx.z + nr.x + sl.y;
}
"#;
    let hlsl = compile_to_hlsl(fxc_src, &HlslOptions::default()).expect("compile builtin mul HLSL");
    assert!(hlsl.source.contains("const float3 c = mul(cross(u.a, u.b), u.m33);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float3 r = mul(reflect(u.a, u.b), u.m33);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float3 rf = mul(refract(u.a, u.b, 0.5), u.m33);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float3 sm = mul(smoothstep(0.0, 1.0, u.a), u.m33);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float3 st = mul(step(0.5, u.a), u.m33);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float3 sl = mul("), "HLSL:\n{}", hlsl.source);
    verify_hlsl_with_fxc("matrix_vector_builtins", &hlsl.source, &hlsl.entry_points);

    let extra_src = r#"
struct U { m22: mat2x2f, m44: mat4x4f, bits: u32, uv: vec2f, dx: vec2f, dy: vec2f }
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var smp: sampler;
@group(0) @binding(3) var<storage, read_write> results: array<f32>;
@compute @workgroup_size(1)
fn cs_main() {
    let p2f = u.m22 * unpack2x16float(u.bits);
    let p2u = u.m22 * unpack2x16unorm(u.bits);
    let p2s = u.m22 * unpack2x16snorm(u.bits);
    let p4u = u.m44 * unpack4x8unorm(u.bits);
    let p4s = u.m44 * unpack4x8snorm(u.bits);
    let tg = u.m44 * textureSampleGrad(tex, smp, u.uv, u.dx, u.dy);
    let tg_off = u.m44 * textureSampleGrad(tex, smp, u.uv, u.dx, u.dy, vec2i(1, -1));
    results[0u] = p2f.x + p2u.y + p2s.x + p4u.y + p4s.z + tg.w + tg_off.x;
}
"#;
    let extra = compile_to_hlsl(extra_src, &HlslOptions::default()).expect("compile unpack/grad HLSL");
    assert!(extra.source.contains("const float2 p2f = mul(_rune_unpack2x16float(u.bits),"), "HLSL:\n{}", extra.source);
    assert!(extra.source.contains("const float2 p2u = mul(_rune_unpack2x16unorm(u.bits),"), "HLSL:\n{}", extra.source);
    assert!(extra.source.contains("const float2 p2s = mul(_rune_unpack2x16snorm(u.bits),"), "HLSL:\n{}", extra.source);
    assert!(extra.source.contains("const float4 p4u = mul(_rune_unpack4x8unorm(u.bits), u.m44);"), "HLSL:\n{}", extra.source);
    assert!(extra.source.contains("const float4 p4s = mul(_rune_unpack4x8snorm(u.bits), u.m44);"), "HLSL:\n{}", extra.source);
    assert!(extra.source.contains("const float4 tg = mul(tex.SampleGrad(smp, u.uv, u.dx, u.dy), u.m44);"), "HLSL:\n{}", extra.source);
    assert!(extra.source.contains("const float4 tg_off = mul(tex.SampleGrad(smp, u.uv, u.dx, u.dy, int2(1, (-1))), u.m44);"), "HLSL:\n{}", extra.source);
    verify_hlsl_with_fxc("matrix_unpack_and_sample_grad", &extra.source, &extra.entry_points);
}

#[test]
fn hlsl_uniform_mat_cx2_arrays_and_raw_storage_matrices() {
    let src = r#"
struct UArr22 { a22: array<mat2x2<f32>, 2>, canary: vec4<f32> }
struct UArr32 { a32: array<mat3x2<f32>, 2> }
struct StoreStruct { pad: vec4<f32>, m43: mat4x3<f32>, m32: mat3x2<f32> }

@group(0) @binding(0) var<uniform> u22: UArr22;
@group(0) @binding(1) var<uniform> u32a: UArr32;
@group(0) @binding(2) var<storage, read_write> m_buf: mat4x4<f32>;
@group(0) @binding(3) var<storage, read_write> s_buf: StoreStruct;
@group(0) @binding(4) var<storage, read_write> results: array<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let p2 = u22.a22[1u] * vec2f(1.0, 2.0);
    let p3 = u32a.a32[1u] * vec3f(1.0, 2.0, 3.0);
    let c3 = u32a.a32[0u][2u];

    let cur = m_buf;
    m_buf = mat4x4f();
    m_buf *= cur;
    m_buf[1u] = vec4f(1.0, 2.0, 3.0, 4.0);
    let mc = m_buf[1u];

    let sm = s_buf.m43;
    s_buf.m43 = sm;
    s_buf.m43[2u] = vec3f(5.0, 6.0, 7.0);
    s_buf.m32[1u] = vec2f(8.0, 9.0);
    let sc = s_buf.m32[1u];

    results[0u] = p2.x + p3.y + c3.x + u22.canary.w + mc.w + sc.y;
}
"#;
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile arrays/storage HLSL");
    assert!(hlsl.source.contains("struct _rune_mat_elem_2x2 { float2 col0; float2 col1; };"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("struct _rune_mat_elem_3x2 { float2 col0; float2 col1; float2 col2; };"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("_rune_mat_elem_2x2_load(u22.a22[1u])"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("_rune_mat_elem_3x2_load(u32a.a32[1u])"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("_rune_store_mat4x4(m_buf, 0u,"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("m_buf.Store4(((uint)(1u) * 16u),"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("s_buf.Store3((16u + ((uint)(2u) * 16u)),"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("s_buf.Store2((80u + ((uint)(1u) * 8u)),"), "HLSL:\n{}", hlsl.source);
    verify_hlsl_with_fxc("matrix_arrays_and_raw_storage", &hlsl.source, &hlsl.entry_points);

    let spv = compile_to_spv(src, &SpvOptions::default()).expect("compile arrays/storage SPIR-V");
    verify_spirv_with_spirv_val("matrix_arrays_and_raw_storage", &spv);

    // Uniform array stride rounds up to 16 bytes (mat3x2f: 24 -> 32, so 2 elems -> trailing offset 64);
    // storage array stride stays unpadded (24, so 2 elems -> trailing offset 48).
    let layout_src = r#"
struct UPad32 { a32: array<mat3x2f, 2>, canary: f32 }
struct SPad32 { a32: array<mat3x2f, 2>, canary: f32 }
@group(0) @binding(0) var<uniform> u: UPad32;
@group(0) @binding(1) var<storage, read> s: SPad32;
@group(0) @binding(2) var<uniform> bare32: array<mat3x2<f32>, 2>;
@group(0) @binding(3) var<uniform> bare44: array<mat4x4<f32>, 2>;
@group(0) @binding(4) var<storage, read_write> results: array<f32>;
@compute @workgroup_size(1)
fn cs_main() {
    let a = bare32[1u] * vec3f(1.0, 2.0, 3.0);
    let b = bare44[1u] * vec4f(1.0, 2.0, 3.0, 4.0);
    let c = u.a32[0u] * vec3f(1.0, 0.0, 0.0);
    results[0u] = a.x + b.w + c.y + u.canary + s.canary;
}
"#;
    let validated = parse_and_validate(layout_src).expect("validate uniform/storage array layout");
    assert_eq!(validated.struct_layout("UPad32").unwrap().fields[1].offset, 64);
    assert_eq!(validated.struct_layout("SPad32").unwrap().fields[1].offset, 48);
    let l_hlsl = compile_to_hlsl(layout_src, &HlslOptions::default()).expect("compile bare uniform arrays HLSL");
    assert!(l_hlsl.source.contains("_rune_mat_elem_3x2 bare32[2];"), "HLSL:\n{}", l_hlsl.source);
    assert!(l_hlsl.source.contains("float4x4 bare44[2];"), "HLSL:\n{}", l_hlsl.source);
    assert!(l_hlsl.source.contains("_rune_mat_elem_3x2_load(bare32[1u])"), "HLSL:\n{}", l_hlsl.source);
    verify_hlsl_with_fxc("matrix_bare_uniform_arrays", &l_hlsl.source, &l_hlsl.entry_points);
    let l_spv = compile_to_spv(layout_src, &SpvOptions::default()).expect("compile bare uniform arrays SPIR-V");
    verify_spirv_with_spirv_val("matrix_bare_uniform_arrays", &l_spv);
}

#[test]
fn shared_uniform_and_storage_struct_layouts_and_msl_stride() {
    let src = r#"
struct Shared { mats: array<mat3x2f, 2>, tail: f32 }
@group(0) @binding(0) var<uniform> u: Shared;
@group(0) @binding(1) var<storage, read> s: Shared;
@group(0) @binding(2) var<uniform> u_bare_arr: array<mat3x2<f32>, 2>;
@group(0) @binding(3) var<storage, read_write> results: array<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let um = u.mats[1u] * vec3f(1.0, 2.0, 3.0);
    let sm = s.mats[1u] * vec3f(1.0, 2.0, 3.0);
    let bm = u_bare_arr[0u] * vec3f(1.0, 0.0, 0.0);
    results[0u] = um.x + sm.y + bm.x + u.tail + s.tail;
}
"#;
    let validated = parse_and_validate(src).expect("validate shared uniform/storage struct");
    let u_layout = validated.struct_layout_for("Shared", true).expect("uniform layout");
    let s_layout = validated.struct_layout_for("Shared", false).expect("storage layout");
    assert_eq!(u_layout.fields[1].offset, 64, "uniform tail after array<mat3x2f, 2> must be at 64");
    assert_eq!(s_layout.fields[1].offset, 48, "storage tail after array<mat3x2f, 2> must be at 48");
    assert_eq!(
        u_layout.fields[0].ty,
        super::Type::Array {
            elem: Box::new(super::Type::Mat(3, 2, super::Scalar::F32)),
            len: Some(2),
            stride: 32,
        }
    );
    assert_eq!(
        s_layout.fields[0].ty,
        super::Type::Array {
            elem: Box::new(super::Type::Mat(3, 2, super::Scalar::F32)),
            len: Some(2),
            stride: 24,
        }
    );

    let msl = compile_to_msl(src, &MslOptions::default()).expect("compile shared struct MSL");
    assert!(msl.source.contains("struct alignas(16) _rune_uarr_mat3x2f { float3x2 v; };"), "MSL:\n{}", msl.source);
    assert!(msl.source.contains("metal::array<float3x2, 2> mats;"), "storage keeps 24B stride:\n{}", msl.source);
    assert!(msl.source.contains("struct _rune_u_Shared"), "shared struct gets uniform variant:\n{}", msl.source);
    assert!(msl.source.contains("metal::array<_rune_uarr_mat3x2f, 2> mats;"), "uniform uses 32B stride:\n{}", msl.source);
    assert!(msl.source.contains("constant _rune_u_Shared& u "), "MSL:\n{}", msl.source);
    assert!(msl.source.contains("const device Shared& s "), "MSL:\n{}", msl.source);
    assert!(msl.source.contains("u.mats[1u].v"), "MSL:\n{}", msl.source);
    assert!(msl.source.contains("u_bare_arr[0u].v"), "MSL:\n{}", msl.source);
    assert!(!msl.source.contains("s.mats[1u].v"), "storage index must not append .v:\n{}", msl.source);
    verify_msl_with_xcrun("matrix_shared_uniform_storage", &msl.source);

    let copy_src = r#"
struct Shared { mats: array<mat3x2f, 2>, tail: f32 }
@group(0) @binding(0) var<uniform> u: Shared;
@group(0) @binding(1) var<storage, read> s: Shared;
@group(0) @binding(2) var<storage, read_write> results: array<f32>;
@compute @workgroup_size(1)
fn cs_main() {
    let copy = u;
    if (u.tail > 0.0) { let copy = s; let _in = copy.mats[0u] * vec3f(1.0, 0.0, 0.0); } else { let copy = s; let _el = copy.mats[0u]; }
    while (false) { let copy = s; let _w = copy.mats[0u]; }
    for (var copy = s; false; ) { let _f = copy.mats[0u]; }
    switch (0u) { default: { let copy = s; let _sw = copy.mats[0u]; } }
    var vcopy: Shared = u;
    let arr = u.mats;
    let m = u.mats[0u];
    let scopy = s;
    let r = copy.mats[0u] * vec3f(1.0, 2.0, 3.0) + vcopy.mats[1u] * vec3f(1.0, 0.0, 0.0)
        + arr[0u] * vec3f(0.0, 1.0, 0.0) + m * vec3f(0.0, 0.0, 1.0) + scopy.mats[0u] * vec3f(1.0, 1.0, 1.0);
    results[0u] = r.x;
}
"#;
    let cmsl = compile_to_msl(copy_src, &MslOptions::default()).expect("compile MSL local copies");
    assert!(cmsl.source.contains("const auto _in = (copy.mats[0u] *"), "inner shadow must not emit .v:\n{}", cmsl.source);
    assert!(cmsl.source.contains("const auto _el = copy.mats[0u];"), "else shadow must not emit .v:\n{}", cmsl.source);
    assert!(cmsl.source.contains("const auto _sw = copy.mats[0u];"), "switch shadow must not emit .v:\n{}", cmsl.source);
    assert!(cmsl.source.contains("copy.mats[0u].v"), "outer copy after branches must keep .v:\n{}", cmsl.source);
    assert!(cmsl.source.contains("_rune_u_Shared vcopy = u;"), "MSL:\n{}", cmsl.source);
    assert!(cmsl.source.contains("vcopy.mats[1u].v"), "MSL:\n{}", cmsl.source);
    assert!(cmsl.source.contains("arr[0u].v"), "MSL:\n{}", cmsl.source);
    assert!(!cmsl.source.contains("scopy.mats[0u].v"), "MSL:\n{}", cmsl.source);
    verify_msl_with_xcrun("matrix_msl_local_copies", &cmsl.source);

    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile shared struct HLSL");
    assert!(hlsl.source.contains("s.Load(48u)"), "storage tail read at 48:\n{}", hlsl.source);
    assert!(hlsl.source.contains("((uint)(1u) * 24u)"), "storage array stride 24:\n{}", hlsl.source);
    assert!(hlsl.source.contains("_rune_mat_elem_3x2_load(u.mats[1u])"), "HLSL:\n{}", hlsl.source);
    verify_hlsl_with_fxc("matrix_shared_uniform_storage", &hlsl.source, &hlsl.entry_points);

    let spv = compile_to_spv(src, &SpvOptions::default()).expect("compile shared struct SPIR-V");
    verify_spirv_with_spirv_val("matrix_shared_uniform_storage", &spv);
}

#[test]
fn const_fixed_point_chain_and_cycle_rejection() {
    let rev_chain = r#"
const D = C * 0.5;
const C = B + A;
const B = A * 2.0;
const A = mat2x2f(0.0, 1.0, -1.0, 0.0);

@group(0) @binding(0) var<storage, read_write> results: array<f32>;
@compute @workgroup_size(1)
fn cs_main() {
    let v = D * vec2f(3.0, 5.0);
    results[0u] = v.x + v.y;
}
"#;
    let hlsl = compile_to_hlsl(rev_chain, &HlslOptions::default()).expect("4-deep const chain HLSL");
    let pos_a = hlsl.source.find("static const float2x2 A =").expect("const A");
    let pos_b = hlsl.source.find("static const float2x2 B =").expect("const B");
    let pos_c = hlsl.source.find("static const float2x2 C =").expect("const C");
    let pos_d = hlsl.source.find("static const float2x2 D =").expect("const D");
    assert!(pos_a < pos_b && pos_b < pos_c && pos_c < pos_d, "consts must emit in topo order:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float2 v = mul(float2(3.0, 5.0), D);"), "HLSL:\n{}", hlsl.source);
    verify_hlsl_with_fxc("matrix_const_chain", &hlsl.source, &hlsl.entry_points);

    let spv = compile_to_spv(rev_chain, &SpvOptions::default()).expect("4-deep const chain SPIR-V");
    verify_spirv_with_spirv_val("matrix_const_chain", &spv);

    for (label, decls) in [
        ("2-cycle", "const X = Y; const Y = X;"),
        ("annotated 2-cycle", "const X: f32 = Y; const Y: f32 = X;"),
        ("self-cycle", "const X = X;"),
        ("3-cycle", "const A = B; const B = C; const C = A;"),
        ("unresolved", "const BAD = UNKNOWN_CONST;"),
        ("annotated unresolved", "const BAD: mat2x2f = UNKNOWN;"),
        ("annotated self-cycle", "const BAD_CYCLE: f32 = BAD_CYCLE;"),
        ("annotated mismatch", "const BAD_TY: mat2x2f = 1.0;"),
    ] {
        let src = format!("{decls} @compute @workgroup_size(1) fn f() {{}}");
        assert!(parse_and_validate(&src).is_err(), "expected error for const `{label}`");
    }

    assert!(
        parse_and_validate("enable f16; const K = 2.0h; @compute @workgroup_size(1) fn f() { let x = mat4x4f() * K; }").is_err(),
        "const K = 2.0h must stay f16 and reject mat4x4f() * K"
    );
    assert!(
        parse_and_validate("enable f16; const K = 2.0h; const K2 = 3.0 * K; @compute @workgroup_size(1) fn f() { let x = mat4x4f() * K2; }").is_err(),
        "const K2 = 3.0 * K must stay f16 and reject mat4x4f() * K2"
    );
    let f16_const_src = "enable f16; const K = 2.0h; @compute @workgroup_size(1) fn f() { let x = mat4x4h() * K; }";
    let f16_msl = compile_to_msl(f16_const_src, &MslOptions::default()).expect("mat4x4h() * const f16 MSL");
    assert!(f16_msl.source.contains("K = 2.0h;"), "MSL must preserve h suffix:\n{}", f16_msl.source);
    assert!(!f16_msl.source.contains("K = 2.0f;"), "MSL must not widen 2.0h to 2.0f:\n{}", f16_msl.source);
}

#[cfg(target_os = "windows")]
#[test]
fn dx12_warp_matrix_execution_matches_cpu_reference() {
    use crate::dx12::{
        Dx12BindGroupDescriptor, Dx12BindGroupEntry, Dx12BindingResource, Dx12BufferBinding,
        Dx12ComputePassDescriptor, Dx12ComputePipelineDescriptor, Dx12Instance,
        Dx12PipelineLayoutDescriptor,
    };
    use crate::types::{
        BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, BufferUsages,
        CommandEncoderDescriptor, DeviceDescriptor, InstanceFlags, MapMode, PollType, ShaderStages,
    };

    const WARP_WGSL: &str = r#"
const ROT = mat2x2f(0.0, 1.0, -1.0, 0.0);

struct UMain {
    m44: mat4x4<f32>,
    m34: mat3x4<f32>,
    v4: vec4<f32>,
    v3: vec3<f32>,
    _pad0: f32,
    p2: vec2<f32>,
    _pad1: vec2<f32>,
}

struct U43 {
    m43: mat4x3<f32>,
    canary43: f32,
}

struct U32 {
    m32: mat3x2<f32>,
    canary32: vec2<f32>,
}

@group(0) @binding(0) var<uniform> um: UMain;
@group(0) @binding(1) var<uniform> u43: U43;
@group(0) @binding(2) var<uniform> u32b: U32;
@group(0) @binding(3) var<storage, read_write> mats: array<mat4x4<f32>>;
@group(0) @binding(4) var<storage, read_write> results: array<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let p44 = um.m44 * um.v4;
    results[0u] = p44.x; results[1u] = p44.y; results[2u] = p44.z; results[3u] = p44.w;

    let p34 = um.m34 * um.v3;
    results[4u] = p34.x; results[5u] = p34.y; results[6u] = p34.z; results[7u] = p34.w;

    let p43 = u43.m43 * um.v4;
    results[8u] = p43.x; results[9u] = p43.y; results[10u] = p43.z;
    results[11u] = u43.canary43;

    let p32 = u32b.m32 * um.v3;
    results[12u] = p32.x; results[13u] = p32.y;
    results[14u] = u32b.canary32.x; results[15u] = u32b.canary32.y;

    let r2 = ROT * um.p2;
    results[16u] = r2.x; results[17u] = r2.y;

    let c3 = um.m44[3u];
    results[18u] = c3.x; results[19u] = c3.y; results[20u] = c3.z; results[21u] = c3.w;

    var rv = um.v4;
    rv *= um.m44;
    results[22u] = rv.x; results[23u] = rv.y; results[24u] = rv.z; results[25u] = rv.w;

    mats[0u] *= um.m44;
    let m0 = mats[0u];
    for (var c = 0u; c < 4u; c += 1u) {
        let col = m0[c];
        let base = 26u + c * 4u;
        results[base + 0u] = col.x;
        results[base + 1u] = col.y;
        results[base + 2u] = col.z;
        results[base + 3u] = col.w;
    }
}
"#;

    let validated = parse_and_validate(WARP_WGSL).expect("validate WARP matrix shader");
    assert_eq!(validated.struct_layout("U43").unwrap().fields[1].offset, 64);
    assert_eq!(validated.struct_layout("U32").unwrap().fields[1].offset, 24);

    fn write_f32s(dst: &mut [u8], byte_off: usize, vals: &[f32]) {
        for (i, &v) in vals.iter().enumerate() {
            dst[byte_off + i * 4..byte_off + (i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    fn mat_vec(m: &[f32], cols: usize, rows: usize, v: &[f32]) -> Vec<f32> {
        (0..rows).map(|r| (0..cols).map(|c| m[c * rows + r] * v[c]).sum()).collect()
    }
    fn vec_mat(v: &[f32], m: &[f32], cols: usize, rows: usize) -> Vec<f32> {
        (0..cols).map(|c| (0..rows).map(|r| v[r] * m[c * rows + r]).sum()).collect()
    }
    fn mat_mat(a: &[f32], k: usize, r: usize, b: &[f32], c: usize) -> Vec<f32> {
        let mut out = vec![0.0f32; c * r];
        for col in 0..c {
            for row in 0..r {
                out[col * r + row] = (0..k).map(|i| a[i * r + row] * b[col * k + i]).sum();
            }
        }
        out
    }
    fn mk_buf(
        device: &crate::dx12::Dx12Device,
        label: &str,
        usage: BufferUsages,
        fill: impl FnOnce(&mut [u8]),
    ) -> crate::dx12::Dx12Buffer {
        let buf = device
            .create_buffer(&BufferDescriptor { label: Some(label), size: 256, usage, mapped_at_creation: true })
            .expect("create buffer");
        fill(&mut buf.get_mapped_range_mut(0..256).expect("map init"));
        buf.unmap().expect("unmap init");
        buf
    }
    fn bgl_entry(binding: u32, ty: BufferBindingType) -> BindGroupLayoutEntry {
        BindGroupLayoutEntry {
            binding,
            visibility: ShaderStages::COMPUTE,
            ty: BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        }
    }
    fn bg_buf<'a>(binding: u32, buffer: &'a crate::dx12::Dx12Buffer) -> Dx12BindGroupEntry<'a> {
        Dx12BindGroupEntry {
            binding,
            resource: Dx12BindingResource::Buffer(Dx12BufferBinding { buffer, offset: 0, size: None }),
        }
    }

    // Asymmetric column-major mat4x4 with translation (10, 20, 30, 1) in column 3.
    let m44: [f32; 16] = [
        2.0, 0.5, -1.0, 0.0,
        -0.25, 3.0, 0.75, 0.0,
        1.5, -2.0, 4.0, 0.0,
        10.0, 20.0, 30.0, 1.0,
    ];
    let m34: [f32; 12] = [1.0, 2.0, 3.0, 4.0, -1.0, 0.5, 2.5, -3.0, 0.25, -4.0, 1.5, 5.0];
    let m43: [f32; 12] = [1.0, -2.0, 3.0, 4.0, 0.5, -1.5, -3.0, 2.0, 0.25, 5.0, 6.0, -7.0];
    let m32: [f32; 6] = [2.0, -1.0, 0.5, 3.0, -4.0, 1.25];
    let s0: [f32; 16] = [
        0.5, 1.0, 0.0, 2.0,
        -1.0, 2.0, 0.5, 0.0,
        0.25, 0.0, -1.5, 1.0,
        3.0, -2.0, 4.0, 0.5,
    ];
    let v4 = [1.5f32, -2.0, 0.5, 1.0];
    let v3 = [2.0f32, -1.0, 4.0];
    let p2 = [3.0f32, 5.0];
    let rot = [0.0f32, 1.0, -1.0, 0.0];
    let canary43 = 42.75f32;
    let canary32 = [77.25f32, -19.5];

    let _ = super::register_runtime_hooks();
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance.request_warp_adapter().expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor { label: Some("wgsl_matrix_warp"), ..Default::default() })
        .expect("create WARP D3D12 device");

    let u_main = mk_buf(&device, "u_main", BufferUsages::UNIFORM | BufferUsages::COPY_DST, |d| {
        write_f32s(d, 0, &m44);
        write_f32s(d, 64, &m34);
        write_f32s(d, 112, &v4);
        write_f32s(d, 128, &v3);
        write_f32s(d, 144, &p2);
    });
    let u_43 = mk_buf(&device, "u_43", BufferUsages::UNIFORM | BufferUsages::COPY_DST, |d| {
        for c in 0..4 {
            write_f32s(d, c * 16, &[m43[c * 3], m43[c * 3 + 1], m43[c * 3 + 2], 999.0]);
        }
        write_f32s(d, 64, &[canary43]);
    });
    let u_32 = mk_buf(&device, "u_32", BufferUsages::UNIFORM | BufferUsages::COPY_DST, |d| {
        write_f32s(d, 0, &m32);
        write_f32s(d, 24, &canary32);
    });
    let s_mats = mk_buf(&device, "s_mats", BufferUsages::STORAGE | BufferUsages::COPY_DST, |d| {
        write_f32s(d, 0, &s0);
    });
    let s_results = mk_buf(&device, "s_results", BufferUsages::STORAGE | BufferUsages::COPY_SRC | BufferUsages::COPY_DST, |_| {});
    let readback = device
        .create_buffer(&BufferDescriptor {
            label: Some("matrix_rb"),
            size: 256,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("create readback");

    let bgl = device.create_bind_group_layout(
        Some("wgsl_matrix_bgl"),
        &[
            bgl_entry(0, BufferBindingType::Uniform),
            bgl_entry(1, BufferBindingType::Uniform),
            bgl_entry(2, BufferBindingType::Uniform),
            bgl_entry(3, BufferBindingType::Storage { read_only: false }),
            bgl_entry(4, BufferBindingType::Storage { read_only: false }),
        ],
    );
    let bg = device
        .create_bind_group(&Dx12BindGroupDescriptor {
            label: Some("wgsl_matrix_bg"),
            layout: &bgl,
            entries: &[
                bg_buf(0, &u_main),
                bg_buf(1, &u_43),
                bg_buf(2, &u_32),
                bg_buf(3, &s_mats),
                bg_buf(4, &s_results),
            ],
        })
        .expect("create bind group");
    let pl = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: Some("wgsl_matrix_pl"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        })
        .expect("create pipeline layout");
    let shader = device.create_shader_wgsl(Some("wgsl_matrix_cs"), WARP_WGSL);
    let cp = device
        .create_compute_pipeline(&Dx12ComputePipelineDescriptor {
            label: Some("wgsl_matrix_cp"),
            layout: &pl,
            module: &shader,
            entry_point: "cs_main",
            constants: &[],
        })
        .expect("create compute pipeline");

    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("wgsl_matrix_enc") })
        .expect("create encoder");
    {
        let mut pass = enc
            .begin_compute_pass(&Dx12ComputePassDescriptor { label: Some("wgsl_matrix_pass") })
            .expect("begin compute pass");
        pass.set_pipeline(&cp);
        pass.set_bind_group(0, &bg, &[]).expect("set bind group");
        pass.dispatch_workgroups(1, 1, 1);
    }
    enc.copy_buffer_to_buffer(&s_results, 0, &readback, 0, 256).expect("copy readback");
    queue.submit([enc.finish().expect("finish encoder")]).expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("wait GPU");

    readback.map_async(MapMode::Read, 0..256, |r| assert!(r.is_ok(), "map readback failed"));
    device.poll(PollType::Poll).expect("poll map");
    let raw = readback.get_mapped_range(0..256).expect("get mapped range").to_vec();
    readback.unmap().expect("unmap readback");
    let got: Vec<f32> = raw
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
        .collect();

    let mut expected = Vec::new();
    expected.extend(mat_vec(&m44, 4, 4, &v4));
    expected.extend(mat_vec(&m34, 3, 4, &v3));
    expected.extend(mat_vec(&m43, 4, 3, &v4));
    expected.push(canary43);
    expected.extend(mat_vec(&m32, 3, 2, &v3));
    expected.extend(canary32);
    expected.extend(mat_vec(&rot, 2, 2, &p2));
    expected.extend(&m44[12..16]);
    expected.extend(vec_mat(&v4, &m44, 4, 4));
    expected.extend(mat_mat(&s0, 4, 4, &m44, 4));

    for (idx, (&g, &e)) in got.iter().zip(&expected).enumerate() {
        assert!((g - e).abs() < 1e-5, "slot {idx}: got {g}, expected {e}");
    }

    const ARR_WGSL: &str = r#"
struct UArr22 { a22: array<mat2x2<f32>, 2>, canary: vec4<f32> }
struct UArr32 { a32: array<mat3x2<f32>, 2> }
@group(0) @binding(0) var<uniform> u22: UArr22;
@group(0) @binding(1) var<uniform> u32a: UArr32;
@group(0) @binding(2) var<storage, read_write> results: array<f32>;
@compute @workgroup_size(1)
fn cs_main() {
    let p0 = u22.a22[0u] * vec2f(1.0, 2.0);
    let p1 = u22.a22[1u] * vec2f(1.0, 2.0);
    let q0 = u32a.a32[0u] * vec3f(2.0, -1.0, 3.0);
    let q1 = u32a.a32[1u] * vec3f(2.0, -1.0, 3.0);
    results[0u] = p0.x; results[1u] = p0.y;
    results[2u] = p1.x; results[3u] = p1.y;
    results[4u] = q0.x; results[5u] = q0.y;
    results[6u] = q1.x; results[7u] = q1.y;
    results[8u] = u22.canary.x; results[9u] = u22.canary.y;
}
"#;
    let a22_0 = [1.0f32, 2.0, 3.0, 4.0];
    let a22_1 = [-2.0f32, 0.5, 1.5, 3.0];
    let a32_0 = [1.0f32, -1.0, 2.0, 3.0, -0.5, 4.0];
    let a32_1 = [0.5f32, 2.5, -1.0, 1.0, 3.0, -2.0];
    let b_u22 = mk_buf(&device, "u22", BufferUsages::UNIFORM | BufferUsages::COPY_DST, |d| {
        write_f32s(d, 0, &a22_0);
        write_f32s(d, 16, &a22_1);
        write_f32s(d, 32, &[11.25, -22.5, 0.0, 0.0]);
    });
    let b_u32 = mk_buf(&device, "u32a", BufferUsages::UNIFORM | BufferUsages::COPY_DST, |d| {
        write_f32s(d, 0, &a32_0);
        write_f32s(d, 32, &a32_1);
    });
    let bgl2 = device.create_bind_group_layout(
        Some("arr_bgl"),
        &[
            bgl_entry(0, BufferBindingType::Uniform),
            bgl_entry(1, BufferBindingType::Uniform),
            bgl_entry(2, BufferBindingType::Storage { read_only: false }),
        ],
    );
    let bg2 = device
        .create_bind_group(&Dx12BindGroupDescriptor {
            label: Some("arr_bg"),
            layout: &bgl2,
            entries: &[bg_buf(0, &b_u22), bg_buf(1, &b_u32), bg_buf(2, &s_results)],
        })
        .expect("create arr bg");
    let pl2 = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: Some("arr_pl"),
            bind_group_layouts: &[Some(&bgl2)],
            immediate_size: 0,
        })
        .expect("create arr pl");
    let sh2 = device.create_shader_wgsl(Some("arr_cs"), ARR_WGSL);
    let cp2 = device
        .create_compute_pipeline(&Dx12ComputePipelineDescriptor {
            label: Some("arr_cp"),
            layout: &pl2,
            module: &sh2,
            entry_point: "cs_main",
            constants: &[],
        })
        .expect("create arr cp");
    let mut enc2 = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("arr_enc") })
        .expect("create arr enc");
    {
        let mut pass = enc2
            .begin_compute_pass(&Dx12ComputePassDescriptor { label: Some("arr_pass") })
            .expect("begin arr pass");
        pass.set_pipeline(&cp2);
        pass.set_bind_group(0, &bg2, &[]).expect("set arr bg");
        pass.dispatch_workgroups(1, 1, 1);
    }
    enc2.copy_buffer_to_buffer(&s_results, 0, &readback, 0, 256).expect("copy arr rb");
    queue.submit([enc2.finish().expect("finish arr enc")]).expect("submit arr");
    device.poll(PollType::wait_indefinitely()).expect("wait arr GPU");
    readback.map_async(MapMode::Read, 0..256, |r| assert!(r.is_ok()));
    device.poll(PollType::Poll).expect("poll arr map");
    let raw2 = readback.get_mapped_range(0..256).expect("map arr").to_vec();
    readback.unmap().expect("unmap arr");
    let got2: Vec<f32> = raw2.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
    let mut exp2 = Vec::new();
    exp2.extend(mat_vec(&a22_0, 2, 2, &[1.0, 2.0]));
    exp2.extend(mat_vec(&a22_1, 2, 2, &[1.0, 2.0]));
    exp2.extend(mat_vec(&a32_0, 3, 2, &[2.0, -1.0, 3.0]));
    exp2.extend(mat_vec(&a32_1, 3, 2, &[2.0, -1.0, 3.0]));
    exp2.extend([11.25, -22.5]);
    for (idx, (&g, &e)) in got2.iter().zip(&exp2).enumerate() {
        assert!((g - e).abs() < 1e-5, "arr slot {idx}: got {g}, expected {e}");
    }
}
