//! Parity, cache-ordering, and end-to-end tests for direct SPIR-V instruction streaming and
//! inline `bool` / low-integer constant front-tables.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use super::layout::{push_str_words, str_word_len};
use super::{
    OP_COMPOSITE_CONSTRUCT, OP_CONSTANT, OP_CONSTANT_COMPOSITE, OP_CONSTANT_FALSE,
    OP_CONSTANT_TRUE, OP_ENTRY_POINT, OP_EXT_INST, OP_EXT_INST_IMPORT, OP_FUNCTION_CALL,
    OP_SWITCH, OP_TYPE_FUNCTION, OP_TYPE_INT, OP_TYPE_STRUCT, SPIRV_MAGIC, SPIRV_VERSION_1_3,
    SpvBuilder, SpvOptions, SpvType, push_inst, push_inst_parts, push_inst_repeat, push_inst_str,
};
use crate::check::Scalar;
use crate::{compile_to_spv, parse_and_validate};

fn ref_encode_str(s: &str) -> Vec<u32> {
    let bytes = s.as_bytes();
    let mut out = vec![0u32; (bytes.len() + 4) / 4];
    for (i, &b) in bytes.iter().enumerate() {
        out[i / 4] |= u32::from(b) << ((i % 4) * 8);
    }
    out
}

fn decode_spv_str(words: &[u32]) -> (String, usize) {
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for (wi, &w) in words.iter().enumerate() {
        let le = w.to_le_bytes();
        if let Some(nul) = le.iter().position(|&b| b == 0) {
            bytes.extend_from_slice(&le[..nul]);
            assert!(le[nul..].iter().all(|&b| b == 0), "non-zero pad after NUL in {w:#010x}");
            return (String::from_utf8(bytes).expect("valid UTF-8 in SPIR-V string"), wi + 1);
        }
        bytes.extend_from_slice(&le);
    }
    panic!("unterminated SPIR-V literal string");
}

fn walk_insts(words: &[u32], mut f: impl FnMut(u16, &[u32])) {
    assert!(words.len() >= 5, "SPIR-V shorter than 5-word header: {}", words.len());
    assert_eq!(words[0], SPIRV_MAGIC);
    assert_eq!(words[1], SPIRV_VERSION_1_3);
    assert_eq!((words[2], words[4]), (0, 0));
    assert!(words[3] >= 2, "invalid SPIR-V ID bound {}", words[3]);
    let mut idx = 5usize;
    while idx < words.len() {
        let hdr = words[idx];
        let (op, wc) = ((hdr & 0xFFFF) as u16, (hdr >> 16) as usize);
        assert!(wc >= 1 && idx + wc <= words.len(), "malformed SPIR-V word at {idx}: {hdr:#x}");
        f(op, &words[idx..idx + wc]);
        idx += wc;
    }
    assert_eq!(idx, words.len());
}

fn empty_module() -> crate::ValidatedModule {
    parse_and_validate("@compute @workgroup_size(1) fn cs() {}").expect("parse empty compute")
}

#[test]
fn string_word_packing_matches_reference_across_lengths_and_utf8() {
    let ascii = "abcdefghijklmnopqrst";
    for len in 0..=20 {
        let s = &ascii[..len];
        let expected = ref_encode_str(s);
        assert_eq!(str_word_len(s), expected.len(), "len={len}");
        let mut buf = vec![0xDEAD_BEEFu32];
        push_str_words(&mut buf, s);
        assert_eq!(buf[0], 0xDEAD_BEEFu32);
        assert_eq!(&buf[1..], expected.as_slice(), "len={len}");
        assert_eq!(decode_spv_str(&buf[1..]), (s.to_owned(), expected.len()));
    }

    let samples = [
        "", "a", "abc", "abcd", "abcde", "GLSL.std.450",
        "\u{00E9}", "\u{00E9}a", "\u{00E9}ab", "\u{00E9}abc",
        "\u{20AC}", "\u{20AC}!", "\u{1F600}", "a\u{1F600}b", "\u{65E5}\u{672C}\u{8A9E}",
    ];
    let heads: [&[u32]; 3] = [&[], &[1u32], &[4u32, 9u32]];
    let tails: [&[u32]; 3] = [&[], &[77u32], &[10u32, 20u32, 30u32]];
    for s in samples {
        let sw = ref_encode_str(s);
        assert_eq!(str_word_len(s), sw.len(), "sample={s:?}");
        for head in heads {
            for tail in tails {
                let mut staged = Vec::with_capacity(head.len() + sw.len() + tail.len());
                staged.extend_from_slice(head);
                staged.extend_from_slice(&sw);
                staged.extend_from_slice(tail);
                let mut expected = vec![0xCAFEu32];
                push_inst(&mut expected, OP_ENTRY_POINT, &staged);
                let mut actual = vec![0xCAFEu32];
                push_inst_str(&mut actual, OP_ENTRY_POINT, head, s, tail);
                assert_eq!(actual, expected, "sample={s:?} head={head:?} tail={tail:?}");
            }
        }
    }
}

