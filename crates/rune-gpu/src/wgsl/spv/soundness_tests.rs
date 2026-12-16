//! Regression tests for WGSL/SPIR-V scoping, oversized array copies, typed zero array constructors,
//! uninitialized function-scope variables, and compile-time `bool(...)` constant folding.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::builtins_tests::for_each_spv_inst;
use super::matrix::OP_CONSTANT_NULL;
use super::{
    DEC_ARRAY_STRIDE, DEC_OFFSET, OP_ACCESS_CHAIN, OP_COMPOSITE_CONSTRUCT, OP_CONSTANT,
    OP_CONSTANT_FALSE, OP_CONSTANT_TRUE, OP_DECORATE, OP_F_UNORD_NOT_EQUAL, OP_LABEL, OP_LOAD,
    OP_LOOP_MERGE,
    OP_MEMBER_DECORATE, OP_STORE, OP_TYPE_POINTER, OP_VARIABLE, SC_FUNCTION, SC_STORAGE_BUFFER,
    SC_UNIFORM, SpvOptions,
};
use crate::wgsl::tests::verify_spirv_with_spirv_val;
use crate::wgsl::{compile_to_spv, parse_and_validate};

#[test]
fn standalone_block_and_for_body_shadowing_do_not_leak() {
    let src = r#"
struct Packet {
    flag: u32,
}

@group(0) @binding(0) var<uniform> u_pkt: Packet;
@group(0) @binding(1) var<storage, read_write> pkt: Packet;
@group(0) @binding(2) var<storage, read_write> out: vec4<u32>;

@compute @workgroup_size(1)
fn cs_main() {
    {
        var pkt = Packet();
        pkt.flag = 11u;
    }
    pkt.flag = 22u;
    {
        let u_pkt = Packet();
        let _shadow = u_pkt.flag;
    }
    let from_uniform = u_pkt.flag;

    for (var i: u32 = 0u; i < 2u; i += 1u) {
        var i: u32 = 99u;
        var pkt = Packet();
        pkt.flag = i;
    }
    for (var k: u32 = 0u; k < 1u; pkt.flag += k) {
        var pkt = Packet();
        let k: u32 = 77u;
        pkt.flag = k;
    }
    out = vec4u(pkt.flag, from_uniform, 0u, 1u);
}
"#;

    let spv = compile_to_spv(src, &SpvOptions::default())
        .expect("block and for-body shadowing shader must compile to SPIR-V");
    let mut ptr_sc: HashMap<u32, u32> = HashMap::new();
    let mut val_ty: HashMap<u32, u32> = HashMap::new();
    let mut const_u32: HashMap<u32, u32> = HashMap::new();
    let mut cont_labels: Vec<u32> = Vec::new();
    let mut cur_label = None;
    let mut var_99: Option<u32> = None;
    let mut saw_post_block_sb_22 = false;
    let mut saw_uniform_load = false;
    let mut loop1_cont_stores: Vec<u32> = Vec::new();
    let mut loop2_cont_sb_store = false;

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_TYPE_POINTER if inst.len() >= 4 => {
            ptr_sc.insert(inst[1], inst[2]);
        }
        OP_CONSTANT if inst.len() >= 4 => {
            const_u32.insert(inst[2], inst[3]);
        }
        OP_VARIABLE if inst.len() >= 3 => {
            val_ty.insert(inst[2], inst[1]);
        }
        OP_ACCESS_CHAIN if inst.len() >= 4 => {
            if let Some(&bty) = val_ty.get(&inst[3])
                && let (Some(&bsc), Some(&rsc)) = (ptr_sc.get(&bty), ptr_sc.get(&inst[1]))
            {
                assert_eq!(bsc, rsc, "OpAccessChain storage class mismatch after shadowed scope");
            }
            val_ty.insert(inst[2], inst[1]);
        }
        OP_LOOP_MERGE if inst.len() >= 3 => cont_labels.push(inst[2]),
        OP_LABEL if inst.len() >= 2 => cur_label = Some(inst[1]),
        OP_LOAD if inst.len() >= 4 => {
            if let Some(&pty) = val_ty.get(&inst[3])
                && ptr_sc.get(&pty) == Some(&SC_UNIFORM)
            {
                saw_uniform_load = true;
            }
            val_ty.insert(inst[2], inst[1]);
        }
        OP_STORE if inst.len() >= 3 => {
            let sc = val_ty.get(&inst[1]).and_then(|t| ptr_sc.get(t)).copied();
            if sc == Some(SC_FUNCTION) && const_u32.get(&inst[2]) == Some(&99) {
                var_99 = Some(inst[1]);
            }
            if sc == Some(SC_STORAGE_BUFFER) && const_u32.get(&inst[2]) == Some(&22) {
                saw_post_block_sb_22 = true;
            }
            if cur_label == cont_labels.first().copied() {
                loop1_cont_stores.push(inst[1]);
            }
            if cur_label == cont_labels.get(1).copied() && sc == Some(SC_STORAGE_BUFFER) {
                loop2_cont_sb_store = true;
            }
        }
        _ => {}
    });

    assert!(saw_post_block_sb_22, "post-block `pkt.flag = 22u` must write StorageBuffer global");
    assert!(saw_uniform_load, "post-block `u_pkt.flag` must read Uniform global");
    assert!(!loop1_cont_stores.is_empty(), "first for-loop update must store loop variable");
    if let Some(inner_i) = var_99 {
        assert!(
            !loop1_cont_stores.contains(&inner_i),
            "for-loop update must increment init `i`, not body-shadowed `i`"
        );
    }
    assert!(loop2_cont_sb_store, "second for-loop update must write outer StorageBuffer `pkt`");
    verify_spirv_with_spirv_val("standalone_block_and_for_body_shadowing", &spv);
}

