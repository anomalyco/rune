//! Regression tests for SPIR-V 1.3 boolean logical ops, widened `f16` arithmetic/deduplication,
//! half-float and 32-bit `bitcast`, pack/unpack builtins, integer `dot`, float-only builtin
//! coercion, vector component lvalues, and `arrayLength`.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::ops::{OP_LOGICAL_EQUAL, OP_LOGICAL_NOT_EQUAL};
use super::super::builtins_tests::for_each_spv_inst;
use super::super::{
    DEC_BINDING, OP_ACCESS_CHAIN, OP_BITCAST, OP_BITWISE_AND, OP_BITWISE_OR, OP_BITWISE_XOR,
    OP_COMPOSITE_CONSTRUCT, OP_COMPOSITE_EXTRACT, OP_CONSTANT, OP_CONVERT_F_TO_S,
    OP_CONVERT_F_TO_U, OP_CONVERT_S_TO_F, OP_CONVERT_U_TO_F, OP_DECORATE, OP_DOT, OP_EXT_INST,
    OP_F_ADD, OP_F_NEGATE,
    OP_F_DIV, OP_F_MUL, OP_F_ORD_EQUAL, OP_F_ORD_GREATER_THAN, OP_F_ORD_GREATER_THAN_EQUAL,
    OP_F_ORD_LESS_THAN, OP_F_ORD_LESS_THAN_EQUAL, OP_F_REM, OP_F_SUB, OP_F_UNORD_NOT_EQUAL,
    OP_I_ADD, OP_I_EQUAL, OP_I_MUL, OP_I_NOT_EQUAL, OP_I_SUB, OP_LOGICAL_AND, OP_LOGICAL_OR,
    OP_S_DIV, OP_S_GREATER_THAN, OP_S_GREATER_THAN_EQUAL, OP_S_LESS_THAN, OP_S_LESS_THAN_EQUAL,
    OP_S_NEGATE, OP_S_REM, OP_SELECT, OP_STORE, OP_TYPE_BOOL, OP_TYPE_FLOAT, OP_TYPE_INT,
    OP_TYPE_POINTER, OP_TYPE_VECTOR,
    OP_U_DIV, OP_U_GREATER_THAN, OP_U_GREATER_THAN_EQUAL, OP_U_LESS_THAN, OP_U_LESS_THAN_EQUAL,
    OP_U_MOD, OP_VARIABLE, OP_VECTOR_SHUFFLE, SpvOptions,
};
use super::{
    GLSL_CEIL, GLSL_COS, GLSL_EXP, GLSL_F_ABS, GLSL_F_CLAMP, GLSL_F_MAX, GLSL_F_MIN, GLSL_F_MIX,
    GLSL_F_SIGN, GLSL_FLOOR, GLSL_FRACT, GLSL_INV_SQRT, GLSL_LENGTH, GLSL_LOG, GLSL_NORMALIZE,
    GLSL_PACK_HALF_2X16, GLSL_PACK_SNORM_2X16, GLSL_PACK_SNORM_4X8, GLSL_PACK_UNORM_2X16,
    GLSL_PACK_UNORM_4X8, GLSL_S_ABS, GLSL_S_CLAMP, GLSL_S_MAX, GLSL_S_MIN, GLSL_S_SIGN, GLSL_SIN,
    GLSL_SQRT, GLSL_U_MAX, GLSL_UNPACK_HALF_2X16, GLSL_UNPACK_SNORM_2X16, GLSL_UNPACK_SNORM_4X8,
    GLSL_UNPACK_UNORM_2X16, GLSL_UNPACK_UNORM_4X8, OP_ARRAY_LENGTH,
};
use crate::wgsl::compile_to_spv;
use crate::wgsl::tests::verify_spirv_with_spirv_val;

