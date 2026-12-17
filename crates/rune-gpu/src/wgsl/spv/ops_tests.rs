//! Regression tests for SPIR-V 1.3 boolean logical ops, widened `f16` arithmetic/deduplication,
//! half-float and 32-bit `bitcast`, pack/unpack builtins, integer `dot`, float-only builtin
//! coercion, vector component lvalues, and `arrayLength`.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::ops::{OP_LOGICAL_EQUAL, OP_LOGICAL_NOT_EQUAL};
use super::super::builtins_tests::for_each_spv_inst;
use super::super::{
    CAP_DERIVATIVE_CONTROL, DEC_BINDING, OP_ACCESS_CHAIN, OP_BITCAST, OP_BITWISE_AND,
    OP_BITWISE_OR, OP_BITWISE_XOR, OP_CAPABILITY, OP_COMPOSITE_CONSTRUCT, OP_COMPOSITE_EXTRACT, OP_CONSTANT, OP_CONVERT_F_TO_S,
    OP_CONVERT_F_TO_U, OP_CONVERT_S_TO_F, OP_CONVERT_U_TO_F, OP_DECORATE, OP_DOT, OP_EXT_INST,
    OP_F_ADD, OP_F_DIV, OP_F_MUL, OP_F_NEGATE, OP_F_ORD_EQUAL, OP_F_ORD_GREATER_THAN,
    OP_F_ORD_GREATER_THAN_EQUAL, OP_F_ORD_LESS_THAN, OP_F_ORD_LESS_THAN_EQUAL, OP_F_REM, OP_F_SUB,
    OP_F_UNORD_NOT_EQUAL, OP_FUNCTION_CALL, OP_FUNCTION_PARAMETER, OP_I_ADD, OP_I_EQUAL, OP_I_MUL, OP_I_NOT_EQUAL,
    OP_I_SUB, OP_LOAD, OP_LOGICAL_AND, OP_LOGICAL_OR, OP_NOT, OP_S_DIV, OP_S_GREATER_THAN,
    OP_S_GREATER_THAN_EQUAL, OP_S_LESS_THAN, OP_S_LESS_THAN_EQUAL, OP_S_NEGATE, OP_S_REM,
    OP_SELECT, OP_SHIFT_LEFT_LOGICAL, OP_SHIFT_RIGHT_ARITHMETIC, OP_SHIFT_RIGHT_LOGICAL, OP_STORE, OP_TYPE_BOOL,
    OP_TYPE_FLOAT, OP_TYPE_INT,
    OP_TYPE_POINTER, OP_TYPE_VECTOR,
    OP_U_DIV, OP_U_GREATER_THAN, OP_U_GREATER_THAN_EQUAL, OP_U_LESS_THAN, OP_U_LESS_THAN_EQUAL,
    OP_U_MOD, OP_VARIABLE, OP_VECTOR_SHUFFLE, SpvOptions,
};
use super::{
    GLSL_ATAN, GLSL_CEIL, GLSL_COS, GLSL_CROSS, GLSL_EXP, GLSL_F_ABS, GLSL_F_CLAMP, GLSL_F_MAX,
    GLSL_F_MIN, GLSL_F_MIX, GLSL_F_SIGN, GLSL_FLOOR, GLSL_FRACT, GLSL_INV_SQRT, GLSL_LENGTH,
    GLSL_LOG, GLSL_NORMALIZE, GLSL_PACK_HALF_2X16, GLSL_PACK_SNORM_2X16, GLSL_PACK_SNORM_4X8,
    GLSL_PACK_UNORM_2X16, GLSL_PACK_UNORM_4X8, GLSL_S_ABS, GLSL_S_CLAMP, GLSL_S_MAX, GLSL_S_MIN,
    GLSL_S_SIGN, GLSL_SIN, GLSL_SINH, GLSL_SQRT, GLSL_U_MAX, GLSL_UNPACK_HALF_2X16,
    GLSL_UNPACK_SNORM_2X16, GLSL_UNPACK_SNORM_4X8, GLSL_UNPACK_UNORM_2X16, GLSL_UNPACK_UNORM_4X8,
    OP_ARRAY_LENGTH, OP_DPDX, OP_DPDX_COARSE, OP_DPDX_FINE, OP_DPDY, OP_DPDY_COARSE, OP_DPDY_FINE,
    OP_FWIDTH, OP_FWIDTH_COARSE, OP_FWIDTH_FINE,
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
    let and_v4: bool = all(v4a & v4b);
    let or_v4: bool = any(v4a | v4b);

    out = vec4f(
        f32(eq_s) + f32(ne_s) + f32(and_s) + f32(or_s),
        f32(land_s) + f32(lor_s) + f32(any(eq_v2)) + f32(all(ne_v2)),
        f32(any(and_v2)) + f32(all(or_v2)),
        f32(eq_v4) + f32(ne_v4) + f32(and_v4) + f32(or_v4),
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
    return vec4<f32>(f32(arith) + b_s, cmps + c2.x + f32(length(v2)), c2.y + c4.x, c4.w + f32(sin(h0)));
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
        OP_I_ADD | OP_I_SUB | OP_I_MUL | OP_S_DIV | OP_U_DIV | OP_S_REM | OP_U_MOD
        | OP_I_EQUAL | OP_I_NOT_EQUAL | OP_S_LESS_THAN | OP_U_LESS_THAN | OP_S_LESS_THAN_EQUAL
        | OP_U_LESS_THAN_EQUAL | OP_S_GREATER_THAN | OP_U_GREATER_THAN | OP_S_GREATER_THAN_EQUAL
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
        OP_F_ADD, OP_F_SUB, OP_F_MUL, OP_F_DIV, OP_F_REM, OP_F_ORD_EQUAL, OP_F_UNORD_NOT_EQUAL,
        OP_F_ORD_LESS_THAN, OP_F_ORD_LESS_THAN_EQUAL, OP_F_ORD_GREATER_THAN, OP_F_ORD_GREATER_THAN_EQUAL,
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
    assert_eq!(
        [
            GLSL_PACK_SNORM_4X8,
            GLSL_PACK_UNORM_4X8,
            GLSL_PACK_SNORM_2X16,
            GLSL_PACK_UNORM_2X16,
            GLSL_PACK_HALF_2X16,
            GLSL_UNPACK_SNORM_2X16,
            GLSL_UNPACK_UNORM_2X16,
            GLSL_UNPACK_HALF_2X16,
            GLSL_UNPACK_SNORM_4X8,
            GLSL_UNPACK_UNORM_4X8,
        ],
        [54, 55, 56, 57, 58, 60, 61, 62, 63, 64]
    );
    let cast_spv =
        compile_to_spv(cast_src, &SpvOptions::default()).expect("half bitcast shader must compile");
    let (mut f32_t, mut u32_t, mut v2f_t, mut v4f_t) = (None, None, None, None);
    let mut c_vty = HashMap::<u32, u32>::new();
    let mut cast_ext = HashMap::<u32, Vec<(u32, u32)>>::new();
    let (mut shuffles, mut constructs, mut bitcasts) = (0usize, 0usize, 0usize);
    for_each_spv_inst(&cast_spv, |op, inst| match op {
        OP_TYPE_FLOAT if inst.len() >= 3 && inst[2] == 32 => f32_t = Some(inst[1]),
        OP_TYPE_INT if inst.len() >= 4 && inst[2] == 32 && inst[3] == 0 => u32_t = Some(inst[1]),
        OP_TYPE_VECTOR if inst.len() >= 4 && Some(inst[2]) == f32_t => match inst[3] {
            2 => v2f_t = Some(inst[1]),
            4 => v4f_t = Some(inst[1]),
            _ => {}
        },
        OP_EXT_INST if inst.len() >= 6 && inst[3] == 1 => {
            let arg_t = c_vty.get(&inst[5]).copied().unwrap_or(0);
            cast_ext.entry(inst[4]).or_default().push((inst[1], arg_t));
            c_vty.insert(inst[2], inst[1]);
        }
        OP_VECTOR_SHUFFLE if inst.len() >= 3 => {
            shuffles += 1;
            c_vty.insert(inst[2], inst[1]);
        }
        OP_COMPOSITE_CONSTRUCT if inst.len() >= 3 => {
            constructs += 1;
            c_vty.insert(inst[2], inst[1]);
        }
        OP_BITCAST if inst.len() >= 3 => {
            bitcasts += 1;
            c_vty.insert(inst[2], inst[1]);
        }
        OP_CONSTANT | OP_LOAD | OP_FUNCTION_PARAMETER | OP_COMPOSITE_EXTRACT if inst.len() >= 3 => {
            c_vty.insert(inst[2], inst[1]);
        }
        _ => {}
    });
    for (op, want_res, want_arg) in [
        (54, u32_t, v4f_t),
        (55, u32_t, v4f_t),
        (56, u32_t, v2f_t),
        (57, u32_t, v2f_t),
        (58, u32_t, v2f_t),
        (60, v2f_t, u32_t),
        (61, v2f_t, u32_t),
        (62, v2f_t, u32_t),
        (63, v4f_t, u32_t),
        (64, v4f_t, u32_t),
    ] {
        let calls = cast_ext.get(&op).unwrap_or_else(|| panic!("missing GLSL.std.450 op {op}"));
        for &(res, arg) in calls {
            assert_eq!(Some(res), want_res, "GLSL.std.450 op {op} result type mismatch");
            assert_eq!(Some(arg), want_arg, "GLSL.std.450 op {op} operand type mismatch");
        }
    }
    assert!(cast_ext[&58].len() >= 11);
    assert!(cast_ext[&62].len() >= 10);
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

    let track_src = r#"
enable f16;
@group(0) @binding(0) var<storage, read_write> out: vec4<u32>;
fn direct_v2h(v: vec2h) -> u32 { return bitcast<u32>(v); }
fn shadow_f32(h: f32) -> u32 { return bitcast<u32>(h); }
fn make_v2h() -> vec2h { return vec2h(0.5h, 1.5h); }
@compute @workgroup_size(1)
fn cs_main() {
    let v_sum = vec2h(1.0h, 2.0h) + vec2h(3.0h, 4.0h);
    let p1: u32 = bitcast<u32>(v_sum);
    let p2: u32 = bitcast<u32>(vec2(1.0h, 2.0h));
    let p3: u32 = bitcast<u32>(abs(vec2h(-1.0h, 2.0h)));
    let p4: u32 = bitcast<u32>(make_v2h());
    let h: f16 = 1.0h;
    var ok_shadow: u32 = shadow_f32(1.0f);
    {
        let h: f32 = 2.0f;
        ok_shadow = ok_shadow ^ bitcast<u32>(h);
    }
    out = vec4u(p1 ^ direct_v2h(v_sum), p2 ^ p3, p4 ^ u32(f32(h)), ok_shadow);
}
"#;
    let track_spv = compile_to_spv(track_src, &SpvOptions::default())
        .expect("logical f16 tracking across ops/params/shadowing must compile");
    let (mut pack_half, mut raw_bc) = (0usize, 0usize);
    for_each_spv_inst(&track_spv, |op, inst| match op {
        OP_EXT_INST if inst.len() >= 5 && inst[3] == 1 && inst[4] == 58 => pack_half += 1,
        OP_BITCAST => raw_bc += 1,
        _ => {}
    });
    assert_eq!(pack_half, 5, "expected 5 PackHalf2x16 ops for tracked vec2h bitcasts");
    assert_eq!(raw_bc, 2, "expected 2 raw OpBitcast ops for f32 param and shadowed f32 local");
    verify_spirv_with_spirv_val("f16_logical_tracking_bitcasts", &track_spv);

    for (label, body) in [
        ("f32_to_vec2f", "let _x = bitcast<vec2f>(1.0f);"),
        ("vec2f_to_u32", "let _x = bitcast<u32>(vec2f(1.0, 2.0));"),
        ("vec2h_to_vec2f", "let _x = bitcast<vec2f>(vec2h(1.0h, 2.0h));"),
        ("f16_to_u16", "let _x = bitcast<u16>(1.0h);"),
        ("u32_to_f16", "let _x = bitcast<f16>(1u);"),
        ("f16_lit_to_u32", "let _x = bitcast<u32>(1.0h);"),
        ("f16_let_lit_to_u32", "let h = 1.0h; let _x = bitcast<u32>(h);"),
        ("f16_while_let_to_u32", "var go = true; while (go) { let h = 1.0h; let _x = bitcast<u32>(h); go = false; }"),
        ("f16_shadow_identical_call", "let h: f16 = 1.0h; let _a = bitcast<f16>(h); { let h: f32 = 1.0f; let _b = bitcast<f16>(h); }"),
        ("f16_let_typed_to_u32", "let h: f16 = 1.0; let _x = bitcast<u32>(h);"),
        ("f16_var_to_u32", "var h: f16 = 1.0h; let _x = bitcast<u32>(h);"),
        ("f16_binop_to_u32", "let _x = bitcast<u32>(1.0h + 2.0h);"),
        ("f16_vec_elem_to_u32", "var v = vec2h(1.0h, 2.0h); let _x = bitcast<u32>(v.x);"),
        ("f16_arr_elem_to_u32", "var a: array<f16, 2>; let _x = bitcast<u32>(a[0]);"),
        ("f16_ctor_to_u32", "let _x = bitcast<u32>(f16(1.0));"),
        ("u32_to_bool", "let _x = bitcast<bool>(1u);"),
        ("bool_to_u32", "let _x = bitcast<u32>(true);"),
    ] {
        let bad = format!("enable f16; @compute @workgroup_size(1) fn cs_main() {{ {body} }}");
        assert!(
            compile_to_spv(&bad, &SpvOptions::default()).is_err(),
            "{label}: invalid bitcast `{body}` must fail"
        );
    }
    for (label, src) in [
        ("f16_param_to_u32", "enable f16; fn f(h: f16) -> u32 { return bitcast<u32>(h); } @compute @workgroup_size(1) fn cs() {}"),
        ("f16_const_to_u32", "enable f16; const H = 1.0h; @compute @workgroup_size(1) fn cs() { let _x = bitcast<u32>(H); }"),
    ] {
        assert!(compile_to_spv(src, &SpvOptions::default()).is_err(), "{label}: must fail");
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
    let di: i32 = dot(vec2i(1, -2), vec2i(3, 4));
    let du3: u32 = dot(vec3u(1u, 2u, 3u), vec3u(4u, 5u, 6u));
    let du4: u32 = dot(vec4(1, 2, 3, 4), vec4u(1u, 1u, 1u, 1u));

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
        OP_CONSTANT | OP_LOAD | OP_COMPOSITE_CONSTRUCT | OP_CONVERT_S_TO_F | OP_CONVERT_U_TO_F
        | OP_CONVERT_F_TO_S | OP_CONVERT_F_TO_U | OP_BITCAST | OP_VECTOR_SHUFFLE | OP_F_ADD
        | OP_F_SUB | OP_F_MUL | OP_F_DIV | OP_F_NEGATE | OP_S_NEGATE | OP_SELECT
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
        GLSL_LENGTH, GLSL_FLOOR, GLSL_CEIL, GLSL_FRACT, GLSL_SIN, GLSL_COS, GLSL_EXP, GLSL_LOG,
        GLSL_SQRT, GLSL_INV_SQRT, GLSL_NORMALIZE, GLSL_F_MIX, GLSL_F_CLAMP, GLSL_S_CLAMP, GLSL_F_MIN, GLSL_U_MAX,
    ] {
        assert!(ext_ops.contains_key(&req), "missing GLSL.std.450 opcode {req}");
    }
    for req in [
        GLSL_LENGTH, GLSL_FLOOR, GLSL_CEIL, GLSL_FRACT, GLSL_SIN, GLSL_COS, GLSL_EXP, GLSL_LOG,
        GLSL_SQRT, GLSL_INV_SQRT, GLSL_NORMALIZE, GLSL_F_MIX,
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

    for (label, stmt) in [
        ("dot_vec2i_as_f32", "let _x: f32 = dot(vec2i(1, 2), vec2i(3, 4));"),
        ("dot_vec2u_as_f32", "let _x: f32 = dot(vec2u(1u, 2u), vec2u(3u, 4u));"),
        ("dot_vec2u_as_i32", "let _x: i32 = dot(vec2u(1u, 2u), vec2u(3u, 4u));"),
        ("dot_vec2i_vec2u", "let _x = dot(vec2i(1, 2), vec2u(3u, 4u));"),
        ("dot_vec2u_vec2i", "let _x = dot(vec2u(1u, 2u), vec2i(3, 4));"),
        ("dot_vec2_neg_abs_vec2u", "let _x = dot(vec2(-1, 2), vec2u(3u, 4u));"),
        ("dot_vec2i_vec2f", "let _x = dot(vec2i(1, 2), vec2f(3.0, 4.0));"),
    ] {
        let bad = format!("@compute @workgroup_size(1) fn cs_main() {{ {stmt} }}");
        assert!(compile_to_spv(&bad, &SpvOptions::default()).is_err(), "{label}: must fail");
    }
}

#[test]
fn symmetric_abstract_int_binary_coercion_preserves_float_and_signed_shift() {
    let src = r#"
@group(0) @binding(0) var<uniform> u: vec4<f32>;
@group(0) @binding(1) var<uniform> ui: vec4<u32>;
@group(0) @binding(2) var<uniform> si: vec4<i32>;
@group(0) @binding(3) var<storage, read_write> out: vec4<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let af: f32 = 1 + u.x;
    let mf: f32 = 2 * u.y;
    let cf: bool = 1 < u.z;
    let vf: vec2<f32> = vec2(1, 2) + vec2f(0.5, 1.5);
    let vs: vec2<f32> = vec2(1, 2) + 0.5;
    let au: u32 = 1 + ui.x;
    let cu: bool = 1 < ui.y;
    let vu: vec2<u32> = vec2(1, 2) + 3u;
    let sf: f32 = f32(select(0, u.w, cf));
    let sh: i32 = si.x >> 1u;
    out = vec4f(
        af + mf + sf + f32(cf),
        vf.x + vf.y + vs.x + vs.y,
        f32(au) + f32(cu) + f32(vu.x),
        f32(sh),
    );
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default())
        .expect("symmetric abstract-int binary coercion shader must compile");
    let (mut f32_t, mut u32_t, mut v2u_t) = (None, None, None);
    let (mut f_add, mut f_mul, mut f_lt, mut u_lt, mut s_lt) = (0, 0, 0, 0, 0);
    let (mut s_to_f, mut f_to_s, mut f_to_u, mut shr_a, mut shr_l, mut i_add) = (0, 0, 0, 0, 0, 0);
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_TYPE_FLOAT if inst.len() >= 3 && inst[2] == 32 => f32_t = Some(inst[1]),
        OP_TYPE_INT if inst.len() >= 4 && inst[2] == 32 && inst[3] == 0 => u32_t = Some(inst[1]),
        OP_TYPE_VECTOR if inst.len() >= 4 && Some(inst[2]) == u32_t && inst[3] == 2 => {
            v2u_t = Some(inst[1]);
        }
        OP_F_ADD => f_add += 1,
        OP_F_MUL => f_mul += 1,
        OP_F_ORD_LESS_THAN => f_lt += 1,
        OP_U_LESS_THAN => u_lt += 1,
        OP_S_LESS_THAN => s_lt += 1,
        OP_CONVERT_S_TO_F => s_to_f += 1,
        OP_CONVERT_F_TO_S => f_to_s += 1,
        OP_CONVERT_F_TO_U => f_to_u += 1,
        OP_SHIFT_RIGHT_ARITHMETIC => shr_a += 1,
        OP_SHIFT_RIGHT_LOGICAL => shr_l += 1,
        OP_I_ADD if inst.len() >= 2 => {
            assert!(
                Some(inst[1]) == u32_t || Some(inst[1]) == v2u_t,
                "1 + u32 and vec2(1, 2) + 3u must emit unsigned OpIAdd"
            );
            i_add += 1;
        }
        OP_SELECT if inst.len() >= 2 => {
            assert_eq!(Some(inst[1]), f32_t, "select(0, u.w, cf) must return f32");
        }
        _ => {}
    });
    assert!(f_add >= 3 && f_mul >= 1 && f_lt == 1 && u_lt == 1 && s_lt == 0);
    assert!(s_to_f >= 4 && f_to_s == 0 && f_to_u == 0);
    assert_eq!((i_add, shr_a, shr_l), (2, 1, 0));
    verify_spirv_with_spirv_val("symmetric_abstract_int_binary_coercion", &spv);
}