#[test]
fn oversized_block_array_copy_uses_structured_loop_without_word_count_overflow() {
    let src = r#"
struct BigWrap {
    items: array<u32, 65533>,
    tail: u32,
}

@group(0) @binding(0) var<storage, read> src_arr: array<u32, 65533>;
@group(0) @binding(1) var<storage, read_write> dst_arr: array<u32, 65533>;
@group(0) @binding(2) var<storage, read> src_wrap: BigWrap;
@group(0) @binding(3) var<storage, read_write> dst_wrap: BigWrap;
@group(0) @binding(4) var<uniform> u_mats: array<mat3x2f, 65>;
@group(0) @binding(5) var<storage, read_write> out: vec4<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let a = src_arr;
    dst_arr = a;
    let w = src_wrap;
    dst_wrap = w;
    let m = u_mats;
    out = vec4f(m[64u][0u].x, 0.0, 0.0, 1.0);
}
"#;

    let spv = compile_to_spv(src, &SpvOptions::default())
        .expect("oversized 65533-element block array copy must compile via structured loop");
    assert!(spv.len() < 10_000, "large array copy must use loops, not unroll ({} words)", spv.len());

    let mut decorated = HashSet::new();
    let mut ptr_info: HashMap<u32, (u32, u32)> = HashMap::new();
    let mut val_ty: HashMap<u32, u32> = HashMap::new();
    let mut loop_merges = 0usize;

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_MEMBER_DECORATE if inst.len() >= 4 && inst[3] == DEC_OFFSET => {
            decorated.insert(inst[1]);
        }
        OP_DECORATE if inst.len() >= 3 && inst[2] == DEC_ARRAY_STRIDE => {
            decorated.insert(inst[1]);
        }
        OP_TYPE_POINTER if inst.len() >= 4 => {
            ptr_info.insert(inst[1], (inst[2], inst[3]));
        }
        OP_VARIABLE if inst.len() >= 3 => {
            if let Some(&(SC_FUNCTION, pointee)) = ptr_info.get(&inst[1]) {
                assert!(
                    !decorated.contains(&pointee),
                    "loop copy must not allocate decorated block/strided Function variable"
                );
            }
            val_ty.insert(inst[2], inst[1]);
        }
        OP_ACCESS_CHAIN if inst.len() >= 4 => {
            val_ty.insert(inst[2], inst[1]);
        }
        OP_COMPOSITE_CONSTRUCT if inst.len() >= 3 => {
            assert!(inst.len() <= u16::MAX as usize, "OpCompositeConstruct word count overflow");
            val_ty.insert(inst[2], inst[1]);
        }
        OP_LOAD if inst.len() >= 4 => {
            if let Some(&pty) = val_ty.get(&inst[3])
                && let Some(&(_, pointee)) = ptr_info.get(&pty)
            {
                assert_eq!(pointee, inst[1], "OpLoad pointee/result type mismatch");
            }
            val_ty.insert(inst[2], inst[1]);
        }
        OP_STORE if inst.len() >= 3 => {
            if let Some(&pty) = val_ty.get(&inst[1])
                && let Some(&(_, pointee)) = ptr_info.get(&pty)
                && let Some(&obj_ty) = val_ty.get(&inst[2])
            {
                assert_eq!(pointee, obj_ty, "OpStore pointee/object type mismatch");
            }
        }
        OP_LOOP_MERGE => loop_merges += 1,
        _ => {}
    });

    assert!(loop_merges >= 5, "expected at least 5 structured copy loops, got {loop_merges}");
    verify_spirv_with_spirv_val("oversized_block_array_copy_loop", &spv);
}

