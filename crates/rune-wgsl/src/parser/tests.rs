use super::{MAX_PARSE_DEPTH, parse_module};
use crate::ast::{BinOp, Expr, Literal, Stmt, TemplateArg, TypeExpr};

fn parse_let_init(expr: &str) -> Expr {
    let src = format!("fn f() {{ let x = {expr}; }}");
    let module = parse_module(&src).unwrap_or_else(|e| panic!("failed to parse `{expr}`: {e}"));
    assert_eq!(module.functions.len(), 1);
    assert_eq!(module.functions[0].body.len(), 1);
    match module.functions[0].body[0].clone() {
        Stmt::Let { init, .. } => init,
        other => panic!("expected Stmt::Let for `{expr}`, got {other:?}"),
    }
}

fn ident(name: &str) -> Expr {
    Expr::Ident(name.to_owned())
}

fn bin(op: BinOp, left: Expr, right: Expr) -> Expr {
    Expr::Binary { op, left: Box::new(left), right: Box::new(right) }
}

#[test]
fn deep_left_binary_member_and_index_chains_fail_cleanly_without_stack_overflow() {
    let depth_limit = MAX_PARSE_DEPTH.to_string();

    let mut deep_add = String::from("fn f() { let x = 1");
    for _ in 0..5_000 {
        deep_add.push_str(" + 1");
    }
    deep_add.push_str("; }");
    let err = parse_module(&deep_add).expect_err("5,000-deep binary chain must fail cleanly");
    assert!(err.message.contains("nesting depth"), "unexpected error: {err}");
    assert!(err.message.contains(&depth_limit), "unexpected error: {err}");

    let mut deep_member = String::from("fn f() { let x = a");
    for _ in 0..5_000 {
        deep_member.push_str(".x");
    }
    deep_member.push_str("; }");
    let err = parse_module(&deep_member).expect_err("5,000-deep member chain must fail cleanly");
    assert!(err.message.contains("nesting depth"), "unexpected error: {err}");

    let mut deep_index = String::from("fn f() { let x = a");
    for _ in 0..5_000 {
        deep_index.push_str("[0u]");
    }
    deep_index.push_str("; }");
    let err = parse_module(&deep_index).expect_err("5,000-deep index chain must fail cleanly");
    assert!(err.message.contains("nesting depth"), "unexpected error: {err}");

    let mut mixed_member_add = String::from("fn f() { let x = v");
    for _ in 0..100 {
        mixed_member_add.push_str(".x");
    }
    for _ in 0..100 {
        mixed_member_add.push_str(" + 1");
    }
    mixed_member_add.push_str("; }");
    let err = parse_module(&mixed_member_add)
        .expect_err("mixed 100-member + 100-binary chain must fail cleanly");
    assert!(err.message.contains("nesting depth"), "unexpected error: {err}");

    let mut mixed_paren_call = String::from("fn f() { let x = (g(v");
    for _ in 0..100 {
        mixed_paren_call.push_str(".x");
    }
    mixed_paren_call.push_str("))");
    for _ in 0..100 {
        mixed_paren_call.push_str(" + 1");
    }
    mixed_paren_call.push_str("; }");
    let err = parse_module(&mixed_paren_call)
        .expect_err("parenthesized call subtree height must compose with outer binary chain");
    assert!(err.message.contains("nesting depth"), "unexpected error: {err}");

    let mut mixed_template_add = String::from("fn f() { let x = array<u32, 1");
    for _ in 0..90 {
        mixed_template_add.push_str(" + 1");
    }
    mixed_template_add.push_str(">()");
    for _ in 0..90 {
        mixed_template_add.push_str(" + 1");
    }
    mixed_template_add.push_str("; }");
    let err = parse_module(&mixed_template_add)
        .expect_err("template-arg expression height must compose with outer binary chain");
    assert!(err.message.contains("nesting depth"), "unexpected error: {err}");

    let mut mixed_nested_tpl_type = String::from("fn f() { let x = bitcast<array<u32, 1");
    for _ in 0..90 {
        mixed_nested_tpl_type.push_str(" + 1");
    }
    mixed_nested_tpl_type.push_str(">>(v)");
    for _ in 0..90 {
        mixed_nested_tpl_type.push_str(" + 1");
    }
    mixed_nested_tpl_type.push_str("; }");
    let err = parse_module(&mixed_nested_tpl_type)
        .expect_err("nested type template-arg expression height must compose with outer chain");
    assert!(err.message.contains("nesting depth"), "unexpected error: {err}");

    let mut deep_tpl_call_len = String::from("fn f() { let x = ");
    for _ in 0..200 {
        deep_tpl_call_len.push_str("array<u32, ");
    }
    deep_tpl_call_len.push('1');
    for _ in 0..200 {
        deep_tpl_call_len.push_str(">()");
    }
    deep_tpl_call_len.push_str("; }");
    let err = parse_module(&deep_tpl_call_len)
        .expect_err("200-deep nested array template call length must fail cleanly");
    assert!(err.message.contains("nesting depth"), "unexpected error: {err}");

    let mut moderate_sum = String::from("fn f() { let x = 1");
    for _ in 1..64 {
        moderate_sum.push_str(" + 1");
    }
    moderate_sum.push_str("; }");
    parse_module(&moderate_sum).expect("64-term sum must stay within MAX_PARSE_DEPTH");

    let mut wide_sum = String::from("fn f() { let x = (1");
    for _ in 1..100 {
        wide_sum.push_str(" + 1");
    }
    wide_sum.push_str(") + (1");
    for _ in 1..100 {
        wide_sum.push_str(" + 1");
    }
    wide_sum.push_str("); }");
    parse_module(&wide_sum)
        .expect("two independent 100-term sums have height 101 and must stay within MAX_PARSE_DEPTH");
}

