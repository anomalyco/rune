//! Regression tests for WGSL/SPIR-V scoping, oversized array copies, typed zero array constructors,
//! uninitialized function-scope variables, and compile-time `bool(...)` constant folding.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use super::builtins_tests::for_each_spv_inst;
use super::fn_emit::{DEC_CENTROID, DEC_INVARIANT, DEC_NO_PERSPECTIVE, OP_PHI};
use super::matrix::OP_CONSTANT_NULL;
use super::{
    DEC_ARRAY_STRIDE, DEC_FLAT, DEC_LOCATION, DEC_OFFSET, OP_ACCESS_CHAIN, OP_BRANCH,
    OP_BRANCH_CONDITIONAL, OP_COMPOSITE_CONSTRUCT, OP_COMPOSITE_EXTRACT, OP_CONSTANT,
    OP_CONSTANT_FALSE, OP_CONSTANT_TRUE, OP_DECORATE, OP_ENTRY_POINT, OP_F_ADD,
    OP_F_ORD_GREATER_THAN, OP_F_UNORD_NOT_EQUAL, OP_FUNCTION, OP_FUNCTION_CALL, OP_FUNCTION_END,
    OP_LABEL, OP_LOAD, OP_LOGICAL_AND, OP_LOGICAL_OR, OP_LOOP_MERGE, OP_MEMBER_DECORATE,
    OP_SELECTION_MERGE, OP_STORE, OP_SWITCH, OP_TYPE_POINTER, OP_VARIABLE, OP_VECTOR_SHUFFLE,
    SC_FUNCTION, SC_INPUT, SC_OUTPUT, SC_STORAGE_BUFFER, SC_UNIFORM, SpvOptions, emit_spv,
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

#[test]
fn short_circuit_logical_ops_emit_selection_merge_and_valid_phi_predecessors() {
    let src = r#"
struct State {
    a: u32,
    b: u32,
    c: u32,
    d: u32,
}

@group(0) @binding(0) var<storage, read> flags: vec4<u32>;
@group(0) @binding(1) var<storage, read_write> out: State;

fn bump() -> bool {
    out.d = out.d + 1u;
    return true;
}

fn bump_idx() -> bool {
    out.c = out.c + 1u;
    return true;
}

@compute @workgroup_size(1)
fn cs_main() {
    let a = flags.x != 0u;
    let b = flags.y != 0u;
    let c = flags.z != 0u;
    let d = flags.w != 0u;
    let and_res = a && bump();
    let or_res = b || bump();
    let nested = (a && b && bump()) || (c && (d || bump()));
    var count: u32 = 0u;
    while (count < 2u && (a || b)) {
        count += 1u;
    }
    var arr: array<vec4<u32>, 2>;
    arr[0u] = vec4<u32>(1u, 2u, 3u, 4u);
    arr[1u] = vec4<u32>(5u, 6u, 7u, 8u);
    let swiz = arr[select(0u, 1u, a && bump_idx())].xy;
    if (and_res && or_res && nested) {
        out.a = count;
        out.b = swiz.x + swiz.y;
    }
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default())
        .expect("short-circuit logical ops shader must compile to SPIR-V");

    let mut total_fn_calls = 0usize;
    let mut logical_and_or = 0usize;
    let mut total_phis = 0usize;
    let mut total_sel_merges = 0usize;

    let mut labels: HashSet<u32> = HashSet::new();
    let mut branch_targets: Vec<u32> = Vec::new();
    let mut preds: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut phis: Vec<(u32, Vec<u32>)> = Vec::new();
    let mut cur_label: Option<u32> = None;
    let mut saw_non_phi = false;
    let mut in_fn = false;

    let check_fn = |labels: &HashSet<u32>,
                    branch_targets: &[u32],
                    preds: &HashMap<u32, Vec<u32>>,
                    phis: &[(u32, Vec<u32>)]| {
        for tgt in branch_targets {
            assert!(labels.contains(tgt), "branch/merge targets undefined label {tgt}");
        }
        for (blk, parents) in phis {
            let mut expected = preds.get(blk).cloned().unwrap_or_default();
            expected.sort_unstable();
            let mut got = parents.clone();
            got.sort_unstable();
            assert_eq!(got, expected, "OpPhi in block {blk} has mismatched predecessors");
            let uniq: HashSet<u32> = parents.iter().copied().collect();
            assert_eq!(uniq.len(), parents.len(), "OpPhi in block {blk} has duplicate parents");
        }
    };

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_FUNCTION if inst.len() >= 5 => {
            in_fn = true;
            cur_label = None;
            saw_non_phi = false;
            labels.clear();
            branch_targets.clear();
            preds.clear();
            phis.clear();
        }
        OP_FUNCTION_END => {
            check_fn(&labels, &branch_targets, &preds, &phis);
            in_fn = false;
            cur_label = None;
        }
        OP_LABEL if in_fn && inst.len() >= 2 => {
            assert!(labels.insert(inst[1]), "duplicate OpLabel {}", inst[1]);
            cur_label = Some(inst[1]);
            saw_non_phi = false;
        }
        OP_PHI if in_fn && inst.len() >= 5 => {
            assert!(!saw_non_phi, "OpPhi emitted after non-OpPhi instruction in block {cur_label:?}");
            let blk = cur_label.expect("OpPhi must be inside a block");
            let mut parents = Vec::new();
            for pair in inst[3..].chunks_exact(2) {
                parents.push(pair[1]);
            }
            phis.push((blk, parents));
            total_phis += 1;
        }
        OP_SELECTION_MERGE if in_fn && inst.len() >= 3 => {
            saw_non_phi = true;
            branch_targets.push(inst[1]);
            total_sel_merges += 1;
        }
        OP_LOOP_MERGE if in_fn && inst.len() >= 4 => {
            saw_non_phi = true;
            branch_targets.push(inst[1]);
            branch_targets.push(inst[2]);
        }
        OP_BRANCH if in_fn && inst.len() >= 2 => {
            saw_non_phi = true;
            let src_blk = cur_label.expect("OpBranch must be inside a block");
            branch_targets.push(inst[1]);
            preds.entry(inst[1]).or_default().push(src_blk);
        }
        OP_BRANCH_CONDITIONAL if in_fn && inst.len() >= 4 => {
            saw_non_phi = true;
            let src_blk = cur_label.expect("OpBranchConditional must be inside a block");
            branch_targets.push(inst[2]);
            branch_targets.push(inst[3]);
            preds.entry(inst[2]).or_default().push(src_blk);
            preds.entry(inst[3]).or_default().push(src_blk);
        }
        OP_FUNCTION_CALL if in_fn && inst.len() >= 4 => {
            saw_non_phi = true;
            total_fn_calls += 1;
        }
        OP_LOGICAL_AND | OP_LOGICAL_OR if in_fn => {
            saw_non_phi = true;
            logical_and_or += 1;
        }
        _ if in_fn && cur_label.is_some() => {
            saw_non_phi = true;
        }
        _ => {}
    });

    assert_eq!(logical_and_or, 0, "runtime &&/|| must not emit branchless OpLogicalAnd/Or");
    assert!(total_phis >= 10, "expected short-circuit OpPhi for every runtime &&/||, got {total_phis}");
    assert!(total_sel_merges >= total_phis, "every OpPhi merge needs an OpSelectionMerge");
    assert_eq!(
        total_fn_calls, 5,
        "speculative emit_lvalue rollback must keep 4 bump() + 1 bump_idx() call without duplication"
    );
    verify_spirv_with_spirv_val("short_circuit_logical_ops", &spv);

    // Module-const logical expressions must stay branchless while resolving const_visiting.
    let const_src = r#"
