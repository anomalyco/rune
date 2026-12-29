//! Deterministic SPIR-V 1.3 regression tests for `var<workgroup>` globals, zero-initialization,
//! workgroup atomics, `ptr<function|private|workgroup, T>` parameters and local aliases, and
//! `@builtin(sample_index | sample_mask | num_workgroups)`.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::builtins_tests::for_each_spv_inst;
use super::calls::{
    MEM_SEM_NONE, MEM_SEM_WORKGROUP, OP_ATOMIC_STORE, OP_CONTROL_BARRIER, SCOPE_WORKGROUP,
};
use super::{
    BI_LOCAL_INVOCATION_INDEX, BI_NUM_WORKGROUPS, BI_SAMPLE_ID, BI_SAMPLE_MASK, BI_VIEW_INDEX,
    CAP_MULTI_VIEW, CAP_SAMPLE_RATE_SHADING, DEC_ARRAY_STRIDE, DEC_BLOCK, DEC_BUILTIN, DEC_FLAT, DEC_OFFSET,
    OP_ACCESS_CHAIN, OP_BRANCH_CONDITIONAL, OP_CAPABILITY, OP_COMPOSITE_CONSTRUCT,
    OP_COMPOSITE_EXTRACT, OP_CONSTANT, OP_DECORATE, OP_ENTRY_POINT, OP_EXT_INST, OP_FUNCTION,
    OP_FUNCTION_CALL, OP_FUNCTION_END, OP_FUNCTION_PARAMETER, OP_I_EQUAL, OP_KILL, OP_LOAD,
    OP_LOOP_MERGE, OP_MEMBER_DECORATE, OP_SELECTION_MERGE, OP_STORE, OP_TYPE_ARRAY, OP_TYPE_INT,
    OP_TYPE_POINTER, OP_TYPE_VECTOR, OP_VARIABLE, SC_FUNCTION, SC_INPUT, SC_OUTPUT, SC_PRIVATE,
    SC_WORKGROUP, SpvOptions,
};
use crate::compile_to_spv;
use crate::tests::verify_spirv_with_spirv_val;

const OP_ATOMIC_I_ADD: u16 = 234;
const SCOPE_DEVICE: u32 = 1;
const GLSL_PACK_HALF_2X16: u32 = 58;

#[derive(Default)]
struct SpvIndex {
    caps: Vec<u32>,
    int_signed: HashMap<u32, u32>,
    vec_types: HashMap<u32, (u32, u32)>,
    arr_types: HashMap<u32, (u32, u32)>,
    ptr_types: HashMap<u32, (u32, u32)>,
    const_u32: HashMap<u32, u32>,
    const_ty: HashMap<u32, u32>,
    vars: Vec<(u32, u32, u32, bool)>,
    var_by_id: HashMap<u32, (u32, u32)>,
    builtins: HashMap<u32, u32>,
    flat_ids: HashSet<u32>,
    block_ids: HashSet<u32>,
    stride_ids: HashSet<u32>,
    offset_ids: HashSet<u32>,
    entry_points: Vec<(u32, u32, String, Vec<u32>)>,
}

fn decode_entry_point(inst: &[u32]) -> (u32, u32, String, Vec<u32>) {
    let mut bytes = Vec::new();
    let mut idx = 3usize;
    while idx < inst.len() {
        let word = inst[idx].to_le_bytes();
        idx += 1;
        if let Some(nul) = word.iter().position(|&b| b == 0) {
            bytes.extend_from_slice(&word[..nul]);
            break;
        }
        bytes.extend_from_slice(&word);
    }
    let name = String::from_utf8(bytes).expect("valid UTF-8 entry point name");
    (inst[1], inst[2], name, inst[idx..].to_vec())
}

impl SpvIndex {
    fn parse(words: &[u32]) -> Self {
        let mut idx = Self::default();
        for_each_spv_inst(words, |op, inst| match op {
            OP_CAPABILITY if inst.len() == 2 => idx.caps.push(inst[1]),
            OP_TYPE_INT if inst.len() == 4 && inst[2] == 32 => {
                idx.int_signed.insert(inst[1], inst[3]);
            }
            OP_TYPE_VECTOR if inst.len() == 4 => {
                idx.vec_types.insert(inst[1], (inst[2], inst[3]));
            }
            OP_TYPE_ARRAY if inst.len() == 4 => {
                idx.arr_types.insert(inst[1], (inst[2], inst[3]));
            }
            OP_TYPE_POINTER if inst.len() == 4 => {
                idx.ptr_types.insert(inst[1], (inst[2], inst[3]));
            }
            OP_CONSTANT if inst.len() == 4 => {
                idx.const_u32.insert(inst[2], inst[3]);
                idx.const_ty.insert(inst[2], inst[1]);
            }
            OP_VARIABLE if inst.len() >= 4 => {
                idx.vars.push((inst[2], inst[3], inst[1], inst.len() > 4));
                idx.var_by_id.insert(inst[2], (inst[3], inst[1]));
            }
            OP_DECORATE if inst.len() >= 3 => match inst[2] {
                DEC_BUILTIN if inst.len() == 4 => {
                    idx.builtins.insert(inst[1], inst[3]);
                }
                DEC_FLAT => {
                    idx.flat_ids.insert(inst[1]);
                }
                DEC_BLOCK => {
                    idx.block_ids.insert(inst[1]);
                }
                DEC_ARRAY_STRIDE => {
                    idx.stride_ids.insert(inst[1]);
                }
                _ => {}
            },
            OP_MEMBER_DECORATE if inst.len() >= 4 && inst[3] == DEC_OFFSET => {
                idx.offset_ids.insert(inst[1]);
            }
            OP_ENTRY_POINT if inst.len() >= 4 => {
                idx.entry_points.push(decode_entry_point(inst));
            }
            _ => {}
        });
        idx
    }

