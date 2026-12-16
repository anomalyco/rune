//! Deterministic unit tests for topological ordering, cycle rejection, and duplicate checking of
//! WGSL module-scope `const`, `alias`, and `struct` declarations.

#![forbid(unsafe_code)]

use crate::builtin_spv::SPIRV_MAGIC;
use crate::wgsl::tests::{verify_hlsl_with_fxc, verify_msl_with_xcrun, verify_spirv_with_spirv_val};
use crate::wgsl::{
    HlslOptions, MslOptions, SpvOptions, compile_to_hlsl, compile_to_msl, compile_to_spv,
    parse_and_validate,
};

fn assert_emitted_before(label: &str, src: &str, earlier: &str, later: &str) {
    let pos_earlier = src.find(earlier).unwrap_or_else(|| panic!("{label}: missing `{earlier}`:\n{src}"));
    let pos_later = src.find(later).unwrap_or_else(|| panic!("{label}: missing `{later}`:\n{src}"));
    assert!(
        pos_earlier < pos_later,
        "{label}: expected `{earlier}` ({pos_earlier}) before `{later}` ({pos_later}):\n{src}"
    );
}

#[test]
fn reverse_ordered_uniform_structs_compile_across_backends() {
    let src = r#"
struct A { b: array<B, 2>, }
struct B { x: vec4<f32>, }
@group(0) @binding(0) var<uniform> u: A;
@fragment
fn fs() -> @location(0) vec4<f32> {
    return u.b[0].x;
}
"#;
    let module = parse_and_validate(src).expect("reverse-ordered uniform structs validate");
    let layout_a = module.struct_layout("A").expect("layout for A");
    assert_eq!(layout_a.size, 32);
    assert_eq!(layout_a.align, 16);
    let layout_b = module.struct_layout("B").expect("layout for B");
    assert_eq!(layout_b.size, 16);
    assert_eq!(layout_b.align, 16);

    let msl = compile_to_msl(src, &MslOptions::default()).expect("compile to MSL");
    assert_emitted_before("msl uniform", &msl.source, "struct B", "struct A");
    verify_msl_with_xcrun("order_uniform_reverse", &msl.source);

    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile to HLSL");
    assert_emitted_before("hlsl uniform", &hlsl.source, "struct B", "struct A");
    verify_hlsl_with_fxc("order_uniform_reverse", &hlsl.source, &hlsl.entry_points);

    let spv = compile_to_spv(src, &SpvOptions::default()).expect("compile to SPIR-V");
    assert_eq!(spv.first().copied(), Some(SPIRV_MAGIC));
    verify_spirv_with_spirv_val("order_uniform_reverse", &spv);
}

#[test]
fn reverse_ordered_raw_storage_structs_compile_in_topo_order() {
    let src = r#"
struct A { b: B, }
struct B { c: C, }
struct C { v: vec4<f32>, }
@group(0) @binding(0) var<storage, read_write> buf: A;
@compute @workgroup_size(1)
fn cs_main() {
    buf.b.c.v = buf.b.c.v + vec4<f32>(1.0, 2.0, 3.0, 4.0);
}
"#;
    let module = parse_and_validate(src).expect("reverse-ordered storage structs validate");
    let names: Vec<&str> = module.ast.structs.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["C", "B", "A"]);

    let msl = compile_to_msl(src, &MslOptions::default()).expect("compile storage to MSL");
    assert_emitted_before("msl storage", &msl.source, "struct C", "struct B");
    assert_emitted_before("msl storage", &msl.source, "struct B", "struct A");
    verify_msl_with_xcrun("order_storage_reverse", &msl.source);

    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile storage to HLSL");
    assert_emitted_before("hlsl storage", &hlsl.source, "struct C", "struct B");
    assert_emitted_before("hlsl storage", &hlsl.source, "struct B", "struct A");
    assert_emitted_before("hlsl storage helpers", &hlsl.source, "_rune_load_rw_C", "_rune_load_rw_B");
    assert_emitted_before("hlsl storage helpers", &hlsl.source, "_rune_load_rw_B", "_rune_load_rw_A");
    verify_hlsl_with_fxc("order_storage_reverse", &hlsl.source, &hlsl.entry_points);

    let spv = compile_to_spv(src, &SpvOptions::default()).expect("compile storage to SPIR-V");
    assert_eq!(spv.first().copied(), Some(SPIRV_MAGIC));
    verify_spirv_with_spirv_val("order_storage_reverse", &spv);
}

