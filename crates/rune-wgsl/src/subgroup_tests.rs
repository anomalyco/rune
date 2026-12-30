//! Cross-backend unit tests for WGSL `enable subgroups;` validation, MSL lowering, SPIR-V 1.3
//! lowering, and HLSL SM 5.1 rejection.

#![forbid(unsafe_code)]

use crate::spv::subgroup::{
    BI_SUBGROUP_LOCAL_INVOCATION_ID, BI_SUBGROUP_SIZE, CAP_GROUP_NON_UNIFORM,
    CAP_GROUP_NON_UNIFORM_ARITHMETIC, CAP_GROUP_NON_UNIFORM_BALLOT, CAP_GROUP_NON_UNIFORM_QUAD,
    CAP_GROUP_NON_UNIFORM_SHUFFLE, CAP_GROUP_NON_UNIFORM_SHUFFLE_RELATIVE,
    CAP_GROUP_NON_UNIFORM_VOTE, GROUP_OP_EXCLUSIVE_SCAN, GROUP_OP_INCLUSIVE_SCAN, GROUP_OP_REDUCE,
    OP_GROUP_NON_UNIFORM_ALL, OP_GROUP_NON_UNIFORM_ANY, OP_GROUP_NON_UNIFORM_BALLOT,
    OP_GROUP_NON_UNIFORM_BITWISE_AND, OP_GROUP_NON_UNIFORM_BITWISE_OR,
    OP_GROUP_NON_UNIFORM_BITWISE_XOR, OP_GROUP_NON_UNIFORM_BROADCAST,
    OP_GROUP_NON_UNIFORM_BROADCAST_FIRST, OP_GROUP_NON_UNIFORM_ELECT, OP_GROUP_NON_UNIFORM_F_ADD,
    OP_GROUP_NON_UNIFORM_F_MAX, OP_GROUP_NON_UNIFORM_F_MIN, OP_GROUP_NON_UNIFORM_F_MUL,
    OP_GROUP_NON_UNIFORM_I_ADD, OP_GROUP_NON_UNIFORM_I_MUL, OP_GROUP_NON_UNIFORM_QUAD_BROADCAST,
    OP_GROUP_NON_UNIFORM_QUAD_SWAP, OP_GROUP_NON_UNIFORM_S_MAX, OP_GROUP_NON_UNIFORM_S_MIN,
    OP_GROUP_NON_UNIFORM_SHUFFLE, OP_GROUP_NON_UNIFORM_SHUFFLE_DOWN,
    OP_GROUP_NON_UNIFORM_SHUFFLE_UP, OP_GROUP_NON_UNIFORM_SHUFFLE_XOR, OP_GROUP_NON_UNIFORM_U_MAX,
    OP_GROUP_NON_UNIFORM_U_MIN,
};
use crate::{
    HlslOptions, MslOptions, SpvOptions, WgslCapabilities, compile_to_hlsl, compile_to_msl,
    compile_to_spv, parse_and_validate, parse_and_validate_with_caps,
};

const ALL_OPS_COMPUTE: &str = r#"
enable subgroups;

const LANE_TWO: u32 = 2u;

@group(0) @binding(0) var<storage, read_write> dst: array<u32>;

@compute @workgroup_size(64)
fn main(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(subgroup_invocation_id) lane: u32,
    @builtin(subgroup_size) sg_size: u32,
) {
    let is_first: bool = subgroupElect();
    let all_ok: bool = subgroupAll(lane < sg_size);
    let any_ok: bool = subgroupAny(is_first);
    let ballot: vec4<u32> = subgroupBallot(all_ok && any_ok);

    let u_add = subgroupAdd(lane);
    let u_ex_add = subgroupExclusiveAdd(1u);
    let u_in_add = subgroupInclusiveAdd(1u);
    let u_mul = subgroupMul(1u);
    let u_ex_mul = subgroupExclusiveMul(1u);
    let u_in_mul = subgroupInclusiveMul(1u);
    let u_min = subgroupMin(lane);
    let u_max = subgroupMax(lane);
    let u_and = subgroupAnd(lane);
    let u_or = subgroupOr(lane);
    let u_xor = subgroupXor(lane);

    let s_val = i32(lane) - 4i;
    let s_min = subgroupMin(s_val);
    let s_max = subgroupMax(s_val);

    let f_val = f32(lane) + 1.0;
    let f_add = subgroupAdd(f_val);
    let f_mul = subgroupMul(f_val);
    let f_min = subgroupMin(f_val);
    let f_max = subgroupMax(f_val);

    let bc = subgroupBroadcast(lane, LANE_TWO);
    let bcf = subgroupBroadcastFirst(lane);
    let sh = subgroupShuffle(lane, 0u);
    let shx = subgroupShuffleXor(lane, 1u);
    let shu = subgroupShuffleUp(lane, 1);
    let shd = subgroupShuffleDown(lane, 1u);

    const Q_IDX: i32 = 3i;
    let qb = quadBroadcast(lane, Q_IDX);
    let qx = quadSwapX(lane);
    let qy = quadSwapY(lane);
    let qd = quadSwapDiagonal(lane);

    dst[gid.x] = ballot.x + u_add + u_ex_add + u_in_add + u_mul + u_ex_mul + u_in_mul
        + u_min + u_max + u_and + u_or + u_xor + u32(s_min + s_max)
        + u32(f_add + f_mul + f_min + f_max) + bc + bcf + sh + shx + shu + shd
        + qb + qx + qy + qd;
}
"#;

