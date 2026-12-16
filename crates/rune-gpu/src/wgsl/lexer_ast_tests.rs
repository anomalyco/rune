//! Unit tests for WGSL lexer line-break/column tracking and iterative AST call walkers.

#![forbid(unsafe_code)]

use std::fmt::Write as _;

use super::ast::{
    AddressSpace, AliasDecl, AssignOp, AttrArg, Attribute, BinOp, ConstDecl, Expr, FnDecl,
    FnParam, GlobalVarDecl, Literal, Module, OverrideDecl, Stmt, StructDecl, StructField,
    SwitchCase, TemplateArg, TypeExpr, UnOp, collect_fn_calls, module_calls_builtin,
    topo_sorted_helpers,
};
use super::lexer::{Span, TokenKind, tokenize};
use super::parser::parse_module;
use super::{SpvOptions, compile_to_spv};

const SPIRV_MAGIC: u32 = 0x0723_0203;
const SPIRV_VERSION_1_3: u32 = 0x0001_0300;

fn call(name: &str, template_args: Vec<TemplateArg>, args: Vec<Expr>) -> Expr {
    Expr::Call { callee: name.to_owned(), template_args, args }
}

fn array_ty_with_call(name: &str) -> TypeExpr {
    TypeExpr::Template {
        name: "array".to_owned(),
        args: vec![
            TemplateArg::Type(TypeExpr::Named("f32".to_owned())),
            TemplateArg::Expr(call(name, vec![], vec![])),
        ],
    }
}

fn attr_with_call(name: &str) -> Attribute {
    Attribute {
        name: "align".to_owned(),
        args: vec![AttrArg::Expr(call(name, vec![], vec![]))],
        span: Span::default(),
    }
}

#[test]
fn bare_cr_terminates_line_comments_and_tracks_lines_and_utf8_comment_columns() {
    let tokens = tokenize("// note\rfn f() {}").expect("bare-CR line comment must lex");
    let summary: Vec<(TokenKind, &str, u32, u32)> =
        tokens.iter().map(|t| (t.kind, t.text, t.span.line, t.span.col)).collect();
    assert_eq!(
        summary,
        vec![
            (TokenKind::Ident, "fn", 2, 1),
            (TokenKind::Ident, "f", 2, 4),
            (TokenKind::LParen, "(", 2, 5),
            (TokenKind::RParen, ")", 2, 6),
            (TokenKind::LBrace, "{", 2, 8),
            (TokenKind::RBrace, "}", 2, 9),
            (TokenKind::Eof, "", 2, 10),
        ]
    );

    let crlf_comment = tokenize("// café\r\nx").expect("CRLF line comment must lex");
    assert_eq!(crlf_comment[0].text, "x");
    assert_eq!((crlf_comment[0].span.line, crlf_comment[0].span.col), (2, 1));

    let mixed = tokenize("a\rb\r\nc\nd\r\r\ne").expect("mixed line endings must lex");
    let pos: Vec<(&str, u32, u32)> =
        mixed.iter().map(|t| (t.text, t.span.line, t.span.col)).collect();
    assert_eq!(
        pos,
        vec![("a", 1, 1), ("b", 2, 1), ("c", 3, 1), ("d", 4, 1), ("e", 6, 1), ("", 6, 2)]
    );

    let nested = tokenize("/* a\rb\r\n/* c\rd */ e */ x")
        .expect("nested block comment with CR/CRLF must lex");
    assert_eq!(nested[0].text, "x");
    assert_eq!((nested[0].span.line, nested[0].span.col), (4, 11));

    let block_utf8 = tokenize("/* café 🚀 */ x").expect("UTF-8 block comment must lex");
    assert_eq!(block_utf8[0].text, "x");
    assert_eq!((block_utf8[0].span.line, block_utf8[0].span.col), (1, 14));

    let line_utf8 = tokenize("// café 🚀").expect("UTF-8 line comment must lex");
    assert_eq!(line_utf8[0].kind, TokenKind::Eof);
    assert_eq!((line_utf8[0].span.line, line_utf8[0].span.col), (1, 10));
}