#[test]
fn streaming_instruction_helpers_match_staged_push_inst() {
    let heads: [&[u32]; 4] = [&[], &[2u32], &[3u32, 4u32], &[5u32, 6u32, 7u32, 8u32]];
    let long = [10u32, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27];
    let tails: [&[u32]; 4] = [&[], &[99u32], &[1u32, 2u32, 3u32], &long];
    for head in heads {
        for tail in tails {
            let mut staged = Vec::with_capacity(head.len() + tail.len());
            staged.extend_from_slice(head);
            staged.extend_from_slice(tail);
            let mut expected = vec![0x1234u32];
            push_inst(&mut expected, OP_COMPOSITE_CONSTRUCT, &staged);
            let mut actual = vec![0x1234u32];
            push_inst_parts(&mut actual, OP_COMPOSITE_CONSTRUCT, head, tail);
            assert_eq!(actual, expected);
        }
        for count in 0..=8usize {
            let mut staged = Vec::with_capacity(head.len() + count);
            staged.extend_from_slice(head);
            staged.resize(head.len() + count, 42u32);
            let mut expected = vec![0x5678u32];
            push_inst(&mut expected, OP_TYPE_STRUCT, &staged);
            let mut actual = vec![0x5678u32];
            push_inst_repeat(&mut actual, OP_TYPE_STRUCT, head, 42u32, count);
            assert_eq!(actual, expected);
        }
    }
}

#[test]
fn const_bool_inline_table_caches_lazily_without_duplicates() {
    let module = empty_module();
    let opts = SpvOptions::default();

    let mut a = SpvBuilder::new(&module, &opts);
    assert_eq!(a.const_bool, [0u32, 0u32]);
    let f0 = a.intern_const_bool(false).expect("false");
    let mark_f = a.types_consts.len();
    assert_eq!(a.const_bool, [f0, 0u32]);
    assert_eq!(a.intern_const_bool(false).expect("false hit"), f0);
    assert_eq!(a.types_consts.len(), mark_f);
    let t0 = a.intern_const_bool(true).expect("true");
    let mark_t = a.types_consts.len();
    assert_eq!(a.const_bool, [f0, t0]);
    assert!(f0 >= 2 && t0 > f0);
    assert_eq!(a.intern_const_bool(true).expect("true hit"), t0);
    assert_eq!(a.types_consts.len(), mark_t);

    let mut b = SpvBuilder::new(&module, &opts);
    let t1 = b.intern_const_bool(true).expect("true first");
    assert_eq!(b.const_bool, [0u32, t1]);
    let f1 = b.intern_const_bool(false).expect("false second");
    assert_eq!(b.const_bool, [f1, t1]);
    assert!(t1 >= 2 && f1 > t1);
}