#[test]
fn comparisons_followed_by_grouped_gt_do_not_misparse_as_template_calls() {
    for (src, op) in [
        ("a < b && c > (d)", BinOp::LogAnd),
        ("a < b || c > (d)", BinOp::LogOr),
        ("a < b == c > (d)", BinOp::Eq),
    ] {
        assert_eq!(
            parse_let_init(src),
            bin(op, bin(BinOp::Lt, ident("a"), ident("b")), bin(BinOp::Gt, ident("c"), ident("d"))),
            "misparsed `{src}`",
        );
    }

    for (src, op) in [
        ("vec2 < b && c > (d)", BinOp::LogAnd),
        ("vec2 < b || c > (d)", BinOp::LogOr),
        ("vec2 < b == c > (d)", BinOp::Eq),
        ("vec2 < b != c > (d)", BinOp::Ne),
    ] {
        assert_eq!(
            parse_let_init(src),
            bin(
                op,
                bin(BinOp::Lt, ident("vec2"), ident("b")),
                bin(BinOp::Gt, ident("c"), ident("d")),
            ),
            "misparsed `{src}`",
        );
    }

    assert_eq!(
        parse_let_init("(vec2 < b) > (c)"),
        bin(BinOp::Gt, bin(BinOp::Lt, ident("vec2"), ident("b")), ident("c")),
    );
    assert_eq!(
        parse_let_init("vec2 < f32 > x"),
        bin(BinOp::Gt, bin(BinOp::Lt, ident("vec2"), ident("f32")), ident("x")),
    );
    assert_eq!(
        parse_let_init("pair(a < b, c > (d))"),
        Expr::Call {
            callee: "pair".to_owned(),
            template_args: Vec::new(),
            args: vec![
                bin(BinOp::Lt, ident("a"), ident("b")),
                bin(BinOp::Gt, ident("c"), ident("d")),
            ],
        },
    );

    assert_eq!(
        parse_let_init("bitcast<vec4<u32>>(v)"),
        Expr::Call {
            callee: "bitcast".to_owned(),
            template_args: vec![TemplateArg::Type(TypeExpr::Template {
                name: "vec4".to_owned(),
                args: vec![TemplateArg::Type(TypeExpr::Named("u32".to_owned()))],
            })],
            args: vec![ident("v")],
        },
    );

    assert_eq!(
        parse_let_init("array<vec2<f32>, (1 + 1)>(p, q)"),
        Expr::Call {
            callee: "array".to_owned(),
            template_args: vec![
                TemplateArg::Type(TypeExpr::Template {
                    name: "vec2".to_owned(),
                    args: vec![TemplateArg::Type(TypeExpr::Named("f32".to_owned()))],
                }),
                TemplateArg::Expr(bin(
                    BinOp::Add,
                    Expr::Lit(Literal::Int(1, None)),
                    Expr::Lit(Literal::Int(1, None)),
                )),
            ],
            args: vec![ident("p"), ident("q")],
        },
    );

    assert_eq!(
        parse_let_init("array<array<u32, 2>>(a, b)"),
        Expr::Call {
            callee: "array".to_owned(),
            template_args: vec![TemplateArg::Type(TypeExpr::Template {
                name: "array".to_owned(),
                args: vec![
                    TemplateArg::Type(TypeExpr::Named("u32".to_owned())),
                    TemplateArg::Expr(Expr::Lit(Literal::Int(2, None))),
                ],
            })],
            args: vec![ident("a"), ident("b")],
        },
    );

    assert_eq!(
        parse_let_init("mat2x2<f32>(1.0, 0.0, 0.0, 1.0)"),
        Expr::Call {
            callee: "mat2x2".to_owned(),
            template_args: vec![TemplateArg::Type(TypeExpr::Named("f32".to_owned()))],
            args: vec![
                Expr::Lit(Literal::Float(1.0, None)),
                Expr::Lit(Literal::Float(0.0, None)),
                Expr::Lit(Literal::Float(0.0, None)),
                Expr::Lit(Literal::Float(1.0, None)),
            ],
        },
    );

    parse_module("fn f() { let x = array<u32, (8 >> 1)>(1u); }")
        .expect("parenthesized shift inside template args must parse");
    parse_module("fn f() { let x = array<array<vec2<f32>>>(); }")
        .expect("triple-nested template call ending in `>>>` must parse");
}