const FRAG_SUBGROUP: &str = r#"
enable subgroups;

struct FsIn {
    @location(0) @interpolate(flat) mask: u32,
    @builtin(subgroup_invocation_id) lane: u32,
    @builtin(subgroup_size) sg_size: u32,
}

@fragment
fn fs(inp: FsIn) -> @location(0) vec4<f32> {
    let merged = subgroupOr(inp.mask);
    return vec4<f32>(f32(merged), f32(inp.lane), f32(inp.sg_size), 1.0);
}
"#;

fn spv_insts(words: &[u32]) -> Vec<(u16, &[u32])> {
    assert!(words.len() >= 5 && words[0] == 0x0723_0203);
    let mut out = Vec::new();
    let mut i = 5;
    while i < words.len() {
        let wc = (words[i] >> 16) as usize;
        let op = (words[i] & 0xFFFF) as u16;
        assert!(wc > 0 && i + wc <= words.len(), "malformed SPIR-V word count at {i}");
        out.push((op, &words[i + 1..i + wc]));
        i += wc;
    }
    out
}

#[test]
fn all_25_subgroup_builtins_lower_to_msl_and_spirv_and_reject_hlsl() {
    assert!(parse_and_validate(ALL_OPS_COMPUTE).is_err());

    let msl = compile_to_msl(ALL_OPS_COMPUTE, &MslOptions::default()).expect("MSL emit");
    for needle in [
        "[[thread_index_in_simdgroup]]",
        "[[threads_per_simdgroup]]",
        "metal::simd_is_first()",
        "metal::simd_all(",
        "metal::simd_any(",
        "metal::simd_ballot(",
        "metal::simd_sum(",
        "metal::simd_prefix_exclusive_sum(",
        "metal::simd_prefix_inclusive_sum(",
        "metal::simd_product(",
        "metal::simd_prefix_exclusive_product(",
        "metal::simd_prefix_inclusive_product(",
        "metal::simd_min(",
        "metal::simd_max(",
        "metal::simd_and(",
        "metal::simd_or(",
        "metal::simd_xor(",
        "metal::simd_broadcast(",
        "metal::simd_broadcast_first(",
        "metal::simd_shuffle(",
        "metal::simd_shuffle_xor(",
        "metal::simd_shuffle_up(",
        "metal::simd_shuffle_down(",
        "metal::quad_broadcast(",
        "metal::quad_shuffle_xor(",
    ] {
        assert!(msl.source.contains(needle), "MSL missing `{needle}`:\n{}", msl.source);
    }

    let spv = compile_to_spv(ALL_OPS_COMPUTE, &SpvOptions::default()).expect("SPIR-V emit");
    let insts = spv_insts(&spv);
    let caps: Vec<u32> = insts.iter().filter(|(op, _)| *op == 17).map(|(_, a)| a[0]).collect();
    for cap in [
        CAP_GROUP_NON_UNIFORM,
        CAP_GROUP_NON_UNIFORM_VOTE,
        CAP_GROUP_NON_UNIFORM_ARITHMETIC,
        CAP_GROUP_NON_UNIFORM_BALLOT,
        CAP_GROUP_NON_UNIFORM_SHUFFLE,
        CAP_GROUP_NON_UNIFORM_SHUFFLE_RELATIVE,
        CAP_GROUP_NON_UNIFORM_QUAD,
    ] {
        assert!(caps.contains(&cap), "missing SPIR-V capability {cap} in {caps:?}");
    }
    for expected_op in [
        OP_GROUP_NON_UNIFORM_ELECT,
        OP_GROUP_NON_UNIFORM_ALL,
        OP_GROUP_NON_UNIFORM_ANY,
        OP_GROUP_NON_UNIFORM_BALLOT,
        OP_GROUP_NON_UNIFORM_BROADCAST,
        OP_GROUP_NON_UNIFORM_BROADCAST_FIRST,
        OP_GROUP_NON_UNIFORM_SHUFFLE,
        OP_GROUP_NON_UNIFORM_SHUFFLE_XOR,
        OP_GROUP_NON_UNIFORM_SHUFFLE_UP,
        OP_GROUP_NON_UNIFORM_SHUFFLE_DOWN,
        OP_GROUP_NON_UNIFORM_I_ADD,
        OP_GROUP_NON_UNIFORM_F_ADD,
        OP_GROUP_NON_UNIFORM_I_MUL,
        OP_GROUP_NON_UNIFORM_F_MUL,
        OP_GROUP_NON_UNIFORM_S_MIN,
        OP_GROUP_NON_UNIFORM_U_MIN,
        OP_GROUP_NON_UNIFORM_F_MIN,
        OP_GROUP_NON_UNIFORM_S_MAX,
        OP_GROUP_NON_UNIFORM_U_MAX,
        OP_GROUP_NON_UNIFORM_F_MAX,
        OP_GROUP_NON_UNIFORM_BITWISE_AND,
        OP_GROUP_NON_UNIFORM_BITWISE_OR,
        OP_GROUP_NON_UNIFORM_BITWISE_XOR,
        OP_GROUP_NON_UNIFORM_QUAD_BROADCAST,
        OP_GROUP_NON_UNIFORM_QUAD_SWAP,
    ] {
        assert!(insts.iter().any(|(op, _)| *op == expected_op), "missing opcode {expected_op}");
    }
    let iadd_ops: Vec<u32> = insts
        .iter()
        .filter(|(op, _)| *op == OP_GROUP_NON_UNIFORM_I_ADD)
        .map(|(_, a)| a[3])
        .collect();
    assert!(iadd_ops.contains(&GROUP_OP_REDUCE));
    assert!(iadd_ops.contains(&GROUP_OP_EXCLUSIVE_SCAN));
    assert!(iadd_ops.contains(&GROUP_OP_INCLUSIVE_SCAN));

    // Broadcast lane index must be an OpConstant (opcode 43) for SPIR-V 1.3 validity.
    let const_ids: Vec<u32> = insts.iter().filter(|(op, _)| *op == 43).map(|(_, a)| a[1]).collect();
    for (op, a) in &insts {
        if *op == OP_GROUP_NON_UNIFORM_BROADCAST || *op == OP_GROUP_NON_UNIFORM_QUAD_BROADCAST {
            assert!(const_ids.contains(&a[4]), "opcode {op} lane operand must be OpConstant");
        }
    }

    let hlsl_err = compile_to_hlsl(ALL_OPS_COMPUTE, &HlslOptions::default())
        .expect_err("HLSL SM 5.1 must reject `enable subgroups;`");
    assert!(hlsl_err.message.contains("subgroups"), "unexpected HLSL error: {hlsl_err}");
}

