//! Deterministic soundness and recursion-depth tests for the WGSL semantic validator.

#![forbid(unsafe_code)]

use std::fmt::Write as _;

use super::{ConstValue, validate_module};
use crate::wgsl::ast::{
    AliasDecl, BinOp, ConstDecl, Expr, FnDecl, Literal, Module, Stmt, TemplateArg, TypeExpr,
};
use crate::wgsl::lexer::Span;
use crate::wgsl::spv::{DEC_BINDING, OP_DECORATE, OP_ENTRY_POINT};
use crate::wgsl::tests::{verify_hlsl_with_fxc, verify_spirv_with_spirv_val};
use crate::wgsl::{
    HlslOptions, SpvOptions, WgslCapabilities, WgslStage, compile_to_hlsl, compile_to_spv,
    parse_and_validate, parse_and_validate_with_caps,
};

const SPIRV_MAGIC: u32 = 0x0723_0203;

fn assert_invalid(label: &str, src: &str) {
    assert!(parse_and_validate(src).is_err(), "{label}: expected validation error for:\n{src}");
}

#[test]
fn deep_call_graph_validates_iteratively_without_stack_overflow() {
    let mut src = String::from("@compute @workgroup_size(1) fn main() { f3999(); }\n");
    for i in (1..4000).rev() {
        writeln!(src, "fn f{i}() {{ f{}(); }}", i - 1).ok();
    }
    src.push_str("fn f0() {}\n");
    parse_and_validate(&src).expect("4,000-deep acyclic call chain must validate iteratively");

    let mutual = "fn a() { b(); } fn b() { c(); } fn c() { a(); } @compute @workgroup_size(1) fn main() {}";
    let err = parse_and_validate(mutual).expect_err("mutual recursion must be rejected");
    assert!(err.message.contains("recursive function call involving"), "unexpected error: {err}");

    let call_ep = "@compute @workgroup_size(1) fn ep() {} fn helper() { ep(); }";
    let err = parse_and_validate(call_ep).expect_err("calling entry point must be rejected");
    assert!(err.message.contains("entry point"), "unexpected error: {err}");
}

#[test]
fn const_rejects_overflow_div_zero_globals_overrides_user_fns_and_locals() {
    let div_zero = parse_and_validate("const C = 1i / 0i; @compute @workgroup_size(1) fn f() {}")
        .expect_err("const division by zero must fail");
    assert!(div_zero.span.is_some(), "const error should preserve source span: {div_zero}");

    let bad_modules = [
        ("mod zero", "const C = 1i % 0i;"),
        ("i32 overflow", "const C = 2147483647i + 1i;"),
        ("u32 underflow", "const C = 0u - 1u;"),
        ("shift oob", "const C = 1u << 32u;"),
        ("composite div zero", "const C = vec2<i32>(1i / 0i, 2i);"),
        ("composite overflow", "const C = vec2<u32>(4294967295u + 1u, 0u);"),
        ("const refs global", "var<private> g: i32 = 1i; const C = g;"),
        ("const refs override", "override O: i32 = 1i; const C = O;"),
        ("const calls user fn", "fn h() -> i32 { return 1i; } const C = h();"),
        ("const calls derivative", "const C = dpdx(1.0);"),
        ("local const refs let", "fn g() { let x = 1i; const C = x; }"),
        ("local const refs var", "fn g() { var x = 1i; const C = x; }"),
        ("local const refs param", "fn g(p: i32) { const C = p; }"),
        ("local const shadowed by let", "const X = 1i; fn g() { let X = 2i; const C = X; }"),
        ("local const refs override", "override O: i32 = 1i; fn g() { const C = O; }"),
        ("local const calls user fn", "fn h() -> i32 { return 1i; } fn g() { const C = h(); }"),
        ("local const div zero", "fn g() { const C = 1i / 0i; }"),
        ("local const composite div zero", "fn g() { const C = vec2<i32>(1i / 0i, 2i); }"),
        ("override refs global", "var<private> g: i32 = 1i; override O: i32 = g;"),
        ("override calls user fn", "fn h() -> i32 { return 1i; } override O: i32 = h();"),
        ("override div zero", "override O: i32 = 1i / 0i;"),
        ("override type mismatch", "override O: u32 = 1.0;"),
        ("private init refs global", "var<private> a: i32 = 1i; var<private> b: i32 = a;"),
        ("private init calls user fn", "fn h() -> i32 { return 1i; } var<private> b: i32 = h();"),
        ("private init type mismatch", "var<private> b: u32 = 1.0;"),
        ("uniform init", "@group(0) @binding(0) var<uniform> u: u32 = 1u;"),
        ("storage init", "@group(0) @binding(0) var<storage, read_write> s: u32 = 1u;"),
        ("workgroup init", "var<workgroup> w: u32 = 1u;"),
    ];
    for (label, decls) in bad_modules {
        assert_invalid(label, &format!("{decls}\n@compute @workgroup_size(1) fn main() {{}}"));
    }

    let ok = r#"
const BASE: u32 = 4u;
const HALF = sin(0.5);
const V = vec2<f32>(cos(0.0), sqrt(4.0));
const S = select(1i, 2i, true);
override O1: u32 = BASE + 1u;
override O2: u32 = O1 * 2u;
var<private> p1: u32 = BASE;
var<private> p2: u32 = O2;
@compute @workgroup_size(1)
fn main() {
    const L = BASE + 2u;
    const LV = vec2<u32>(L, 1u);
    let _u = LV.x + p1 + p2 + u32(S);
    let _f = HALF + V.x;
}
"#;
    parse_and_validate(ok).expect("valid const, override, and private initializers must pass");
}

