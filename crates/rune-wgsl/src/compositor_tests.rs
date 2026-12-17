//! Compositor-shader parity tests for HLSL, validator, and SPIR-V (Wave 2A, part of `#8166`).
//!
//! MSL forward-helper ordering and float `fmod` lowering are covered in Wave 2B.

#![forbid(unsafe_code)]

use super::spv::{
    OP_CONVERT_S_TO_F, OP_F_ADD, OP_F_DIV, OP_F_MUL, OP_F_REM, OP_F_SUB, SPIRV_MAGIC,
    SPIRV_VERSION_1_3,
};
use super::tests::{verify_hlsl_with_fxc, verify_spirv_with_spirv_val};
use super::{HlslOptions, SpvOptions, compile_to_hlsl, compile_to_spv, parse_and_validate};

fn spv_opcodes(words: &[u32]) -> Vec<u16> {
    assert!(words.len() >= 10, "SPIR-V too short: {} words", words.len());
    assert_eq!(words[0], SPIRV_MAGIC, "bad SPIR-V magic");
    assert_eq!(words[1], SPIRV_VERSION_1_3, "expected SPIR-V 1.3");
    let mut out = Vec::new();
    let mut i = 5usize;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = (words[i] & 0xffff) as u16;
        assert!(wc >= 1 && i + wc <= words.len(), "malformed SPIR-V word at {i}");
        out.push(op);
        i += wc;
    }
    out
}