#[test]
fn const_int_low_tables_and_hashmap_fallback_preserve_ids() {
    let module = empty_module();
    let opts = SpvOptions::default();
    let mut b = SpvBuilder::new(&module, &opts);

    let (mut u_ids, mut prev) = ([0u32; 16], 0u32);
    for v in (0u32..16u32).rev() {
        let id = b.intern_const_u32(v).expect("u32 lo");
        assert!(id > prev && id >= 2);
        prev = id;
        u_ids[v as usize] = id;
    }
    assert!(b.const_u32.is_empty(), "0..16 u32 must stay in inline table");
    assert_eq!(b.const_u32_lo, u_ids);
    let mark_u = b.types_consts.len();
    for v in 0u32..16u32 {
        assert_eq!(b.intern_const_u32(v).expect("u32 lo hit"), u_ids[v as usize]);
    }
    assert_eq!(b.types_consts.len(), mark_u);
    for v in [16u32, 17u32, 1024u32, u32::MAX] {
        let id = b.intern_const_u32(v).expect("u32 hi");
        assert_eq!(b.const_u32.get(&v).copied(), Some(id));
        let mark = b.types_consts.len();
        assert_eq!(b.intern_const_u32(v).expect("u32 hi hit"), id);
        assert_eq!(b.types_consts.len(), mark);
    }

    let mut i_ids = [0u32; 16];
    for v in (0i32..16i32).rev() {
        let id = b.intern_const_i32(v).expect("i32 lo");
        assert!(id > prev);
        prev = id;
        i_ids[v as usize] = id;
    }
    assert!(b.const_i32.is_empty(), "0..16 i32 must stay in inline table");
    assert_eq!(b.const_i32_lo, i_ids);
    let mark_i = b.types_consts.len();
    for v in 0i32..16i32 {
        assert_eq!(b.intern_const_i32(v).expect("i32 lo hit"), i_ids[v as usize]);
    }
    assert_eq!(b.types_consts.len(), mark_i);
    for v in [-1i32, -16i32, i32::MIN, 16i32, i32::MAX] {
        let id = b.intern_const_i32(v).expect("i32 hi");
        assert_eq!(b.const_i32.get(&v).copied(), Some(id));
        let mark = b.types_consts.len();
        assert_eq!(b.intern_const_i32(v).expect("i32 hi hit"), id);
        assert_eq!(b.types_consts.len(), mark);
    }
}

#[test]
fn fn_type_inline_and_heap_paths_preserve_id_order_and_uniform_mat_cols() {
    let module = empty_module();
    let opts = SpvOptions::default();
    let mut b = SpvBuilder::new(&module, &opts);

    // Return type interned first (2), function type ID allocated before params (3),
    // then U32 (4) and F32 (5), preserving origin/dev ID assignment order.
    let fn_id = b
        .intern_type(SpvType::Fn(Box::new(SpvType::Void), vec![SpvType::U32, SpvType::F32]))
        .expect("fn2");
    assert_eq!(fn_id, 3u32);
    let tail_start = b.types_consts.len() - 5;
    assert_eq!(
        &b.types_consts[tail_start..],
        &[(5u32 << 16) | u32::from(OP_TYPE_FUNCTION), 3u32, 2u32, 4u32, 5u32]
    );

    for arity in [0usize, 1usize, 8usize, 10usize] {
        let start = b.types_consts.len();
        let fid = b
            .intern_type(SpvType::Fn(Box::new(SpvType::Void), vec![SpvType::U32; arity]))
            .expect("fn arity");
        let wc = (3 + arity) as u32;
        assert_eq!(b.types_consts[start], (wc << 16) | u32::from(OP_TYPE_FUNCTION));
        assert_eq!((b.types_consts[start + 1], b.types_consts[start + 2]), (fid, 2u32));
        assert!(b.types_consts[start + 3..].iter().all(|&p| p == 4u32));
        assert_eq!(b.types_consts.len() - start, wc as usize);
    }

    let col_id = b.intern_type(SpvType::Vec(2, Scalar::F32)).expect("vec2f");
    let mat_start = b.types_consts.len();
    let mat_struct = b.intern_type(SpvType::UniformMatCols(3, 2, Scalar::F32)).expect("mat3x2");
    assert_eq!(
        &b.types_consts[mat_start..],
        &[(5u32 << 16) | u32::from(OP_TYPE_STRUCT), mat_struct, col_id, col_id, col_id]
    );
}