#[test]
fn symmetric_abstract_literals_pass_while_ill_typed_ops_and_ctors_fail() {
    let header = r#"
const BASE = 2;
alias MyF = f32;
struct Pair { a: f32, b: u32, }
@group(0) @binding(0) var<storage, read> buf: array<u32>;
@group(0) @binding(1) var<storage, read> fixed: array<u32, 4>;
var<private> priv_arr: array<u32, 4>;
"#;
    let ok = format!(
        r#"{header}
@compute @workgroup_size(1)
fn main() {{
    let x: u32 = 3u;
    let a: u32 = 1 + x;
    let b: u32 = x + 1;
    let c: u32 = BASE + x;
    let d: u32 = x + BASE;
    let f: f32 = 1 + 2.5;
    let g: f32 = 2.5 + 1;
    var q = vec3f(1.0);
    q += 1;
    let conv = vec2<f32>(vec2<u32>(1u, 2u));
    let pack = vec4<f32>(vec2<f32>(1.0, 2.0), 3.0, 4.0);
    let splat = vec3<f32>(1.0);
    let zero_v = vec4<u32>();
    let sh1: i32 = 1i << 2u;
    let sh2: u32 = 1u << 2;
    let sh3: u32 = x >> 1;
    let b_and = (true & false) | (true == false);
    let v_and = vec2<bool>(true, false) & vec2<bool>(false, true);
    let arr1 = array<f32, 2>(1, 2.0);
    let arr2 = array(1, 2.0);
    let n = arrayLength(&buf);
    let p = Pair(1, 2);
    let pz = Pair();
    var px_val = 1i;
    let px = &px_val;
    let deref_v = *px;
    let sc = f32() + f32(1.0) + MyF() + MyF(2.0) + f32(f16()) + f32(i32()) + f32(u32()) + f32(bool());
    let _keep = a + b + c + d + sh2 + sh3 + n + p.b + pz.b + zero_v.x + u32(sh1 + deref_v) + u32(b_and) + u32(any(v_and));
    let _keep_f = f + g + q.x + conv.x + pack.w + splat.z + arr1[0u] + arr2[1u] + p.a + sc;
}}
"#
    );
    parse_and_validate(&ok).expect("symmetric abstract literals and valid ops/ctors must pass");

    let bad_stmts = [
        ("neg u32", "let _x = -1u;"),
        ("neg bool", "let _x = -true;"),
        ("not i32", "let _x = !1i;"),
        ("bitnot f32", "let _x = ~1.0;"),
        ("bitnot bool", "let _x = ~true;"),
        ("i32 + u32", "let _x = 1i + 1u;"),
        ("i32 + float", "let _x = 1i + 1.0;"),
        ("float + i32", "let _x = 1.0 + 1i;"),
        ("u32 + float", "let _x = 1u + 1.0;"),
        ("int && int", "let _x = 1 && 0;"),
        ("bool && int", "let _x = true && 1;"),
        ("bool < bool", "let _x = true < false;"),
        ("i32 == u32", "let _x = 1i == 1u;"),
        ("int == bool", "let _x = 1 == true;"),
        ("vec2 + vec3", "let _x = vec2f(1.0) + vec3f(1.0);"),
        ("vec2 == vec3", "let _x = vec2f(1.0) == vec3f(1.0);"),
        ("vec2 < scalar", "let _x = vec2f(1.0) < 1.0;"),
        ("neg shift left", "let _x = 1u << -1;"),
        ("neg shift right", "let _x = 1u >> -2;"),
        ("signed shift rhs", "let _x = 1u << 1i;"),
        ("float shift lhs", "let _x = 1.0 << 1u;"),
        ("float bitand", "let _x = 1.0 & 1.0;"),
        ("bool bitxor", "let _x = true ^ false;"),
        ("vec splat i32->f32", "let _x = vec2<f32>(1i);"),
        ("vec splat bool->f32", "let _x = vec2<f32>(true);"),
        ("vec conv width mismatch", "let _x = vec2<f32>(vec3<f32>(1.0));"),
        ("vec too few comps", "let _x = vec3<f32>(1.0, 2.0);"),
        ("vec too many comps", "let _x = vec2<f32>(1.0, 2.0, 3.0);"),
        ("vec mixed concrete", "let _x = vec2<f32>(1i, 2i);"),
        ("untyped vec mixed", "let _x = vec2(1i, 2u);"),
        ("array elem mismatch", "let _x = array<f32, 2>(1i, 2i);"),
        ("untyped array mixed", "let _x = array(1i, 2u);"),
        ("struct field mismatch 1", "let _x = Pair(1i, 2u);"),
        ("struct field mismatch 2", "let _x = Pair(1.0, 2.0);"),
        ("struct field arity", "let _x = Pair(1.0);"),
        ("arrayLength 0 args", "let _x = arrayLength();"),
        ("arrayLength non-ptr", "let _x = arrayLength(buf);"),
        ("arrayLength fixed storage", "let _x = arrayLength(&fixed);"),
        ("arrayLength private", "let _x = arrayLength(&priv_arr);"),
        ("deref literal", "let _x = *1i;"),
        ("deref scalar var", "var v = 1i; let _x = *v;"),
        ("deref scalar let", "let v = 1i; let _x = *v;"),
        ("addr-of deref non-ptr", "var v = 1i; let _x = &(*v);"),
        ("f32 ctor 2 args", "let _x = f32(1.0, 2.0);"),
        ("f16 ctor 2 args", "let _x = f16(1.0, 2.0);"),
        ("i32 ctor 2 args", "let _x = i32(1i, 2i);"),
        ("u32 ctor 2 args", "let _x = u32(1u, 2u);"),
        ("bool ctor 2 args", "let _x = bool(true, false);"),
        ("alias scalar ctor 2 args", "let _x = MyF(1.0, 2.0);"),
        ("shadowed abstract const", "let BASE = 2i; let x: u32 = 1u; let _y = BASE + x;"),
    ];
    for (label, stmt) in bad_stmts {
        let src = format!("{header}\n@compute @workgroup_size(1) fn main() {{ {stmt} }}");
        assert_invalid(label, &src);
    }
}

#[test]
fn layout_attrs_zero_arrays_loop_continuing_switch_and_missing_returns_are_enforced() {
    let bad_modules = [
        ("align 0", "struct S { @align(0) a: f32, }"),
        ("align non-pow2", "struct S { @align(3) a: f32, }"),
        ("align < base f32", "struct S { @align(2) a: f32, }"),
        ("align < base vec4", "struct S { @align(8) a: vec4<f32>, }"),
        ("size < base", "struct S { @size(2) a: f32, }"),
        ("size on rta", "struct S { @size(16) a: array<f32>, }"),
        ("rta not last", "struct S { a: array<f32>, b: f32, }"),
        ("zero array literal", "struct S { a: array<f32, 0>, }"),
        ("zero array const", "const Z: u32 = 0u; struct S { a: array<f32, Z>, }"),
        ("rta struct in uniform", "struct R { a: array<f32>, } @group(0) @binding(0) var<uniform> u: R;"),
        ("rta in private", "var<private> p: array<f32>;"),
        ("rta in workgroup", "var<workgroup> w: array<f32>;"),
        ("rta local var", "fn g() { var a: array<f32>; }"),
        ("rta local let", "@group(0) @binding(0) var<storage, read> b: array<f32>; fn g() { let a = b; }"),
        ("rta param", "fn g(a: array<u32>) {}"),
        ("rta struct param", "struct R { a: array<u32>, } fn g(r: R) {}"),
        ("rta function ptr param", "fn g(p: ptr<function, array<u32>>) {}"),
        ("rta private struct ptr param", "struct R { a: array<u32>, } fn g(p: ptr<private, R>) {}"),
        ("rta uniform ptr param", "fn g(p: ptr<uniform, array<u32>>) {}"),
        ("rta workgroup ptr param", "fn g(p: ptr<workgroup, array<u32>>) {}"),
        ("nested rta unsized", "@group(0) @binding(0) var<storage, read> b: array<array<u32>>;"),
        ("nested rta fixed", "@group(0) @binding(0) var<storage, read> b: array<array<u32>, 4>;"),
        ("nested rta struct fixed", "struct R { a: array<u32>, } @group(0) @binding(0) var<storage, read> b: array<R, 2>;"),
        ("nested rta struct unsized", "struct R { a: array<u32>, } @group(0) @binding(0) var<storage, read> b: array<R>;"),
        ("nested rta alias", "alias Rta = array<u32>; @group(0) @binding(0) var<storage, read> b: array<Rta, 2>;"),
        ("rta untyped array ctor", "@group(0) @binding(0) var<storage, read> b: array<u32>; fn g() { let _x = array(b)[0u]; }"),
        ("continue in continuing", "fn g() { loop { continuing { continue; } } }"),
        ("continue in continuing if", "fn g() { loop { continuing { if (true) { continue; } break if true; } } }"),
        ("continue in continuing switch", "fn g() { loop { continuing { switch (0u) { default: { continue; } } break if true; } } }"),
        ("continue after nested loop in continuing", "fn g() { loop { continuing { loop { break; } continue; } } }"),
        ("switch float", "fn g() { switch (1.0) { default: {} } }"),
        ("switch bool", "fn g() { switch (true) { default: {} } }"),
        ("switch missing default", "fn g(x: i32) { switch (x) { case 1i: {} } }"),
        ("switch dup default", "fn g(x: i32) { switch (x) { default: {} default: {} } }"),
        ("switch dup combined default", "fn g(x: i32) { switch (x) { case 1i, default: {} default: {} } }"),
        ("switch dup default same clause", "fn g(x: i32) { switch (x) { case 1i, default, default: {} } }"),
        ("switch dup only default same clause", "fn g(x: i32) { switch (x) { case default, default: {} } }"),
        ("switch dup case", "fn g(x: i32) { switch (x) { case 1i: {} case 1i: {} default: {} } }"),
        ("switch dup multi case", "fn g(x: i32) { switch (x) { case 1i, 1i: {} default: {} } }"),
        ("switch signed mismatch", "fn g(x: i32) { switch (x) { case 1u: {} default: {} } }"),
        ("switch neg abstract on u32", "fn g(u: u32) { switch (u) { case -1: {} default: {} } }"),
        ("switch non-const case", "fn g(x: i32) { let y = 1i; switch (x) { case y: {} default: {} } }"),
        ("missing return empty", "fn g() -> i32 {}"),
        ("missing return if no else", "fn g(c: bool) -> i32 { if (c) { return 1i; } }"),
        ("missing return switch break", "fn g(x: i32) -> i32 { switch (x) { case 0i: { return 1i; } default: { break; } } }"),
        ("missing return loop break", "fn g() -> i32 { loop { break; } }"),
        ("missing return loop break if", "fn g() -> i32 { loop { continuing { break if true; } } }"),
        ("discard not return", "@fragment fn fs() -> @location(0) vec4<f32> { discard; }"),
    ];
    for (label, decls) in bad_modules {
        assert_invalid(label, &format!("{decls}\n@compute @workgroup_size(1) fn main() {{}}"));
    }

    let ok = r#"
struct StorageOk { @align(16) @size(32) a: vec2<f32>, tail: array<u32>, }
@group(0) @binding(0) var<storage, read> s: StorageOk;
@group(0) @binding(1) var<storage, read> rows: array<array<u32, 4>>;
fn rta_len(p: ptr<storage, array<u32>>) -> u32 { return arrayLength(p); }
fn rta_struct(p: ptr<storage, StorageOk, read>) -> u32 { return p.tail[0u]; }
fn ret_if(c: bool) -> i32 { if (c) { return 1i; } else { return 2i; } }
fn ret_sw(x: i32) -> i32 { switch (x) { case 1i, 2i: { return 1i; } default: { return 0i; } } }
fn ret_loop() -> i32 { loop { for (var i = 0; i < 2; i++) { break; } return 1i; } }
@fragment fn fs() -> @location(0) vec4<f32> { if (true) { discard; } return vec4<f32>(0.0); }
@compute @workgroup_size(1)
fn main() {
    var i = 0u;
    loop {
        let step = 1u;
        i += step;
        continuing {
            for (var j = 0; j < 2; j++) { continue; }
            break if step == 1u;
        }
    }
    switch (0) { case 0u, 1u: {} default: {} }
    switch (1i) { case 1i, default: {} }
    let _k = ret_if(true) + ret_sw(1i) + ret_loop() + i32(s.tail[0u] + i + rta_len(&s.tail) + rta_struct(&s) + rows[0u][0u]);
}
"#;
    parse_and_validate(ok).expect("valid layout attrs, loop continuing, switch, and returns must pass");
}