const C_AND = true && false;
const C_OR = false || true;
@group(0) @binding(0) var<storage, read_write> out: vec4<u32>;
@compute @workgroup_size(1)
fn cs_main() {
    out = vec4<u32>(u32(C_AND), u32(C_OR), 0u, 1u);
}
"#;
    let const_spv = compile_to_spv(const_src, &SpvOptions::default())
        .expect("module-const logical ops must compile");
    let (mut has_and, mut has_or, mut const_phis) = (false, false, 0usize);
    for_each_spv_inst(&const_spv, |op, _| match op {
        OP_LOGICAL_AND => has_and = true,
        OP_LOGICAL_OR => has_or = true,
        OP_PHI => const_phis += 1,
        _ => {}
    });
    assert!(has_and && has_or, "module-const &&/|| must keep branchless OpLogicalAnd/Or");
    assert_eq!(const_phis, 0, "module-const &&/|| must not emit OpPhi");
    verify_spirv_with_spirv_val("const_logical_ops_branchless", &const_spv);
}

#[test]
fn exponential_composite_const_dag_memoizes_linearly_and_preserves_dominance() {
    let mut src = String::from("const C0 = vec2<f32>(1.0, 0.5);
");
    for i in 1..=31 {
        writeln!(src, "const C{i} = C{prev} + C{prev};", prev = i - 1).expect("write");
    }
    src.push_str(
        r#"
@group(0) @binding(0) var<storage, read> cond: vec4<u32>;
@group(0) @binding(1) var<storage, read_write> out: vec4<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    var acc = C31 + C31;
    if (cond.x != 0u) {
        acc += C31;
    } else {
        acc += C31;
    }
    let guarded = (cond.y != 0u) && (C31.x > 0.0);
    acc += C31;
    out = vec4<f32>(acc.x, acc.y, f32(guarded), 1.0);
}
"#,
    );

    let spv = compile_to_spv(&src, &SpvOptions::default())
        .expect("31-level composite-const DAG must compile without exponential blowup");
    assert!(spv.len() < 4_000, "memoized DAG should stay compact, got {} words", spv.len());

    let mut cur_blk = 0u32;
    let mut fadd_blk: HashMap<u32, u32> = HashMap::new();
    let mut fadd_count = 0usize;
    fn count_cross_block(ids: &[u32], blk: u32, map: &HashMap<u32, u32>) -> usize {
        ids.iter().filter(|id| map.get(id).is_some_and(|&def_blk| def_blk != blk)).count()
    }
    let mut cross_block_uses = 0usize;

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_LABEL if inst.len() >= 2 => cur_blk = inst[1],
        OP_F_ADD if inst.len() >= 5 => {
            cross_block_uses += count_cross_block(&inst[3..5], cur_blk, &fadd_blk);
            fadd_blk.insert(inst[2], cur_blk);
            fadd_count += 1;
        }
        OP_STORE if inst.len() >= 3 => {
            cross_block_uses += count_cross_block(&inst[1..3], cur_blk, &fadd_blk);
        }
        OP_COMPOSITE_EXTRACT if inst.len() >= 4 => {
            cross_block_uses += count_cross_block(&inst[3..4], cur_blk, &fadd_blk);
        }
        OP_COMPOSITE_CONSTRUCT if inst.len() >= 4 => {
            cross_block_uses += count_cross_block(&inst[3..], cur_blk, &fadd_blk);
        }
        OP_F_ORD_GREATER_THAN if inst.len() >= 5 => {
            cross_block_uses += count_cross_block(&inst[3..5], cur_blk, &fadd_blk);
        }
        _ => {}
    });

    assert!(fadd_count < 250, "expected linear OpFAdd count, got {fadd_count}");
    assert!(fadd_count >= 150, "expected fresh per-block DAG emission, got {fadd_count}");
    assert_eq!(cross_block_uses, 0, "const_memo must not reuse SSA IDs across OpLabel boundaries");
    verify_spirv_with_spirv_val("exponential_composite_const_dag", &spv);
}