#[test]
fn end_to_end_spv_emission_exercises_streaming_paths_and_is_deterministic() {
    let src = r#"
struct Uni { tint: vec4<f32>, rot: mat3x3<f32>, items: array<vec4<f32>, 2> }
struct Store { m: mat2x2<f32>, a: array<u32, 4> }
struct VsIn { @location(0) pos: vec2<f32>, @location(1) uv: vec2<f32> }
struct VsOut { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> }

@group(0) @binding(0) var<uniform> u: Uni;
@group(0) @binding(1) var<storage, read_write> sb: Store;
@group(0) @binding(2) var tex: texture_2d<f32>;
@group(0) @binding(3) var samp: sampler;

var<private> p_v4: vec4<f32> = vec4<f32>(2.0);
var<private> p_ms: mat2x2<f32> = mat2x2<f32>(1.0, 0.0, 0.0, 1.0);
var<private> p_mc: mat2x2<f32> = mat2x2<f32>(vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0));

fn sum2(x: i32, y: i32) -> i32 { return x + y; }
fn sum10(a0: u32, a1: u32, a2: u32, a3: u32, a4: u32, a5: u32, a6: u32, a7: u32, a8: u32, a9: u32) -> u32 {
    return a0 + a1 + a2 + a3 + a4 + a5 + a6 + a7 + a8 + a9;
}

@vertex fn main(vi: VsIn) -> VsOut {
    let p3 = u.rot * vec3<f32>(vi.pos, 1.0);
    return VsOut(vec4<f32>(p3.xy, 0.0, 1.0), vi.uv);
}
@fragment fn fs_up(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    return textureSample(tex, samp, uv) + u.tint + p_v4;
}
@compute @workgroup_size(1) fn a() { _ = u.tint.x; }
@compute @workgroup_size(1) fn abc() { _ = u.tint.y; }
@compute @workgroup_size(1) fn cs_entry(@builtin(local_invocation_index) idx: u32) {
    let loaded = sb;
    let uitems = u.items;
    let big = array<u32, 20>(0u, 1u, 2u, 3u, 4u, 5u, 6u, 7u, 8u, 9u, 10u, 11u, 12u, 13u, 14u, 15u, 16u, 17u, 18u, 19u);
    let s10 = sum10(big[0u], big[1u], big[2u], big[3u], big[4u], big[5u], big[15u], big[16u], big[17u], big[18u]);
    let s2 = sum2(0i, 1i) + sum2(2i, 3i) + sum2(4i, 5i) + sum2(6i, 7i) + sum2(8i, 9i)
        + sum2(10i, 11i) + sum2(12i, 13i) + sum2(14i, 15i) + sum2(16i, -1i) + sum2(0i, 15i);
    let rt_ms = mat2x2<f32>(1.0, 2.0, 3.0, 4.0);
    let rt_mc = mat2x2<f32>(vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0));
    let bf = vec2<f32>(vec2<bool>(true, false));
    let bf2 = vec2<f32>(vec2<bool>(false, true));
    var acc: u32 = s10 + u32(s2) + loaded.a[0u];
    switch (i32(idx)) {
        case -1i, 0i: { acc = acc + 1u; }
        case 1i, 2i: { acc = acc + 2u; }
        default: { acc = acc + 3u; }
    }
    let c = clamp(bf.x + bf2.y + rt_ms[0u].x + rt_mc[1u].y + p_ms[0u].x + p_mc[1u].y + uitems[0u].x, 0.0, 1.0);
    sb.a = array<u32, 4>(acc, u32(c), 0u, 15u);
    sb.m = loaded.m;
}
"#;
    let first = compile_to_spv(src, &SpvOptions::default()).expect("compile rich shader");
    let second = compile_to_spv(src, &SpvOptions::default()).expect("recompile rich shader");
    assert_eq!(first, second, "SPIR-V output must be deterministic");

    let (mut ops, mut entries, mut int_types) = (HashSet::new(), HashSet::new(), HashSet::new());
    let mut ext_imports = Vec::new();
    let mut int_consts: HashMap<(u32, u32), usize> = HashMap::new();
    let (mut true_count, mut false_count) = (0usize, 0usize);
    walk_insts(&first, |op, inst| {
        ops.insert(op);
        match op {
            OP_EXT_INST_IMPORT => ext_imports.push(decode_spv_str(&inst[2..]).0),
            OP_ENTRY_POINT => { entries.insert(decode_spv_str(&inst[3..]).0); }
            OP_TYPE_INT => { int_types.insert(inst[1]); }
            OP_CONSTANT if int_types.contains(&inst[1]) && inst.len() == 4 => {
                *int_consts.entry((inst[1], inst[3])).or_insert(0) += 1;
            }
            OP_CONSTANT_TRUE => true_count += 1,
            OP_CONSTANT_FALSE => false_count += 1,
            _ => {}
        }
    });

    assert_eq!(ext_imports, ["GLSL.std.450"]);
    let expected_entries: HashSet<String> =
        ["a", "abc", "main", "fs_up", "cs_entry"].into_iter().map(str::to_owned).collect();
    assert_eq!(entries, expected_entries);
    for required in [
        OP_TYPE_FUNCTION, OP_TYPE_STRUCT, OP_FUNCTION_CALL, OP_COMPOSITE_CONSTRUCT,
        OP_CONSTANT_COMPOSITE, OP_SWITCH, OP_EXT_INST,
    ] {
        assert!(ops.contains(&required), "missing expected opcode {required}");
    }
    assert_eq!((true_count, false_count), (1, 1));
    assert!(int_consts.values().all(|&n| n == 1), "duplicate integer OpConstant: {int_consts:?}");
}