fn nested_add_expr(depth: usize) -> Expr {
    let mut expr = Expr::Lit(Literal::Int(1, Some('i')));
    for _ in 0..depth {
        expr = Expr::Binary {
            op: BinOp::Add,
            left: Box::new(expr),
            right: Box::new(Expr::Lit(Literal::Int(1, Some('i')))),
        };
    }
    expr
}

fn empty_fn(name: &str, body: Vec<Stmt>) -> FnDecl {
    FnDecl {
        attrs: Vec::new(),
        name: name.to_owned(),
        params: Vec::new(),
        return_attrs: Vec::new(),
        return_ty: None,
        body,
        span: Span::default(),
    }
}

#[test]
fn direct_validate_module_rejects_excessive_ast_depth() {
    let deep_expr_mod = Module {
        functions: vec![empty_fn("f", vec![Stmt::Expr(nested_add_expr(300))])],
        ..Module::default()
    };
    let err = validate_module(deep_expr_mod, WgslCapabilities::empty())
        .expect_err("300-deep Expr::Binary in fn body must fail validation");
    assert!(err.message.contains("depth"), "unexpected error: {err}");

    let deep_const_mod = Module {
        consts: vec![ConstDecl {
            name: "DEEP".to_owned(),
            ty: None,
            init: nested_add_expr(300),
            span: Span::default(),
        }],
        ..Module::default()
    };
    let err = validate_module(deep_const_mod, WgslCapabilities::empty())
        .expect_err("300-deep Expr::Binary in const must fail validation");
    assert!(err.message.contains("depth"), "unexpected error: {err}");

    let mut stmt = Stmt::Block(Vec::new());
    for _ in 0..300 {
        stmt = Stmt::Block(vec![stmt]);
    }
    let deep_stmt_mod = Module {
        functions: vec![empty_fn("f", vec![stmt])],
        ..Module::default()
    };
    let err = validate_module(deep_stmt_mod, WgslCapabilities::empty())
        .expect_err("300-deep Stmt::Block must fail validation");
    assert!(err.message.contains("depth"), "unexpected error: {err}");

    let ok_mod = Module {
        consts: vec![ConstDecl {
            name: "OK".to_owned(),
            ty: None,
            init: nested_add_expr(64),
            span: Span::default(),
        }],
        functions: vec![empty_fn("f", vec![Stmt::Expr(nested_add_expr(64))])],
        ..Module::default()
    };
    validate_module(ok_mod, WgslCapabilities::empty())
        .expect("64-deep synthetic AST within MAX_CHECK_DEPTH must pass");
}