#[test]
fn fragment_subgroup_builtins_hoist_in_msl_and_decorate_flat_in_spirv() {
    let msl = compile_to_msl(FRAG_SUBGROUP, &MslOptions::default()).expect("fragment MSL");
    assert!(msl.source.contains("[[thread_index_in_simdgroup]]"), "{}", msl.source);
    assert!(msl.source.contains("[[threads_per_simdgroup]]"), "{}", msl.source);
    assert!(msl.source.contains("metal::simd_or("), "{}", msl.source);

    let spv = compile_to_spv(FRAG_SUBGROUP, &SpvOptions::default()).expect("fragment SPIR-V");
    let insts = spv_insts(&spv);
    let caps: Vec<u32> = insts.iter().filter(|(op, _)| *op == 17).map(|(_, a)| a[0]).collect();
    assert!(caps.contains(&CAP_GROUP_NON_UNIFORM));
    assert!(caps.contains(&CAP_GROUP_NON_UNIFORM_ARITHMETIC));
    assert!(!caps.contains(&CAP_GROUP_NON_UNIFORM_QUAD));
    assert!(!caps.contains(&CAP_GROUP_NON_UNIFORM_SHUFFLE));

    for bi in [BI_SUBGROUP_SIZE, BI_SUBGROUP_LOCAL_INVOCATION_ID] {
        let var_id = insts
            .iter()
            .find(|(op, a)| *op == 71 && a.len() == 3 && a[1] == 11 && a[2] == bi)
            .map(|(_, a)| a[0])
            .unwrap_or_else(|| panic!("missing BuiltIn {bi} decoration"));
        let has_flat = insts.iter().any(|(op, a)| *op == 71 && a.len() == 2 && a[0] == var_id && a[1] == 14);
        assert!(has_flat, "fragment BuiltIn {bi} must be decorated Flat (VUID-StandaloneSpirv-Flat-04744)");
    }
}