#[test]
fn pointer_arg_aliasing_resolves_low_int_and_fallback_indices() {
    let src = r#"
fn two(a: ptr<function, u32>, b: ptr<function, u32>) { *a = *a + 1u; *b = *b + 2u; }
@compute @workgroup_size(1) fn cs() {
    var arr: array<u32, 20>;
    two(&arr[0u], &arr[0i]);
    two(&arr[15u], &arr[15i]);
    two(&arr[16u], &arr[16i]);
    two(&arr[0u], &arr[1u]);
    two(&arr[0u], &arr[15u]);
}
"#;
    let spv = compile_to_spv(src, &SpvOptions::default()).expect("compile ptr alias shader");
    let mut calls = Vec::new();
    walk_insts(&spv, |op, inst| {
        if op == OP_FUNCTION_CALL && inst.len() == 6 { calls.push((inst[4], inst[5])); }
    });
    assert_eq!(calls.len(), 5);
    assert_eq!(calls[0].0, calls[0].1, "&arr[0u] and &arr[0i] must share scratch");
    assert_eq!(calls[1].0, calls[1].1, "&arr[15u] and &arr[15i] must share scratch");
    assert_eq!(calls[2].0, calls[2].1, "&arr[16u] and &arr[16i] must share scratch");
    assert_ne!(calls[3].0, calls[3].1, "&arr[0u] and &arr[1u] must stay distinct");
    assert_ne!(calls[4].0, calls[4].1, "&arr[0u] and &arr[15u] must stay distinct");
}

#[test]
fn invalid_switch_selector_returns_error_cleanly() {
    let mut expr = String::from("0i");
    for _ in 0..75 {
        expr.push_str(" + 1i");
    }
    let src = format!(
        "fn pick(x: i32) -> u32 {{ switch (x) {{ case {expr}: {{ return 1u; }} default: {{ return 0u; }} }} }} @compute @workgroup_size(1) fn cs() {{ _ = pick(0i); }}"
    );
    let err = compile_to_spv(&src, &SpvOptions::default())
        .expect_err("over-deep switch selector must fail cleanly");
    assert!(err.to_string().contains("depth"), "unexpected error: {err}");
}

#[test]
fn private_const_dag_is_memoized_and_deduplicated() {
    let levels = 13;
    let mut wgsl = String::from(
        "struct S0 { a: f32, b: f32, c: f32, d: f32 }\nconst c0 = S0(1.0, 2.0, 3.0, 4.0);\n",
    );
    for i in 1..=levels {
        let p = i - 1;
        wgsl.push_str(&format!(
            "struct S{i} {{ a: S{p}, b: S{p}, c: S{p}, d: S{p} }}\nconst c{i} = S{i}(c{p}, c{p}, c{p}, c{p});\n"
        ));
    }
    wgsl.push_str(&format!(
        "var<private> p: S{levels} = c{levels};\n@compute @workgroup_size(1) fn main() {{ _ = p; }}\n"
    ));
    let spv = compile_to_spv(&wgsl, &SpvOptions::default()).expect("memoized const DAG");
    assert!(spv.len() < 2_000, "expected compact SPIR-V, got {} words", spv.len());
}