#[test]
fn disjoint_entry_points_may_share_group_and_binding() {
    let compute = r#"
@group(0) @binding(0) var<uniform> a: vec4<f32>;
@group(0) @binding(0) var<storage, read> b: array<u32>;
@group(0) @binding(0) var<uniform> unused_c: vec4<f32>;
@group(0) @binding(1) var<uniform> shared_u: vec4<f32>;
fn read_b() -> u32 { return b[0u]; }
fn dead_helper() -> f32 { return unused_c.x; }
@compute @workgroup_size(1) fn ep_a() { _ = a.x + shared_u.x; }
@compute @workgroup_size(1) fn ep_b() { _ = read_b(); _ = shared_u.y; }
"#;
    parse_and_validate(compute)
        .expect("disjoint compute entry points and unused globals may reuse @group/@binding");

    let render = r#"
@group(1) @binding(2) var<uniform> vs_u: vec4<f32>;
@group(1) @binding(2) var<uniform> fs_u: vec4<f32>;
@vertex fn vs() -> @builtin(position) vec4<f32> { return vs_u; }
@fragment fn fs() -> @location(0) vec4<f32> { return fs_u; }
"#;
    parse_and_validate(render)
        .expect("disjoint vertex and fragment entry points may reuse @group/@binding");

    let compute_spv = compile_to_spv(compute, &SpvOptions::default())
        .expect("disjoint compute entry points must compile to SPIR-V");
    assert_eq!(compute_spv.first().copied(), Some(SPIRV_MAGIC));
    verify_spirv_with_spirv_val("disjoint_entry_points_compute", &compute_spv);

    let render_spv = compile_to_spv(render, &SpvOptions::default())
        .expect("disjoint vertex and fragment entry points must compile to SPIR-V");
    assert_eq!(render_spv.first().copied(), Some(SPIRV_MAGIC));
    verify_spirv_with_spirv_val("disjoint_entry_points_render", &render_spv);

    // Covers uniform and texture disjoint entry points; HLSL sampler-alias heap ordinals
    // (hlsl/bindings.rs:435-475) follow #8521.
    let fragment = r#"
@group(0) @binding(0) var<uniform> u_a: vec4<f32>;
@group(0) @binding(1) var tex_a: texture_2d<f32>;
@group(0) @binding(0) var<uniform> u_b: vec4<f32>;
@group(0) @binding(1) var tex_b: texture_2d<f32>;
@fragment
fn fs_a(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return u_a + textureLoad(tex_a, vec2<i32>(pos.xy), 0);
}
@fragment
fn fs_b(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return u_b + textureLoad(tex_b, vec2<i32>(pos.xy), 0);
}
"#;
    let fs_spv = compile_to_spv(fragment, &SpvOptions::default())
        .expect("disjoint fragment entry points must compile to SPIR-V");
    assert_eq!(fs_spv.first().copied(), Some(SPIRV_MAGIC));
    let (mut entries, mut binding0, mut binding1) = (0usize, 0usize, 0usize);
    let mut i = 5;
    while i < fs_spv.len() {
        let wc = (fs_spv[i] >> 16) as usize;
        let op = (fs_spv[i] & 0xffff) as u16;
        assert!(wc >= 1 && i + wc <= fs_spv.len(), "malformed SPIR-V word count at {i}");
        if op == OP_ENTRY_POINT {
            entries += 1;
        } else if op == OP_DECORATE && wc == 4 && fs_spv[i + 2] == DEC_BINDING {
            match fs_spv[i + 3] {
                0 => binding0 += 1,
                1 => binding1 += 1,
                _ => {}
            }
        }
        i += wc;
    }
    assert_eq!((entries, binding0, binding1), (2, 2, 2));
    verify_spirv_with_spirv_val("disjoint_entry_points_fs", &fs_spv);

    let mut opts_a = HlslOptions { entry_point: Some("fs_a".to_owned()), ..Default::default() };
    opts_a.resource_map.insert((0, 0), (0, 0));
    opts_a.resource_map.insert((0, 1), (0, 0));
    let hlsl_a = compile_to_hlsl(fragment, &opts_a).expect("compile fs_a to HLSL");
    assert_eq!(hlsl_a.entry_points, vec![("fs_a".to_owned(), WgslStage::Fragment, "ps_5_1")]);
    assert!(
        hlsl_a.source.contains("cbuffer _U_u_a : register(b0, space0)"),
        "HLSL:\n{}",
        hlsl_a.source
    );
    assert!(
        hlsl_a.source.contains("Texture2D<float4> tex_a : register(t0, space0);"),
        "HLSL:\n{}",
        hlsl_a.source
    );
    for omitted in ["cbuffer _U_u_b", "tex_b", "fs_b"] {
        assert!(!hlsl_a.source.contains(omitted), "unexpected `{omitted}` in:\n{}", hlsl_a.source);
    }
    verify_hlsl_with_fxc("disjoint_entry_points_fs_a", &hlsl_a.source, &hlsl_a.entry_points);

    let opts_b = HlslOptions { entry_point: Some("fs_b".to_owned()), ..opts_a };
    let hlsl_b = compile_to_hlsl(fragment, &opts_b).expect("compile fs_b to HLSL");
    assert_eq!(hlsl_b.entry_points, vec![("fs_b".to_owned(), WgslStage::Fragment, "ps_5_1")]);
    assert!(
        hlsl_b.source.contains("cbuffer _U_u_b : register(b0, space0)"),
        "HLSL:\n{}",
        hlsl_b.source
    );
    assert!(
        hlsl_b.source.contains("Texture2D<float4> tex_b : register(t0, space0);"),
        "HLSL:\n{}",
        hlsl_b.source
    );
    for omitted in ["cbuffer _U_u_a", "tex_a", "fs_a"] {
        assert!(!hlsl_b.source.contains(omitted), "unexpected `{omitted}` in:\n{}", hlsl_b.source);
    }
    verify_hlsl_with_fxc("disjoint_entry_points_fs_b", &hlsl_b.source, &hlsl_b.entry_points);
}

#[test]
fn single_entry_point_reaching_duplicate_group_binding_is_rejected() {
    let direct = r#"
@group(0) @binding(0) var<uniform> first: vec4<f32>;
@group(0) @binding(0) var<uniform> second: vec4<f32>;
@compute @workgroup_size(1) fn ep_direct() { _ = first.x + second.x; }
"#;
    let err = parse_and_validate(direct).expect_err("direct duplicate binding must fail");
    assert_eq!(
        err.message,
        "duplicate @group(0) @binding(0) on 'second' (also used by 'first' in entry point 'ep_direct')"
    );
    assert!(err.span.is_some(), "collision error must retain source span: {err}");

    let transitive = r#"
@group(2) @binding(3) var<uniform> first: vec4<f32>;
@group(2) @binding(3) var<storage, read_write> second: array<u32>;
fn leaf() { second[0u] += 1u; }
fn mid() { leaf(); }
@compute @workgroup_size(1) fn ep_trans() { _ = first.x; mid(); }
"#;
    let err = parse_and_validate(transitive).expect_err("transitive duplicate binding must fail");
    assert_eq!(
        err.message,
        "duplicate @group(2) @binding(3) on 'second' (also used by 'first' in entry point 'ep_trans')"
    );

    let place_ops = r#"
@group(0) @binding(1) var<storage, read_write> p_buf: u32;
@group(0) @binding(1) var<storage, read_write> q_buf: u32;
fn take_ptr(p: ptr<storage, u32, read_write>) { *p = 1u; }
@compute @workgroup_size(1) fn ep_ptr() { take_ptr(&p_buf); q_buf++; }
"#;
    let err = parse_and_validate(place_ops).expect_err("addr-of and incr duplicate binding must fail");
    assert_eq!(
        err.message,
        "duplicate @group(0) @binding(1) on 'q_buf' (also used by 'p_buf' in entry point 'ep_ptr')"
    );
}

#[test]
fn shadowed_param_or_local_does_not_trigger_false_binding_conflict() {
    let shadowed = r#"
@group(0) @binding(0) var<uniform> first: vec4<f32>;
@group(0) @binding(0) var<uniform> second: vec4<f32>;
fn helper_param(first: f32) -> f32 { return first; }
fn helper_local() -> f32 { let first = 2.0; return first; }
fn uses_first() -> f32 { return first.x; }
@compute @workgroup_size(1)
fn ep_param(@builtin(local_invocation_index) first: u32) {
    _ = f32(first) + second.x;
}
@compute @workgroup_size(1)
fn ep_local() {
    _ = helper_param(1.0) + helper_local() + second.y;
    {
        let first = 3.0;
        _ = first;
    }
}
@compute @workgroup_size(1)
fn ep_fn_shadow(@builtin(local_invocation_index) uses_first: u32) {
    _ = f32(uses_first) + second.x;
}
"#;
    parse_and_validate(shadowed)
        .expect("shadowed parameter or local must not count as referencing the outer global");

    let init_ref = r#"
@group(0) @binding(0) var<uniform> first: vec4<f32>;
@group(0) @binding(0) var<uniform> second: vec4<f32>;
@compute @workgroup_size(1) fn ep_init_ref() {
    let first = first.x;
    _ = first + second.x;
}
"#;
    let err = parse_and_validate(init_ref)
        .expect_err("reading outer global in shadowing initializer must still conflict");
    assert_eq!(
        err.message,
        "duplicate @group(0) @binding(0) on 'second' (also used by 'first' in entry point 'ep_init_ref')"
    );

    let call_local_shadow = r#"
@group(0) @binding(0) var<uniform> first: vec4<f32>;
@group(0) @binding(0) var<uniform> second: vec4<f32>;
fn helper() -> f32 { return first.x; }
@compute @workgroup_size(1) fn ep_call_local() {
    _ = second.x;
    let helper = 1u;
    _ = helper();
}
"#;
    let err = parse_and_validate(call_local_shadow)
        .expect_err("calling a local shadowing a module function must be rejected");
    assert_eq!(err.message, "cannot call shadowed local 'helper' as a function");
    assert!(err.span.is_some(), "shadowed-call error must retain source span: {err}");

    let call_param_shadow = r#"
@group(0) @binding(0) var<uniform> first: vec4<f32>;
@group(0) @binding(0) var<uniform> second: vec4<f32>;
fn helper() -> f32 { return first.x; }
@compute @workgroup_size(1) fn ep_call_param(@builtin(local_invocation_index) helper: u32) {
    _ = second.x;
    _ = helper();
}
"#;
    let err = parse_and_validate(call_param_shadow)
        .expect_err("calling a parameter shadowing a module function must be rejected");
    assert_eq!(err.message, "cannot call shadowed local 'helper' as a function");

    let call_in_init = r#"
@group(0) @binding(0) var<uniform> first: vec4<f32>;
@group(0) @binding(0) var<uniform> second: vec4<f32>;
fn helper() -> f32 { return first.x; }
@compute @workgroup_size(1) fn ep_call_init() {
    let helper = helper();
    _ = helper + second.x;
}
"#;
    let err = parse_and_validate(call_in_init)
        .expect_err("calling outer function in its shadowing initializer must still conflict");
    assert_eq!(
        err.message,
        "duplicate @group(0) @binding(0) on 'second' (also used by 'first' in entry point 'ep_call_init')"
    );
}