#[test]
fn explicitly_typed_zero_array_ctors_and_invalid_lengths_validated() {
    let ok_src = r#"
const N: u32 = 3u;

fn make_arr() -> array<u32, 2> {
    return array<u32, 2>();
}

@group(0) @binding(0) var<storage, read_write> out: vec4<u32>;

@compute @workgroup_size(1)
fn cs_main() {
    var a: array<u32, 2> = array<u32, 2>();
    var b: array<f32, N> = array<f32, N>();
    var c: array<u32, 1 + 1> = array<u32, 2>();
    c = array<u32, 2>();
    var d = array<u32, 2>();
    d = a;
    let e = make_arr();
    out = vec4u(c[0u] + d[1u] + e[0u], u32(b[2u]), 0u, 1u);
}
"#;
    parse_and_validate(ok_src).expect("explicitly typed zero-value array<T, N>() must validate");
    let spv = compile_to_spv(ok_src, &SpvOptions::default())
        .expect("explicitly typed zero-value array<T, N>() must compile to SPIR-V");
    verify_spirv_with_spirv_val("explicitly_typed_zero_array_ctors", &spv);

    for (label, stmt) in [
        ("empty_array", "let bad = array();"),
        ("unsized_zero", "let bad = array<u32>();"),
        ("zero_len", "let bad = array<u32, 0>();"),
        ("too_few", "let bad = array<u32, 2>(1u);"),
        ("too_many", "let bad = array<u32, 2>(1u, 2u, 3u);"),
        ("decl_len_mismatch", "var bad: array<u32, 2> = array<u32, 3>();"),
        ("decl_elem_mismatch", "var bad: array<u32, 2> = array<f32, 2>();"),
    ] {
        let bad_src = format!("@compute @workgroup_size(1) fn cs_main() {{ {stmt} }}");
        assert!(
            parse_and_validate(&bad_src).is_err(),
            "{label}: invalid array constructor must fail validation"
        );
    }
}