#[test]
fn bool_scalar_and_vector_equality_and_bitwise_ops_pass_spirv_val() {
    assert_eq!(OP_LOGICAL_EQUAL, 164);
    assert_eq!(OP_LOGICAL_NOT_EQUAL, 165);

    let src = r#"
@group(0) @binding(0) var<uniform> u: vec4<f32>;
@group(0) @binding(1) var<storage, read_write> out: vec4<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let a: bool = u.x > 0.0;
    let b: bool = u.y > 0.0;
    let eq_s: bool = a == b;
    let ne_s: bool = a != b;
    let and_s: bool = a & b;
    let or_s: bool = a | b;
    let land_s: bool = a && b;
    let lor_s: bool = a || b;

    let va: vec2<bool> = u.xy > vec2f(0.0, 0.0);
    let vb: vec2<bool> = u.zw > vec2f(0.0, 0.0);
    let eq_v2: vec2<bool> = va == vb;
    let ne_v2: vec2<bool> = va != vb;
    let and_v2: vec2<bool> = va & vb;
    let or_v2: vec2<bool> = va | vb;

    let v4a: vec4<bool> = u > vec4f(0.0);
    let v4b: vec4<bool> = u > vec4f(1.0);
    let eq_v4: bool = all(v4a == v4b);
    let ne_v4: bool = any(v4a != v4b);

    out = vec4f(
        f32(eq_s) + f32(ne_s) + f32(and_s) + f32(or_s),
        f32(land_s) + f32(lor_s) + f32(any(eq_v2)) + f32(all(ne_v2)),
        f32(any(and_v2)) + f32(all(or_v2)),
        f32(eq_v4) + f32(ne_v4),
    );
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("bool ops shader must compile");
    let mut bool_types = HashSet::new();
    let (mut log_eq, mut log_ne, mut log_and, mut log_or) = (0usize, 0usize, 0usize, 0usize);
    let mut bad_int_or_bit_ops = 0usize;
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_TYPE_BOOL if inst.len() >= 2 => {
            bool_types.insert(inst[1]);
        }
        OP_TYPE_VECTOR if inst.len() >= 4 && bool_types.contains(&inst[2]) => {
            bool_types.insert(inst[1]);
        }
        OP_LOGICAL_EQUAL if inst.len() >= 5 => {
            assert!(bool_types.contains(&inst[1]), "OpLogicalEqual must return bool/bvec");
            log_eq += 1;
        }
        OP_LOGICAL_NOT_EQUAL if inst.len() >= 5 => {
            assert!(bool_types.contains(&inst[1]), "OpLogicalNotEqual must return bool/bvec");
            log_ne += 1;
        }
        OP_LOGICAL_AND if inst.len() >= 5 => {
            assert!(bool_types.contains(&inst[1]), "OpLogicalAnd must return bool/bvec");
            log_and += 1;
        }
        OP_LOGICAL_OR if inst.len() >= 5 => {
            assert!(bool_types.contains(&inst[1]), "OpLogicalOr must return bool/bvec");
            log_or += 1;
        }
        OP_I_EQUAL | OP_I_NOT_EQUAL | OP_BITWISE_AND | OP_BITWISE_OR | OP_BITWISE_XOR => {
            bad_int_or_bit_ops += 1;
        }
        _ => {}
    });
    assert!(log_eq >= 3, "expected scalar and vector OpLogicalEqual, got {log_eq}");
    assert!(log_ne >= 3, "expected scalar and vector OpLogicalNotEqual, got {log_ne}");
    assert!(log_and >= 3, "expected scalar and vector OpLogicalAnd, got {log_and}");
    assert!(log_or >= 3, "expected scalar and vector OpLogicalOr, got {log_or}");
    assert_eq!(bad_int_or_bit_ops, 0, "bool ops must not emit integer/bitwise opcodes");
    verify_spirv_with_spirv_val("bool_scalar_and_vector_ops", &spv);

    // If the validator permits `^` on bools, SPIR-V lowering must map it to OpLogicalNotEqual.
    let xor_src = r#"