#[test]
fn duplicate_global_names_and_duplicate_binding_attrs_are_rejected() {
    let bad_cases = [
        ("dup global", "var<private> g: u32; var<private> g: u32;", "duplicate global"),
        ("global vs scalar const", "const g = 1u; var<private> g: u32;", "duplicate global"),
        ("global vs composite const", "const g = vec2<u32>(1u, 2u); var<private> g: u32;", "duplicate global"),
        ("global vs override", "override g: u32 = 1u; var<private> g: u32;", "duplicate global"),
        ("global vs struct", "struct g { x: u32, } var<private> g: u32;", "duplicate global"),
        ("global vs alias", "alias g = u32; var<private> g: u32;", "duplicate global"),
        ("global vs fn", "var<private> g: u32; fn g() {}", "duplicate function"),
        ("dup @group", "@group(0) @group(0) @binding(0) var<uniform> u: u32;", "duplicate @group"),
        ("dup @binding", "@group(0) @binding(0) @binding(1) var<uniform> u: u32;", "duplicate @binding"),
    ];
    for (label, src, expected) in bad_cases {
        let Err(err) = parse_and_validate(src) else {
            panic!("{label}: expected validation error for:\n{src}");
        };
        assert!(err.message.contains(expected), "{label}: unexpected error: {err}");
    }
}