#[test]
fn struct_dag_expansion_is_bounded_and_const_null_is_linear() {
    let mut u32_dag = String::from("struct S0 { x: u32 }\n");
    for i in 1..=28 {
        let p = i - 1;
        u32_dag.push_str(&format!("struct S{i} {{ a: S{p}, b: S{p} }}\n"));
    }
    // Block struct load exceeds expansion budget instead of blowing up.
    let load_src = format!(
        "{u32_dag}@group(0) @binding(0) var<storage, read> buf: S28;\n@compute @workgroup_size(1) fn main() {{ let v = buf; _ = v; }}\n"
    );
    assert!(compile_to_spv(&load_src, &SpvOptions::default()).is_err());

    // Private zero-init uses DAG-safe nullability check and emits a compact OpConstantNull.
    let null_src = format!(
        "{u32_dag}var<private> p: S28 = S28();\n@compute @workgroup_size(1) fn main() {{ _ = p; }}\n"
    );
    let null_spv = compile_to_spv(&null_src, &SpvOptions::default()).expect("S28 const null");
    assert!(null_spv.len() < 2_000, "expected compact SPIR-V, got {} words", null_spv.len());

    // Atomic workgroup zero-init exceeds expansion budget.
    let mut atomic_dag = String::from("struct S0 { x: atomic<u32> }\n");
    for i in 1..=28 {
        let p = i - 1;
        atomic_dag.push_str(&format!("struct S{i} {{ a: S{p}, b: S{p} }}\n"));
    }
    let leaf = format!("w{}.x", ".a".repeat(28));
    let wg_src = format!(
        "{atomic_dag}var<workgroup> w: S28;\n@compute @workgroup_size(1) fn main() {{ _ = atomicLoad(&{leaf}); }}\n"
    );
    assert!(compile_to_spv(&wg_src, &SpvOptions::default()).is_err());

    // Storage struct store with large array leaf exceeds expansion budget.
    let mut arr_dag = String::from("struct S0 { x: array<u32, 65> }\n");
    for i in 1..=20 {
        let p = i - 1;
        arr_dag.push_str(&format!("struct S{i} {{ a: S{p}, b: S{p} }}\n"));
    }
    let store_src = format!(
        "{arr_dag}@group(0) @binding(0) var<storage, read_write> buf: S20;\n@compute @workgroup_size(1) fn main() {{ buf = S20(); }}\n"
    );
    assert!(compile_to_spv(&store_src, &SpvOptions::default()).is_err());
}

#[test]
fn wide_struct_and_word_count_overflow_are_rejected() {
    let mut buf = Vec::new();
    let max_tail = vec![1u32; usize::from(u16::MAX) - 3];
    assert!(super::layout::try_push_inst_parts(&mut buf, OP_COMPOSITE_CONSTRUCT, &[2, 3], &max_tail).is_ok());
    assert_eq!(buf[0] >> 16, u32::from(u16::MAX));

    let too_wide = vec![1u32; usize::from(u16::MAX) - 2];
    assert!(super::layout::try_push_inst_parts(&mut buf, OP_COMPOSITE_CONSTRUCT, &[2, 3], &too_wide).is_err());

    let mut wgsl = String::with_capacity(65_535 * 14);
    wgsl.push_str("struct Wide {\n");
    for i in 0..65_535 {
        wgsl.push_str(&format!("f{i}: u32,\n"));
    }
    wgsl.push_str("}\n@group(0) @binding(0) var<storage, read> buf: Wide;\n@compute @workgroup_size(1) fn main() { let v = buf; _ = v; }\n");
    assert!(compile_to_spv(&wgsl, &SpvOptions::default()).is_err());
}

#[test]
fn nested_fixed_array_product_uses_loops_instead_of_unrolling() {
    let wgsl = "\
@group(0) @binding(0) var<storage, read_write> buf: array<array<array<array<u32, 64>, 64>, 64>, 64>;
@compute @workgroup_size(1) fn main() {
    let v = buf;
    buf = v;
}
";
    let spv = compile_to_spv(wgsl, &SpvOptions::default()).expect("nested array copy");
    assert!(spv.len() < 10_000, "expected loop-backed copy, got {} words", spv.len());
}