#[test]
fn deep_helper_call_chain_sorts_and_compiles_to_spv_without_stack_overflow() {
    const DEPTH: usize = 4_000;
    let mut src = format!("@compute @workgroup_size(1) fn main() {{ f{}(); }}\n", DEPTH - 1);
    for i in (1..DEPTH).rev() {
        writeln!(src, "fn f{i}() {{ f{}(); }}", i - 1).ok();
    }
    src.push_str("fn f0() {}\n");

    let module = parse_module(&src).expect("deep helper chain must parse");
    let sorted = topo_sorted_helpers(&module.functions);
    assert_eq!(sorted.len(), DEPTH);
    for (idx, decl) in sorted.iter().enumerate() {
        assert_eq!(decl.name, format!("f{idx}"));
    }

    let spv = compile_to_spv(&src, &SpvOptions::default())
        .expect("deep helper chain must compile to SPIR-V without stack overflow");
    assert!(spv.len() >= 10, "SPIR-V output unexpectedly short: {}", spv.len());
    assert_eq!(spv[0], SPIRV_MAGIC);
    assert_eq!(spv[1], SPIRV_VERSION_1_3);

    // Cyclic helper graphs must terminate and emit each helper exactly once.
    let cyclic = parse_module("fn a() { b(); } fn b() { a(); } fn s() { s(); }")
        .expect("cyclic helpers must parse");
    let mut cyclic_names: Vec<&str> =
        topo_sorted_helpers(&cyclic.functions).into_iter().map(|f| f.name.as_str()).collect();
    cyclic_names.sort_unstable();
    assert_eq!(cyclic_names, vec!["a", "b", "s"]);
}