#[test]
fn atan_sinh_cross_and_derivatives_enforce_types_and_fragment_stage() {
    let all = WgslCapabilities::all();
    let derivs = [
        "dpdx", "dpdy", "fwidth", "dpdxFine", "dpdyFine", "fwidthFine",
        "dpdxCoarse", "dpdyCoarse", "fwidthCoarse",
    ];
    let ok = r#"
enable f16;
const V = vec3(1, 0, 0);
const CV: vec3<f32> = cross(V, V);
fn frag_helper(d: f32) -> f32 {
    return max(fwidth(d), dpdxFine(d));
}
fn uncalled_helper(d: f32) -> f32 {
    return dpdyCoarse(d);
}
@vertex
fn vs() -> @builtin(position) vec4<f32> {
    let a: f32 = atan(1) + sinh(0);
    let c: vec3<f32> = cross(vec3(1, 0, 0), vec3(0, 1, 0));
    return vec4<f32>(a + c.x, c.y, c.z, 1.0);
}
@fragment
fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> {
    let a = atan(1) + atan(1.0) + atan(1.0f) + sinh(0) + sinh(0.5);
    let av = atan(vec2(1, 2)) + sinh(vec2f(0.0, 1.0));
    let ah: f16 = atan(1.0h) + sinh(0.5h);
    let c0: vec3<f32> = cross(vec3(1, 0, 0), vec3(0, 1, 0));
    let c1: vec3<f16> = cross(vec3h(1.0h, 0.0h, 0.0h), vec3(0, 1, 0));
    let c2: vec3<f16> = cross(vec3(1.0, 0.0, 0.0), vec3h(0.0h, 1.0h, 0.0h));
    const LV = vec3(0, 1, 0);
    let c3: vec3<f32> = cross(V, LV) + CV;
    let c4: vec3<f16> = cross(V, vec3h(0.0h, 1.0h, 0.0h));
    let an = atan(~1) + sinh(~1) + dpdx(~1) + atan(V).x + dpdx(V).y;
    let d0 = dpdx(1) + dpdy(1.0) + fwidth(uv.x) + frag_helper(uv.y);
    let d1 = dpdx(vec2(1, 2)) + dpdyFine(uv) + fwidthCoarse(uv);
    let d2 = dpdxCoarse(vec3f(0.0)) + fwidthFine(vec4f(0.0)).xyz;
    return vec4<f32>(a + av.x + f32(ah) + c0.z + f32(c1.z + c2.z), d0 + d1.x + c3.x + f32(c4.z) + an, d1.y + d2.x, 1.0);
}
@compute @workgroup_size(1)
fn cs() {
    let _x: vec3<f32> = cross(vec3(1, 0, 0), vec3(0, 1, 0));
    let _y: f32 = atan(1) + sinh(0);
}
"#;
    parse_and_validate_with_caps(ok, all)
        .expect("valid atan/sinh/cross, abstract args, and fragment-only/uncalled derivative helpers must pass");
    parse_and_validate_with_caps(
        "fn atan(x: f32) -> f32 { return x + 1.0; } fn dpdx(x: f32) -> f32 { return x; } @compute @workgroup_size(1) fn cs() { _ = atan(1.0) + dpdx(1.0); }",
        all,
    )
    .expect("user-defined helpers may shadow atan/dpdx");

    for name in derivs {
        let vs_src = format!(
            "@vertex fn vs() -> @builtin(position) vec4<f32> {{ _ = {name}(1.0); return vec4<f32>(0.0); }}"
        );
        let Err(err) = parse_and_validate_with_caps(&vs_src, all) else {
            panic!("{name} in @vertex must fail");
        };
        assert!(err.message.contains("only valid in fragment shaders"), "{name} in @vertex: {err}");
        let cs_src = format!("@compute @workgroup_size(1) fn cs() {{ _ = {name}(1.0); }}");
        assert_invalid(&format!("{name} in @compute"), &cs_src);

        let f16_src = format!(
            "enable f16; @fragment fn fs() -> @location(0) vec4<f32> {{ _ = {name}(1.0h); return vec4<f32>(0.0); }}"
        );
        let Err(err) = parse_and_validate_with_caps(&f16_src, all) else {
            panic!("{name}(1.0h) must be rejected");
        };
        assert!(err.message.contains("f32"), "{name}(1.0h): {err}");
    }

    for (label, src) in [
        (
            "transitive vertex 0-global",
            "fn leaf(x: f32) -> f32 { return dpdx(x); } fn mid(x: f32) -> f32 { return leaf(x); } @vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(mid(1.0)); }",
        ),
        (
            "transitive compute 0-global",
            "fn leaf(x: f32) -> f32 { return fwidthCoarse(x); } @compute @workgroup_size(1) fn cs() { _ = leaf(1.0); }",
        ),
        (
            "shared helper reached by vertex and fragment",
            "fn h(x: f32) -> f32 { return fwidth(x); } @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(h(1.0)); } @vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(h(1.0)); }",
        ),
    ] {
        let err = parse_and_validate_with_caps(src, all).expect_err(label);
        assert!(err.message.contains("only valid in fragment shaders"), "{label}: {err}");
    }

    let bad_stmts = [
        ("atan i32", "_ = atan(1i);"),
        ("atan u32", "_ = atan(1u);"),
        ("atan bool", "_ = atan(true);"),
        ("atan vec2i", "_ = atan(vec2i(1, 2));"),
        ("atan mat", "_ = atan(mat2x2f());"),
        ("atan struct", "_ = atan(S(1.0));"),
        ("atan array", "_ = atan(array<f32, 2>(1.0, 2.0));"),
        ("atan 0 args", "_ = atan();"),
        ("atan 2 args", "_ = atan(1.0, 2.0);"),
        ("atan as i32", "let _x: i32 = atan(1);"),
        ("atan const i32", "const CI = 1i; _ = atan(CI);"),
        ("sinh i32", "_ = sinh(1i);"),
        ("sinh u32", "_ = sinh(1u);"),
        ("sinh vec2 bool", "_ = sinh(vec2<bool>(true, false));"),
        ("sinh 0 args", "_ = sinh();"),
        ("cross vec2", "_ = cross(vec2f(1.0), vec2f(1.0));"),
        ("cross vec4", "_ = cross(vec4f(1.0), vec4f(1.0));"),
        ("cross scalar", "_ = cross(1.0, 2.0);"),
        ("cross vec3i", "_ = cross(vec3i(1), vec3i(2));"),
        ("cross vec3u", "_ = cross(vec3u(1u), vec3u(2u));"),
        ("cross vec3 bool", "_ = cross(vec3<bool>(true), vec3<bool>(false));"),
        ("cross mixed f32 f16", "_ = cross(vec3f(1.0), vec3h(1.0h));"),
        ("cross mixed f16 f32", "_ = cross(vec3h(1.0h), vec3f(1.0));"),
        ("cross mixed i32 abs", "_ = cross(vec3i(1), vec3(0, 1, 0));"),
        ("cross const vec3i", "const VI = vec3i(1, 0, 0); _ = cross(VI, VI);"),
        ("cross typed const i32", "const VI: vec3<i32> = vec3(1, 0, 0); _ = cross(VI, VI);"),
        ("cross typed const f32 vs f16", "const VF: vec3<f32> = vec3(1, 0, 0); _ = cross(VF, vec3h(0.0h, 1.0h, 0.0h));"),
        ("cross shadowed abs vec const", "const V = vec3(1, 0, 0); { let V = vec3i(1, 0, 0); _ = cross(V, V); }"),
        ("cross let-concretized abs vec const", "const V = vec3(1, 0, 0); let l = V; _ = cross(l, l);"),
        ("cross shape mismatch", "_ = cross(vec3f(1.0), vec2f(1.0));"),
        ("cross 1 arg", "_ = cross(vec3f(1.0));"),
        ("cross 3 args", "_ = cross(vec3f(1.0), vec3f(1.0), vec3f(1.0));"),
        ("dpdx f16 local", "let h: f16 = 1.0h; _ = dpdx(h);"),
        ("dpdx f16 vec", "_ = dpdx(vec2h(1.0h, 2.0h));"),
        ("dpdx i32", "_ = dpdx(1i);"),
        ("dpdx u32", "_ = dpdx(1u);"),
        ("dpdx bool", "_ = dpdx(true);"),
        ("dpdx vec2i", "_ = dpdx(vec2i(1, 2));"),
        ("dpdx mat", "_ = dpdx(mat2x2f());"),
        ("dpdx struct", "_ = dpdx(S(1.0));"),
        ("dpdx array", "_ = dpdx(array<f32, 2>(1.0, 2.0));"),
        ("dpdx 0 args", "_ = dpdx();"),
        ("dpdx 2 args", "_ = dpdx(1.0, 2.0);"),
    ];
    for (label, stmt) in bad_stmts {
        let src = format!(
            "enable f16; struct S {{ x: f32 }} @fragment fn fs() -> @location(0) vec4<f32> {{ {stmt} return vec4<f32>(0.0); }}"
        );
        assert!(parse_and_validate_with_caps(&src, all).is_err(), "{label}: must fail");
    }
}
#[test]
fn atomic_signedness_validation_and_f16_length_distance_return_types() {
    let ok_src = r#"
enable f16;
struct S { si: atomic<i32>, su: atomic<u32> }
@group(0) @binding(0) var<storage, read_write> rw: S;
@group(0) @binding(1) var<storage, read> ro_i: atomic<i32>;
@group(0) @binding(2) var<storage, read> ro_u: atomic<u32>;
var<workgroup> wg_i: atomic<i32>;
var<workgroup> wg_u: atomic<u32>;

@compute @workgroup_size(1)
fn cs_main() {
    let li: i32 = atomicLoad(&rw.si) + atomicLoad(&ro_i) + atomicLoad(&wg_i);
    let lu: u32 = atomicLoad(&rw.su) + atomicLoad(&ro_u) + atomicLoad(&wg_u);
    atomicStore(&rw.si, -2147483648);
    atomicStore(&wg_i, 2147483647);
    atomicStore(&rw.su, 0);
    atomicStore(&wg_u, 4294967295);
    let ri: i32 = atomicAdd(&rw.si, 1i) + atomicSub(&rw.si, 1i) + atomicMin(&rw.si, -5)
        + atomicMax(&rw.si, 5) + atomicAnd(&rw.si, 3i) + atomicOr(&rw.si, 1i)
        + atomicXor(&rw.si, 2i) + atomicExchange(&wg_i, li);
    let ru: u32 = atomicAdd(&rw.su, 1u) + atomicSub(&rw.su, 1u) + atomicMin(&rw.su, 5)
        + atomicMax(&rw.su, 9) + atomicAnd(&rw.su, 3u) + atomicOr(&rw.su, 1u)
        + atomicXor(&rw.su, 2u) + atomicExchange(&wg_u, lu);
    _ = ri;
    _ = ru;

    let one_f: f32 = 1.0;
    let lh: f16 = length(vec2h(1.0h, 2.0h)) + 1.0h;
    let dh: f16 = distance(vec2h(1.0h, 0.0h), vec2h(0.0h, 1.0h)) + lh;
    let dha: f16 = distance(vec2h(1.0h, 0.0h), vec2(0.0, 1.0)) + dh;
    let lf: f32 = one_f + length(vec2f(1.0, 2.0));
    let df: f32 = one_f + distance(vec2(0, 0), vec2(3, 4));
    let qf: f32 = quantizeToF16(1) + quantizeToF16(1.5) + quantizeToF16(vec2(1, 2)).x;
    let sf: f32 = saturate(1) + saturate(one_f);
    let sh: f16 = saturate(1.0h);
    _ = f32(dha + sh) + lf + df + qf + sf;
}
"#;
    parse_and_validate_with_caps(ok_src, WgslCapabilities::all())
        .expect("valid signed/unsigned atomics and f16 length/distance must validate");

    let bad_stmts = [
        ("load i32 into u32", "let _x: u32 = atomicLoad(&rw.si);"),
        ("load u32 into i32", "let _x: i32 = atomicLoad(&rw.su);"),
        ("add i32 into u32", "let _x: u32 = atomicAdd(&rw.si, 1i);"),
        ("add u32 into i32", "let _x: i32 = atomicAdd(&rw.su, 1u);"),
        ("min i32 into u32", "let _x: u32 = atomicMin(&rw.si, 0i);"),
        ("max u32 into i32", "let _x: i32 = atomicMax(&rw.su, 0u);"),
        ("store i32 val to u32", "atomicStore(&rw.su, 1i);"),
        ("store u32 val to i32", "atomicStore(&rw.si, 1u);"),
        ("add mismatch", "_ = atomicAdd(&rw.si, 1u);"),
        ("store u32 neg abs", "atomicStore(&rw.su, -1);"),
        ("store u32 hi abs", "atomicStore(&rw.su, 4294967296);"),
        ("store i32 hi abs", "atomicStore(&rw.si, 2147483648);"),
        ("store i32 lo abs", "atomicStore(&rw.si, -2147483649);"),
        ("add u32 neg abs", "_ = atomicAdd(&rw.su, -1);"),
        ("store ro storage", "atomicStore(&ro_u, 1u);"),
        ("add ro storage", "_ = atomicAdd(&ro_u, 1u);"),
        ("load non-atomic", "_ = atomicLoad(&rw.plain);"),
        ("load non-ptr", "_ = atomicLoad(rw.su);"),
        ("load 0 args", "_ = atomicLoad();"),
        ("load 2 args", "_ = atomicLoad(&rw.su, 1u);"),
        ("store 1 arg", "atomicStore(&rw.su);"),
        ("store into u32", "let _x: u32 = atomicStore(&rw.su, 1u);"),
        ("add 1 arg", "_ = atomicAdd(&rw.su);"),
        ("add 3 args", "_ = atomicAdd(&rw.su, 1u, 2u);"),
        ("store private atomic", "atomicStore(&priv_u, 1u);"),
        ("length f16 + f32", "let one: f32 = 1.0; _ = one + length(vec2h(1.0h, 2.0h));"),
        ("distance f16 + f32", "let one: f32 = 1.0; _ = one + distance(vec2h(1.0h, 0.0h), vec2h(0.0h, 1.0h));"),
        ("quantizeToF16 i32", "_ = quantizeToF16(1i);"),
        ("quantizeToF16 u32", "_ = quantizeToF16(1u);"),
        ("quantizeToF16 vec2i", "_ = quantizeToF16(vec2i(1, 2));"),
        ("quantizeToF16 vec2u", "_ = quantizeToF16(vec2u(1u, 2u));"),
        ("quantizeToF16 f16", "_ = quantizeToF16(1.0h);"),
        ("quantizeToF16 0 args", "_ = quantizeToF16();"),
        ("quantizeToF16 as i32", "let _x: i32 = quantizeToF16(1);"),
        ("saturate i32", "_ = saturate(1i);"),
    ];
    for (label, stmt) in bad_stmts {
        let src = format!(
            "enable f16; struct S {{ si: atomic<i32>, su: atomic<u32>, plain: u32 }} \
             @group(0) @binding(0) var<storage, read_write> rw: S; \
             @group(0) @binding(1) var<storage, read> ro_u: atomic<u32>; \
             var<private> priv_u: atomic<u32>; \
             @compute @workgroup_size(1) fn cs_main() {{ {stmt} }}"
        );
        assert!(
            parse_and_validate_with_caps(&src, WgslCapabilities::all()).is_err(),
            "{label}: must fail validation"
        );
    }
}