#[test]
fn f16_and_validation_errors_are_enforced() {
    let f16_ok = r#"
enable f16;
enable subgroups;
@compute @workgroup_size(32)
fn cs() {
    let h: f16 = 1.0h;
    let s = subgroupAdd(vec2<f16>(h, h));
    _ = s;
}
"#;
    parse_and_validate_with_caps(f16_ok, WgslCapabilities::SUBGROUPS).expect("f16 + subgroups");
    let _ = compile_to_msl(f16_ok, &MslOptions::default()).expect("f16 MSL");
    let _ = compile_to_spv(f16_ok, &SpvOptions { shader_f16: true, ..Default::default() })
        .expect("f16 SPIR-V");

    let bad_cases = [
        (
            "missing enable",
            "@compute @workgroup_size(1) fn cs() { _ = subgroupElect(); }",
            "enable subgroups;",
        ),
        (
            "f16 without enable f16",
            "enable subgroups;\n@compute @workgroup_size(1) fn cs() { _ = subgroupAdd(1.0h); }",
            "enable f16;",
        ),
        (
            "vertex builtin value",
            "enable subgroups;\n@vertex fn vs(@builtin(subgroup_size) n: u32) -> @builtin(position) vec4<f32> { return vec4<f32>(f32(n)); }",
            "compute or fragment inputs",
        ),
        (
            "wrong builtin type",
            "enable subgroups;\n@compute @workgroup_size(1) fn cs(@builtin(subgroup_invocation_id) n: i32) { _ = n; }",
            "requires type u32",
        ),
        (
            "vertex direct call",
            "enable subgroups;\n@vertex fn vs() -> @builtin(position) vec4<f32> { _ = subgroupElect(); return vec4<f32>(0.0); }",
            "compute or fragment shaders",
        ),
        (
            "vertex transitive helper",
            "enable subgroups;\nfn leaf() -> bool { return subgroupElect(); }\nfn mid() -> bool { return leaf(); }\n@vertex fn vs() -> @builtin(position) vec4<f32> { _ = mid(); return vec4<f32>(0.0); }",
            "compute or fragment shaders",
        ),
        (
            "bitwise on float",
            "enable subgroups;\n@compute @workgroup_size(1) fn cs() { _ = subgroupOr(1.0); }",
            "integer scalar or vector",
        ),
        (
            "non-const broadcast lane",
            "enable subgroups;\n@compute @workgroup_size(1) fn cs(@builtin(subgroup_invocation_id) l: u32) { _ = subgroupBroadcast(1u, l); }",
            "constant integer expression",
        ),
        (
            "i32 broadcast lane",
            "enable subgroups;\n@compute @workgroup_size(1) fn cs() { _ = subgroupBroadcast(1u, 0i); }",
            "u32 constant expression",
        ),
        (
            "quadBroadcast out of range",
            "enable subgroups;\n@compute @workgroup_size(1) fn cs() { _ = quadBroadcast(1u, 4u); }",
            "0..4",
        ),
        (
            "shuffle i32 lane",
            "enable subgroups;\n@compute @workgroup_size(1) fn cs() { _ = subgroupShuffle(1u, 1i); }",
            "must be u32",
        ),
        (
            "ballot non-bool",
            "enable subgroups;\n@compute @workgroup_size(1) fn cs() { _ = subgroupBallot(1u); }",
            "bool argument",
        ),
    ];
    for (label, src, needle) in bad_cases {
        let err = parse_and_validate_with_caps(src, WgslCapabilities::all())
            .expect_err(label);
        assert!(err.message.contains(needle), "{label}: expected `{needle}` in `{err}`");
    }
}