#[test]
fn iterative_ast_walkers_preserve_order_and_inspect_template_args() {
    let span = Span::default();
    let stmts = vec![
        Stmt::Let {
            name: "a".to_owned(),
            ty: Some(TypeExpr::Template {
                name: "array".to_owned(),
                args: vec![
                    TemplateArg::Type(array_ty_with_call("c01_ty_nested")),
                    TemplateArg::Expr(call("c02_ty_len", vec![], vec![])),
                ],
            }),
            init: call(
                "c03_outer",
                vec![
                    TemplateArg::Type(array_ty_with_call("c04_targ_ty")),
                    TemplateArg::Expr(call("c05_targ_expr", vec![], vec![])),
                ],
                vec![
                    Expr::Unary {
                        op: UnOp::Neg,
                        expr: Box::new(call("c06_arg0_un", vec![], vec![])),
                    },
                    Expr::Binary {
                        op: BinOp::Add,
                        left: Box::new(call("c07_arg1_l", vec![], vec![])),
                        right: Box::new(call("c08_arg1_r", vec![], vec![])),
                    },
                ],
            ),
            span,
        },
        Stmt::Const {
            name: "b".to_owned(),
            ty: Some(array_ty_with_call("c09_const_ty")),
            init: Expr::Member {
                base: Box::new(call("c10_const_mem", vec![], vec![])),
                field: "x".to_owned(),
            },
            span,
        },
        Stmt::Var {
            name: "c".to_owned(),
            ty: Some(array_ty_with_call("c11_var_ty")),
            init: Some(Expr::Index {
                base: Box::new(call("c12_idx_base", vec![], vec![])),
                index: Box::new(call("c13_idx_off", vec![], vec![])),
            }),
            span,
        },
        Stmt::Assign {
            lhs: call("c14_assign_l", vec![], vec![]),
            op: AssignOp::Assign,
            rhs: call("c15_assign_r", vec![], vec![]),
            span,
        },
        Stmt::PhonyAssign { rhs: call("c16_phony", vec![], vec![]), span },
        Stmt::IncrDecr { lhs: call("c17_incr", vec![], vec![]), incr: true, span },
        Stmt::Block(vec![
            Stmt::Break(span),
            Stmt::Continue(span),
            Stmt::Discard(span),
            Stmt::Expr(Expr::Ident("not_a_call".to_owned())),
            Stmt::Expr(Expr::Lit(Literal::Int(1, None))),
            Stmt::Expr(call("c18_blk", vec![], vec![])),
        ]),
        Stmt::If {
            cond: call("c19_if_c", vec![], vec![]),
            then_body: vec![Stmt::Expr(call("c20_if_t", vec![], vec![]))],
            else_body: Some(vec![Stmt::Expr(call("c21_if_e", vec![], vec![]))]),
            span,
        },
        Stmt::For {
            init: Some(Box::new(Stmt::Expr(call("c22_for_i", vec![], vec![])))),
            cond: Some(call("c23_for_c", vec![], vec![])),
            update: Some(Box::new(Stmt::Expr(call("c24_for_u", vec![], vec![])))),
            body: vec![Stmt::Expr(call("c25_for_b", vec![], vec![]))],
            span,
        },
        Stmt::While {
            cond: call("c26_while_c", vec![], vec![]),
            body: vec![Stmt::Expr(call("c27_while_b", vec![], vec![]))],
            span,
        },
        Stmt::Loop {
            body: vec![Stmt::Expr(call("c28_loop_b", vec![], vec![]))],
            continuing: Some(vec![Stmt::Expr(call("c29_loop_cont", vec![], vec![]))]),
            span,
        },
        Stmt::Switch {
            selector: call("c30_sw_sel", vec![], vec![]),
            cases: vec![
                SwitchCase {
                    selectors: vec![
                        call("c31_case0_s0", vec![], vec![]),
                        call("c32_case0_s1", vec![], vec![]),
                    ],
                    is_default: false,
                    body: vec![Stmt::Expr(call("c33_case0_b", vec![], vec![]))],
                },
                SwitchCase {
                    selectors: vec![],
                    is_default: true,
                    body: vec![Stmt::Return {
                        value: Some(call("c34_case1_ret", vec![], vec![])),
                        span,
                    }],
                },
            ],
            span,
        },
    ];

    let mut calls = Vec::new();
    collect_fn_calls(&stmts, &mut calls);
    assert_eq!(
        calls,
        vec![
            "c01_ty_nested",
            "c02_ty_len",
            "c03_outer",
            "c04_targ_ty",
            "c05_targ_expr",
            "c06_arg0_un",
            "c07_arg1_l",
            "c08_arg1_r",
            "c09_const_ty",
            "c10_const_mem",
            "c11_var_ty",
            "c12_idx_base",
            "c13_idx_off",
            "c14_assign_l",
            "c15_assign_r",
            "c16_phony",
            "c17_incr",
            "c18_blk",
            "c19_if_c",
            "c20_if_t",
            "c21_if_e",
            "c22_for_i",
            "c23_for_c",
            "c24_for_u",
            "c25_for_b",
            "c26_while_c",
            "c27_while_b",
            "c28_loop_b",
            "c29_loop_cont",
            "c30_sw_sel",
            "c31_case0_s0",
            "c32_case0_s1",
            "c33_case0_b",
            "c34_case1_ret",
        ]
    );

    let module = Module {
        aliases: vec![AliasDecl { name: "A".to_owned(), ty: array_ty_with_call("in_alias_ty"), span }],
        structs: vec![StructDecl {
            name: "S".to_owned(),
            fields: vec![StructField {
                attrs: vec![attr_with_call("in_field_attr")],
                name: "x".to_owned(),
                ty: array_ty_with_call("in_field_ty"),
                span,
            }],
            span,
        }],
        consts: vec![ConstDecl {
            name: "C".to_owned(),
            ty: Some(array_ty_with_call("in_const_ty")),
            init: call("in_const_init", vec![], vec![]),
            span,
        }],
        overrides: vec![OverrideDecl {
            attrs: vec![attr_with_call("in_override_attr")],
            name: "O".to_owned(),
            ty: Some(array_ty_with_call("in_override_ty")),
            init: Some(call("in_override_init", vec![], vec![])),
            span,
        }],
        globals: vec![GlobalVarDecl {
            attrs: vec![attr_with_call("in_global_attr")],
            space: AddressSpace::Private,
            access: None,
            name: "g".to_owned(),
            ty: Some(array_ty_with_call("in_global_ty")),
            init: Some(call("in_global_init", vec![], vec![])),
            span,
        }],
        functions: vec![FnDecl {
            attrs: vec![
                Attribute {
                    name: "builtin".to_owned(),
                    args: vec![AttrArg::Ident("not_a_call_attr".to_owned())],
                    span,
                },
                attr_with_call("in_fn_attr"),
            ],
            name: "f".to_owned(),
            params: vec![FnParam {
                attrs: vec![attr_with_call("in_param_attr")],
                name: "p".to_owned(),
                ty: array_ty_with_call("in_param_ty"),
                span,
            }],
            return_attrs: vec![attr_with_call("in_ret_attr")],
            return_ty: Some(array_ty_with_call("in_ret_ty")),
            body: vec![Stmt::Expr(Expr::Ident("not_a_call_ident".to_owned()))],
            span,
        }],
        ..Default::default()
    };

    for expected in [
        "in_alias_ty",
        "in_field_attr",
        "in_field_ty",
        "in_const_ty",
        "in_const_init",
        "in_override_attr",
        "in_override_ty",
        "in_override_init",
        "in_global_attr",
        "in_global_ty",
        "in_global_init",
        "in_fn_attr",
        "in_param_attr",
        "in_param_ty",
        "in_ret_attr",
        "in_ret_ty",
    ] {
        assert!(module_calls_builtin(&module, expected), "expected callee {expected} to be found");
    }
    for absent in ["not_a_call_attr", "not_a_call_ident", "array", "f32", "absent"] {
        assert!(!module_calls_builtin(&module, absent), "unexpected callee {absent} matched");
    }

    // Deeply nested expression traverses iteratively without overflowing the call stack.
    let mut deep = call("leaf", vec![], vec![]);
    for _ in 0..8_000 {
        deep = Expr::Unary { op: UnOp::Neg, expr: Box::new(deep) };
    }
    let mut deep_mod = Module {
        consts: vec![ConstDecl { name: "D".to_owned(), ty: None, init: deep, span }],
        ..Default::default()
    };
    assert!(module_calls_builtin(&deep_mod, "leaf"));
    assert!(!module_calls_builtin(&deep_mod, "missing"));

    let mut cur = deep_mod.consts.pop().map(|c| c.init);
    while let Some(Expr::Unary { expr: inner, .. }) = cur {
        cur = Some(*inner);
    }
}
