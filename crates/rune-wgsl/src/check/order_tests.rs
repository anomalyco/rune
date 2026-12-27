//! Deterministic unit tests for topological ordering, cycle rejection, and duplicate checking of
//! WGSL module-scope `const`, `alias`, and `struct` declarations.

#![forbid(unsafe_code)]

use crate::tests::{verify_hlsl_with_fxc, verify_msl_with_xcrun, verify_spirv_with_spirv_val};
use crate::{
    HlslOptions, MslOptions, SpvOptions, compile_to_hlsl, compile_to_msl, compile_to_spv,
    parse_and_validate,
};

const SPIRV_MAGIC: u32 = 0x0723_0203;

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

}

#[test]
fn preserves_independent_alias_struct_and_const_order() {
    let already_ordered = r#"
alias Alpha = f32;
alias Beta = u32;
struct First { x: f32, }
struct Second { y: Beta, }
alias Gamma = Second;
const K1: u32 = 1u;
const K2: u32 = 2u;
@compute @workgroup_size(1)
fn cs_main() {}
"#;
    let ordered = parse_and_validate(already_ordered).expect("ordered module validates");
    let alias_names: Vec<&str> = ordered.ast.aliases.iter().map(|a| a.name.as_str()).collect();
    let struct_names: Vec<&str> = ordered.ast.structs.iter().map(|s| s.name.as_str()).collect();
    let const_names: Vec<&str> = ordered.ast.consts.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(alias_names, vec!["Alpha", "Beta", "Gamma"]);
    assert_eq!(struct_names, vec!["First", "Second"]);
    assert_eq!(const_names, vec!["K1", "K2"]);

    let forward_struct = r#"
struct S { b: B, }
alias A = f32;
alias B = u32;
@compute @workgroup_size(1)
fn cs_main() {}
"#;
    let fwd = parse_and_validate(forward_struct).expect("forward struct with aliases validates");
    let fwd_aliases: Vec<&str> = fwd.ast.aliases.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(fwd_aliases, vec!["A", "B"]);
}

#[test]
fn rejects_deep_nested_array_alias_without_overflow() {
    use std::fmt::Write as _;

    let build_nested = |depth: usize, reverse: bool| {
        let mut src = String::new();
        if reverse {
            for i in (1..=depth).rev() {
                writeln!(src, "alias A{i} = array<A{}, 1>;", i - 1).ok();
            }
            src.push_str("alias A0 = u32;\n");
        } else {
            src.push_str("alias A0 = u32;\n");
            for i in 1..=depth {
                writeln!(src, "alias A{i} = array<A{}, 1>;", i - 1).ok();
            }
        }
        src.push_str("@compute @workgroup_size(1) fn cs_main() {}\n");
        src
    };

    assert!(
        parse_and_validate(&build_nested(super::MAX_TYPE_DEPTH, false)).is_ok(),
        "nesting at MAX_TYPE_DEPTH should succeed"
    );
    for (label, depth, reverse) in [
        ("just over limit", super::MAX_TYPE_DEPTH + 1, false),
        ("200-level forward", 200, false),
        ("200-level reverse", 200, true),
    ] {
        let Err(err) = parse_and_validate(&build_nested(depth, reverse)) else {
            panic!("{label}: expected depth error");
        };
        assert!(
            err.message.contains("depth"),
            "{label}: expected error containing `depth`, got `{}`",
            err.message
        );
    }

    let mut ptr_src = String::from("alias A0 = u32;\n");
    for i in 1..=super::MAX_TYPE_DEPTH {
        writeln!(ptr_src, "alias A{i} = array<A{}, 1>;", i - 1).ok();
    }
    writeln!(ptr_src, "alias P = ptr<function, A{}>;", super::MAX_TYPE_DEPTH).ok();
    ptr_src.push_str("@compute @workgroup_size(1) fn cs_main() {}\n");
    let Err(err) = parse_and_validate(&ptr_src) else {
        panic!("ptr wrapping MAX_TYPE_DEPTH array: expected depth error");
    };
    assert!(err.message.contains("depth"), "expected `depth`, got `{}`", err.message);
}