    fn is_u32(&self, ty_id: u32) -> bool {
        self.int_signed.get(&ty_id) == Some(&0)
    }

    fn is_i32(&self, ty_id: u32) -> bool {
        self.int_signed.get(&ty_id) == Some(&1)
    }

    fn is_u32_array_1(&self, ty_id: u32) -> bool {
        let Some(&(elem, len_id)) = self.arr_types.get(&ty_id) else { return false };
        self.is_u32(elem) && self.const_u32.get(&len_id) == Some(&1)
    }
}

fn fn_insts(words: &[u32], target_fn: u32) -> Vec<(u16, Vec<u32>)> {
    let mut out = Vec::new();
    let mut active = false;
    for_each_spv_inst(words, |op, inst| {
        if op == OP_FUNCTION && inst.len() >= 3 {
            active = inst[2] == target_fn;
        }
        if active {
            out.push((op, inst.to_vec()));
        }
        if op == OP_FUNCTION_END {
            active = false;
        }
    });
    out
}

#[test]
fn workgroup_globals_zero_init_and_atomics_pass_spirv_val() {
    assert_eq!(SC_WORKGROUP, 4);
    assert_eq!((SCOPE_WORKGROUP, MEM_SEM_NONE, MEM_SEM_WORKGROUP), (2, 0, 0x108));

    let src = r#"
struct Pair { a: f32, b: u32 }
struct Mix { tag: u32, cnt: atomic<i32>, bins: array<atomic<u32>, 2> }

@group(0) @binding(0) var<storage, read_write> out: Pair;
@group(0) @binding(1) var<storage, read_write> sb_atom: atomic<u32>;
var<workgroup> wg_u: u32;
var<workgroup> wg_arr: array<f32, 4>;
var<workgroup> wg_pair: Pair;
var<workgroup> wg_au: atomic<u32>;
var<workgroup> wg_ai: atomic<i32>;
var<workgroup> wg_mix: Mix;

fn bump_atom(p: ptr<workgroup, atomic<u32>>) -> u32 {
    return atomicAdd(p, 1u);
}

fn touch_wg_u() {
    wg_u = 7u;
}

fn shadow_helper(wg_u: u32) -> u32 {
    return wg_u + 1u;
}

struct CsIn {
    @builtin(local_invocation_index) idx: u32,
}

@compute @workgroup_size(4)
fn cs_synth() {
    wg_u = 3u;
    wg_arr[0u] = 1.5;
    wg_pair.a = 2.0;
    wg_pair.b = 4u;
    atomicStore(&wg_au, 10u);
    let lu: u32 = atomicLoad(&wg_au) + bump_atom(&wg_au) + atomicSub(&wg_au, 1u)
        + atomicMin(&wg_au, 20u) + atomicMax(&wg_au, 2u) + atomicAnd(&wg_au, 15u)
        + atomicOr(&wg_au, 1u) + atomicXor(&wg_au, 3u) + atomicExchange(&wg_au, 0u);
    atomicStore(&wg_ai, -5i);
    let li: i32 = atomicLoad(&wg_ai) + atomicAdd(&wg_ai, 2i) + atomicSub(&wg_ai, 1i)
        + atomicMin(&wg_ai, -9i) + atomicMax(&wg_ai, 9i) + atomicAnd(&wg_ai, 7i)
        + atomicOr(&wg_ai, 1i) + atomicXor(&wg_ai, 3i) + atomicExchange(&wg_ai, 0i);
    let p_bin = &wg_mix.bins[1u];
    let b0: u32 = atomicAdd(p_bin, 1u);
    let p_sb = &sb_atom;
    let s0: u32 = atomicAdd(p_sb, 1u);
    out.a = wg_arr[0u] + wg_pair.a + f32(li);
    out.b = wg_u + wg_pair.b + lu + b0 + s0 + wg_mix.tag + u32(atomicLoad(&wg_mix.cnt));
}

@compute @workgroup_size(4)
fn cs_reuse(@builtin(local_invocation_index) li: u32) {
    wg_u = li;
}

@compute @workgroup_size(4)
fn cs_reuse_struct(inp: CsIn) {
    wg_u = inp.idx;
}

@compute @workgroup_size(1)
fn cs_transitive() {
    touch_wg_u();
}

@compute @workgroup_size(1)
fn cs_shadowed() {
    var wg_u: u32 = 1u;
    out.b = shadow_helper(wg_u);
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("workgroup shader must compile");
    let idx = SpvIndex::parse(&spv);

    let wg_vars: HashSet<u32> = idx
        .vars
        .iter()
        .filter(|&&(_, sc, _, _)| sc == SC_WORKGROUP)
        .map(|&(vid, _, pty, has_init)| {
            assert!(!has_init, "Workgroup OpVariable {vid} must not have an initializer");
            let (_, pointee) = idx.ptr_types[&pty];
            assert!(!idx.block_ids.contains(&pointee), "Workgroup type must not have Block");
            assert!(!idx.offset_ids.contains(&pointee), "Workgroup type must not have Offset");
            assert!(!idx.stride_ids.contains(&pointee), "Workgroup type must not have ArrayStride");
            vid
        })
        .collect();
    assert_eq!(wg_vars.len(), 6, "expected 6 var<workgroup> globals");

    let ep_by_name = |name: &str| {
        idx.entry_points.iter().find(|e| e.2 == name).expect("missing entry point")
    };
    for ep in &idx.entry_points {
        assert!(
            ep.3.iter().all(|id| !wg_vars.contains(id)),
            "SPIR-V 1.3 OpEntryPoint '{}' must not list Workgroup vars",
            ep.2
        );
    }

    let synth = ep_by_name("cs_synth");
    let synth_li: Vec<u32> = synth
        .3
        .iter()
        .copied()
        .filter(|id| idx.builtins.get(id) == Some(&BI_LOCAL_INVOCATION_INDEX))
        .collect();
    assert_eq!(synth_li.len(), 1, "cs_synth must synthesize exactly one LocalInvocationIndex");
    assert!(!idx.flat_ids.contains(&synth_li[0]), "compute builtin must not carry Flat");
    let synth_body = fn_insts(&spv, synth.1);
    assert!(synth_body.iter().any(|(op, _)| *op == OP_I_EQUAL));
    assert!(synth_body.iter().any(|(op, _)| *op == OP_SELECTION_MERGE));
    assert!(synth_body.iter().any(|(op, _)| *op == OP_BRANCH_CONDITIONAL));
    assert!(synth_body.iter().any(|(op, _)| *op == OP_LOOP_MERGE), "expected loop for atomic array");
    assert!(synth_body.iter().any(|(op, i)| *op == OP_STORE && wg_vars.contains(&i[1])), "expected OpStore for plain workgroup global");
    let barriers: Vec<_> = synth_body
        .iter()
        .filter(|(op, _)| *op == OP_CONTROL_BARRIER)
        .map(|(_, i)| (idx.const_u32[&i[1]], idx.const_u32[&i[2]], idx.const_u32[&i[3]]))
        .collect();
    assert_eq!(barriers, vec![(2, 2, 0x108)]);

    let mut wg_zero_u = 0usize;
    let mut wg_zero_i = 0usize;
    let mut wg_atomic_adds = 0usize;
    let mut dev_atomic_adds = 0usize;
    for (op, inst) in &synth_body {
        if *op == OP_ATOMIC_STORE && inst.len() == 5 {
            assert_eq!((idx.const_u32[&inst[2]], idx.const_u32[&inst[3]]), (2, 0));
            if idx.const_u32.get(&inst[4]) == Some(&0) {
                let vty = idx.const_ty[&inst[4]];
                if idx.is_u32(vty) {
                    wg_zero_u += 1;
                } else if idx.is_i32(vty) {
                    wg_zero_i += 1;
                }
            }
        } else if *op == OP_ATOMIC_I_ADD && inst.len() == 7 {
            match idx.const_u32[&inst[4]] {
                SCOPE_WORKGROUP => wg_atomic_adds += 1,
                SCOPE_DEVICE => dev_atomic_adds += 1,
                other => panic!("unexpected atomic scope {other}"),
            }
        }
    }
    assert!(wg_zero_u >= 2, "expected u32 atomic zero-init stores, got {wg_zero_u}");
    assert!(wg_zero_i >= 2, "expected i32 atomic zero-init stores, got {wg_zero_i}");
    assert_eq!((wg_atomic_adds, dev_atomic_adds), (2, 1));

    for reuse_name in ["cs_reuse", "cs_reuse_struct", "cs_transitive"] {
        let ep = ep_by_name(reuse_name);
        let li_count = ep
            .3
            .iter()
            .copied()
            .filter(|id| idx.builtins.get(id) == Some(&BI_LOCAL_INVOCATION_INDEX))
            .count();
        assert_eq!(li_count, 1, "{reuse_name} must bind exactly one LocalInvocationIndex");
        let b = fn_insts(&spv, ep.1);
        assert!(b.iter().any(|(op, _)| *op == OP_CONTROL_BARRIER), "{reuse_name} needs barrier");
    }

    let shad = ep_by_name("cs_shadowed");
    assert!(shad.3.is_empty(), "shadowed workgroup var must not synthesize LocalInvocationIndex");
    assert!(
        !fn_insts(&spv, shad.1).iter().any(|(op, _)| *op == OP_CONTROL_BARRIER),
        "shadowed workgroup var must not emit zero-init barrier"
    );
    verify_spirv_with_spirv_val("workgroup_globals_zero_init_and_atomics", &spv);

    // `opts.entry_point` skips unreachable workgroup globals and unreachable helpers referencing them.
    let split_src = r#"
var<workgroup> wg_a: u32;
var<workgroup> wg_b: u32;
fn touch_b() { wg_b = 9u; }
@compute @workgroup_size(1) fn cs_only_a() { wg_a = 1u; }
@compute @workgroup_size(1) fn cs_only_b() { touch_b(); }
"#;
    let only_a = compile_to_spv(
        split_src,
        &SpvOptions { entry_point: Some("cs_only_a".to_owned()), ..Default::default() },
    )
    .expect("filtered entry point must compile");
    let only_a_idx = SpvIndex::parse(&only_a);
    let a_wg_count = only_a_idx.vars.iter().filter(|&&(_, sc, _, _)| sc == SC_WORKGROUP).count();
    assert_eq!(a_wg_count, 1, "unreachable workgroup global must be skipped");
    verify_spirv_with_spirv_val("workgroup_entry_point_filter", &only_a);

    for (label, bad) in [
        ("frag workgroup", "var<workgroup> w: u32; @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(f32(w)); }"),
        ("vert workgroup via helper", "var<workgroup> w: u32; fn r() -> u32 { return w; } @vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(f32(r())); }"),
        ("rta workgroup", "var<workgroup> w: array<f32>; @compute @workgroup_size(1) fn cs() {}"),
    ] {
        compile_to_spv(bad, &SpvOptions::default()).expect_err(label);
    }
}

#[test]
fn pointer_params_and_local_aliases_pass_spirv_val() {
    let src = r#"
enable f16;

struct Pair { a: vec2<f32>, b: f32 }
alias MutF = ptr<function, f32>;
alias PrivU = ptr<private, u32>;
alias WgAtom = ptr<workgroup, atomic<u32>>;
alias HalfPtr = ptr<function, vec2<f16>>;

@group(0) @binding(0) var<storage, read_write> out: vec4<f32>;
var<private> g_f: f32 = 1.0;
var<private> g_arr: array<u32, 4>;
var<workgroup> wg_u: u32;
var<workgroup> wg_atom: atomic<u32>;
var<workgroup> wg_pair: Pair;

fn bump_f(p: MutF) { *p = *p + 1.0; }
fn bump_f_rw(p: ptr<function, f32, read_write>) { *p += 2.0; }
fn bump_u_priv(p: PrivU) { (*p)++; }
fn bump_priv_f(p: ptr<private, f32>) { *p = *p + 3.0; }
fn read_pair(p: ptr<function, Pair>) -> f32 { return p.a.y + (*p).b; }
fn swiz_vec(p: ptr<function, vec4<f32>>) -> vec2<f32> { p.x = 4.0; return p.xy; }
fn inner_wg(q: ptr<workgroup, u32>) { *q = *q + 5u; }
fn outer_wg(p: ptr<workgroup, u32>) { let q = p; inner_wg(q); }
fn inc_wg(p: WgAtom) -> u32 { return atomicAdd(p, 1u); }
fn pack_h_alias(p: HalfPtr) -> u32 { return bitcast<u32>(*p); }
fn pack_h_inline(p: ptr<function, vec2<f16>>) -> u32 { return bitcast<u32>(*p); }
fn sum_arr_f(p: ptr<function, array<f32, 2>>) -> f32 { p[0u] = (*p)[1u] + 1.0; return p[0u]; }

@compute @workgroup_size(1)
fn cs_ptr() {
    var x: f32 = 1.0;
    let px: ptr<function, f32> = &x;
    let qx = px;
    let rx = &*px;
    bump_f(px);
    bump_f_rw(qx);
    bump_f(rx);
    var arr: array<f32, 2>;
    arr[0u] = 2.0;
    arr[1u] = 3.0;
    bump_f(&arr[0u]);
    let sa: f32 = sum_arr_f(&arr);
    var pr: Pair = Pair(vec2<f32>(1.0, 2.0), 3.0);
    bump_f(&pr.b);
    let rp: f32 = read_pair(&pr);
    var vv: vec4<f32> = vec4<f32>(0.0, 6.0, 0.0, 0.0);
    let sv: vec2<f32> = swiz_vec(&vv);
    bump_priv_f(&g_f);
    bump_u_priv(&g_arr[1u]);
    let p_same = &g_arr[0u];
    bump_u_priv(p_same);
    var i: u32 = 0u;
    let pe = &arr[i];
    i = 1u;
    *pe = 9.0;
    outer_wg(&wg_u);
    let wa: u32 = inc_wg(&wg_atom);
    wg_pair.b = 7.0;
    var hv: vec2<f16> = vec2<f16>(1.0h, 2.0h);
    let hp: u32 = pack_h_alias(&hv) ^ pack_h_inline(&hv);
    _ = px;
    out = vec4<f32>(x + sa + rp + sv.x + sv.y, g_f + wg_pair.b, f32(g_arr[1u] + wa), f32(hp));
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("pointer shader must compile");
    let idx = SpvIndex::parse(&spv);

    // 2 user var<private> + 2 fresh Private scratch variables for &g_arr[1u] and p_same.
    let priv_vars: Vec<u32> =
        idx.vars.iter().filter(|&&(_, sc, _, _)| sc == SC_PRIVATE).map(|&(v, ..)| v).collect();
    assert_eq!(priv_vars.len(), 4, "expected 2 user + 2 scratch Private OpVariables");
    for ep in &idx.entry_points {
        assert!(ep.3.iter().all(|id| !priv_vars.contains(id)), "Private vars must stay out of EP");
    }

    // Every pointer argument passed to OpFunctionCall must be an OpVariable or OpFunctionParameter.
    let mut mem_objs: HashSet<u32> = idx.var_by_id.keys().copied().collect();
    let mut access_chains = HashSet::new();
    let mut pack_half = 0usize;
    for_each_spv_inst(&spv, |op, inst| match op {
        OP_FUNCTION_PARAMETER if inst.len() == 3 && idx.ptr_types.contains_key(&inst[1]) => {
            mem_objs.insert(inst[2]);
        }
        OP_ACCESS_CHAIN if inst.len() >= 4 => {
            access_chains.insert(inst[2]);
        }
        OP_FUNCTION_CALL if inst.len() >= 4 => {
            for &arg in &inst[4..] {
                assert!(!access_chains.contains(&arg), "OpFunctionCall passed OpAccessChain {arg}");
            }
        }
        OP_EXT_INST if inst.len() == 6 && inst[3] == 1 && inst[4] == GLSL_PACK_HALF_2X16 => {
            pack_half += 1;
        }
        _ => {}
    });
    assert!(mem_objs.len() > idx.var_by_id.len(), "expected pointer OpFunctionParameters");
    assert_eq!(pack_half, 2, "expected PackHalf2x16 for both aliased and inline ptr<..., vec2<f16>>");
    assert!(
        idx.vars.iter().filter(|&&(_, sc, _, _)| sc == SC_FUNCTION).count() >= 7,
        "expected user locals plus Function copy-in/copy-out scratch OpVariables"
    );
    verify_spirv_with_spirv_val("pointer_params_and_local_aliases", &spv);

    // Single-evaluation of sub-object pointer index expression during Private copy-in/copy-out.
    let single_eval = r#"
var<private> g_arr: array<u32, 4>;
var<private> g_cnt: u32 = 0u;
fn bump(p: ptr<private, u32>) { *p = *p + 1u; }
fn pick() -> u32 { g_cnt = g_cnt + 1u; return 0u; }
@compute @workgroup_size(1)
fn cs() { bump(&g_arr[pick()]); }
"#;
    let se_spv = compile_to_spv(single_eval, &SpvOptions::default()).expect("single eval compile");
    let se_idx = SpvIndex::parse(&se_spv);
    let cs_id = se_idx.entry_points[0].1;
    let call_count = fn_insts(&se_spv, cs_id).iter().filter(|(op, _)| *op == OP_FUNCTION_CALL).count();
    assert_eq!(call_count, 2, "pick() must be evaluated once plus one bump() call");
    verify_spirv_with_spirv_val("private_subobject_single_eval", &se_spv);

    let wg_msg = "sub-object ptr<workgroup, ...> call argument requires whole workgroup variable";
    for (label, bad, needle) in [
        ("wg index", "var<workgroup> a: array<u32, 2>; fn f(p: ptr<workgroup, u32>) { *p = 1u; } @compute @workgroup_size(1) fn cs() { f(&a[0u]); }", wg_msg),
        ("wg field", "struct S { x: u32 } var<workgroup> s: S; fn f(p: ptr<workgroup, u32>) { *p = 1u; } @compute @workgroup_size(1) fn cs() { f(&s.x); }", wg_msg),
        ("wg alias sub", "var<workgroup> a: array<u32, 2>; fn f(p: ptr<workgroup, u32>) { *p = 1u; } @compute @workgroup_size(1) fn cs() { let p = &a[0u]; f(p); }", wg_msg),
        ("wg forward sub", "struct S { x: u32 } var<workgroup> s: S; fn f(p: ptr<workgroup, u32>) { *p = 1u; } fn g(p: ptr<workgroup, S>) { f(&p.x); } @compute @workgroup_size(1) fn cs() { g(&s); }", wg_msg),
        ("uniform ptr param", "fn f(p: ptr<uniform, f32>) -> f32 { return *p; } @compute @workgroup_size(1) fn cs() {}", "unsupported ptr"),
        ("storage ptr param", "fn f(p: ptr<storage, f32, read_write>) { *p = 1.0; } @compute @workgroup_size(1) fn cs() {}", "unsupported ptr"),
    ] {
        let err = compile_to_spv(bad, &SpvOptions::default()).expect_err(label);
        assert!(err.message.contains(needle), "{label}: {err}");
    }
}

#[test]
fn sample_builtins_and_num_workgroups_pass_spirv_val() {
    assert_eq!(CAP_SAMPLE_RATE_SHADING, 35);
    assert_eq!((BI_SAMPLE_ID, BI_SAMPLE_MASK, BI_NUM_WORKGROUPS), (18, 20, 24));

    let standalone = r#"
@fragment
fn fs_mask(@builtin(sample_index) sid: u32, @builtin(sample_mask) in_mask: u32) -> @builtin(sample_mask) u32 {
    return in_mask & (1u << sid);
}
"#;
    let spv = compile_to_spv(standalone, &SpvOptions::default()).expect("standalone sample mask");
    let idx = SpvIndex::parse(&spv);
    assert!(idx.caps.contains(&CAP_SAMPLE_RATE_SHADING), "sample_index requires SampleRateShading");

    let sid_var = idx
        .builtins
        .iter()
        .find_map(|(&id, &bi)| (bi == BI_SAMPLE_ID).then_some(id))
        .expect("missing SampleId var");
    let (sid_sc, sid_pty) = idx.var_by_id[&sid_var];
    assert_eq!(sid_sc, SC_INPUT);
    assert!(idx.is_u32(idx.ptr_types[&sid_pty].1));
    assert!(idx.flat_ids.contains(&sid_var), "SampleId input must be Flat");

    let mut mask_in = None;
    let mut mask_out = None;
    for (&id, &bi) in &idx.builtins {
        if bi == BI_SAMPLE_MASK {
            let (sc, pty) = idx.var_by_id[&id];
            let pointee = idx.ptr_types[&pty].1;
            assert!(idx.is_u32_array_1(pointee), "SampleMask must be OpTypeArray u32 1");
            assert!(!idx.stride_ids.contains(&pointee), "SampleMask array must not have ArrayStride");
            if sc == SC_INPUT {
                assert!(idx.flat_ids.contains(&id), "SampleMask input must be Flat");
                mask_in = Some(id);
            } else {
                assert_eq!(sc, SC_OUTPUT);
                assert!(!idx.flat_ids.contains(&id), "SampleMask output must not be Flat");
                mask_out = Some(id);
            }
        }
    }
    let (mask_in, mask_out) = (mask_in.expect("mask in"), mask_out.expect("mask out"));
    let body = fn_insts(&spv, idx.entry_points[0].1);
    let loaded_arr = body
        .iter()
        .find_map(|(op, i)| (*op == OP_LOAD && i.len() >= 4 && i[3] == mask_in).then(|| i[2]))
        .expect("OpLoad on SampleMask input");
    assert!(
        body.iter().any(|(op, i)| *op == OP_COMPOSITE_EXTRACT && i.len() == 5 && i[3] == loaded_arr && i[4] == 0),
        "SampleMask input must OpCompositeExtract index 0"
    );
    let stored_arr = body
        .iter()
        .find_map(|(op, i)| (*op == OP_STORE && i.len() >= 3 && i[1] == mask_out).then(|| i[2]))
        .expect("OpStore on SampleMask output");
    assert!(
        body.iter().any(|(op, i)| *op == OP_COMPOSITE_CONSTRUCT && i.len() == 4 && i[2] == stored_arr),
        "SampleMask output must OpCompositeConstruct from scalar u32"
    );
    verify_spirv_with_spirv_val("sample_builtins_standalone", &spv);

    let struct_src = r#"
struct FsIn {
    @builtin(sample_index) sid: u32,
    @builtin(sample_mask) mask: u32,
}
struct FsOut {
    @location(0) color: vec4<f32>,
    @builtin(sample_mask) mask: u32,
}
@fragment
fn fs_struct(inp: FsIn) -> FsOut {
    if (inp.mask == 0u) {
        discard;
    }
    if (inp.sid == 0u) {
        return FsOut(vec4<f32>(1.0), 1u);
    }
    return FsOut(vec4<f32>(0.5), inp.mask);
}
"#;
    let st_spv = compile_to_spv(struct_src, &SpvOptions::default()).expect("struct sample mask");
    let st_idx = SpvIndex::parse(&st_spv);
    let st_out = st_idx
        .builtins
        .iter()
        .find_map(|(&id, &bi)| (bi == BI_SAMPLE_MASK && st_idx.var_by_id[&id].0 == SC_OUTPUT).then_some(id))
        .expect("struct SampleMask output");
    let st_body = fn_insts(&st_spv, st_idx.entry_points[0].1);
    assert!(st_body.iter().any(|(op, _)| *op == OP_KILL), "discard must emit OpKill");
    let st_stores = st_body.iter().filter(|(op, i)| *op == OP_STORE && i[1] == st_out).count();
    assert_eq!(st_stores, 2, "both return paths must store SampleMask output");
    assert!(!st_idx.flat_ids.contains(&st_out), "struct SampleMask output must not be Flat");
    verify_spirv_with_spirv_val("sample_builtins_struct_discard", &st_spv);

    let mask_only = "@fragment fn fs(@builtin(sample_mask) m: u32) -> @location(0) vec4<f32> { return vec4<f32>(f32(m), 0.0, 0.0, 1.0); }";
    let mo_spv = compile_to_spv(mask_only, &SpvOptions::default()).expect("mask-only compile");
    assert!(!SpvIndex::parse(&mo_spv).caps.contains(&CAP_SAMPLE_RATE_SHADING));
    verify_spirv_with_spirv_val("sample_mask_without_sample_index", &mo_spv);

    let nwg_src = r#"
struct CsIn { @builtin(num_workgroups) nwg: vec3<u32> }
@group(0) @binding(0) var<storage, read_write> out: vec4<u32>;
@compute @workgroup_size(1) fn cs_nwg(@builtin(num_workgroups) nwg: vec3<u32>) {
    out = vec4<u32>(nwg.x, nwg.y, nwg.z, 1u);
}
@compute @workgroup_size(1) fn cs_nwg_struct(inp: CsIn) {
    out = vec4<u32>(inp.nwg.x, inp.nwg.y, inp.nwg.z, 2u);
}
"#;
    let nwg_spv = compile_to_spv(nwg_src, &SpvOptions::default()).expect("num_workgroups compile");
    let nwg_idx = SpvIndex::parse(&nwg_spv);
    assert!(!nwg_idx.caps.contains(&CAP_SAMPLE_RATE_SHADING));
    let nwg_vars: Vec<u32> = nwg_idx
        .builtins
        .iter()
        .filter_map(|(&id, &bi)| (bi == BI_NUM_WORKGROUPS).then_some(id))
        .collect();
    assert_eq!(nwg_vars.len(), 2);
    for vid in nwg_vars {
        let (sc, pty) = nwg_idx.var_by_id[&vid];
        assert_eq!(sc, SC_INPUT);
        assert!(!nwg_idx.flat_ids.contains(&vid));
        let (elem, len) = nwg_idx.vec_types[&nwg_idx.ptr_types[&pty].1];
        assert!(nwg_idx.is_u32(elem) && len == 3);
    }
    verify_spirv_with_spirv_val("num_workgroups_compute", &nwg_spv);

    for (label, bad) in [
        ("sample_index vert", "@vertex fn vs(@builtin(sample_index) s: u32) -> @builtin(position) vec4<f32> { return vec4<f32>(f32(s)); }"),
        ("sample_index compute", "@compute @workgroup_size(1) fn cs(@builtin(sample_index) s: u32) { _ = s; }"),
        ("sample_index output", "@fragment fn fs() -> @builtin(sample_index) u32 { return 0u; }"),
        ("sample_index i32", "@fragment fn fs(@builtin(sample_index) s: i32) -> @location(0) vec4<f32> { return vec4<f32>(f32(s)); }"),
        ("sample_mask vert", "@vertex fn vs(@builtin(sample_mask) m: u32) -> @builtin(position) vec4<f32> { return vec4<f32>(f32(m)); }"),
        ("sample_mask compute", "@compute @workgroup_size(1) fn cs(@builtin(sample_mask) m: u32) { _ = m; }"),
        ("sample_mask i32", "@fragment fn fs(@builtin(sample_mask) m: i32) -> @location(0) vec4<f32> { return vec4<f32>(f32(m)); }"),
        ("num_workgroups vert", "@vertex fn vs(@builtin(num_workgroups) n: vec3<u32>) -> @builtin(position) vec4<f32> { return vec4<f32>(f32(n.x)); }"),
        ("num_workgroups frag", "@fragment fn fs(@builtin(num_workgroups) n: vec3<u32>) -> @location(0) vec4<f32> { return vec4<f32>(f32(n.x)); }"),
        ("num_workgroups u32", "@compute @workgroup_size(1) fn cs(@builtin(num_workgroups) n: u32) { _ = n; }"),
    ] {
        compile_to_spv(bad, &SpvOptions::default()).expect_err(label);
    }
}

#[test]
fn view_index_builtin_emits_multiview_cap_and_flat_fragment_only() {
    assert_eq!(CAP_MULTI_VIEW, 4439);
    assert_eq!(BI_VIEW_INDEX, 4440);

    let vs_src = r#"
struct VsIn { @builtin(view_index) v: u32 }
@vertex fn vs_param(@builtin(view_index) v: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(v), 0.0, 0.0, 1.0);
}
@vertex fn vs_struct(inp: VsIn) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(inp.v), 0.0, 0.0, 1.0);
}
"#;
    for ep in ["vs_param", "vs_struct"] {
        let opts = SpvOptions { entry_point: Some(ep.to_owned()), ..Default::default() };
        let spv = compile_to_spv(vs_src, &opts).unwrap_or_else(|e| panic!("{ep}: {e}"));
        let idx = SpvIndex::parse(&spv);
        assert!(idx.caps.contains(&CAP_MULTI_VIEW), "{ep}: missing MultiView capability");
        let vi_var = idx
            .builtins
            .iter()
            .find_map(|(&id, &bi)| (bi == BI_VIEW_INDEX).then_some(id))
            .unwrap_or_else(|| panic!("{ep}: missing ViewIndex builtin"));
        let (sc, pty) = idx.var_by_id[&vi_var];
        assert_eq!(sc, SC_INPUT);
        assert!(idx.is_u32(idx.ptr_types[&pty].1));
        assert!(!idx.flat_ids.contains(&vi_var), "{ep}: vertex ViewIndex must not be Flat");
        verify_spirv_with_spirv_val(ep, &spv);
    }

    let fs_src = r#"