#[test]
fn atan_sinh_and_cross_scalar_vec_f16_abstract_and_const_pass_spirv_val() {
    assert_eq!([GLSL_ATAN, GLSL_SINH, GLSL_CROSS], [18, 19, 68]);
    let src = r#"
enable f16;
const C_ATAN: f32 = atan(1.0);
const C_SINH = sinh(0.5);
const C_CROSS: vec3<f32> = cross(vec3(1, 0, 0), vec3(0, 1, 0));
struct CrossIn { a: vec3<f32>, s: f32, b: vec3<f32>, _p0: f32, v2: vec2<f32>, _p1: vec2<f32>, v4: vec4<f32> }
@group(0) @binding(0) var<uniform> u: CrossIn;
@group(0) @binding(1) var<storage, read_write> out: vec4<f32>;
@compute @workgroup_size(1) fn cs_main() {
    let c0: vec3<f32> = cross(u.a, u.b);
    let a1: f32 = atan(u.s); let a2: vec2<f32> = atan(u.v2);
    let a3: vec3<f32> = atan(u.a); let a4: vec4<f32> = atan(u.v4);
    let s1: f32 = sinh(u.s); let s2: vec2<f32> = sinh(u.v2);
    let s3: vec3<f32> = sinh(u.a); let s4: vec4<f32> = sinh(u.v4);
    let ai: f32 = atan(1) + sinh(0); let av2: vec2<f32> = atan(vec2(1, 2));
    let ac: vec3<f32> = cross(vec3(1, 0, 0), vec3(0, 1, 0));
    let ah: f16 = atan(f16(u.s));
    let ah2: u32 = bitcast<u32>(atan(vec2h(1.0h, 2.0h)));
    let sh2: u32 = bitcast<u32>(sinh(vec2h(0.5h, -0.5h)));
    let ch: vec3<f16> = cross(vec3<f16>(u.a), vec3(0, 1, 0));
    let ch_pack: u32 = bitcast<u32>(ch.xy);
    out = vec4<f32>(
        a1 + a2.x + a3.x + a4.x + c0.x + ac.x + C_ATAN + C_CROSS.z,
        s1 + s2.y + s3.y + s4.y + c0.y + ai + av2.y + C_SINH,
        a3.z + s3.z + c0.z + f32(ah) + f32(ch.z),
        a4.w + s4.w + f32(ah2 ^ sh2 ^ ch_pack),
    );
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("atan/sinh/cross shader compiles");
    let (mut f32_t, mut v3f_t, mut deriv_caps, mut pack_half) = (None, None, 0usize, 0usize);
    let (mut int_tys, mut float_tys) = (HashSet::new(), HashSet::new());
    let (mut const_u, mut ptr_member, mut load_member, mut val_ty) = (
        HashMap::<u32, u32>::new(), HashMap::<u32, u32>::new(),
        HashMap::<u32, u32>::new(), HashMap::<u32, u32>::new(),
    );
    let (mut atan_tys, mut sinh_tys, mut crosses) = (Vec::new(), Vec::new(), Vec::new());
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_CAPABILITY if inst.len() >= 2 && inst[1] == CAP_DERIVATIVE_CONTROL => deriv_caps += 1,
        OP_TYPE_INT if inst.len() >= 4 => { int_tys.insert(inst[1]); }
        OP_TYPE_FLOAT if inst.len() >= 3 => {
            assert_eq!(inst[2], 32, "widened f16 must not emit 16-bit OpTypeFloat");
            f32_t = Some(inst[1]); float_tys.insert(inst[1]);
        }
        OP_TYPE_VECTOR if inst.len() >= 4 && Some(inst[2]) == f32_t => {
            float_tys.insert(inst[1]);
            if inst[3] == 3 { v3f_t = Some(inst[1]); }
        }
        OP_CONSTANT if inst.len() >= 4 => {
            if int_tys.contains(&inst[1]) { const_u.insert(inst[2], inst[3]); }
            val_ty.insert(inst[2], inst[1]);
        }
        OP_ACCESS_CHAIN if inst.len() >= 5 => {
            if let Some(&m) = const_u.get(&inst[4]) { ptr_member.insert(inst[2], m); }
        }
        OP_LOAD if inst.len() >= 4 => {
            if let Some(&m) = ptr_member.get(&inst[3]) { load_member.insert(inst[2], m); }
            val_ty.insert(inst[2], inst[1]);
        }
        OP_COMPOSITE_CONSTRUCT | OP_CONVERT_S_TO_F | OP_VECTOR_SHUFFLE if inst.len() >= 3 => {
            val_ty.insert(inst[2], inst[1]);
        }
        OP_EXT_INST if inst.len() >= 6 && inst[3] == 1 => {
            val_ty.insert(inst[2], inst[1]);
            match inst[4] {
                GLSL_ATAN | GLSL_SINH => {
                    assert_eq!(inst.len(), 6);
                    assert!(float_tys.contains(&inst[1]) && val_ty.get(&inst[5]) == Some(&inst[1]));
                    if inst[4] == GLSL_ATAN { atan_tys.push(inst[1]); } else { sinh_tys.push(inst[1]); }
                }
                GLSL_CROSS => {
                    assert_eq!(inst.len(), 7);
                    assert_eq!(Some(inst[1]), v3f_t);
                    assert_eq!((val_ty.get(&inst[5]), val_ty.get(&inst[6])), (v3f_t.as_ref(), v3f_t.as_ref()));
                    crosses.push((inst[5], inst[6]));
                }
                GLSL_PACK_HALF_2X16 => pack_half += 1,
                _ => {}
            }
        }
        _ => {}
    });
    assert_eq!((atan_tys.len(), sinh_tys.len(), crosses.len(), pack_half, deriv_caps), (9, 7, 4, 3, 0));
    assert_eq!(atan_tys.iter().collect::<HashSet<_>>().len(), 4);
    assert_eq!(sinh_tys.iter().collect::<HashSet<_>>().len(), 4);
    assert_eq!((load_member.get(&crosses[0].0), load_member.get(&crosses[0].1)), (Some(&0), Some(&2)));
    verify_spirv_with_spirv_val("atan_sinh_and_cross", &spv);
    let edge_spv = compile_to_spv("const V = vec3(1, 0, 0); const CV = cross(V, V); @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(atan(~1) + sinh(~1) + dpdx(~1) + cross(V, V).x + CV.y, 0.0, 0.0, 1.0); }", &SpvOptions::default()).expect("bitnot/const vec compile");
    let (mut i32_t, mut nots, mut stofs) = (None, 0usize, 0usize);
    for_each_spv_inst(&edge_spv, |op, inst| match op { OP_TYPE_INT if inst.len() >= 4 && inst[2] == 32 && inst[3] == 1 => i32_t = Some(inst[1]), OP_NOT if inst.len() >= 2 => { assert_eq!(Some(inst[1]), i32_t); nots += 1; } OP_CONVERT_S_TO_F => stofs += 1, _ => {} });
    assert!(nots == 3 && stofs >= 3, "got ({nots}, {stofs})"); verify_spirv_with_spirv_val("atan_bitnot_and_const_vec", &edge_spv);
    let shad_spv = compile_to_spv("fn atan(x: f32) -> f32 { return x + 1.0; } @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(atan(1.0), 0.0, 0.0, 1.0); }", &SpvOptions::default()).expect("shadowed atan compiles");
    let (mut calls, mut ga) = (0usize, 0usize);
    for_each_spv_inst(&shad_spv, |op, inst| match op { OP_FUNCTION_CALL => calls += 1, OP_EXT_INST if inst.len() >= 6 && inst[3] == 1 && inst[4] == GLSL_ATAN => ga += 1, _ => {} });
    assert_eq!((calls, ga), (1, 0)); verify_spirv_with_spirv_val("shadowed_atan", &shad_spv);
}