#[test]
fn deep_struct_chains_and_const_expr_trees_return_clean_err_without_stack_overflow() {
    let mut structs = String::from("struct S0 { x: u32, }
");
    for i in 1..=120 {
        writeln!(structs, "struct S{i} {{ a: S{prev}, }}", prev = i - 1).expect("write");
    }
    for (label, suffix) in [
        (
            "storage_global",
            "@group(0) @binding(0) var<storage, read> g: S120; @compute @workgroup_size(1) fn cs_main() {}",
        ),
        (
            "local_var",
            "@compute @workgroup_size(1) fn cs_main() { var s: S120; _ = s.a; }",
        ),
        (
            "zero_ctor",
            "@compute @workgroup_size(1) fn cs_main() { let s = S120(); _ = s.a; }",
        ),
    ] {
        let src = format!("{structs}{suffix}
");
        let err = compile_to_spv(&src, &SpvOptions::default())
            .expect_err("deep struct chain must return depth error");
        assert!(err.to_string().contains("depth"), "{label}: unexpected error: {err}");
    }

    // Diamond struct DAG within MAX_COMPOSITE_DEPTH compiles in linear time.
    let mut diamond = String::from("struct D0 { x: u32, }
");
    for i in 1..=20 {
        writeln!(diamond, "struct D{i} {{ a: D{p}, b: D{p}, }}", p = i - 1).expect("write");
    }
    diamond.push_str(
        "@group(0) @binding(0) var<storage, read> d: D20; @compute @workgroup_size(1) fn cs_main() {}
",
    );
    compile_to_spv(&diamond, &SpvOptions::default())
        .expect("20-level diamond struct DAG within depth cap must compile");

    // Deep switch case selector expressions (> MAX_CONST_DEPTH = 64, <= MAX_PARSE_DEPTH = 128).
    for (label, ty, term) in [("signed", "i32", "1i"), ("unsigned", "u32", "1u")] {
        let mut expr = format!("0{}", if ty == "i32" { "i" } else { "u" });
        for _ in 0..75 {
            expr.push_str(" + ");
            expr.push_str(term);
        }
        let src = format!(
            "fn pick(x: {ty}) -> u32 {{ switch (x) {{ case {expr}: {{ return 1u; }} default: {{ return 0u; }} }} }}
             @compute @workgroup_size(1) fn cs_main() {{ _ = pick(0{}); }}
",
            if ty == "i32" { "i" } else { "u" }
        );
        let err = compile_to_spv(&src, &SpvOptions::default())
            .expect_err("deep switch selector const tree must fail cleanly");
        assert!(err.to_string().contains("depth"), "{label}: unexpected error: {err}");
    }

    // Deep emit_expr chain (> MAX_SPV_DEPTH = 256) below MAX_CONST_DEPTH (64).
    let mut chain = String::from("const E0 = vec2<f32>(1.0, 0.0);
");
    for i in 1..=50 {
        let p = i - 1;
        writeln!(chain, "const E{i} = E{p} + E{p} + E{p} + E{p} + E{p} + E{p} + E{p};")
            .expect("write");
    }
    chain.push_str(
        "@group(0) @binding(0) var<storage, read_write> out: vec4<f32>;
         @compute @workgroup_size(1) fn cs_main() { let v = E50; out = vec4<f32>(v.x, v.y, 0.0, 1.0); }
",
    );
    let err = compile_to_spv(&chain, &SpvOptions::default())
        .expect_err("deep composite-const expression chain must hit MAX_SPV_DEPTH");
    assert!(err.to_string().contains("depth"), "unexpected error: {err}");
}

#[test]
fn entry_point_const_locations_interpolation_invariance_and_local_switch_consts_pass_spirv_val() {
    let src = r#"
const LOC_BASE: u32 = 1u;
const LOC_POS: u32 = LOC_BASE - 1u;
const LOC_OUT: u32 = 0u;
const MOD_TAG: i32 = 100i;

struct VsOut {
    @invariant @builtin(position) pos: vec4<f32>,
    @location(LOC_BASE) @interpolate(flat) tag_u: u32,
    @location(LOC_BASE + 1u) @interpolate(flat) flat_f: f32,
    @location(LOC_BASE + 2u) @interpolate(linear, centroid) lin_uv: vec2<f32>,
    @location(LOC_BASE + 3u) @interpolate(perspective, centroid) persp_uv: vec2<f32>,
    @location(LOC_BASE + 4u) @interpolate(linear) lin_only: vec2<f32>,
}

@vertex
fn vs_main(@location(LOC_POS) p: vec2<f32>, @location(LOC_BASE) id: u32) -> VsOut {
    var o: VsOut;
    o.pos = vec4<f32>(p.x, p.y, 0.0, 1.0);
    o.tag_u = id;
    o.flat_f = f32(id);
    o.lin_uv = p;
    o.persp_uv = p;
    o.lin_only = p;
    return o;
}

@vertex
fn vs_direct(@location(LOC_POS) p: vec2<f32>) -> @invariant @builtin(position) vec4<f32> {
    return vec4<f32>(p.x, p.y, 0.0, 1.0);
}

fn eval_local_switches(si: i32, su: u32) -> u32 {
    const MOD_TAG: i32 = 7i;
    const NEG_K: i32 = -3i;
    const BASE_U: u32 = 10u;
    const HIGH_U: u32 = BASE_U + 5u;
    const TOP_U: u32 = 0x80000000u;
    var acc: u32 = 0u;
    switch (si) {
        case MOD_TAG: { acc += 1u; }
        case NEG_K: { acc += 2u; }
        case -NEG_K: { acc += 3u; }
        case NEG_K + 1i: { acc += 4u; }
        default: { acc += 5u; }
    }
    {
        const MOD_TAG: i32 = 99i;
        switch (si) {
            case MOD_TAG: { acc += 10u; }
            default: {}
        }
    }
    switch (su) {
        case BASE_U: { acc += 20u; }
        case HIGH_U: { acc += 30u; }
        case TOP_U: { acc += 40u; }
        default: {}
    }
    return acc;
}

@fragment
fn fs_main(i: VsOut) -> @location(LOC_OUT) vec4<f32> {
    let s = eval_local_switches(i32(i.tag_u), i.tag_u);
    let sum = i.flat_f + i.lin_uv.x + i.persp_uv.y + i.lin_only.x + i.pos.x + f32(s);
    return vec4<f32>(sum, 0.0, 0.0, 1.0);
}

@fragment
fn fs_direct(
    @invariant @builtin(position) pos: vec4<f32>,
    @location(LOC_POS) @interpolate(flat) id: u32,
    @location(LOC_BASE) @interpolate(linear, centroid) uv: vec2<f32>,
) -> @location(LOC_OUT) vec4<f32> {
    return vec4<f32>(pos.x + f32(id), uv.x, uv.y, 1.0);
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default())
        .expect("entry-point const locations, interp/invariant, and local switch consts must compile");

    let mut var_stage: HashMap<u32, u32> = HashMap::new();
    let mut var_sc: HashMap<u32, u32> = HashMap::new();
    let mut bare_decs: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut locations: HashSet<u32> = HashSet::new();
    let mut switch_lits: HashSet<u32> = HashSet::new();

    for_each_spv_inst(&spv, |op, inst| match op {
        OP_ENTRY_POINT if inst.len() >= 4 => {
            let exec_model = inst[1];
            let mut k = 3usize;
            while k < inst.len() && !inst[k].to_le_bytes().contains(&0) {
                k += 1;
            }
            if k < inst.len() {
                for &vid in &inst[k + 1..] {
                    var_stage.insert(vid, exec_model);
                }
            }
        }
        OP_VARIABLE if inst.len() >= 4 => {
            var_sc.insert(inst[2], inst[3]);
        }
        OP_DECORATE if inst.len() >= 3 => {
            if inst[2] == DEC_LOCATION && inst.len() >= 4 {
                locations.insert(inst[3]);
            } else if inst.len() == 3 {
                bare_decs.entry(inst[1]).or_default().push(inst[2]);
            }
        }
        OP_SWITCH if inst.len() >= 3 => {
            for pair in inst[3..].chunks_exact(2) {
                switch_lits.insert(pair[0]);
            }
        }
        _ => {}
    });

    for loc in 0u32..=5 {
        assert!(locations.contains(&loc), "missing const-evaluated @location({loc})");
    }

    let (mut flat_cnt, mut nopersp_cnt, mut centroid_cnt, mut inv_cnt) = (0, 0, 0, 0);
    for (vid, decs) in &bare_decs {
        let uniq: HashSet<u32> = decs.iter().copied().collect();
        assert_eq!(uniq.len(), decs.len(), "duplicate OpDecorate on variable {vid}: {decs:?}");
        let stage = var_stage.get(vid).copied();
        let sc = var_sc.get(vid).copied();
        let is_inter = (stage == Some(0) && sc == Some(SC_OUTPUT))
            || (stage == Some(4) && sc == Some(SC_INPUT));
        for &d in decs {
            if matches!(d, DEC_FLAT | DEC_NO_PERSPECTIVE | DEC_CENTROID) {
                assert!(is_inter, "interp decoration {d} emitted outside inter-stage var {vid}");
            }
            match d {
                DEC_FLAT => flat_cnt += 1,
                DEC_NO_PERSPECTIVE => nopersp_cnt += 1,
                DEC_CENTROID => centroid_cnt += 1,
                DEC_INVARIANT => {
                    assert_eq!(
                        (stage, sc),
                        (Some(0), Some(SC_OUTPUT)),
                        "Invariant emitted on non-vertex-output var {vid}"
                    );
                    inv_cnt += 1;
                }
                _ => {}
            }
        }
    }
    assert_eq!(flat_cnt, 5, "expected 5 Flat decorations without duplicates");
    assert_eq!(nopersp_cnt, 5, "expected 5 NoPerspective decorations");
    assert_eq!(centroid_cnt, 5, "expected 5 Centroid decorations");
    assert_eq!(inv_cnt, 2, "expected 2 Invariant decorations on vertex outputs only");

    assert!(!switch_lits.contains(&100u32), "local const must shadow module MOD_TAG");
    for expected in [7u32, (-3i32) as u32, 3u32, (-2i32) as u32, 99u32, 10u32, 15u32, 0x8000_0000] {
        assert!(switch_lits.contains(&expected), "missing local-const switch literal {expected:#x}");
    }

    verify_spirv_with_spirv_val("entry_point_io_and_local_switch_consts", &spv);

    for (label, bad) in [
        (
            "shadowed_by_let",
            "const TAG: i32 = 1i; fn f(x: i32) { let TAG: i32 = x; switch (x) { case TAG: {} default: {} } } @compute @workgroup_size(1) fn cs_main() {}",
        ),
        (
            "negated_local_u32",
            "fn f(x: u32) { const K: u32 = 1u; switch (x) { case -K: {} default: {} } } @compute @workgroup_size(1) fn cs_main() {}",
        ),
    ] {
        assert!(
            compile_to_spv(bad, &SpvOptions::default()).is_err(),
            "{label}: invalid local switch selector must fail"
        );
    }
}

#[test]
fn module_const_composite_ignores_shadowing_locals() {
    let src = r#"
struct Pair { x: i32, y: i32, }
const A: i32 = 1;
const B: vec2<i32> = vec2<i32>(A, A);
const P: Pair = Pair(3, 4);
const Q: vec2<i32> = vec2<i32>(P.x, P.y);
fn use_with_let() -> vec2<i32> {
    let A: i32 = 88;
    let v = B;
    return v;
}
@group(0) @binding(0) var<storage, read_write> out: vec4<i32>;
@compute @workgroup_size(1)
fn cs_main() {
    const A: i32 = 99;
    let v = B;
    var bx: i32 = 0;
    { const B: vec2<i32> = vec2<i32>(55, 66); bx = B.x; }
    let v2 = B;
    var P: Pair = Pair(77, 77);
    let q = Q;
    let w = use_with_let();
    out = vec4<i32>(v.x + v2.y, q.x + q.y, w.x + A, bx + P.x);
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("shader must compile");
    let mut const_i32: HashMap<u32, i32> = HashMap::new();
    let mut pairs: Vec<(Option<i32>, Option<i32>)> = Vec::new();
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_CONSTANT if inst.len() >= 4 => { const_i32.insert(inst[2], inst[3] as i32); }
        OP_COMPOSITE_CONSTRUCT if inst.len() == 5 => {
            pairs.push((const_i32.get(&inst[3]).copied(), const_i32.get(&inst[4]).copied()));
        }
        _ => {}
    });
    assert_eq!(pairs.iter().filter(|&&p| p == (Some(1), Some(1))).count(), 2, "B must emit vec2(1, 1) once per fn: {pairs:?}");
    assert!(!pairs.contains(&(Some(99), Some(99))), "local const A leaked into B: {pairs:?}");
    assert!(!pairs.contains(&(Some(88), Some(88))), "local let A leaked into B: {pairs:?}");
    assert!(pairs.contains(&(Some(3), Some(4))), "local var P shadowed module const P in Q: {pairs:?}");
    assert!(pairs.contains(&(Some(55), Some(66))), "local const B must still override module B: {pairs:?}");
    verify_spirv_with_spirv_val("module_const_composite_shadowing", &spv);
}

#[test]
fn switch_case_rejects_override_selectors() {
    for (label, src) in [
        ("i32_override", "override K: i32 = 1i; fn f(x: i32) { switch (x) { case K: {} default: {} } } @compute @workgroup_size(1) fn cs_main() {}"),
        ("u32_override", "override K: u32 = 2u; fn f(x: u32) { switch (x) { case K: {} default: {} } } @compute @workgroup_size(1) fn cs_main() {}"),
        ("override_expr", "override K: i32 = 1i; fn f(x: i32) { switch (x) { case K + 1i: {} default: {} } } @compute @workgroup_size(1) fn cs_main() {}"),
        ("local_from_override", "override K: i32 = 1i; fn f(x: i32) { const L: i32 = K; switch (x) { case L: {} default: {} } } @compute @workgroup_size(1) fn cs_main() {}"),
    ] {
        let res = parse_and_validate(src).and_then(|m| emit_spv(&m, &SpvOptions::default()));
        assert!(res.is_err(), "{label}: override selector must fail");
    }
    let ov = parse_and_validate("override K: i32 = 1i; @compute @workgroup_size(1) fn cs_main() {}").expect("override decl must validate");
    assert!(super::matrix::eval_switch_selector(&ov, &HashMap::new(), &crate::wgsl::ast::Expr::Ident("K".to_owned()), true).is_err(), "spv must reject override selector");
    let shadowed = "override K: i32 = 1i; fn f(x: i32) { const K: i32 = 5i; switch (x) { case K: {} default: {} } } @compute @workgroup_size(1) fn cs_main() {}";
    let spv = compile_to_spv(shadowed, &SpvOptions::default()).expect("local const shadowing override must compile");
    verify_spirv_with_spirv_val("switch_local_const_shadows_override", &spv);
}

#[test]
fn nested_indexed_swizzle_avoids_exponential_rollback() {
    let (mut swiz, mut elem, mut unif) = ("0u".to_owned(), "0u".to_owned(), "0u".to_owned());
    for _ in 0..24 {
        swiz = format!("v.xy[{swiz}]");
        elem = format!("arr[{elem}].xy[0u]");
        unif = format!("u.a[{unif}].x");
    }
    let src = format!(
        "struct U {{ a: array<vec4<u32>, 2>, }}\nstruct Named {{ xy: u32, }}\n\
         @group(0) @binding(0) var<uniform> u: U;\n\
         @group(0) @binding(1) var<storage, read> named: Named;\n\
         @group(0) @binding(2) var<storage, read_write> out: vec4<u32>;\n\
         @compute @workgroup_size(1) fn cs_main() {{\n\
             var v = vec4<u32>(0u, 1u, 0u, 1u);\n\
             var arr: array<vec4<u32>, 2>;\n\
             arr[0u] = vec4<u32>(0u, 1u, 0u, 1u); arr[1u] = vec4<u32>(1u, 0u, 1u, 0u);\n\
             out = vec4<u32>({swiz}, {elem}, {unif}, named.xy);\n\
         }}"
    );
    let spv = compile_to_spv(&src, &SpvOptions::default()).expect("nested indexed swizzles must compile linearly");
    let (mut shuffles, mut extracts) = (0usize, 0usize);
    for_each_spv_inst(&spv, |op, _| match op {
        OP_VECTOR_SHUFFLE => shuffles += 1,
        OP_COMPOSITE_EXTRACT => extracts += 1,
        _ => {}
    });
    assert_eq!(shuffles, 48, "expected 24 v.xy + 24 arr[...].xy shuffles");
    assert_eq!(extracts, 24, "expected 24 u.a[...].x extracts (named.xy loads via access chain)");
    assert!(spv.len() < 4_000, "unexpected SPIR-V bloat: {} words", spv.len());
    verify_spirv_with_spirv_val("nested_indexed_swizzle", &spv);
}