struct FsIn { @builtin(view_index) v: u32 }
@fragment fn fs_param(@builtin(view_index) v: u32) -> @location(0) vec4<f32> {
    return vec4<f32>(f32(v), 0.0, 0.0, 1.0);
}
@fragment fn fs_struct(inp: FsIn) -> @location(0) vec4<f32> {
    return vec4<f32>(f32(inp.v), 0.0, 0.0, 1.0);
}
"#;
    for ep in ["fs_param", "fs_struct"] {
        let opts = SpvOptions { entry_point: Some(ep.to_owned()), ..Default::default() };
        let spv = compile_to_spv(fs_src, &opts).unwrap_or_else(|e| panic!("{ep}: {e}"));
        let idx = SpvIndex::parse(&spv);
        assert!(idx.caps.contains(&CAP_MULTI_VIEW), "{ep}: missing MultiView capability");
        let vi_var = idx
            .builtins
            .iter()
            .find_map(|(&id, &bi)| (bi == BI_VIEW_INDEX).then_some(id))
            .unwrap_or_else(|| panic!("{ep}: missing ViewIndex builtin"));
        let (sc, pty) = idx.var_by_id[&vi_var];
        assert_eq!(sc, SC_INPUT);
        assert!(idx.is_u32(idx.ptr_types[&pty].1));
        assert!(idx.flat_ids.contains(&vi_var), "{ep}: fragment ViewIndex must be Flat");
        verify_spirv_with_spirv_val(ep, &spv);
    }

    let unused_src = "@vertex fn vs(@builtin(vertex_index) v: u32) -> @builtin(position) vec4<f32> { return vec4<f32>(f32(v), 0.0, 0.0, 1.0); }";
    let unused_spv = compile_to_spv(unused_src, &SpvOptions::default()).expect("unused compile");
    let unused_idx = SpvIndex::parse(&unused_spv);
    assert!(!unused_idx.caps.contains(&CAP_MULTI_VIEW));
    assert!(!unused_idx.builtins.values().any(|&bi| bi == BI_VIEW_INDEX));
}