#[test]
fn forward_const_type_annotation_and_array_template_arg() {
    let alias_src = r#"
const X: MyU32 = 1u;
const Y: MyU32 = 2;
struct A { a: array<u32, Y>, }
alias MyU32 = u32;
@group(0) @binding(0) var<storage, read> s: A;
@compute @workgroup_size(1)
fn cs_main() {
    let _v = s.a[0u] + X;
}
"#;
    let module = parse_and_validate(alias_src).expect("forward scalar alias on const validates");
    assert_eq!(module.const_value("X"), Some(super::ConstValue::U32(1)));
    assert_eq!(module.const_value("Y"), Some(super::ConstValue::U32(2)));
    let layout_a = module.struct_layout("A").expect("layout for A");
    assert_eq!((layout_a.size, layout_a.align), (8, 4));

    let msl = compile_to_msl(alias_src, &MslOptions::default()).expect("compile alias const MSL");
    verify_msl_with_xcrun("order_const_forward_alias", &msl.source);
    let hlsl = compile_to_hlsl(alias_src, &HlslOptions::default()).expect("compile alias const HLSL");
    verify_hlsl_with_fxc("order_const_forward_alias", &hlsl.source, &hlsl.entry_points);
    let spv = compile_to_spv(alias_src, &SpvOptions::default()).expect("compile alias const SPIR-V");
    verify_spirv_with_spirv_val("order_const_forward_alias", &spv);

    let zero_arr_src = r#"
const ARR = array<u32, N>();
const N: u32 = 2u;
@compute @workgroup_size(1)
fn cs_main() {}
"#;
    let zero_mod = parse_and_validate(zero_arr_src).expect("forward N in array ctor validates");
    let const_names: Vec<&str> = zero_mod.ast.consts.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(const_names, vec!["N", "ARR"]);
    let zero_msl = compile_to_msl(zero_arr_src, &MslOptions::default()).expect("MSL zero array");
    assert_emitted_before("msl forward N", &zero_msl.source, "constant uint N", "constant auto ARR");
    let zero_hlsl = compile_to_hlsl(zero_arr_src, &HlslOptions::default()).expect("HLSL zero array");
    verify_hlsl_with_fxc("order_const_array_template", &zero_hlsl.source, &zero_hlsl.entry_points);
}

#[test]
fn aliased_array_of_shared_uniform_and_storage_struct() {
    let src = r#"
alias ArrShared = array<Shared, 2>;
struct Shared { mats: array<mat3x2f, 2>, tail: f32, }
struct Wrap { arr: ArrShared, end_val: f32, }
alias InnerArr = array<f32, 2>;
alias OuterArr = array<InnerArr, 2>;
struct WrapNested { a: OuterArr, }
@group(0) @binding(0) var<uniform> u: Wrap;
@group(0) @binding(1) var<storage, read> s: Wrap;
@group(0) @binding(2) var<uniform> un: WrapNested;
@compute @workgroup_size(1)
fn cs_main() {
    let _v = u.end_val + s.end_val + un.a[0u][0u];
}
"#;
    let module = parse_and_validate(src).expect("shared uniform/storage aliased array validates");
    let u_shared = module.struct_layout_for("Shared", true).expect("uniform Shared");
    let s_shared = module.struct_layout_for("Shared", false).expect("storage Shared");
    assert_eq!((u_shared.size, u_shared.align), (80, 16));
    assert_eq!((s_shared.size, s_shared.align), (56, 8));

    let u_wrap = module.struct_layout_for("Wrap", true).expect("uniform Wrap");
    let s_wrap = module.struct_layout_for("Wrap", false).expect("storage Wrap");
    assert_eq!(
        u_wrap.fields[0].ty,
        super::Type::Array {
            elem: Box::new(super::Type::Struct("Shared".to_owned())),
            len: Some(2),
            stride: 80,
        }
    );
    assert_eq!(u_wrap.fields[1].offset, 160);
    assert_eq!((u_wrap.size, u_wrap.align), (176, 16));

    assert_eq!(
        s_wrap.fields[0].ty,
        super::Type::Array {
            elem: Box::new(super::Type::Struct("Shared".to_owned())),
            len: Some(2),
            stride: 56,
        }
    );
    assert_eq!(s_wrap.fields[1].offset, 112);
    assert_eq!((s_wrap.size, s_wrap.align), (120, 8));

    let u_nested = module.struct_layout_for("WrapNested", true).expect("uniform WrapNested");
    assert_eq!((u_nested.size, u_nested.align), (64, 16));
    assert!(matches!(u_nested.fields[0].ty, super::Type::Array { len: Some(2), stride: 32, .. }));
}

#[test]
fn deep_512_level_declaration_chains_do_not_overflow() {
    use std::fmt::Write as _;

    const DEPTH: usize = 512;
    let mut src = String::new();
    for i in 0..DEPTH - 1 {
        writeln!(src, "const C{i}: u32 = C{} + 1u;", i + 1).ok();
    }
    writeln!(src, "const C{}: u32 = 1u;", DEPTH - 1).ok();
    for i in 0..DEPTH - 1 {
        writeln!(src, "alias A{i} = A{};", i + 1).ok();
    }
    writeln!(src, "alias A{} = u32;", DEPTH - 1).ok();
    for i in 0..DEPTH - 1 {
        writeln!(src, "struct S{i} {{ f: S{}, }}", i + 1).ok();
    }
    writeln!(src, "struct S{} {{ f: vec4<f32>, }}", DEPTH - 1).ok();
    src.push_str(
        "@group(0) @binding(0) var<uniform> u: S0;\n\
         @compute @workgroup_size(1)\n\
         fn cs_main() { let _n: A0 = C0; }\n",
    );

    let module = parse_and_validate(&src).expect("512-level declaration chains validate");
    assert_eq!(module.const_u32("C0"), Some(DEPTH as u32));
    assert_eq!(module.ast.consts.first().map(|c| c.name.as_str()), Some("C511"));
    assert_eq!(module.ast.consts.last().map(|c| c.name.as_str()), Some("C0"));
    assert_eq!(module.ast.aliases.first().map(|a| a.name.as_str()), Some("A511"));
    assert_eq!(module.ast.aliases.last().map(|a| a.name.as_str()), Some("A0"));
    assert_eq!(module.ast.structs.first().map(|s| s.name.as_str()), Some("S511"));
    assert_eq!(module.ast.structs.last().map(|s| s.name.as_str()), Some("S0"));
    assert!(module.uniform_structs.contains_key("S511"));
    assert_eq!(module.struct_layout("S0").map(|l| (l.size, l.align)), Some((16, 16)));
}