@group(0) @binding(0) var<uniform> u: vec4<f32>;
@group(0) @binding(1) var<storage, read_write> out: vec4<f32>;
@compute @workgroup_size(1)
fn cs_main() {
    let a = u.x > 0.0;
    let b = u.y > 0.0;
    let va = u.xy > vec2f(0.0, 0.0);
    let vb = u.zw > vec2f(0.0, 0.0);
    out = vec4f(f32(a ^ b), f32(any(va ^ vb)), 0.0, 1.0);
}
"#;
    if let Ok(xor_spv) = compile_to_spv(xor_src, &SpvOptions::default()) {
        let (mut xor_ne, mut bit_xor) = (0usize, 0usize);
        for_each_spv_inst(&xor_spv, |op, _| match op {
            OP_LOGICAL_NOT_EQUAL => xor_ne += 1,
            OP_BITWISE_XOR => bit_xor += 1,
            _ => {}
        });
        assert_eq!(xor_ne, 2, "bool ^ must lower to OpLogicalNotEqual");
        assert_eq!(bit_xor, 0, "bool ^ must never emit OpBitwiseXor");
        verify_spirv_with_spirv_val("bool_xor_ops", &xor_spv);
    }
}

#[test]
fn f16_widened_ops_splat_dedup_and_half_bitcasts_pass_spirv_val() {
    let arith_src = r#"
enable f16;
alias H = f16;
alias V2H = vec2<f16>;
alias V4H = vec4<f16>;

@group(0) @binding(0) var<uniform> u: vec4<f32>;
@group(0) @binding(1) var<storage, read_write> out: vec4<f32>;

fn eval_f16(h0: H, h1: H, v2: V2H, v4: V4H) -> vec4<f32> {
    let arith = (h0 + h1) - (h0 * h1) + (h0 / h1) + (h0 % h1);
    let cmps = f32(h0 == h1)
        + f32(h0 != h1)
        + f32(h0 < h1)
        + f32(h0 <= h1)
        + f32(h0 > h1)
        + f32(h0 >= h1);
    let splat2 = (v2 + 2.0h) * 0.5h;
    let splat4 = (2.0h * v4) - 1;
    let b_s = f32(abs(h0)) + f32(sign(h0)) + f32(min(h0, h1)) + f32(clamp(h0, 0.0h, 1.0h));
    let b_v2 = max(v2, splat2) + mix(v2, splat2, 0.25h) + normalize(v2);
    let b_v4 = clamp(splat4, vec4h(0.0h), vec4h(1.0h));
    let c2 = vec2<f32>(v2) + vec2<f32>(b_v2);
    let c4 = vec4<f32>(v4) + vec4<f32>(b_v4);
    return vec4<f32>(f32(arith) + b_s, cmps + c2.x + length(v2), c2.y + c4.x, c4.w + f32(sin(h0)));
}

@compute @workgroup_size(1)
fn cs_main() {
    out = eval_f16(f16(u.x), f16(u.y), vec2<f16>(u.xy), vec4<f16>(u));
}
"#;
    let arith_spv = compile_to_spv(arith_src, &SpvOptions::default())
        .expect("widened f16 arithmetic shader must compile");
    let mut vec_shapes = HashMap::<(u32, u32), usize>::new();
    let mut float_ops = HashSet::new();
    let mut ext_ops = HashSet::new();
    let mut bad_ops = 0usize;
    for_each_spv_inst(&arith_spv, |op, inst| match op {
        OP_TYPE_FLOAT if inst.len() >= 3 => {
            assert_eq!(inst[2], 32, "widened f16 must not emit 16-bit OpTypeFloat");
        }
        OP_TYPE_VECTOR if inst.len() >= 4 => {
            *vec_shapes.entry((inst[2], inst[3])).or_insert(0) += 1;
        }
        OP_F_ADD
        | OP_F_SUB
        | OP_F_MUL
        | OP_F_DIV
        | OP_F_REM
        | OP_F_ORD_EQUAL
        | OP_F_UNORD_NOT_EQUAL
        | OP_F_ORD_LESS_THAN
        | OP_F_ORD_LESS_THAN_EQUAL
        | OP_F_ORD_GREATER_THAN
        | OP_F_ORD_GREATER_THAN_EQUAL => {
            float_ops.insert(op);
        }
        OP_EXT_INST if inst.len() >= 5 && inst[3] == 1 => {
            ext_ops.insert(inst[4]);
        }
        OP_I_ADD
        | OP_I_SUB
        | OP_I_MUL
        | OP_S_DIV
        | OP_U_DIV
        | OP_S_REM
        | OP_U_MOD
        | OP_I_EQUAL
        | OP_I_NOT_EQUAL
        | OP_S_LESS_THAN
        | OP_U_LESS_THAN
        | OP_S_LESS_THAN_EQUAL
        | OP_U_LESS_THAN_EQUAL
        | OP_S_GREATER_THAN
        | OP_U_GREATER_THAN
        | OP_S_GREATER_THAN_EQUAL
        | OP_U_GREATER_THAN_EQUAL => {
            bad_ops += 1;
        }
        _ => {}
    });
    for (&(elem, lanes), &count) in &vec_shapes {
        assert_eq!(count, 1, "duplicate OpTypeVector(elem={elem}, lanes={lanes}) emitted");
    }
    assert_eq!(bad_ops, 0, "widened f16 ops must not emit integer opcodes");
    for req in [
        OP_F_ADD,
        OP_F_SUB,
        OP_F_MUL,
        OP_F_DIV,
        OP_F_REM,
        OP_F_ORD_EQUAL,
        OP_F_UNORD_NOT_EQUAL,
        OP_F_ORD_LESS_THAN,
        OP_F_ORD_LESS_THAN_EQUAL,
        OP_F_ORD_GREATER_THAN,
        OP_F_ORD_GREATER_THAN_EQUAL,
    ] {
        assert!(float_ops.contains(&req), "missing float opcode {req} for widened f16");
    }
    for req in [GLSL_F_ABS, GLSL_F_SIGN, GLSL_F_MIN, GLSL_F_MAX, GLSL_F_CLAMP, GLSL_F_MIX] {
        assert!(ext_ops.contains(&req), "missing float GLSL.std.450 opcode {req}");
    }
    for bad in [GLSL_S_ABS, GLSL_S_SIGN, GLSL_S_MIN, GLSL_S_MAX, GLSL_S_CLAMP] {
        assert!(!ext_ops.contains(&bad), "unexpected signed-int GLSL.std.450 opcode {bad}");
    }
    verify_spirv_with_spirv_val("f16_widened_ops_and_dedup", &arith_spv);

    let cast_src = r#"
enable f16;
alias H = f16;
alias V2H = vec2<f16>;
alias V4H = vec4<f16>;

@group(0) @binding(0) var<uniform> u: vec4<f32>;
@group(0) @binding(1) var<storage, read_write> out: vec4<u32>;

fn run_casts(h: H, v2: V2H, v4: V4H) -> vec4<u32> {
    let p_u: u32 = bitcast<u32>(v2);
    let p_i: i32 = bitcast<i32>(vec2h(1.0h, -2.0h));
    let p_f: f32 = bitcast<f32>(vec2<f16>(0.5h, 1.5h));
    let u_u: vec2<f16> = bitcast<vec2<f16>>(p_u);
    let u_i: vec2h = bitcast<vec2h>(p_i);
    let u_f: vec2h = bitcast<vec2h>(p_f);
    let rt_u: u32 = bitcast<u32>(u_u);

    let p4_u: vec2<u32> = bitcast<vec2<u32>>(v4);
    let p4_i: vec2<i32> = bitcast<vec2i>(vec4h(1.0h, 2.0h, 3.0h, 4.0h));
    let p4_f: vec2<f32> = bitcast<vec2f>(vec4<f16>(1.0h, 2.0h, 3.0h, 4.0h));
    let u4_u: vec4<f16> = bitcast<vec4<f16>>(p4_u);
    let u4_i: vec4h = bitcast<vec4h>(p4_i);
    let u4_f: vec4h = bitcast<vec4h>(p4_f);

    let keep_h: f16 = bitcast<f16>(h);
    let keep_lit: f16 = bitcast<f16>(1.0h);
    let b32: u32 = bitcast<u32>(1.0f);
    let bv2: vec2<u32> = bitcast<vec2u>(vec2f(1.0, 2.0));

    let ps16 = pack2x16snorm(vec2f(0.25, -0.25));
    let pu16 = pack2x16unorm(vec2f(0.25, 0.75));
    let ps8 = pack4x8snorm(u);
    let pu8 = pack4x8unorm(u);
    let pf16 = pack2x16float(u.xy);
    let sum_u = unpack2x16snorm(ps16).x
        + unpack2x16unorm(pu16).y
        + unpack4x8snorm(ps8).z
        + unpack4x8unorm(pu8).w
        + unpack2x16float(pf16).x
        + f32(u_i.x)
        + f32(u_f.y)
        + f32(u4_u.x)
        + f32(u4_i.y)
        + f32(u4_f.z)
        + f32(keep_h)
        + f32(keep_lit);
    return vec4<u32>(rt_u ^ b32, p4_u.x ^ bv2.x, p4_u.y ^ bv2.y, bitcast<u32>(sum_u));
}

@compute @workgroup_size(1)
fn cs_main() {
    out = run_casts(f16(u.x), vec2<f16>(u.xy), vec4<f16>(u));
}
"#;
    let cast_spv =
        compile_to_spv(cast_src, &SpvOptions::default()).expect("half bitcast shader must compile");
    let mut cast_ext = HashMap::<u32, usize>::new();
    let (mut shuffles, mut constructs, mut bitcasts) = (0usize, 0usize, 0usize);
    for_each_spv_inst(&cast_spv, |op, inst| match op {
        OP_EXT_INST if inst.len() >= 5 && inst[3] == 1 => {
            *cast_ext.entry(inst[4]).or_insert(0) += 1;
        }
        OP_VECTOR_SHUFFLE => shuffles += 1,
        OP_COMPOSITE_CONSTRUCT => constructs += 1,
        OP_BITCAST => bitcasts += 1,
        _ => {}
    });
    for req in [
        GLSL_PACK_SNORM_2X16,
        GLSL_PACK_UNORM_2X16,
        GLSL_PACK_SNORM_4X8,
        GLSL_PACK_UNORM_4X8,
        GLSL_PACK_HALF_2X16,
        GLSL_UNPACK_SNORM_2X16,
        GLSL_UNPACK_UNORM_2X16,
        GLSL_UNPACK_HALF_2X16,
        GLSL_UNPACK_SNORM_4X8,
        GLSL_UNPACK_UNORM_4X8,
    ] {
        assert!(cast_ext.get(&req).copied().unwrap_or(0) >= 1, "missing GLSL.std.450 op {req}");
    }
    assert!(cast_ext[&GLSL_PACK_HALF_2X16] >= 11);
    assert!(cast_ext[&GLSL_UNPACK_HALF_2X16] >= 10);
    assert!(shuffles >= 9 && constructs >= 3 && bitcasts >= 10);
    verify_spirv_with_spirv_val("f16_half_bitcasts_and_pack_unpack", &cast_spv);

    let noop_src = r#"
enable f16;
@group(0) @binding(0) var<storage, read_write> out: u32;
@compute @workgroup_size(1)
fn cs_main() {
    let a = bitcast<f16>(1.0h);
    let b = bitcast<u32>(7u);
    out = b + u32(f32(a));
}
"#;
    let noop_spv = compile_to_spv(noop_src, &SpvOptions::default()).expect("noop bitcast compiles");
    let mut noop_bitcasts = 0usize;
    for_each_spv_inst(&noop_spv, |op, _| {
        if op == OP_BITCAST {
            noop_bitcasts += 1;
        }
    });
    assert_eq!(noop_bitcasts, 0, "identity f16/u32 bitcasts must be no-ops");
    verify_spirv_with_spirv_val("noop_bitcasts", &noop_spv);

    for (label, expr) in [
        ("f32_to_vec2f", "bitcast<vec2f>(1.0f)"),
        ("vec2f_to_u32", "bitcast<u32>(vec2f(1.0, 2.0))"),
        ("f16_to_u16", "bitcast<u16>(1.0h)"),
        ("u32_to_f16", "bitcast<f16>(1u)"),
        ("f16_lit_to_u32", "bitcast<u32>(1.0h)"),
        ("f16_ctor_to_u32", "bitcast<u32>(f16(1.0))"),
        ("u32_to_bool", "bitcast<bool>(1u)"),
        ("bool_to_u32", "bitcast<u32>(true)"),
    ] {
        let bad = format!(
            "enable f16; @compute @workgroup_size(1) fn cs_main() {{ let _x = {expr}; }}"
        );
        assert!(
            compile_to_spv(&bad, &SpvOptions::default()).is_err(),
            "{label}: invalid bitcast `{expr}` must fail"
        );
    }
}