#[test]
fn fragment_derivatives_emit_core_and_derivative_control_opcodes_and_pass_spirv_val() {
    assert_eq!(CAP_DERIVATIVE_CONTROL, 51);
    let ctrl_list = [
        ("dpdxFine", OP_DPDX_FINE), ("dpdyFine", OP_DPDY_FINE), ("fwidthFine", OP_FWIDTH_FINE),
        ("dpdxCoarse", OP_DPDX_COARSE), ("dpdyCoarse", OP_DPDY_COARSE), ("fwidthCoarse", OP_FWIDTH_COARSE),
    ];
    assert_eq!(
        [OP_DPDX, OP_DPDY, OP_FWIDTH, OP_DPDX_FINE, OP_DPDY_FINE, OP_FWIDTH_FINE, OP_DPDX_COARSE, OP_DPDY_COARSE, OP_FWIDTH_COARSE],
        [207, 208, 209, 210, 211, 212, 213, 214, 215]
    );
    let inspect = |spv: &[u32]| {
        let (mut f32_t, mut caps) = (None, 0usize);
        let (mut float_tys, mut val_ty, mut counts) =
            (HashSet::new(), HashMap::<u32, u32>::new(), HashMap::<u16, usize>::new());
        for_each_spv_inst(spv, |op, inst| match op {
            OP_CAPABILITY if inst.len() >= 2 && inst[1] == CAP_DERIVATIVE_CONTROL => caps += 1,
            OP_TYPE_FLOAT if inst.len() >= 3 && inst[2] == 32 => { f32_t = Some(inst[1]); float_tys.insert(inst[1]); }
            OP_TYPE_VECTOR if inst.len() >= 4 && Some(inst[2]) == f32_t => { float_tys.insert(inst[1]); }
            OP_DPDX | OP_DPDY | OP_FWIDTH | OP_DPDX_FINE | OP_DPDY_FINE | OP_FWIDTH_FINE
            | OP_DPDX_COARSE | OP_DPDY_COARSE | OP_FWIDTH_COARSE => {
                assert_eq!(inst.len(), 4);
                assert!(float_tys.contains(&inst[1]) && val_ty.get(&inst[3]) == Some(&inst[1]));
                *counts.entry(op).or_insert(0) += 1;
                val_ty.insert(inst[2], inst[1]);
            }
            OP_CONSTANT | OP_LOAD | OP_COMPOSITE_CONSTRUCT | OP_CONVERT_S_TO_F
            | OP_FUNCTION_PARAMETER if inst.len() >= 3 => { val_ty.insert(inst[2], inst[1]); }
            _ => {}
        });
        (caps, counts)
    };
    let core_src = r#"
fn aa_helper(d: f32) -> f32 { return fwidth(d); }
@vertex fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(vi & 1u), f32((vi >> 1u) & 1u), 0.0, 1.0);
}
@fragment fn fs(@location(0) s: f32, @location(1) v2: vec2<f32>, @location(2) v3: vec3<f32>, @location(3) v4: vec4<f32>) -> @location(0) vec4<f32> {
    let d1 = dpdx(s) + dpdy(s) + fwidth(s) + aa_helper(s) + dpdx(1) + fwidth(1.0);
    let d2 = dpdx(v2) + dpdy(v2) + fwidth(v2) + dpdx(vec2(1, 2));
    let d3 = dpdx(v3) + dpdy(v3) + fwidth(v3); let d4 = dpdx(v4) + dpdy(v4) + fwidth(v4);
    return vec4<f32>(d1 + d2.x + d3.x + d4.x, d2.y + d3.y + d4.y, d3.z + d4.z, d4.w);
}
"#;
    let core_spv = compile_to_spv(core_src, &SpvOptions::default()).expect("core derivs compile");
    let (core_caps, core_ops) = inspect(&core_spv);
    assert_eq!(core_caps, 0, "core-only derivatives must omit DerivativeControl");
    assert_eq!((core_ops.get(&OP_DPDX), core_ops.get(&OP_DPDY), core_ops.get(&OP_FWIDTH)), (Some(&6), Some(&4), Some(&6)));
    for (_, op) in ctrl_list { assert!(!core_ops.contains_key(&op), "unexpected opcode {op}"); }
    verify_spirv_with_spirv_val("fragment_derivatives_core", &core_spv);
    let ctrl_src = r#"