#[test]
fn const_scalar_casts_hints_and_float_overflow_are_checked() {
    let ok = "enable f16; const U_RAW: u32 = 42u; const I_RAW: i32 = -7i;
const F_U = f32(42u); const F_I = f32(-7i); const F_B = f32(true); const F_AI: f32 = 12;
const H_U = f16(65504u); const H_AI: f16 = -65504; const H_OK = f16(65504) * f16(1);
const H_EQ = f16(65504) == f16(65504); const H_REF: f16 = 65504.0; const H_F = f32(H_REF) * 2.0;
const U_NI = u32(-1i); const I_HU = i32(2147483648u); const U_F = u32(7.9); const U_F32 = u32(7.9f);
const I_F = i32(-7.9); const U_B = u32(true); const I_B = i32(true); const ABS_BIG = 1e39;
const I_MIN: i32 = -2147483648; const U_MAX: u32 = 4294967295; alias ArrCast = array<f32, u32(3.9)>;
override N = 1u + 2u; override N2 = N + 1u; override O_I = -2147483648; override O_F = 1.5;
fn shadow_ok() { const H = f16(65504); { const H: f32 = 65504.0; const _OK = H * 2.0; } }
@compute @workgroup_size(1) fn main() {}";
    let m = parse_and_validate(ok).expect("valid const scalar casts and hints must pass");
    assert_eq!((m.const_f32("U_RAW"), m.const_f32("I_RAW")), (Some(42.0), Some(-7.0)));
    assert_eq!((m.override_default("N"), m.override_default("N2")), (Some(ConstValue::U32(3)), Some(ConstValue::U32(4))));
    assert_eq!((m.override_default("O_I"), m.override_default("O_F")), (Some(ConstValue::I32(i32::MIN)), Some(ConstValue::F32(1.5))));
    for (name, want) in [
        ("F_U", ConstValue::F32(42.0)), ("F_I", ConstValue::F32(-7.0)), ("F_B", ConstValue::F32(1.0)), ("F_AI", ConstValue::F32(12.0)),
        ("H_U", ConstValue::F32(65504.0)), ("H_AI", ConstValue::F32(-65504.0)), ("H_OK", ConstValue::F32(65504.0)),
        ("H_EQ", ConstValue::Bool(true)), ("H_F", ConstValue::F32(131008.0)), ("ABS_BIG", ConstValue::AbstractFloat(1e39)),
        ("U_NI", ConstValue::U32(u32::MAX)), ("I_HU", ConstValue::I32(i32::MIN)), ("U_F", ConstValue::U32(7)), ("U_F32", ConstValue::U32(7)),
        ("I_F", ConstValue::I32(-7)), ("U_B", ConstValue::U32(1)), ("I_B", ConstValue::I32(1)),
        ("I_MIN", ConstValue::I32(i32::MIN)), ("U_MAX", ConstValue::U32(u32::MAX)),
    ] { assert_eq!(m.const_value(name), Some(want), "{name}"); }
    for decl in [
        "const C = u32(-1);", "const C = u32(4294967296);", "const C = i32(2147483648);", "const C = i32(-2147483649);",
        "const C = f32(1e39);", "enable f16; const C = f16(65505.0);", "enable f16; const C = f16(100000u);",
        "const C: u32 = -1;", "const C: u32 = 4294967296;", "const C: i32 = 2147483648;", "const C: i32 = -2147483649;",
        "const C: f32 = 1e39;", "enable f16; const C: f16 = 70000.0;", "enable f16; const C: f16 = 70000;",
        "const C: f32 = 1u;", "const C: u32 = 1i;", "override O: f32 = 1u + 2u;", "alias A = array<f32, u32(-1)>;",
        "const C = 1.0 / 0.0;", "const C = 0.0 / 0.0;", "const C = 1.0 % 0.0;", "const C = 1e200 * 1e200;",
        "fn g() { const L = 1e20f * 1e20f; }", "enable f16; const C = f16(65504) * f16(2);",
        "enable f16; const C = 65504.0h + 1.0h;", "enable f16; const H: f16 = 65504.0; const C = H * 2.0;",
        "enable f16; const H = 65504.0h; override O = H * 2.0;", "enable f16; override H = f16(65504); override O = H * f16(2);",
        "enable f16; const H: f16 = 65504.0; var<private> p = H * 2.0;", "enable f16; fn g() { const L = f16(65504) * f16(2); }",
        "enable f16; fn g() { const H = f16(65504); const C = H * 2.0; }", "enable f16; const H: f16 = 65504.0; fn g() { const C = H * 2.0; }",
        "override N = 2147483648;", "override N = -2147483649;", "override F = 1e39;",
    ] { assert_invalid(decl, &format!("{decl}\n@compute @workgroup_size(1) fn main() {{}}")); }
    let ovf = parse_and_validate("const C = 1e20f * 1e20f; @compute @workgroup_size(1) fn f() {}").expect_err("f32 overflow");
    assert!(ovf.message.contains("floating-point const arithmetic overflow or NaN"), "{ovf}");
    let cast = |name: &str, callee: &str, lit: Literal| ConstDecl {
        name: name.to_owned(), ty: None, span: Span::default(),
        init: Expr::Call { callee: callee.to_owned(), template_args: Vec::new(), args: vec![Expr::Lit(lit)] },
    };
    let nan_m = validate_module(Module {
        consts: vec![cast("BA", "bool", Literal::Float(f64::NAN, None)), cast("BF", "bool", Literal::Float(f64::NAN, Some('f')))],
        ..Module::default()
    }, WgslCapabilities::empty()).expect("bool(NaN) const cast must fold to false");
    assert_eq!((nan_m.const_bool("BA"), nan_m.const_bool("BF")), (Some(false), Some(false)));
    for (callee, lit) in [
        ("u32", Literal::Float(f64::NAN, None)), ("u32", Literal::Float(f64::INFINITY, Some('f'))),
        ("i32", Literal::Float(f64::NEG_INFINITY, None)), ("f32", Literal::Float(f64::NAN, None)),
    ] { assert!(validate_module(Module { consts: vec![cast("X", callee, lit)], ..Module::default() }, WgslCapabilities::empty()).is_err(), "{callee}"); }
}