#[test]
fn integer_dot_abstract_float_builtins_vec_lvalues_and_array_length_pass_spirv_val() {
    let src = r#"
@group(0) @binding(0) var<storage, read_write> out_v: vec4<f32>;
@group(0) @binding(1) var<storage, read_write> out_arr: array<vec4<f32>, 2>;
@group(0) @binding(2) var<storage, read_write> out_u: vec4<u32>;
@group(0) @binding(3) var<storage, read> dyn_buf: array<u32>;

@compute @workgroup_size(1)
fn cs_main() {
    let vf: vec2<f32> = vec2(1, 2.0);
    let vu: vec2<u32> = vec2(1, 2u);
    let vf3: vec3<f32> = vec3(1, 2, 3.0);

    let df: f32 = dot(vf, vec2f(3.0, 4.0));
    let dmf: f32 = dot(vec2(1, 2), vec2f(3.0, 4.0));
    let di: i32 = i32(dot(vec2i(1, -2), vec2i(3, 4)));
    let du3: u32 = u32(dot(vec3u(1u, 2u, 3u), vec3u(4u, 5u, 6u)));
    let du4: u32 = u32(dot(vec4(1, 2, 3, 4), vec4u(1u, 1u, 1u, 1u)));

    let len_v: f32 = length(vec2(3, 4));
    let u_sum = floor(1) + ceil(2) + fract(3) + sin(1) + cos(0) + exp(1) + log(2) + sqrt(4)
        + inverseSqrt(4);
    let n3 = vec3<f32>(normalize(vec3(1, 0, 0)));
    let m_s = f32(mix(0, 1, 0.5));
    let m_v = vec2<f32>(mix(0, vec2(1, 2), 0.5));
    let c_f = vec2<f32>(clamp(1, 0, vec2f(2.0, 3.0)));
    let c_i = vec2<i32>(clamp(1, 0, vec2i(2, 3)));
    let mn = f32(min(1, 2.0));
    let mx = u32(max(1, 2u));

    var lv = vec4f(0.0, 0.0, 0.0, 0.0);
    lv.x = df + dmf + len_v + f32(u_sum);
    lv.y = n3.x + m_s + m_v.y;
    lv.z += c_f.x + mn + vf3.z;
    lv.w = c_f.y;
    lv.r += 0.5;
    lv.g += 0.25;
    lv.b += 0.125;
    lv.a += 0.0625;

    out_v.x = lv.x;
    out_v.y = lv.y;
    out_v.z = lv.z;
    out_v.a = lv.a;
    out_arr[0u].y = lv.y;

    var uv = vec2u(0u, 0u);
    uv.x += vu.y + du3 + du4;
    uv.x++;
    uv.y = mx + arrayLength(&dyn_buf);
    out_u = vec4u(uv.x, uv.y, u32(di), u32(c_i.x));
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default())
        .expect("dot/builtins/lvalues/arrayLength shader must compile");

    let mut f32_ty = None;
    let mut u32_ty = None;
    let mut float_types = HashSet::new();
    let mut ptr_pointee = HashMap::<u32, u32>::new();
    let mut vec_ptr_types = HashSet::new();
    let mut bindings = HashMap::<u32, u32>::new();
    let mut val_ty = HashMap::<u32, u32>::new();
    let mut dot_count = 0usize;
    let mut imul_count = 0usize;
    let mut iadd_count = 0usize;
    let mut extract_count = 0usize;
    let mut vec_elem_stores = 0usize;
    let mut vec_elem_ac = HashSet::new();
    let mut array_lengths = Vec::new();
    let mut ext_ops = HashMap::<u32, Vec<(u32, Vec<u32>)>>::new();

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_TYPE_FLOAT if inst.len() >= 3 && inst[2] == 32 => {
            f32_ty = Some(inst[1]);
            float_types.insert(inst[1]);
        }
        OP_TYPE_INT if inst.len() >= 4 && inst[2] == 32 && inst[3] == 0 => {
            u32_ty = Some(inst[1]);
        }
        OP_TYPE_VECTOR if inst.len() >= 4 => {
            if Some(inst[2]) == f32_ty {
                float_types.insert(inst[1]);
            }
            vec_ptr_types.insert(inst[1]);
        }
        OP_TYPE_POINTER if inst.len() >= 4 => {
            ptr_pointee.insert(inst[1], inst[3]);
        }
        OP_DECORATE if inst.len() >= 4 && inst[2] == DEC_BINDING => {
            bindings.insert(inst[1], inst[3]);
        }
        OP_VARIABLE if inst.len() >= 3 => {
            val_ty.insert(inst[2], inst[1]);
        }
        OP_DOT if inst.len() >= 5 => {
            assert_eq!(Some(inst[1]), f32_ty, "OpDot must return f32");
            assert!(
                float_types.contains(val_ty.get(&inst[3]).unwrap_or(&0))
                    && float_types.contains(val_ty.get(&inst[4]).unwrap_or(&0)),
                "OpDot operands must be float vectors"
            );
            val_ty.insert(inst[2], inst[1]);
            dot_count += 1;
        }
        OP_I_MUL if inst.len() >= 5 => {
            val_ty.insert(inst[2], inst[1]);
            imul_count += 1;
        }
        OP_I_ADD if inst.len() >= 5 => {
            val_ty.insert(inst[2], inst[1]);
            iadd_count += 1;
        }
        OP_COMPOSITE_EXTRACT if inst.len() >= 5 => {
            val_ty.insert(inst[2], inst[1]);
            extract_count += 1;
        }
        OP_ACCESS_CHAIN if inst.len() >= 5 => {
            if let Some(&bty) = val_ty.get(&inst[3])
                && let Some(&bpointee) = ptr_pointee.get(&bty)
                && vec_ptr_types.contains(&bpointee)
            {
                vec_elem_ac.insert(inst[2]);
            }
            val_ty.insert(inst[2], inst[1]);
        }
        OP_STORE if inst.len() >= 3 => {
            if vec_elem_ac.contains(&inst[1]) {
                vec_elem_stores += 1;
            }
        }
        OP_ARRAY_LENGTH if inst.len() == 5 => {
            assert_eq!(Some(inst[1]), u32_ty, "OpArrayLength must return u32");
            array_lengths.push((inst[3], inst[4]));
            val_ty.insert(inst[2], inst[1]);
        }
        OP_EXT_INST if inst.len() >= 6 && inst[3] == 1 => {
            let arg_tys = inst[5..].iter().map(|id| val_ty.get(id).copied().unwrap_or(0)).collect();
            ext_ops.entry(inst[4]).or_default().push((inst[1], arg_tys));
            val_ty.insert(inst[2], inst[1]);
        }
        OP_CONSTANT
        | OP_LOAD
        | OP_COMPOSITE_CONSTRUCT
        | OP_CONVERT_S_TO_F
        | OP_CONVERT_U_TO_F
        | OP_CONVERT_F_TO_S
        | OP_CONVERT_F_TO_U
        | OP_BITCAST
        | OP_VECTOR_SHUFFLE
        | OP_F_ADD
        | OP_F_SUB
        | OP_F_MUL
        | OP_F_DIV
        | OP_F_NEGATE
        | OP_S_NEGATE
        | OP_SELECT
            if inst.len() >= 3 =>
        {
            val_ty.insert(inst[2], inst[1]);
        }
        _ => {}
    });

    assert_eq!(dot_count, 2, "expected 2 float OpDot instructions");
    assert_eq!(imul_count, 3, "expected 3 integer dot OpIMul instructions");
    assert!(extract_count >= 9, "expected component extracts for 2+3+4 integer dots");
    assert!(iadd_count >= 6, "expected OpIAdd reductions for 2+3+4 integer dots");
    assert!(vec_elem_stores >= 15, "expected scalar stores via vector OpAccessChain");

    for req in [
        GLSL_LENGTH,
        GLSL_FLOOR,
        GLSL_CEIL,
        GLSL_FRACT,
        GLSL_SIN,
        GLSL_COS,
        GLSL_EXP,
        GLSL_LOG,
        GLSL_SQRT,
        GLSL_INV_SQRT,
        GLSL_NORMALIZE,
        GLSL_F_MIX,
        GLSL_F_CLAMP,
        GLSL_S_CLAMP,
        GLSL_F_MIN,
        GLSL_U_MAX,
    ] {
        assert!(ext_ops.contains_key(&req), "missing GLSL.std.450 opcode {req}");
    }
    for req in [
        GLSL_LENGTH,
        GLSL_FLOOR,
        GLSL_CEIL,
        GLSL_FRACT,
        GLSL_SIN,
        GLSL_COS,
        GLSL_EXP,
        GLSL_LOG,
        GLSL_SQRT,
        GLSL_INV_SQRT,
        GLSL_NORMALIZE,
        GLSL_F_MIX,
    ] {
        for (res_ty, arg_tys) in &ext_ops[&req] {
            assert!(float_types.contains(res_ty), "float builtin {req} must return float type");
            for arg_ty in arg_tys {
                assert!(float_types.contains(arg_ty), "float builtin {req} must take float operand");
            }
        }
    }

    let dyn_var = bindings
        .iter()
        .find_map(|(&id, &b)| (b == 3).then_some(id))
        .expect("dyn_buf OpVariable at binding 3");
    assert_eq!(array_lengths, vec![(dyn_var, 0)]);
    verify_spirv_with_spirv_val("int_dot_builtins_vec_lvalues_array_length", &spv);

    // Top-level storage struct trailing runtime array: emits member index 1 when unwrapped,
    // or fails descriptively while storage structs remain wrapped in a synthetic block.
    let struct_arr_src = r#"