#[test]
fn integer_and_float_literal_overflows_are_rejected_at_parse_time() {
    for (lit, expected) in [
        ("0u", Literal::Int(0, Some('u'))),
        ("4294967295u", Literal::Int(i64::from(u32::MAX), Some('u'))),
        ("0xffffffffu", Literal::Int(i64::from(u32::MAX), Some('u'))),
        ("0i", Literal::Int(0, Some('i'))),
        ("2147483647i", Literal::Int(i64::from(i32::MAX), Some('i'))),
        ("0x7fffffffi", Literal::Int(i64::from(i32::MAX), Some('i'))),
        ("0", Literal::Int(0, None)),
        ("9223372036854775807", Literal::Int(i64::MAX, None)),
        ("0x7fffffffffffffff", Literal::Int(i64::MAX, None)),
    ] {
        assert_eq!(parse_let_init(lit), Expr::Lit(expected), "literal `{lit}`");
    }

    for valid in [
        "-2147483648",
        "0.0",
        "1e39",
        "1.7976931348623157e308",
        "0.0f",
        "3.4028234e38f",
        "0.0h",
        "65504.0h",
        "-65504.0h",
    ] {
        let src = format!("fn f() {{ let x = {valid}; }}");
        parse_module(&src).unwrap_or_else(|e| panic!("valid literal `{valid}` rejected: {e}"));
    }

    for invalid in [
        "4294967296u",
        "0x100000000u",
        "18446744073709551615u",
        "2147483648i",
        "0x80000000i",
        "4294967295i",
        "9223372036854775808",
        "0x8000000000000000",
        "18446744073709551616",
        "0x",
        "0X",
        "0xu",
        "0xi",
        "1e309",
        "1e309f",
        "3.5e38f",
        "1e39f",
        "65504.5h",
        "65505.0h",
        "1e39h",
        "1e309h",
        "1e",
        "1.0e+",
    ] {
        let src = format!("fn f() {{ let x = {invalid}; }}");
        assert!(parse_module(&src).is_err(), "invalid literal `{invalid}` must be rejected");
    }
}