@fragment fn fs(@location(0) s: f32, @location(1) v2: vec2<f32>, @location(2) v3: vec3<f32>, @location(3) v4: vec4<f32>) -> @location(0) vec4<f32> {
    let a = dpdxFine(s) + dpdyFine(s) + fwidthFine(s) + dpdxCoarse(s) + dpdyCoarse(s) + fwidthCoarse(s);
    let b = dpdxFine(v2) + dpdyCoarse(v2); let c = fwidthFine(v3) + fwidthCoarse(v3);
    let d = dpdyFine(v4) + dpdxCoarse(v4);
    return vec4<f32>(a + b.x + c.x + d.x, b.y + c.y + d.y, c.z + d.z, d.w);
}
"#;
    let ctrl_spv = compile_to_spv(ctrl_src, &SpvOptions::default()).expect("ctrl derivs compile");
    let (ctrl_caps, ctrl_ops) = inspect(&ctrl_spv);
    assert_eq!(ctrl_caps, 1, "DerivativeControl must be emitted exactly once");
    for (name, op) in ctrl_list {
        assert_eq!(ctrl_ops.get(&op), Some(&2), "missing {name}");
        let one = format!("@fragment fn fs(@location(0) x: f32) -> @location(0) vec4<f32> {{ return vec4<f32>({name}(x), 0.0, 0.0, 1.0); }}");
        let (caps, ops) = inspect(&compile_to_spv(&one, &SpvOptions::default()).expect(name));
        assert_eq!((caps, ops.get(&op).copied()), (1, Some(1)), "{name}");
    }
    verify_spirv_with_spirv_val("fragment_derivatives_fine_coarse", &ctrl_spv);
}