#[test]
fn mat2_and_mat3_rotation_and_ctor_validation() {
    let src = r#"
fn rot2(a: f32) -> mat2x2f {
    let c = cos(a);
    let s = sin(a);
    return mat2x2f(c, s, -s, c);
}

fn rot3z(a: f32) -> mat3x3f {
    let c = cos(a);
    let s = sin(a);
    return mat3x3f(vec3f(c, s, 0.0), vec3f(-s, c, 0.0), vec3f(0.0, 0.0, 1.0));
}

@fragment
fn fs_rot(@location(0) uv: vec2f) -> @location(0) vec4f {
    let r2 = rot2(0.5);
    let r2_copy = mat2x2f(r2);
    let p2 = r2_copy * uv;
    let p3 = rot3z(0.25) * vec3f(p2, 1.0);
    return vec4f(p3, 1.0);
}
"#;
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile rotation HLSL");
    assert!(hlsl.source.contains("return float2x2(c, s, (-s), c);"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float2 p2 = mul(uv, r2_copy);"), "HLSL:\n{}", hlsl.source);
    assert!(
        hlsl.source.contains("const float3 p3 = mul(float3(p2, 1.0), rot3z(0.25));"),
        "HLSL:\n{}",
        hlsl.source
    );
    verify_hlsl_with_fxc("compositor_rotation", &hlsl.source, &hlsl.entry_points);

    let spv = compile_to_spv(src, &SpvOptions::default()).expect("compile rotation SPIR-V");
    verify_spirv_with_spirv_val("compositor_rotation", &spv);

    let inferred_src = r#"
@fragment
fn fs_ctors(@location(0) uv: vec2f) -> @location(0) vec4f {
    let vi = vec2(1i, 2i);
    let vu = vec3(1u, 2u, 3u);
    let vb = vec2(true, false);
    let vf = vec2(1.0, 2.0);
    let mf = mat2x2(1, 0, 0, 1);
    let p = mf * (uv + vf);
    let sel = select(0.0, 1.0, vb.y);
    return vec4f(p.x + f32(vi.y), p.y + f32(vu.z), sel, 1.0);
}
"#;
    let inferred = compile_to_hlsl(inferred_src, &HlslOptions::default())
        .expect("compile inferred vector/matrix ctors HLSL");
    assert!(inferred.source.contains("const int2 vi = int2(1, 2);"), "HLSL:\n{}", inferred.source);
    assert!(
        inferred.source.contains("const uint3 vu = uint3(1u, 2u, 3u);"),
        "HLSL:\n{}",
        inferred.source
    );
    assert!(
        inferred.source.contains("const bool2 vb = bool2(true, false);"),
        "HLSL:\n{}",
        inferred.source
    );
    assert!(
        inferred.source.contains("const float2 vf = float2(1.0, 2.0);"),
        "HLSL:\n{}",
        inferred.source
    );
    assert!(
        inferred.source.contains("const float2x2 mf = float2x2(1, 0, 0, 1);"),
        "HLSL:\n{}",
        inferred.source
    );
    verify_hlsl_with_fxc("compositor_inferred_ctors", &inferred.source, &inferred.entry_points);

    let half_src = r#"
enable f16;
@compute @workgroup_size(1)
fn cs_half() {
    let vh = vec2(1.0h, 2.0h);
    let mh = mat2x2(1.0h, 0.0h, 0.0h, 1.0h);
    let _p = mh * vh;
}
"#;
    let half_hlsl = compile_to_hlsl(half_src, &HlslOptions::default()).expect("compile half HLSL");
    assert!(half_hlsl.source.contains("half2(1.0, 2.0)"), "HLSL:\n{}", half_hlsl.source);
    assert!(
        half_hlsl.source.contains("half2x2(1.0, 0.0, 0.0, 1.0)"),
        "HLSL:\n{}",
        half_hlsl.source
    );

    let bad_ctors = [
        ("1-scalar mat2x2f", "let _m = mat2x2f(1.0);"),
        ("1-scalar mat2x2<f32>", "let _m = mat2x2<f32>(1.0);"),
        ("1-scalar untyped mat2x2", "let _m = mat2x2(1.0);"),
        ("1-scalar alias M22", "let _m = M22(1.0);"),
        ("1-vec mat2x2f", "let _m = mat2x2f(vec2f(1.0, 0.0));"),
        ("wrong-dim mat arg", "let _m = mat2x2f(mat3x3f());"),
        ("2-scalar mat2x2f", "let _m = mat2x2f(1.0, 2.0);"),
        ("3-scalar mat2x2f", "let _m = mat2x2f(1.0, 2.0, 3.0);"),
        ("5-scalar mat2x2f", "let _m = mat2x2f(1.0, 2.0, 3.0, 4.0, 5.0);"),
        ("wrong-row col vecs", "let _m = mat2x2f(vec3f(1.0), vec3f(1.0));"),
        ("int col vecs", "let _m = mat2x2f(vec2i(1, 0), vec2i(0, 1));"),
        ("int scalars", "let _m = mat2x2f(1i, 0i, 0i, 1i);"),
        ("uint scalars", "let _m = mat2x2f(1u, 0u, 0u, 1u);"),
    ];
    for (label, body) in bad_ctors {
        let bad = format!("alias M22 = mat2x2f; @compute @workgroup_size(1) fn f() {{ {body} }}");
        assert!(parse_and_validate(&bad).is_err(), "expected error for `{label}`");
    }
}

#[test]
fn forward_helper_chain_hlsl_spv_and_call_graph_rejections() {
    let src = r#"
fn step_a(v: vec2f) -> vec2f { return step_b(v) + vec2f(1.0, 0.0); }
fn step_b(v: vec2f) -> vec2f { return step_c(v) * 2.0; }
fn step_c(v: vec2f) -> vec2f { return vec2f(v.y, v.x); }
fn indep_first(x: f32) -> f32 { return x + 1.0; }
fn indep_second(x: f32) -> f32 { return x + 2.0; }
fn dead_helper(x: f32) -> f32 { return x * 9.0; }

@fragment
fn fs_main(@location(0) uv: vec2f) -> @location(0) vec4f {
    let r = step_a(uv);
    return vec4f(r.x, r.y, indep_first(0.5), indep_second(0.5));
}
"#;
    let opts = HlslOptions { entry_point: Some("fs_main".to_owned()), ..Default::default() };
    let hlsl = compile_to_hlsl(src, &opts).expect("compile forward helper chain HLSL");
    let pos_c = hlsl.source.find("float2 step_c(").expect("step_c");
    let pos_b = hlsl.source.find("float2 step_b(").expect("step_b");
    let pos_a = hlsl.source.find("float2 step_a(").expect("step_a");
    let pos_i1 = hlsl.source.find("float indep_first(").expect("indep_first");
    let pos_i2 = hlsl.source.find("float indep_second(").expect("indep_second");
    assert!(pos_c < pos_b && pos_b < pos_a, "callees must precede callers:\n{}", hlsl.source);
    assert!(pos_i1 < pos_i2, "independent helpers keep declaration order:\n{}", hlsl.source);
    assert!(!hlsl.source.contains("dead_helper"), "reachability filter retained:\n{}", hlsl.source);
    verify_hlsl_with_fxc("compositor_forward_helpers", &hlsl.source, &hlsl.entry_points);

    let spv = compile_to_spv(src, &SpvOptions::default()).expect("compile forward helpers SPIR-V");
    verify_spirv_with_spirv_val("compositor_forward_helpers", &spv);

    let direct_rec = "fn rec(x: f32) -> f32 { return rec(x); } @compute @workgroup_size(1) fn f() {}";
    let err = parse_and_validate(direct_rec).expect_err("direct recursion must fail");
    assert!(err.message.contains("recursive function call involving"), "unexpected error: {err}");

    let mutual_rec = "fn a(x: f32) -> f32 { return b(x); } fn b(x: f32) -> f32 { return a(x); } @compute @workgroup_size(1) fn f() {}";
    let err = parse_and_validate(mutual_rec).expect_err("mutual recursion must fail");
    assert!(err.message.contains("recursive function call involving"), "unexpected error: {err}");

    let call_vs = "@vertex fn vs() -> @builtin(position) vec4f { return vec4f(0.0); } fn h() -> vec4f { return vs(); }";
    let call_fs = "@fragment fn fs() -> @location(0) vec4f { return vec4f(0.0); } fn h() -> vec4f { return fs(); }";
    let call_cs = "@compute @workgroup_size(1) fn cs1() {} @compute @workgroup_size(1) fn cs2() { cs1(); }";
    for (label, bad) in [("call vertex", call_vs), ("call fragment", call_fs), ("call compute", call_cs)] {
        assert!(parse_and_validate(bad).is_err(), "expected entry-point call error for `{label}`");
    }
}

#[test]
fn vector_scalar_compound_assignments_and_spv_hint() {
    let src = r#"
@fragment
fn fs_hash(@location(0) p: vec2f) -> @location(0) vec4f {
    var q = fract(p.xyx * 0.1031);
    q += dot(q, q.yzx + 33.33);
    q -= 0.5;
    q *= 1.5;
    q /= 2.0;
    q %= 3.0;
    q += 1;
    let h = fract((q.x + q.y) * q.z);
    return vec4f(h, q.x, q.y, 1.0);
}
"#;
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile hash HLSL");
    verify_hlsl_with_fxc("compositor_hash_compound", &hlsl.source, &hlsl.entry_points);

    let spv = compile_to_spv(src, &SpvOptions::default()).expect("compile hash SPIR-V");
    let ops = spv_opcodes(&spv);
    for expected in [OP_F_ADD, OP_F_SUB, OP_F_MUL, OP_F_DIV, OP_F_REM] {
        assert!(ops.contains(&expected), "missing SPIR-V opcode {expected}");
    }
    assert!(
        !ops.contains(&OP_CONVERT_S_TO_F),
        "vector-scalar `q += 1` must materialize float constant directly without OpConvertSToF"
    );
    verify_spirv_with_spirv_val("compositor_hash_compound", &spv);
}

#[test]
fn hlsl_subscript_preservation_and_member_validation() {
    let hlsl_src = r#"
const KERNEL = array<vec2f, 4>(
    vec2f(1.0, 0.2),
    vec2f(-1.0, 0.4),
    vec2f(0.5, 0.6),
    vec2f(-0.5, 0.8),
);
const KERNEL_TYPED: array<vec2f, 2> = array<vec2f, 2>(vec2f(0.1, 0.2), vec2f(0.3, 0.4));

@fragment
fn fs_subscripts(@location(0) uv: vec2f) -> @location(0) vec4f {
    let v = vec2f(uv.x, uv.y);
    let arr = array<vec2f, 2>(vec2f(1.0, 2.0), vec2f(3.0, 4.0));
    var acc = 0.0;
    {
        let v = 1.0;
        let arr = array<f32, 1>(2.0);
        acc += v + arr[0u];
    }
    if (uv.x > 0.0) {
        let v = 3.0;
        let arr = array<f32, 1>(4.0);
        acc += v + arr[0u];
    } else {
        let v = 5.0;
        acc += v;
    }
    for (var v = 0u; v < 1u; v++) {
        let arr = array<f32, 1>(f32(v));
        acc += arr[0u];
    }
    while (false) {
        let v = 6.0;
        let arr = array<f32, 1>(7.0);
        acc += v + arr[0u];
    }
    loop {
        let v = 8.0;
        let arr = array<f32, 1>(9.0);
        acc += v + arr[0u];
        break;
    }
    switch (0u) {
        default: {
            let v = 10.0;
            let arr = array<f32, 1>(11.0);
            acc += v + arr[0u];
        }
    }
    let after_v = v;
    let after_arr = arr[1u];
    let cmp = uv > vec2f(0.5);
    let cmp_bit = select(0.0, 1.0, cmp.y) + select(0.0, 1.0, (uv > vec2f(0.5)).y);
    let k = KERNEL[2u];
    let kt = KERNEL_TYPED[1u];
    var taps: array<vec2f, 2>;
    let zero_tap = taps[0u];
    taps[1u] = vec2f(0.25, 0.75);
    let set_tap = taps[1u];
    let st = step(0.5, uv).y + smoothstep(0.0, 1.0, uv).y + min(1.0, uv).y
        + max(0.0, uv).y + pow(2.0, uv).y + clamp(0.5, vec2f(0.0), vec2f(1.0)).y
        + fma(0.5, 0.5, uv).y + mix(0.0, 1.0, uv).y;
    return vec4f(after_v.y + after_arr.y, k.y + kt.y + zero_tap.y + set_tap.y, cmp_bit, acc + st);
}
"#;
    let hlsl = compile_to_hlsl(hlsl_src, &HlslOptions::default()).expect("compile subscript HLSL");
    assert!(hlsl.source.contains("static const float2 KERNEL[4] = {"), "HLSL:\n{}", hlsl.source);
    assert!(
        hlsl.source.contains("static const float2 KERNEL_TYPED[2] = {"),
        "HLSL:\n{}",
        hlsl.source
    );
    assert!(hlsl.source.contains("const float2 after_v = v;"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float2 after_arr = arr[1u];"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const bool2 cmp = "), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float2 k = KERNEL[2u];"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("float2 taps[2] = (float2[2])0;"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("const float2 zero_tap = taps[0u];"), "HLSL:\n{}", hlsl.source);
    verify_hlsl_with_fxc("compositor_subscripts", &hlsl.source, &hlsl.entry_points);

    let spv_src = r#"
const KERNEL = array<vec2f, 4>(
    vec2f(1.0, 0.2),
    vec2f(-1.0, 0.4),
    vec2f(0.5, 0.6),
    vec2f(-0.5, 0.8),
);
@fragment
fn fs_spv(@location(0) uv: vec2f) -> @location(0) vec4f {
    let v = vec2f(uv.x, uv.y);
    var acc = 0.0;
    if (uv.x > 0.0) {
        let v = 1.0;
        acc += v;
    }
    var taps: array<vec2f, 2>;
    taps[0u] = vec2f(0.25, 0.75);
    let cmp = uv > vec2f(0.5);
    let bit = select(0.0, 1.0, cmp.y) + select(0.0, 1.0, (uv > vec2f(0.5)).y);
    return vec4f(v.y, KERNEL[2u].y, taps[0u].y, acc + bit);
}
"#;
    let spv = compile_to_spv(spv_src, &SpvOptions::default()).expect("compile subscript SPIR-V");
    verify_spirv_with_spirv_val("compositor_subscripts", &spv);

    let ptr_src = r#"
struct Pair { a: vec2f, b: f32 }
fn read_ptr(p: ptr<function, Pair>) -> f32 { return p.a.y + p.b; }
@compute @workgroup_size(1)
fn cs_ptr() {
    var x = Pair(vec2f(1.0, 2.0), 3.0);
    let _v = read_ptr(&x);
}
"#;
    parse_and_validate(ptr_src).expect("ptr<function, Pair> member access must validate");

    let bad_members = [
        ("scalar literal .y", "let _x = 1.0.y;"),
        ("scalar binding .y", "let s = 1.0; let _x = s.y;"),
        ("vec2 .z", "let _x = vec2f(1.0, 2.0).z;"),
        ("vec2 .w", "let _x = vec2f(1.0, 2.0).w;"),
        ("vec2 mixed .xb", "let _x = vec2f(1.0, 2.0).xb;"),
        ("vec3 .w", "let _x = vec3f(1.0, 2.0, 3.0).w;"),
        ("vec3 .a", "let _x = vec3f(1.0, 2.0, 3.0).a;"),
        ("mat2x2f .x", "let _x = mat2x2f().x;"),
        ("array .x", "let a = array<f32, 2>(1.0, 2.0); let _x = a.x;"),
    ];
    for (label, body) in bad_members {
        let bad = format!("@compute @workgroup_size(1) fn f() {{ {body} }}");
        assert!(parse_and_validate(&bad).is_err(), "expected error for `{label}`");
    }
}

#[test]
fn matrix_ctor_rejects_comparison_and_logical_abstract_ints() {
    let cases = [
        "mat2x2f(1 == 1, 0, 0, 1)",
        "mat2x2(1 == 1, 0, 0, 1)",
        "mat2x2f(1 != 2, 0, 0, 1)",
        "mat2x2f(1 < 2, 0, 0, 1)",
        "mat2x2f(1 <= 2, 0, 0, 1)",
        "mat2x2f(1 > 2, 0, 0, 1)",
        "mat2x2f(1 >= 2, 0, 0, 1)",
        "mat2x2f(true, 0, 0, 1)",
        "mat2x2f(!true, 0, 0, 1)",
        "mat2x2f(true && false, 0, 0, 1)",
        "mat2x2f(true || false, 0, 0, 1)",
        "mat2x2f(1 && 0, 0, 0, 1)",
        "mat2x2f(1, 0, 1 == 1, 1)",
    ];
    for expr in cases {
        let src = format!("@compute @workgroup_size(1) fn f() {{ let _m = {expr}; }}");
        assert!(parse_and_validate(&src).is_err(), "expected error for `{expr}`");
    }
}

#[test]
fn vec_ctor_infers_bool_from_comparison_and_logical_args() {
    let src = r#"
@fragment
fn f() -> @location(0) vec4f {
    let cmp = vec2(1 == 1, 2 == 3);
    let flags = vec2(1 < 2 && 3 >= 2, !(4 != 5));
    return vec4f(select(0.0, 1.0, cmp.x), select(0.0, 1.0, flags.y), 0.0, 1.0);
}
"#;
    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile bool vec ctor HLSL");
    assert!(
        hlsl.source.contains("const bool2 cmp = bool2((1 == 1), (2 == 3));"),
        "HLSL:\n{}",
        hlsl.source
    );
    assert!(hlsl.source.contains("const bool2 flags = bool2("), "HLSL:\n{}", hlsl.source);
    assert!(!hlsl.source.contains("float2((1 == 1)"), "HLSL:\n{}", hlsl.source);
    verify_hlsl_with_fxc("compositor_bool_vec_ctor", &hlsl.source, &hlsl.entry_points);
}

#[test]
fn hlsl_local_array_lowers_const_expr_length() {
    let src = r#"
const BASE = 2;
@fragment
fn f() -> @location(0) vec4f {
    var taps: array<vec2f, 1 + 1>;
    var scaled: array<vec2f, (BASE * 2) - 1>;
    return vec4f(taps[0u].y, scaled[2u].y, 0.0, 1.0);
}
"#;
    let hlsl =
        compile_to_hlsl(src, &HlslOptions::default()).expect("compile const-expr array HLSL");
    assert!(hlsl.source.contains("float2 taps[2] = (float2[2])0;"), "HLSL:\n{}", hlsl.source);
    assert!(hlsl.source.contains("float2 scaled[3] = (float2[3])0;"), "HLSL:\n{}", hlsl.source);
    assert!(!hlsl.source.contains("array taps"), "HLSL:\n{}", hlsl.source);
    verify_hlsl_with_fxc("compositor_const_expr_array", &hlsl.source, &hlsl.entry_points);

    let unsized_src = "@compute @workgroup_size(1) fn f() { var bad: array<vec2f>; }";
    assert!(
        compile_to_hlsl(unsized_src, &HlslOptions::default()).is_err(),
        "expected unsized error"
    );

    let for_arr = r#"
@fragment
fn f() -> @location(0) vec4f {
    var acc = 0.0;
    for (var a: array<f32, 1 + 1>; a[0u] < 1.0; a[0u] += 1.0) {
        acc += a[1u];
    }
    return vec4f(acc, 0.0, 0.0, 1.0);
}
"#;
    let for_hlsl =
        compile_to_hlsl(for_arr, &HlslOptions::default()).expect("compile for-init array HLSL");
    assert!(
        for_hlsl.source.contains("for (float a[2] = (float[2])0;"),
        "HLSL:\n{}",
        for_hlsl.source
    );
    assert!(!for_hlsl.source.contains("array a"), "HLSL:\n{}", for_hlsl.source);
    verify_hlsl_with_fxc("compositor_for_init_array", &for_hlsl.source, &for_hlsl.entry_points);

    let bad_for = "@compute @workgroup_size(1) fn f() { for (var bad: array<f32>; false; ) {} }";
    assert!(
        compile_to_hlsl(bad_for, &HlslOptions::default()).is_err(),
        "expected unsized for-init array error"
    );
}

#[test]
fn const_eval_rejects_integer_overflow_and_div_by_zero() {
    let cases = [
        "9223372036854775807 + 1",
        "(-9223372036854775807 - 1) - 1",
        "9223372036854775807 * 2",
        "-(-9223372036854775807 - 1)",
        "(-9223372036854775807 - 1) / -1",
        "(-9223372036854775807 - 1) % -1",
        "1 / 0",
        "1 % 0",
        "4294967295u + 2u",
        "1u - 2u",
        "2147483647i + 1i",
        "1u << 32u",
        "1u >> 32u",
        "1 << 64",
        "1 << -1",
    ];
    for expr in cases {
        let src = format!("@compute @workgroup_size(1) fn f() {{ var a: array<f32, {expr}>; }}");
        assert!(parse_and_validate(&src).is_err(), "expected error for const len `{expr}`");
    }
}

#[test]
fn incr_decr_validates_vector_swizzle_bounds() {
    let bad_cases = [
        "var v = vec2i(1, 2); v.z++;",
        "var v = vec2i(1, 2); v.w--;",
        "var v = vec2i(1, 2); v.xx++;",
        "var v = vec2i(1, 2); v.xy++;",
        "var v = vec2i(1, 2); v.xx.x++;",
        "var v = vec2i(1, 2); v.xy[0]++;",
        "var v = vec2i(1, 2); v++;",
        "var f = 1.0; f++;",
        "var b = true; b++;",
        "let c = 1i; c++;",
        "let c = 1i; (*(&c))++;",
        "var x = 1i; (*x)++;",
        "1i++;",
    ];
    for body in bad_cases {
        let bad = format!("@compute @workgroup_size(1) fn f() {{ {body} }}");
        assert!(parse_and_validate(&bad).is_err(), "expected error for `{body}`");
    }
    let ok = "@compute @workgroup_size(1) fn f() { var v = vec2i(1, 2); var u = 0u; var i = 0i; v.x++; v.y--; u++; i--; }";
    parse_and_validate(ok).expect("writable scalar integer incr/decr must validate");
}

#[test]
fn ptr_addr_of_and_incr_decr_enforce_writability() {
    let bad_bodies = [
        "let c = 1i; let p = &c; (*p)++;",
        "let c = 1i; let _p = &c;",
        "const K = 1i; let _p = &K;",
        "let _p = &1i;",
        "var v = vec2i(1, 2); let _p = &v.x;",
    ];
    for body in bad_bodies {
        let src = format!("@compute @workgroup_size(1) fn f() {{ {body} }}");
        assert!(parse_and_validate(&src).is_err(), "expected error for `{body}`");
    }
    let bad_modules = [
        ("param addr-of", "fn f(a: i32) { let _p = &a; }"),
        (
            "uniform ptr incr",
            "struct U { field: i32 } @group(0) @binding(0) var<uniform> u: U; @compute @workgroup_size(1) fn f() { let p = &u.field; (*p)++; }",
        ),
        (
            "storage read ptr incr",
            "@group(0) @binding(0) var<storage, read> s: i32; @compute @workgroup_size(1) fn f() { let p = &s; (*p)++; }",
        ),
        (
            "storage default ptr assign",
            "@group(0) @binding(0) var<storage> s: i32; @compute @workgroup_size(1) fn f() { let p = &s; (*p) = 2i; }",
        ),
        ("ptr<storage, i32, read> param", "fn f(p: ptr<storage, i32, read>) { (*p)++; }"),
        ("ptr<storage, i32> param", "fn f(p: ptr<storage, i32>) { (*p)++; }"),
        ("ptr<uniform, i32> param", "fn f(p: ptr<uniform, i32>) { (*p)++; }"),
        (
            "read-to-rw ptr upgrade",
            "@group(0) @binding(0) var<storage, read> s: i32; @compute @workgroup_size(1) fn f() { let p: ptr<storage, i32, read_write> = &s; (*p)++; }",
        ),
    ];
    for (label, src) in bad_modules {
        assert!(parse_and_validate(src).is_err(), "expected error for `{label}`");
    }
    let ok_src = r#"
struct U { field: i32 }
var<private> g: i32;
var<workgroup> w: i32;
@group(0) @binding(0) var<storage, read_write> rw: i32;
@group(0) @binding(1) var<uniform> u: U;
@group(0) @binding(2) var<storage, read> ro: i32;
@compute @workgroup_size(1)
fn f() {
    var x = 1i;
    let p = &x;
    (*p)++;
    let p_ann: ptr<function, i32> = &x;
    (*p_ann)--;
    let pg = &g;
    (*pg)++;
    let pw = &w;
    (*pw)++;
    let prw = &rw;
    (*prw)++;
    let pu = &u.field;
    let _r = *pu;
    let pro = &ro;
    let _s = *pro;
}
"#;
    parse_and_validate(ok_src).expect("writable ptr incr/decr and read-only ptr reads must validate");
}