#[test]
fn break_if_local_var_address_space_and_const_assert_enforce_wgsl_grammar() {
    for valid in [
        "fn f() { var i = 0u; loop { continuing { i++; break if i >= 4u; } } }",
        "fn f() { loop { continuing { ; break if true; } } }",
        "fn f() { loop { continuing { loop { break; continuing { break if true; } } break if true; } } }",
        "fn f() { loop { continuing { if (true) { break; } break if true; } } }",
        "fn f() { var x: i32; var<function> y: i32 = 1; var<function> z = 2u; }",
        "requires readonly_and_readwrite_storage_textures; requires a, b,; diagnostic(off, derivative_uniformity); diagnostic(warning, chromium.unreachable_code,); const_assert 1 < 2; const_assert(true);",
        "fn f() { const_assert 1 + 1 == 2; }",
    ] {
        parse_module(valid).unwrap_or_else(|e| panic!("valid WGSL rejected: `{valid}`: {e}"));
    }

    for invalid in [
        "fn f() { break if true; }",
        "fn f() { loop { break if true; } }",
        "fn f() { for (var i = 0; i < 4; i++) { break if true; } }",
        "fn f() { while (true) { break if true; } }",
        "fn f() { loop { continuing { break if true;; } } }",
        "fn f() { loop { continuing { break if true; ; } } }",
        "fn f() { loop { continuing { break if true; var x = 1; } } }",
        "fn f() { loop { continuing { break if true; break if false; } } }",
        "fn f() { loop { continuing { if (true) { break if false; } } } }",
        "fn f() { loop { continuing { if (true) {} else { break if false; } } } }",
        "fn f() { loop { continuing { { break if false; } } } }",
        "fn f() { loop { continuing { for (var i = 0; i < 1; i++) { break if false; } } } }",
        "fn f() { loop { continuing { while (true) { break if false; } } } }",
        "fn f() { loop { continuing { switch (1) { default: { break if false; } } } } }",
        "fn f() { loop { continuing { loop { break if false; } } } }",
        "fn f() { var<uniform> x: i32; }",
        "fn f() { var<storage> x: i32; }",
        "fn f() { var<private> x: i32; }",
        "fn f() { var<workgroup> x: i32; }",
        "fn f() { var<unknown> x: i32; }",
        "fn f() { var<> x: i32; }",
        "fn f() { var<function, read_write> x: i32; }",
        "fn f() { var<function, read> x: i32; }",
        "fn f() { var<function,> x: i32; }",
        "fn f() { var<function x: i32; }",
        "const_assert true",
        "const_assert ;",
        "const_assert 1 + ;",
        "const_assert 1 2;",
        "requires;",
        "requires a b;",
        "requires readonly_and_readwrite_storage_textures",
        "requires foo fn f() {}",
        "requires foo const X = 1;",
        "diagnostic();",
        "diagnostic(off);",
        "diagnostic(off,);",
        "diagnostic(off, a.);",
        "diagnostic(off, a.b.c);",
        "diagnostic(off, derivative_uniformity)",
        "diagnostic(off, derivative_uniformity) fn f() {}",
        "diagnostic(off, derivative_uniformity) const X = 1;",
        "fn f() { const_assert true }",
        "fn f() { const_assert ; }",
        "fn f() { const_assert 1 + ; }",
    ] {
        assert!(parse_module(invalid).is_err(), "invalid WGSL must be rejected: `{invalid}`");
    }
}

#[test]
fn wgsl_reserved_words_are_rejected_at_parse_time() {
    use super::reserved::{WGSL_RESERVED_COUNT, is_reserved_word, reserved_word};

    let words: Vec<&str> = (0..WGSL_RESERVED_COUNT).map(reserved_word).collect();
    assert!(words.windows(2).all(|w| w[0] < w[1]), "reserved table must stay strictly sorted");
    for word in words {
        assert!(is_reserved_word(word));
        let src = format!("struct S {{ {word}: u32 }}");
        let Err(err) = parse_module(&src) else {
            panic!("reserved word `{word}` must be rejected");
        };
        assert!(
            err.message.contains("reserved WGSL keyword") && err.message.contains(word),
            "unexpected error for `{word}`: {err}"
        );
    }

    for invalid in [
        "struct EffectUniforms { meta: vec4<u32>, }",
        "fn f(filter: f32) -> f32 { return filter; }",
        "fn f() { let target = 1u; }",
        "fn meta() {}",
        "fn f(u: vec4<u32>) -> u32 { return u.meta; }",
    ] {
        let err = parse_module(invalid).expect_err(invalid);
        assert!(err.message.contains("reserved WGSL keyword"), "unexpected error: {err}");
    }

    let valid = r#"
// meta filter target final (comments are ignored)
/* nested /* meta */ comment */
struct S {
    effect_meta: vec4<u32>,
    shader_meta: vec4<u32>,
    temporal_meta: vec4<u32>,
    meta2: vec4<u32>,
    point: vec4<f32>,
}
"#;
    parse_module(valid).expect("non-reserved identifiers and comments must parse");
    for ok in ["", "a", "meta2", "effect_meta", "point", "reinterpret_cast_x"] {
        assert!(!is_reserved_word(ok), "`{ok}` must not be reserved");
    }
}