#[test]
fn deep_helper_chain_4000_emits_workgroup_zero_init_and_barrier() {
    use std::fmt::Write as _;

    const DEPTH: usize = 4_000;
    let mut src = format!(
        "var<workgroup> wg_deep: u32;\n@compute @workgroup_size(1) fn main() {{ f{}(); }}\n",
        DEPTH - 1
    );
    for i in (1..DEPTH).rev() {
        writeln!(src, "fn f{i}() {{ f{}(); }}", i - 1).ok();
    }
    src.push_str("fn f0() { wg_deep = 1u; }\n");

    let spv = compile_to_spv(
        &src,
        &SpvOptions { entry_point: Some("main".to_owned()), ..Default::default() },
    )
    .expect("4000-deep helper chain reaching var<workgroup> must compile");
    let idx = SpvIndex::parse(&spv);
    let wg_count = idx.vars.iter().filter(|&&(_, sc, _, _)| sc == SC_WORKGROUP).count();
    assert_eq!(wg_count, 1, "reachable var<workgroup> at depth 4000 must be retained");
    let main_ep = idx.entry_points.iter().find(|e| e.2 == "main").expect("main ep");
    let li_count = main_ep
        .3
        .iter()
        .copied()
        .filter(|id| idx.builtins.get(id) == Some(&BI_LOCAL_INVOCATION_INDEX))
        .count();
    assert_eq!(li_count, 1, "main must synthesize LocalInvocationIndex at depth 4000");
    assert!(
        fn_insts(&spv, main_ep.1).iter().any(|(op, _)| *op == OP_CONTROL_BARRIER),
        "main must emit workgroup zero-init barrier for depth-4000 helper chain"
    );
}