#[test]
fn diamond_struct_dag_emits_leaf_before_parents() {
    let src = r#"
struct A { b: B, c: C, }
struct B { d: D, }
struct C { d: D, }
struct D { x: vec4<f32>, }
@group(0) @binding(0) var<uniform> u: A;
@fragment
fn fs_main() -> @location(0) vec4<f32> {
    return u.b.d.x + u.c.d.x;
}
"#;
    let module = parse_and_validate(src).expect("diamond DAG validates");
    let names: Vec<&str> = module.ast.structs.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, vec!["D", "B", "C", "A"]);
    let layout_a = module.struct_layout("A").expect("layout for A");
    assert_eq!((layout_a.size, layout_a.align), (32, 16));

    let msl = compile_to_msl(src, &MslOptions::default()).expect("compile diamond to MSL");
    assert_emitted_before("msl diamond", &msl.source, "struct D", "struct B");
    assert_emitted_before("msl diamond", &msl.source, "struct D", "struct C");
    assert_emitted_before("msl diamond", &msl.source, "struct B", "struct A");
    assert_emitted_before("msl diamond", &msl.source, "struct C", "struct A");
    verify_msl_with_xcrun("order_diamond", &msl.source);

    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile diamond to HLSL");
    assert_emitted_before("hlsl diamond", &hlsl.source, "struct D", "struct B");
    assert_emitted_before("hlsl diamond", &hlsl.source, "struct D", "struct C");
    assert_emitted_before("hlsl diamond", &hlsl.source, "struct B", "struct A");
    assert_emitted_before("hlsl diamond", &hlsl.source, "struct C", "struct A");
    verify_hlsl_with_fxc("order_diamond", &hlsl.source, &hlsl.entry_points);

    let spv = compile_to_spv(src, &SpvOptions::default()).expect("compile diamond to SPIR-V");
    assert_eq!(spv.first().copied(), Some(SPIRV_MAGIC));
    verify_spirv_with_spirv_val("order_diamond", &spv);
}

#[test]
fn interleaved_forward_alias_const_and_struct_resolve() {
    let src = r#"
struct A { b: ArrB }
alias ArrB = array<B, LEN>;
struct B { v: Vec4 }
alias Vec4 = vec4<f32>;
const LEN: u32 = BASE + 1u;
const BASE: u32 = 1u;
@group(0) @binding(0) var<uniform> u: A;
@fragment
fn fs_main() -> @location(0) vec4<f32> {
    return u.b[1u].v;
}
"#;
    let module = parse_and_validate(src).expect("interleaved decls validate");
    assert_eq!(module.const_u32("BASE"), Some(1));
    assert_eq!(module.const_u32("LEN"), Some(2));
    let layout_a = module.struct_layout("A").expect("layout for A");
    assert_eq!((layout_a.size, layout_a.align), (32, 16));
    assert!(module.uniform_structs.contains_key("B"));

    let msl = compile_to_msl(src, &MslOptions::default()).expect("compile interleaved to MSL");
    assert_emitted_before("msl consts", &msl.source, "constant uint BASE", "constant uint LEN");
    assert_emitted_before("msl structs", &msl.source, "struct B", "struct A");
    verify_msl_with_xcrun("order_interleaved", &msl.source);

    let hlsl = compile_to_hlsl(src, &HlslOptions::default()).expect("compile interleaved to HLSL");
    assert_emitted_before("hlsl consts", &hlsl.source, "static const uint BASE", "static const uint LEN");
    assert_emitted_before("hlsl structs", &hlsl.source, "struct B", "struct A");
    verify_hlsl_with_fxc("order_interleaved", &hlsl.source, &hlsl.entry_points);

    let spv = compile_to_spv(src, &SpvOptions::default()).expect("compile interleaved to SPIR-V");
    assert_eq!(spv.first().copied(), Some(SPIRV_MAGIC));
    verify_spirv_with_spirv_val("order_interleaved", &spv);
}