#[test]
fn rejects_cyclic_and_duplicate_declarations() {
    let cases = [
        ("self struct cycle", "struct A { a: A }", "cyclic"),
        ("mutual struct cycle", "struct A { b: B } struct B { a: A }", "cyclic"),
        ("alias cycle", "alias A = B; alias B = array<A, 2>;", "cyclic"),
        ("mixed struct-alias cycle", "struct A { b: B } alias B = array<A, 2>;", "cyclic"),
        ("const self cycle via template arg", "const A = array<u32, A>();", "cyclic"),
        ("const-alias cycle", "const N: A = 1u; alias A = array<u32, N>;", "cyclic"),
        (
            "const-alias-struct cycle",
            "const N: A = 1u; alias A = S; struct S { x: array<u32, N> }",
            "cyclic",
        ),
        ("const cycle via expr template arg", "const A = array<u32, B + 1u>(); const B = A;", "cyclic"),
        ("duplicate const", "const A = 1u; const A = 2u;", "duplicate const 'A'"),
        ("duplicate struct", "struct A { x: f32 } struct A { y: f32 }", "duplicate struct 'A'"),
        ("duplicate alias", "alias A = f32; alias A = u32;", "duplicate alias 'A'"),
        ("const then alias collision", "const A = 1u; alias A = u32;", "duplicate"),
        ("struct then const collision", "struct A { x: f32 } const A = 1u;", "duplicate"),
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

#[test]
fn struct_nesting_depth_enforces_max_type_depth() {
    use std::fmt::Write as _;

    let build_structs = |depth: usize, reverse: bool| {
        let mut src = String::new();
        if reverse {
            for i in (2..=depth).rev() {
                writeln!(src, "struct S{i} {{ a: S{}, p: f32 }}", i - 1).ok();
            }
            src.push_str("struct S1 { x: f32 }\n");
        } else {
            src.push_str("struct S1 { x: f32 }\n");
            for i in 2..=depth {
                writeln!(src, "struct S{i} {{ a: S{}, p: f32 }}", i - 1).ok();
            }
        }
        src.push_str("@compute @workgroup_size(1) fn cs_main() {}\n");
        src
    };

    assert!(
        parse_and_validate(&build_structs(super::MAX_TYPE_DEPTH, false)).is_ok(),
        "struct chain at MAX_TYPE_DEPTH should succeed"
    );
    for (label, depth, reverse) in [
        ("just over limit", super::MAX_TYPE_DEPTH + 1, false),
        ("200-level forward", 200, false),
        ("200-level reverse", 200, true),
    ] {
        let Err(err) = parse_and_validate(&build_structs(depth, reverse)) else {
            panic!("{label}: expected depth error");
        };
        assert!(err.message.contains("depth"), "{label}: got `{}`", err.message);
    }

    let mut arr_src = build_structs(super::MAX_TYPE_DEPTH, false);
    writeln!(arr_src, "alias Wrap = array<S{}, 1>;", super::MAX_TYPE_DEPTH).ok();
    let Err(err) = parse_and_validate(&arr_src) else {
        panic!("array wrapping MAX_TYPE_DEPTH struct: expected depth error");
    };
    assert!(err.message.contains("depth"), "expected `depth`, got `{}`", err.message);

    let mut wrap_src = String::from("alias A0 = u32;\n");
    for i in 1..=super::MAX_TYPE_DEPTH {
        writeln!(wrap_src, "alias A{i} = array<A{}, 1>;", i - 1).ok();
    }
    writeln!(wrap_src, "struct Wrap {{ a: A{} }}", super::MAX_TYPE_DEPTH).ok();
    wrap_src.push_str("@compute @workgroup_size(1) fn cs_main() {}\n");
    let Err(err) = parse_and_validate(&wrap_src) else {
        panic!("struct wrapping MAX_TYPE_DEPTH alias: expected depth error");
    };
    assert!(err.message.contains("depth"), "expected `depth`, got `{}`", err.message);
}