#[test]
fn ptr_call_args_evaluate_left_to_right_and_guard_subobject_aliasing() {
    // Phase 1 evaluates all args left-to-right; phase 2 loads copy-in strictly after bump0().
    let order_src = r#"
var<private> g_arr: array<u32, 2>;
fn bump0() -> u32 { g_arr[0u] = g_arr[0u] + 1u; return g_arr[0u]; }
fn take(p: ptr<private, u32>, v: u32) { *p = *p + v; }
@compute @workgroup_size(1)
fn cs() { take(&g_arr[0u], bump0()); }
"#;
    let order_spv = compile_to_spv(order_src, &SpvOptions::default()).expect("order test compile");
    let order_idx = SpvIndex::parse(&order_spv);
    let body = fn_insts(&order_spv, order_idx.entry_points[0].1);
    let (ac_pos, ac_id) = body
        .iter()
        .enumerate()
        .find_map(|(pos, (op, i))| (*op == OP_ACCESS_CHAIN && i.len() >= 4).then(|| (pos, i[2])))
        .expect("OpAccessChain for &g_arr[0u]");
    let calls: Vec<usize> = body
        .iter()
        .enumerate()
        .filter_map(|(pos, (op, _))| (*op == OP_FUNCTION_CALL).then_some(pos))
        .collect();
    assert_eq!(calls.len(), 2, "expected bump0() then take()");
    let copy_in_pos = body
        .iter()
        .enumerate()
        .find_map(|(pos, (op, i))| (*op == OP_LOAD && i.len() >= 4 && i[3] == ac_id).then_some(pos))
        .expect("copy-in OpLoad from OpAccessChain");
    assert!(
        ac_pos < calls[0] && calls[0] < copy_in_pos && copy_in_pos < calls[1],
        "expected access chain ({ac_pos}) < bump0 ({}) < copy-in load ({copy_in_pos}) < take ({})",
        calls[0],
        calls[1]
    );
    verify_spirv_with_spirv_val("ptr_call_two_phase_order", &order_spv);

    // Identical static paths (including 0u vs 0i and aliases) share one scratch; disjoint get two.
    let dedup_src = r#"
struct S { x: u32, y: u32 }
fn two(a: ptr<function, u32>, b: ptr<function, u32>) { *a = *a + 1u; *b = *b + 2u; }
fn ok_param_disjoint(a: ptr<function, S>) { var loc: S; two(&a.x, &a.y); two(&a.x, &loc.x); }
@compute @workgroup_size(1)
fn cs(@builtin(local_invocation_index) i: u32) {
    var s: S;
    var arr: array<u32, 2>;
    let ps = &s;
    let qi = &arr[i];
    two(&s.x, &s.x);
    two(&arr[0u], &arr[0i]);
    two(&ps.x, &s.x);
    two(qi, qi);
    two(&s.x, &s.y);
}
"#;
    let dedup_spv = compile_to_spv(dedup_src, &SpvOptions::default()).expect("dedup test compile");
    let dedup_idx = SpvIndex::parse(&dedup_spv);
    let cs_calls: Vec<(u32, u32)> = fn_insts(&dedup_spv, dedup_idx.entry_points[0].1)
        .iter()
        .filter_map(|(op, i)| (*op == OP_FUNCTION_CALL && i.len() == 6).then(|| (i[4], i[5])))
        .collect();
    assert_eq!(cs_calls.len(), 5);
    assert_eq!(cs_calls[0].0, cs_calls[0].1, "two(&s.x, &s.x) must share scratch");
    assert_eq!(cs_calls[1].0, cs_calls[1].1, "two(&arr[0u], &arr[0i]) must share scratch");
    assert_eq!(cs_calls[2].0, cs_calls[2].1, "two(&ps.x, &s.x) must share scratch");
    assert_eq!(cs_calls[3].0, cs_calls[3].1, "two(qi, qi) must share scratch");
    assert_ne!(cs_calls[4].0, cs_calls[4].1, "two(&s.x, &s.y) must use distinct scratch");
    verify_spirv_with_spirv_val("ptr_call_subobject_dedup", &dedup_spv);

    for (label, bad) in [
        ("dyn same arr", "var<private> a: array<u32, 4>; fn two(x: ptr<private, u32>, y: ptr<private, u32>) {} @compute @workgroup_size(1) fn cs(@builtin(local_invocation_index) i: u32) { two(&a[i], &a[i]); }"),
        ("dyn diff idx", "var<private> a: array<u32, 4>; fn two(x: ptr<private, u32>, y: ptr<private, u32>) {} @compute @workgroup_size(1) fn cs(@builtin(local_invocation_index) i: u32) { let j = i + 1u; two(&a[i], &a[j]); }"),
        ("dyn and const", "fn two(x: ptr<function, u32>, y: ptr<function, u32>) {} @compute @workgroup_size(1) fn cs(@builtin(local_invocation_index) i: u32) { var a: array<u32, 4>; two(&a[i], &a[0u]); }"),
        ("nested prefix", "struct I { x: u32 } struct O { i: I } fn f(a: ptr<function, I>, b: ptr<function, u32>) {} @compute @workgroup_size(1) fn cs() { var o: O; f(&o.i, &o.i.x); }"),
        ("whole and field", "struct S { x: u32 } fn f(a: ptr<function, S>, b: ptr<function, u32>) {} @compute @workgroup_size(1) fn cs() { var s: S; f(&s, &s.x); }"),
        ("field and whole", "struct S { x: u32 } fn f(a: ptr<function, u32>, b: ptr<function, S>) {} @compute @workgroup_size(1) fn cs() { var s: S; f(&s.x, &s); }"),
        ("two fn ptr params", "struct S { x: u32 } fn h(a: ptr<function, u32>, b: ptr<function, u32>) {} fn g(a: ptr<function, S>, b: ptr<function, S>) { h(&a.x, &b.x); } @compute @workgroup_size(1) fn cs() {}"),
        ("two fn ptr params via let", "struct S { x: u32 } fn h(a: ptr<function, u32>, b: ptr<function, u32>) {} fn g(a: ptr<function, S>, b: ptr<function, S>) { let qa = a; let qb = &(*b).x; h(&qa.x, qb); } @compute @workgroup_size(1) fn cs() {}"),
        ("fn ptr param sub and whole", "struct S { x: u32 } fn h(a: ptr<function, u32>, b: ptr<function, S>) {} fn g(a: ptr<function, S>, b: ptr<function, S>) { h(&a.x, b); } @compute @workgroup_size(1) fn cs() {}"),
        ("priv ptr param and global", "struct S { x: u32 } var<private> pg: S; fn h(a: ptr<private, u32>, b: ptr<private, u32>) {} fn g(a: ptr<private, S>) { h(&a.x, &pg.x); } @compute @workgroup_size(1) fn cs() {}"),
        ("priv ptr param whole and global sub", "struct S { x: u32 } var<private> pg: S; fn h(a: ptr<private, S>, b: ptr<private, u32>) {} fn g(a: ptr<private, S>) { h(a, &pg.x); } @compute @workgroup_size(1) fn cs() {}"),
    ] {
        let err = compile_to_spv(bad, &SpvOptions::default()).expect_err(label);
        assert!(
            err.message.contains("potentially aliasing pointer arguments"),
            "{label}: {err}"
        );
    }
}