#[test]
fn uninitialized_function_vars_are_zero_initialized() {
    let src = r#"
struct Boxed {
    x: u32,
    arr: array<f32, 2>,
}

@group(0) @binding(0) var<storage, read_write> out: vec4<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    var acc = 0.0;
    for (var i: u32 = 0u; i < 2u; i++) {
        var s_u: u32;
        var s_f: f32;
        var s_b: bool;
        var v: vec4f;
        var m: mat2x2f;
        var a: array<u32, 4>;
        var st: Boxed;
        acc += f32(s_u) + s_f + f32(s_b) + v.x + m[0u].y + f32(a[i]) + f32(st.x) + st.arr[1u];
        a[0u] = 9u;
        st.x = 5u;
    }
    out = vec4f(acc, 0.0, 0.0, 1.0);
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default())
        .expect("uninitialized local vars must compile to SPIR-V");

    let mut fn_vars = HashSet::new();
    let mut null_consts = HashSet::new();
    let mut stored_vars = HashSet::new();
    let mut in_loop = false;
    let mut null_stores_in_loop = 0usize;

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_CONSTANT_NULL if inst.len() >= 3 => {
            null_consts.insert(inst[2]);
        }
        OP_VARIABLE if inst.len() >= 4 && inst[3] == SC_FUNCTION => {
            fn_vars.insert(inst[2]);
        }
        OP_LOOP_MERGE => in_loop = true,
        OP_STORE if inst.len() >= 3 => {
            if fn_vars.contains(&inst[1]) {
                stored_vars.insert(inst[1]);
                if in_loop && null_consts.contains(&inst[2]) {
                    null_stores_in_loop += 1;
                }
            }
        }
        OP_LOAD | OP_ACCESS_CHAIN if inst.len() >= 4 => {
            if fn_vars.contains(&inst[3]) {
                assert!(
                    stored_vars.contains(&inst[3]),
                    "Function variable {} read or indexed before zero-initialization OpStore",
                    inst[3]
                );
            }
        }
        _ => {}
    });

    assert_eq!(stored_vars.len(), fn_vars.len(), "every Function var must be initialized");
    assert!(null_stores_in_loop >= 2, "array and struct locals must re-zero with OpConstantNull");
    verify_spirv_with_spirv_val("uninitialized_function_vars_zero_init", &spv);
}

#[test]
fn const_bool_casts_fold_numeric_and_nan_values() {
    let src = r#"
const B_TRUE = bool(true);
const B_FALSE = bool(false);
const B_U1 = bool(1u);
const B_U0 = bool(0u);
const B_I1 = bool(-1i);
const B_I0 = bool(0i);
const B_F1 = bool(1.0);
const B_F1F = bool(1.0f);
const B_F0 = bool(0.0);
const B_NEG0 = bool(-0.0);
const B_NEG0F = bool(-0.0f);
const B_H1 = bool(0.5h);
const B_HNEG0 = bool(-0.0h);
const B_AI = bool(7);
const B_AI0 = bool(0);
const B_ZERO = bool();

@group(0) @binding(0) var<storage, read_write> out: vec4<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    var z: f32 = 0.0;
    let b_nan = bool(z / z);
    out = vec4f(f32(B_U1), f32(B_NEG0), f32(b_nan), f32(B_ZERO));
}
"#;
    let module = parse_and_validate(src).expect("const bool casts must validate");
    for (name, expected) in [
        ("B_TRUE", true),
        ("B_FALSE", false),
        ("B_U1", true),
        ("B_U0", false),
        ("B_I1", true),
        ("B_I0", false),
        ("B_F1", true),
        ("B_F1F", true),
        ("B_F0", false),
        ("B_NEG0", false),
        ("B_NEG0F", false),
        ("B_H1", true),
        ("B_HNEG0", false),
        ("B_AI", true),
        ("B_AI0", false),
        ("B_ZERO", false),
    ] {
        assert_eq!(module.const_bool(name), Some(expected), "const {name} folded incorrectly");
    }

    let spv = compile_to_spv(src, &SpvOptions::default())
        .expect("const bool casts shader must compile to SPIR-V");
    let (mut has_true, mut has_false, mut has_funord_ne) = (false, false, false);
    for_each_spv_inst(&spv, |op, _| {
        has_true |= op == OP_CONSTANT_TRUE;
        has_false |= op == OP_CONSTANT_FALSE;
        has_funord_ne |= op == OP_F_UNORD_NOT_EQUAL;
    });
    assert!(has_true && has_false, "expected both OpConstantTrue and OpConstantFalse");
    assert!(has_funord_ne, "runtime bool(z / z) must emit OpFUnordNotEqual for NaN semantics");
    verify_spirv_with_spirv_val("const_bool_casts_fold", &spv);
}