struct Buf {
    head: u32,
    items: array<u32>,
}
@group(0) @binding(0) var<storage, read> buf: Buf;
@group(0) @binding(1) var<storage, read_write> out: u32;
@compute @workgroup_size(1)
fn cs_main() {
    out = arrayLength(&buf.items);
}
"#;
    match compile_to_spv(struct_arr_src, &SpvOptions::default()) {
        Ok(s_spv) => {
            let mut saw_member_1 = false;
            for_each_spv_inst(&s_spv, |op, inst| {
                if op == OP_ARRAY_LENGTH && inst.len() == 5 && inst[4] == 1 {
                    saw_member_1 = true;
                }
            });
            assert!(saw_member_1, "expected OpArrayLength on TopBlock struct member 1");
            verify_spirv_with_spirv_val("array_length_top_block_struct", &s_spv);
        }
        Err(err) => {
            assert!(
                err.message.contains("TopBlock") || err.message.contains("wrapped"),
                "unexpected arrayLength(&buf.items) error: {err}"
            );
        }
    }

    let fixed_arr_src = r#"
@group(0) @binding(0) var<storage, read> fixed_buf: array<u32, 4>;
@group(0) @binding(1) var<storage, read_write> out: u32;
@compute @workgroup_size(1)
fn cs_main() {
    out = arrayLength(&fixed_buf);
}
"#;
    assert!(
        compile_to_spv(fixed_arr_src, &SpvOptions::default()).is_err(),
        "arrayLength on fixed-size storage array must fail"
    );

    let swizzle_lhs_src = r#"
@compute @workgroup_size(1)
fn cs_main() {
    var v = vec4f(0.0);
    v.xy = vec2f(1.0, 2.0);
}
"#;
    assert!(
        compile_to_spv(swizzle_lhs_src, &SpvOptions::default()).is_err(),
        "multi-component swizzle lvalue must fail"
    );
}