#[test]
fn multi_hop_forward_consts_and_alias_uniform_reachability() {
    let src = r#"
@group(0) @binding(0) var<uniform> u: UAlias;
alias UAlias = Outer;
struct Outer {
    @align(ALIGN) @size(SIZE) vals: array<f32, COUNT>,
}
const COUNT: u32 = C2 + 1u;
const C2: u32 = C1 + 1u;
const C1: u32 = C0 + 1u;
const C0: u32 = 1u;
const ALIGN: u32 = A2 * 2u;
const A2: u32 = A1 * 2u;
const A1: u32 = 8u;
const SIZE: u32 = S2 + 16u;
const S2: u32 = S1 + 16u;
const S1: u32 = 64u;
@compute @workgroup_size(1)
fn cs_main() {
    let _x = u.vals[3u];
}
"#;
    let module = parse_and_validate(src).expect("multi-hop const chain validates");
    assert_eq!(module.const_u32("COUNT"), Some(4));
    assert_eq!(module.const_u32("ALIGN"), Some(32));
    assert_eq!(module.const_u32("SIZE"), Some(96));
    assert!(module.uniform_structs.contains_key("Outer"));
    let outer = module.struct_layout_for("Outer", true).expect("uniform layout for Outer");
    assert_eq!((outer.size, outer.align), (96, 32));
    assert_eq!(outer.fields[0].size, 96);
    assert!(matches!(outer.fields[0].ty, super::Type::Array { len: Some(4), stride: 16, .. }));

    let already_ordered = r#"
struct First { x: f32, }
struct Second { y: f32, }
alias RefSecond = Second;
const K1: u32 = 1u;
const K2: u32 = 2u;
@compute @workgroup_size(1)
fn cs_main() {}
"#;
    let ordered = parse_and_validate(already_ordered).expect("ordered module validates");
    let struct_names: Vec<&str> = ordered.ast.structs.iter().map(|s| s.name.as_str()).collect();
    let const_names: Vec<&str> = ordered.ast.consts.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(struct_names, vec!["First", "Second"]);
    assert_eq!(const_names, vec!["K1", "K2"]);
}

#[test]
fn rejects_cyclic_and_duplicate_type_declarations() {
    let cases = [
        ("self struct cycle", "struct A { a: A }", "cyclic"),
        ("mutual struct cycle", "struct A { b: B } struct B { a: A }", "cyclic"),
        ("alias cycle", "alias A = B; alias B = array<A, 2>;", "cyclic"),
        ("mixed struct-alias cycle", "struct A { b: B } alias B = array<A, 2>;", "cyclic"),
        ("duplicate struct", "struct A { x: f32 } struct A { y: f32 }", "duplicate struct 'A'"),
        ("duplicate alias", "alias A = f32; alias A = u32;", "duplicate alias 'A'"),
        ("alias then struct collision", "alias A = f32; struct A { x: f32 }", "duplicate"),
        ("struct then alias collision", "struct A { x: f32 } alias A = f32;", "duplicate"),
    ];
    for (label, decls, expected) in cases {
        let src = format!("{decls}\n@compute @workgroup_size(1) fn f() {{}}\n");
        let Err(err) = parse_and_validate(&src) else {
            panic!("{label}: expected error containing `{expected}`");
        };
        assert!(
            err.message.contains(expected),
            "{label}: expected error containing `{expected}`, got `{}`",
            err.message
        );
    }
}