#[test]
fn template_arity_element_types_array_overflow_and_storage_formats_are_validated() {
    for fmt in [
        "rgba32float", "rgba16float", "r32float", "rgba8unorm", "rgba8snorm", "rgba32sint", "rgba16sint",
        "rgba8sint", "r32sint", "rgba32uint", "rgba16uint", "rgba8uint", "r32uint", "rg32float", "rg16float",
        "rg11b10ufloat", "r16float", "rgba16unorm", "rgb10a2unorm", "rg16unorm", "rg8unorm", "r16unorm",
        "r8unorm", "rgba16snorm", "rg16snorm", "rg8snorm", "r16snorm", "r8snorm", "rg32sint", "rg16sint",
        "rg8sint", "r16sint", "r8sint", "rgb10a2uint", "rg32uint", "rg16uint", "rg8uint", "r16uint", "r8uint", "bgra8unorm",
    ] {
        let src = format!("@group(0) @binding(0) var t: texture_storage_2d<{fmt}, write>; @compute @workgroup_size(1) fn f() {{}}");
        parse_and_validate(&src).unwrap_or_else(|e| panic!("{fmt}: {e}"));
    }
    parse_and_validate(
        "var<workgroup> ai: atomic<i32>; var<workgroup> au: atomic<u32>;
@group(0) @binding(0) var t0: texture_2d<f32>; @group(0) @binding(1) var t1: texture_multisampled_2d<u32>;
@group(0) @binding(2) var t2: texture_3d<i32>; @group(0) @binding(3) var t3: texture_2d_array<f32>;
@group(0) @binding(4) var t4: texture_cube<u32>; @group(0) @binding(5) var t5: texture_cube_array<i32>;
@group(0) @binding(6) var s0: texture_storage_2d_array<rgba8unorm, read>;
@group(0) @binding(7) var s1: texture_storage_3d<bgra8unorm, read_write>;
@compute @workgroup_size(1) fn main() {}",
    ).expect("valid atomic, sampled, and storage textures must pass");
    for decl in [
        "alias T = vec2<f32, f32>;", "alias T = vec3<>;", "alias T = mat2x2<f32, f32>;",
        "fn g() { let _v = vec2<f32, f32>(1.0); }", "fn g() { let _m = mat2x2<f32, f32>(1.0, 0.0, 0.0, 1.0); }",
        "fn g() { let _v = vec2<1>(1.0); }", "fn g() { let _m = mat2x2<1>(1.0, 0.0, 0.0, 1.0); }",
        "var<workgroup> a: atomic<f32>;", "var<workgroup> a: atomic<bool>;",
        "enable f16; var<workgroup> a: atomic<f16>;", "var<workgroup> a: atomic<u32, i32>;",
        "enable f16; @group(0) @binding(0) var t: texture_2d<f16>;",
        "@group(0) @binding(0) var t: texture_2d<bool>;", "@group(0) @binding(0) var t: texture_2d<f32, u32>;",
        "enable f16; @group(0) @binding(0) var t: texture_multisampled_2d<f16>;",
        "@group(0) @binding(0) var t: texture_3d<bool>;",
        "enable f16; @group(0) @binding(0) var t: texture_2d_array<f16>;",
        "@group(0) @binding(0) var t: texture_cube<bool>;",
        "@group(0) @binding(0) var t: texture_cube_array<f32, f32>;",
        "alias A = array<f32, 1, 2>;", "alias A = array<vec4<f32>, 268435456>;",
        "@group(0) @binding(0) var t: texture_storage_2d<>;",
        "@group(0) @binding(0) var t: texture_storage_2d<rgba8unorm>;",
        "@group(0) @binding(0) var t: texture_storage_2d<rgba8unorm, write, read>;",
        "@group(0) @binding(0) var t: texture_storage_2d<bogus_fmt, write>;",
        "@group(0) @binding(0) var t: texture_storage_3d<rgba8unorm, bogus>;",
        "@group(0) @binding(0) var t: texture_storage_2d<1, write>;",
        "@group(0) @binding(0) var t: texture_storage_2d<rgba8unorm, 1>;",
    ] { assert_invalid(decl, &format!("{decl}\n@compute @workgroup_size(1) fn main() {{}}")); }
    let ovf = parse_and_validate("alias Big = array<f32, 1073741824>; @compute @workgroup_size(1) fn f() {}").expect_err("array overflow");
    assert!(ovf.message.contains("array byte size overflowed u32"), "{ovf}");
    let bad_len = Module {
        aliases: vec![AliasDecl {
            name: "Bad".to_owned(), span: Span::default(),
            ty: TypeExpr::Template { name: "array".to_owned(), args: vec![
                TemplateArg::Type(TypeExpr::Named("f32".to_owned())),
                TemplateArg::Type(TypeExpr::Template { name: "vec2".to_owned(), args: vec![TemplateArg::Type(TypeExpr::Named("u32".to_owned()))] }),
            ] },
        }],
        ..Module::default()
    };
    assert!(validate_module(bad_len, WgslCapabilities::empty()).is_err());
}

#[test]
fn aliased_entry_point_io_structs_populate_reflected_locations() {
    let src = "struct VsIn { @location(0) pos: vec2<f32>, @location(2) uv: vec2<f32>, }
struct VsOut { @builtin(position) clip: vec4<f32>, @location(1) uv: vec2<f32>, @location(3) col: vec4<f32>, }
alias InAlias = VsIn; alias OutStep = VsOut; alias OutAlias = OutStep;
@vertex fn vs(inp: InAlias) -> OutAlias { return VsOut(vec4<f32>(inp.pos, 0.0, 1.0), inp.uv, vec4<f32>(1.0)); }
@fragment fn fs(inp: OutAlias) -> @location(0) vec4<f32> { return inp.col; }";
    let m = parse_and_validate(src).expect("aliased entry-point I/O structs must validate");
    let (vs, fs) = (m.entry_point("vs").expect("vs"), m.entry_point("fs").expect("fs"));
    assert_eq!((vs.input_locations.as_slice(), vs.output_locations.as_slice()), (&[0, 2][..], &[1, 3][..]));
    assert_eq!((fs.input_locations.as_slice(), fs.output_locations.as_slice()), (&[1, 3][..], &[0][..]));
}