#[test]
fn int_shifts_masked_and_div_rem_guarded_for_scalars_and_vectors() {
    let src = "struct In { si: i32, di: i32, su: u32, du: u32, vi: vec2<i32>, vdi: vec2<i32>, vu: vec2<u32>, vdu: vec2<u32>, sh: u32, _p0: u32, vsh: vec2<u32> }
@group(0) @binding(0) var<uniform> u: In; @group(0) @binding(1) var<storage, read_write> out: vec4<i32>;
@compute @workgroup_size(1) fn cs_main() {
    let a = (u.si / u.di) + (u.si % u.di) + (u.si << u.sh) + (u.si >> u.sh) + (u.si >> 2);
    let b = (u.su / u.du) + (u.su % u.du) + (u.su << u.sh) + (u.su >> u.sh);
    let va = (u.vi / u.vdi) + (u.vi % u.vdi) + (u.vi << u.vsh) + (u.vi >> u.vsh);
    let vb = (u.vu / u.vdu) + (u.vu % u.vdu) + (u.vu << u.vsh) + (u.vu >> u.vsh);
    out = vec4<i32>(a, i32(b), va.x + va.y, i32(vb.x + vb.y)); }";
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("guarded shift/div/rem compiles");
    let (mut b_t, mut i_t, mut u_t, mut vb_t, mut vi_t, mut vu_t) = (None, None, None, None, None, None);
    let (mut val_ty, mut def_op, mut consts) = (HashMap::<u32, u32>::new(), HashMap::<u32, u16>::new(), HashSet::<u32>::new());
    let (mut shifts, mut divs, mut selects, mut land, mut lor) = (0usize, 0usize, 0usize, 0usize, 0usize);
    for_each_spv_inst(&spv, |op, inst| {
        match op {
            OP_TYPE_BOOL if inst.len() >= 2 => b_t = Some(inst[1]),
            OP_TYPE_INT if inst.len() >= 4 && inst[2] == 32 && inst[3] == 1 => i_t = Some(inst[1]),
            OP_TYPE_INT if inst.len() >= 4 && inst[2] == 32 && inst[3] == 0 => u_t = Some(inst[1]),
            OP_TYPE_VECTOR if inst.len() >= 4 && inst[3] == 2 => {
                if Some(inst[2]) == b_t { vb_t = Some(inst[1]); }
                else if Some(inst[2]) == i_t { vi_t = Some(inst[1]); }
                else if Some(inst[2]) == u_t { vu_t = Some(inst[1]); }
            }
            OP_CONSTANT if inst.len() >= 4 && (Some(inst[1]) == i_t || Some(inst[1]) == u_t) => { consts.insert(inst[3]); }
            OP_SHIFT_LEFT_LOGICAL | OP_SHIFT_RIGHT_LOGICAL | OP_SHIFT_RIGHT_ARITHMETIC if inst.len() == 5 => {
                let want_u = if Some(inst[1]) == i_t || Some(inst[1]) == u_t { u_t } else { vu_t };
                assert_eq!(def_op.get(&inst[4]), Some(&OP_BITWISE_AND), "shift RHS must be masked");
                assert_eq!(val_ty.get(&inst[4]).copied(), want_u, "shift RHS must be unsigned");
                shifts += 1;
            }
            OP_S_DIV | OP_U_DIV | OP_S_REM | OP_U_MOD if inst.len() == 5 => {
                assert_eq!(def_op.get(&inst[4]), Some(&OP_SELECT), "divisor must be guarded by OpSelect");
                assert_eq!(val_ty.get(&inst[4]), Some(&inst[1]), "guarded divisor type mismatch");
                divs += 1;
            }
            OP_SELECT if inst.len() == 6 => {
                let want_b = if Some(inst[1]) == i_t || Some(inst[1]) == u_t { b_t } else { vb_t };
                assert_eq!(val_ty.get(&inst[3]).copied(), want_b, "OpSelect cond bool shape mismatch");
                assert_eq!((val_ty.get(&inst[4]), val_ty.get(&inst[5])), (Some(&inst[1]), Some(&inst[1])));
                selects += 1;
            }
            OP_LOGICAL_AND => land += 1,
            OP_LOGICAL_OR => lor += 1,
            _ => {}
        }
        if inst.len() >= 3 && matches!(op, OP_CONSTANT | OP_LOAD | OP_COMPOSITE_CONSTRUCT | OP_BITCAST | OP_BITWISE_AND | OP_I_EQUAL | OP_LOGICAL_AND | OP_LOGICAL_OR | OP_SELECT | OP_I_ADD | OP_S_DIV | OP_U_DIV | OP_S_REM | OP_U_MOD | OP_SHIFT_LEFT_LOGICAL | OP_SHIFT_RIGHT_LOGICAL | OP_SHIFT_RIGHT_ARITHMETIC) {
            val_ty.insert(inst[2], inst[1]);
            def_op.insert(inst[2], op);
        }
    });
    assert_eq!((shifts, divs, selects, land, lor), (9, 8, 8, 4, 4));
    assert!(consts.contains(&31) && consts.contains(&(i32::MIN as u32)) && consts.contains(&u32::MAX));
    verify_spirv_with_spirv_val("int_shifts_masked_and_div_rem_guarded", &spv);
}
