use super::lex::{Delim, MAX_DELIM_DEPTH, Token, lex};
use crate::guard::{GuardOutcome, check_edit, check_edit_in_crate, contract};

#[test]
fn braced_const_generic_return_and_impl_headers_are_preserved() {
    let base = "fn f() -> Buf<{4}> { todo!() }";
    let changed_sig = "fn f() -> Buf<{8}> { todo!() }";
    let changed_body = "fn f() -> Buf<{4}> { panic!() }";
    assert_eq!(check_edit(base, changed_body), GuardOutcome::Compatible);
    assert_eq!(check_edit(base, changed_sig), GuardOutcome::RestartNeeded);

    let where_base = "fn f<T>() -> fn() -> Buf<{4}> where Foo<{2}>: Bar<T> { todo!() }";
    let where_body = "fn f<T>() -> fn() -> Buf<{4}> where Foo<{2}>: Bar<T> { unreachable!() }";
    let where_sig = "fn f<T>() -> fn() -> Buf<{4}> where Foo<{9}>: Bar<T> { todo!() }";
    assert_eq!(check_edit(where_base, where_body), GuardOutcome::Compatible);
    assert_eq!(check_edit(where_base, where_sig), GuardOutcome::RestartNeeded);

    let impl_base = "impl Buf<{4}> { fn get(&self) -> u32 { 1 } }";
    let impl_body = "impl Buf<{4}> { fn get(&self) -> u32 { 2 } }";
    let impl_sig = "impl Buf<{8}> { fn get(&self) -> u32 { 1 } }";
    assert_eq!(check_edit(impl_base, impl_body), GuardOutcome::Compatible);
    assert_eq!(check_edit(impl_base, impl_sig), GuardOutcome::RestartNeeded);

    // Braced const generic in a `const` item with an associated-type `=` stays balanced.
    assert_eq!(
        check_edit(
            "const X: &dyn Iterator<Item = u8> = &[];",
            "const X: &dyn Iterator<Item = u16> = &[];",
        ),
        GuardOutcome::RestartNeeded
    );
}

#[test]
fn inner_and_outer_attributes_preserve_statement_start_for_nested_items() {
    let base = "fn f() { #![allow(dead_code)] static X: u32 = 1; }";
    let edited = "fn f() { #![allow(dead_code)] static X: u32 = 2; }";
    assert_eq!(check_edit(base, edited), GuardOutcome::RestartNeeded);

    let with_outer = "fn f() { #![allow(dead_code)] #[allow(unused)] static X: u32 = 1; }";
    let with_outer_edited = "fn f() { #![allow(dead_code)] #[allow(unused)] static X: u32 = 2; }";
    assert_eq!(
        check_edit(with_outer, with_outer_edited),
        GuardOutcome::RestartNeeded
    );

    let pinned_base = "const A: u32 = 1; fn f() { #![allow(dead_code)] static X: u32 = A; }";
    let pinned_edited = "const A: u32 = 2; fn f() { #![allow(dead_code)] static X: u32 = A; }";
    assert_eq!(
        check_edit(pinned_base, pinned_edited),
        GuardOutcome::RestartNeeded
    );
}

#[test]
fn multibyte_utf8_in_block_comments_and_malformed_escapes_never_panics() {
    let base = "/* café 🦀 /* nested naïve */ */ fn view() -> u32 { /* résumé */ 1 }";
    let edited = "/* café 🦀 /* nested naïve */ */ fn view() -> u32 { /* über */ 2 }";
    assert_eq!(check_edit(base, edited), GuardOutcome::Compatible);

    for bad in [
        "fn view() { let _ = '\\xé'; }",
        "fn view() { let _ = '\\x1é'; }",
        "fn view() { let _ = '\\u{café}'; }",
        "fn view() { let _ = '\\u{é'; }",
        "/* unterminated café",
    ] {
        // Must return Ok or Err cleanly without panicking on UTF-8 char boundaries.
        drop(contract(bad));
    }
    assert!(matches!(
        check_edit("fn view() {}", "fn view() { let _ = '\\x1é'; }"),
        GuardOutcome::SyntaxError(_)
    ));
}

#[test]
fn rejects_malformed_let_statements_and_item_headers() {
    for bad in [
        "fn f() { let = ; }",
        "fn f() { let x = ; }",
        "fn f() { let x: = 1; }",
        "fn f() { let mut = 1; }",
        "fn f() { let ; }",
        "fn f() { = 1; }",
        "fn f() { const X: = 1; }",
        "fn main() { let = ; }",
        "fn f {}",
        "fn f() -> {}",
        "fn let() {}",
        "use ;",
        "struct ;",
        "static X = 1;",
    ] {
        assert!(
            matches!(check_edit("fn ok() {}", bad), GuardOutcome::SyntaxError(_)),
            "expected SyntaxError for: {bad}"
        );
    }

    // Valid let-else, if-let, while-let, and typed destructuring still pass and scrub.
    let valid = "fn f(o: Option<u32>) -> u32 { #[allow(unused)] let (a, b): (u32, u32) = (1, 2); let Some(v) = o else { return 0; }; if let Some(x) = Some(v) { x + a + b } else { 0 } }";
    assert_eq!(
        check_edit(valid, &valid.replace("x + a + b", "x + 9")),
        GuardOutcome::Compatible
    );
}

#[test]
fn safe_macro_args_fall_back_to_opaque_when_not_parseable_as_expressions() {
    // Guarded `matches!` patterns cannot be parsed as plain expressions; retain as opaque contract.
    let guarded_a = "fn f(x: Option<i32>) -> bool { matches!(x, Some(v) if v > 0) }";
    let guarded_b = "fn f(x: Option<i32>) -> bool { matches!(x, Some(v) if v > 1) }";
    assert_eq!(check_edit(guarded_a, guarded_b), GuardOutcome::RestartNeeded);

    // `ref` binding and trailing `..` struct patterns are also pattern-only.
    assert_eq!(
        check_edit(
            "fn f(x: Option<i32>) -> bool { matches!(x, Some(ref v)) }",
            "fn f(x: Option<i32>) -> bool { matches!(x, Some(ref w)) }",
        ),
        GuardOutcome::RestartNeeded
    );
    assert_eq!(
        check_edit(
            "fn f(x: S) -> bool { matches!(x, S { a, .. }) }",
            "fn f(x: S) -> bool { matches!(x, S { b, .. }) }",
        ),
        GuardOutcome::RestartNeeded
    );

    // Plain expression arguments inside `matches!`, `format!`, and `vec!` remain scrubbable.
    assert_eq!(
        check_edit(
            "fn f(x: u32) -> bool { matches!(x, 1 | 2) }",
            "fn f(x: u32) -> bool { matches!(x, 3 | 4) }",
        ),
        GuardOutcome::Compatible
    );
    assert_eq!(
        check_edit(
            "fn f(a: u32) -> String { format!(\"{:?}\", a..) }",
            "fn f(a: u32) -> String { format!(\"{:?}\", 1..a) }",
        ),
        GuardOutcome::Compatible
    );
}

#[test]
fn raw_ident_const_pinning_and_keyword_fn_names() {
    for (before, after) in [
        ("const r#N: usize = 4; struct S([u8; N]);", "const r#N: usize = 8; struct S([u8; N]);"),
        ("const N: usize = 4; struct S([u8; r#N]);", "const N: usize = 8; struct S([u8; r#N]);"),
        ("const r#type: usize = 4; struct S([u8; r#type]);", "const r#type: usize = 8; struct S([u8; r#type]);"),
        ("const r#TITLE: &str = \"a\"; fn main() { let _ = TITLE; }", "const r#TITLE: &str = \"b\"; fn main() { let _ = TITLE; }"),
        ("const TITLE: &str = \"a\"; fn r#main() { let _ = TITLE; }", "const TITLE: &str = \"b\"; fn r#main() { let _ = TITLE; }"),
        ("fn r#main() { let _ = 1; }", "fn r#main() { let _ = 2; }"),
        ("fn view() { const r#N: usize = 4; struct L([u8; N]); }", "fn view() { const r#N: usize = 8; struct L([u8; N]); }"),
        ("fn view() { const N: usize = 4; struct L([u8; r#N]); }", "fn view() { const N: usize = 8; struct L([u8; r#N]); }"),
        ("const fn r#match() -> u32 { 1 }", "const fn r#match() -> u32 { 2 }"),
    ] {
        assert_eq!(check_edit(before, after), GuardOutcome::RestartNeeded, "{before}");
    }
    assert_eq!(
        check_edit(
            "const r#TITLE: &str = \"a\"; fn view() -> &'static str { TITLE }",
            "const r#TITLE: &str = \"b\"; fn view() -> &'static str { TITLE }",
        ),
        GuardOutcome::Compatible
    );
    assert_eq!(
        check_edit("fn r#match() -> u32 { 1 }", "fn r#match() -> u32 { 2 }"),
        GuardOutcome::Compatible
    );
    assert_eq!(
        check_edit_in_crate(
            "pub const r#HEX: u32 = 1;",
            "pub const r#HEX: u32 = 2;",
            ["use crate::HEX as C; enum E { A = C as isize }"],
        ),
        GuardOutcome::RestartNeeded
    );
    assert_eq!(
        check_edit_in_crate(
            "pub const HEX: u32 = 1;",
            "pub const HEX: u32 = 2;",
            ["use crate::r#HEX as C; enum E { A = C as isize }"],
        ),
        GuardOutcome::RestartNeeded
    );
}

#[test]
fn format_string_placeholders_pin_consts_only_in_pinned_contexts() {
    for (before, after) in [
        ("const TITLE: &str = \"a\"; fn main() { println!(\"{TITLE}\"); }", "const TITLE: &str = \"b\"; fn main() { println!(\"{TITLE}\"); }"),
        ("const TITLE: &str = \"a\"; fn main() { println!(\"{r#TITLE}\"); }", "const TITLE: &str = \"b\"; fn main() { println!(\"{r#TITLE}\"); }"),
        ("const TITLE: &str = \"a\"; fn main() { println!(\"{TITLE }\"); }", "const TITLE: &str = \"b\"; fn main() { println!(\"{TITLE }\"); }"),
        ("const TITLE: &str = \"a\"; fn main() { println!(\"{ r#TITLE }\"); }", "const TITLE: &str = \"b\"; fn main() { println!(\"{ r#TITLE }\"); }"),
        ("const TITLE: &str = \"a\"; fn main() { println!(r#\"{TITLE}\"#); }", "const TITLE: &str = \"b\"; fn main() { println!(r#\"{TITLE}\"#); }"),
        ("const TITLE: &str = \"a\"; fn main() { println!(\"{{{TITLE}}}\"); }", "const TITLE: &str = \"b\"; fn main() { println!(\"{{{TITLE}}}\"); }"),
        ("const WIDTH: usize = 4; fn main() { println!(\"{:WIDTH$}\", 1); }", "const WIDTH: usize = 8; fn main() { println!(\"{:WIDTH$}\", 1); }"),
        ("const WIDTH: usize = 4; fn main() { println!(\"{:0WIDTH$}\", 1); }", "const WIDTH: usize = 8; fn main() { println!(\"{:0WIDTH$}\", 1); }"),
        ("const PREC: usize = 2; fn main() { println!(\"{:>4.PREC$}\", 1.5); }", "const PREC: usize = 3; fn main() { println!(\"{:>4.PREC$}\", 1.5); }"),
        ("const WIDTH: usize = 6; const PREC: usize = 2; fn main() { println!(\"{:WIDTH$.PREC$}\", 1.5); }", "const WIDTH: usize = 6; const PREC: usize = 3; fn main() { println!(\"{:WIDTH$.PREC$}\", 1.5); }"),
        ("const TITLE: &str = \"a\"; fn view() { log_macro!(\"{TITLE}\"); }", "const TITLE: &str = \"b\"; fn view() { log_macro!(\"{TITLE}\"); }"),
    ] {
        assert_eq!(check_edit(before, after), GuardOutcome::RestartNeeded, "{before}");
    }
    for (before, after) in [
        ("const TITLE: &str = \"a\"; fn view() -> String { format!(\"{TITLE}\") }", "const TITLE: &str = \"b\"; fn view() -> String { format!(\"{TITLE}\") }"),
        ("const TITLE: &str = \"a\"; fn main() { println!(\"{{TITLE}}\"); }", "const TITLE: &str = \"b\"; fn main() { println!(\"{{TITLE}}\"); }"),
        ("const A: &str = \"x\"; fn main() { println!(\"\\u{A}\"); }", "const A: &str = \"y\"; fn main() { println!(\"\\u{A}\"); }"),
        ("const X: &str = \"a\"; fn main() { println!(\"{0:1$}\", 1, 2); }", "const X: &str = \"b\"; fn main() { println!(\"{0:1$}\", 1, 2); }"),
    ] {
        assert_eq!(check_edit(before, after), GuardOutcome::Compatible, "{before}");
    }
}

#[test]
fn destructuring_and_deref_control_flow_assignments_allow_eq_while_bare_eq_rejects() {
    for (before, after) in [
        (
            "fn f(next: Point, other: Point) { let (mut x, mut y); Point { x, y } = next; }",
            "fn f(next: Point, other: Point) { let (mut x, mut y); Point { x, y } = other; }",
        ),
        (
            "fn f(cond: bool, a: &mut i32, b: &mut i32) { *if cond { a } else { b } = 1; }",
            "fn f(cond: bool, a: &mut i32, b: &mut i32) { *if cond { a } else { b } = 2; }",
        ),
        (
            "fn f(c1: bool, c2: bool, a: &mut i32, b: &mut i32, c: &mut i32) { *if c1 { a } else if c2 { b } else { c } = 1; }",
            "fn f(c1: bool, c2: bool, a: &mut i32, b: &mut i32, c: &mut i32) { *if c1 { a } else if c2 { b } else { c } = 2; }",
        ),
        (
            "fn f(x: u32, a: &mut i32, b: &mut i32) { *match x { 0 => a, _ => b } = 1; }",
            "fn f(x: u32, a: &mut i32, b: &mut i32) { *match x { 0 => a, _ => b } = 2; }",
        ),
    ] {
        assert_eq!(check_edit(before, after), GuardOutcome::Compatible, "{before}");
    }
    for bad in [
        "fn f() { = 1; }",
        "fn f() { foo(); = 1; }",
        "fn f() { if c {} = 1; }",
        "fn f() { if c {} else {} = 1; }",
        "fn f() { if c {} else if d {} = 1; }",
        "fn f() { match x {} = 1; }",
        "fn f() { loop {} = 1; }",
        "fn f() { while c {} = 1; }",
        "fn f() { for x in xs {} = 1; }",
        "fn f() { 'a: loop {} = 1; }",
        "fn f() { { let _ = 1; } = 1; }",
        "fn f() { unsafe { let _ = 1; } = 1; }",
        "fn f() { async { let _ = 1; } = 1; }",
        "fn f() { const { 1 } = 1; }",
    ] {
        assert!(
            matches!(check_edit("fn ok() {}", bad), GuardOutcome::SyntaxError(_)),
            "expected SyntaxError for: {bad}"
        );
    }
}

#[test]
fn delimiter_nesting_depth_cap_and_iterative_token_drop_prevent_stack_overflow() {
    assert_eq!(MAX_DELIM_DEPTH, 128);

    std::thread::Builder::new()
        .name("guard-delim-depth".into())
        .stack_size(1024 * 1024)
        .spawn(|| {
            // Exact boundary: 128 nested delimiters succeed in `lex`, 129 fail with depth_limit.
            for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
                let at_limit = format!(
                    "{}{}",
                    open.to_string().repeat(MAX_DELIM_DEPTH),
                    close.to_string().repeat(MAX_DELIM_DEPTH)
                );
                assert!(lex(&at_limit).is_ok(), "depth {MAX_DELIM_DEPTH} for {open}{close}");

                let over_limit = format!(
                    "{}{}",
                    open.to_string().repeat(MAX_DELIM_DEPTH + 1),
                    close.to_string().repeat(MAX_DELIM_DEPTH + 1)
                );
                let err = lex(&over_limit).expect_err("depth MAX_DELIM_DEPTH + 1 must fail");
                assert!(err.is_depth_limit(), "expected depth-limit error, got: {err}");
            }

            // Valid Rust function at exact total depth 128 (`{` + 127 nested parens) still patches,
            // while 128 inner parens (total depth 129) triggers conservative RestartNeeded.
            let body_128_a = format!(
                "fn f() -> i32 {{ {}1{} }}",
                "(".repeat(MAX_DELIM_DEPTH - 1),
                ")".repeat(MAX_DELIM_DEPTH - 1)
            );
            let body_128_b = format!(
                "fn f() -> i32 {{ {}2{} }}",
                "(".repeat(MAX_DELIM_DEPTH - 1),
                ")".repeat(MAX_DELIM_DEPTH - 1)
            );
            assert_eq!(check_edit(&body_128_a, &body_128_b), GuardOutcome::Compatible);

            let body_129 = format!(
                "fn f() -> i32 {{ {}1{} }}",
                "(".repeat(MAX_DELIM_DEPTH),
                ")".repeat(MAX_DELIM_DEPTH)
            );
            let err = contract(&body_129).expect_err("depth 129 must error");
            assert!(err.is_depth_limit(), "expected depth-limit error, got: {err}");
            assert_eq!(check_edit(&body_128_a, &body_129), GuardOutcome::RestartNeeded);
            assert_eq!(check_edit(&body_129, &body_128_a), GuardOutcome::RestartNeeded);

            // Real syntax error on either side still reports SyntaxError even beside depth limit.
            assert!(matches!(
                check_edit(&body_129, "fn f() { let = ; }"),
                GuardOutcome::SyntaxError(_)
            ));
            assert!(matches!(
                check_edit("fn f() { let = ; }", &body_129),
                GuardOutcome::SyntaxError(_)
            ));

            // Wide sequential sibling groups at shallow depth are unaffected by the depth cap.
            let wide_a = format!("fn f() {{ {} }}", "let _ = (1); ".repeat(512));
            let wide_b = format!("fn f() {{ {} }}", "let _ = (2); ".repeat(512));
            assert_eq!(check_edit(&wide_a, &wide_b), GuardOutcome::Compatible);

            // Pathological 40,000-level nesting across all delimiter forms must never overflow.
            let deep_parens = format!("{}{}", "(".repeat(40_000), ")".repeat(40_000));
            let deep_brackets = format!("{}{}", "[".repeat(40_000), "]".repeat(40_000));
            let deep_braces = format!("{}{}", "{".repeat(40_000), "}".repeat(40_000));
            let deep_mixed = format!("{}{}", "([{".repeat(15_000), "}])".repeat(15_000));
            let deep_use = format!(
                "use a::{}b as c{};",
                "{a::".repeat(20_000),
                "}".repeat(20_000)
            );
            for input in [
                &deep_parens,
                &deep_brackets,
                &deep_braces,
                &deep_mixed,
                &deep_use,
            ] {
                let err = contract(input).expect_err("deep nesting must fail cleanly");
                assert!(err.is_depth_limit(), "expected depth-limit error, got: {err}");
                assert_eq!(
                    check_edit("fn ok() {}", input),
                    GuardOutcome::RestartNeeded
                );
            }

            // A deeply nested sibling file in `check_edit_in_crate` degrades cleanly without abort.
            assert_eq!(
                check_edit_in_crate(
                    "pub const N: usize = 1;",
                    "pub const N: usize = 2;",
                    [deep_parens.as_str()],
                ),
                GuardOutcome::RestartNeeded
            );

            // Iterative `Drop for Token` handles arbitrarily deep synthetic `Token::Group` trees.
            let mut tok = Token::Ident("leaf".to_owned());
            for _ in 0..50_000 {
                tok = Token::Group(Delim::Paren, vec![tok]);
            }
            drop(tok);
        })
        .expect("spawn guard depth thread")
        .join()
        .expect("guard depth thread panicked");
}

#[test]
fn deep_const_expressions_and_delimiters_never_overflow_stack() {
    // Run on a 1 MiB stack (matching Windows' default thread stack) to guarantee bounded frames.
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            // Deep flat unary, binary, cast, method-call, and reference-type chains must bail out
            // of const scrubbing conservatively (`Ok` contract, `RestartNeeded` on edit) without
            // overflowing.
            let deep_unary = format!("const X: bool = {}true;", "! ".repeat(100_000));
            assert!(contract(&deep_unary).is_ok());

            let deep_unary_edited = format!("const X: bool = {}false;", "! ".repeat(100_000));
            assert_eq!(
                check_edit(&deep_unary, &deep_unary_edited),
                GuardOutcome::RestartNeeded
            );

            let deep_binary = format!("const X: i32 = 1{};", " + 1".repeat(100_000));
            assert!(contract(&deep_binary).is_ok());

            let deep_cast = format!("const X: i32 = 1{};", " as i32".repeat(100_000));
            assert!(contract(&deep_cast).is_ok());

            let deep_methods = format!("const X: Foo = Foo::new(){};", ".a()".repeat(100_000));
            assert!(contract(&deep_methods).is_ok());

            let deep_ref_ty = format!("const X: {}i32 = 0;", "& ".repeat(100_000));
            assert!(contract(&deep_ref_ty).is_ok());

            // Deeply nested delimiters must report a depth-limit `GuardError` from `contract` and
            // fall back conservatively to `RestartNeeded` (not `SyntaxError`) from `check_edit`,
            // instead of overflowing recursive walks or `Token::Group` drop.
            let deep_parens = format!(
                "const X: i32 = {}1{};",
                "(".repeat(100_000),
                ")".repeat(100_000)
            );
            assert!(contract(&deep_parens).is_err_and(|e| e.is_depth_limit()));

            let deep_braces_a =
                format!("fn f() {}{}{}", "{".repeat(100_000), "1", "}".repeat(100_000));
            let deep_braces_b =
                format!("fn f() {}{}{}", "{".repeat(100_000), "2", "}".repeat(100_000));
            assert_eq!(
                check_edit("fn f() { 1 }", &deep_braces_a),
                GuardOutcome::RestartNeeded
            );
            assert_eq!(
                check_edit(&deep_braces_a, &deep_braces_b),
                GuardOutcome::RestartNeeded
            );
            // A real syntax error alongside an over-depth file still reports `SyntaxError`.
            assert!(matches!(
                check_edit(&deep_braces_a, "fn f( {"),
                GuardOutcome::SyntaxError(_)
            ));

            // Exact `MAX_PARSE_DEPTH` (128) boundary: height 128 still scrubs, height 129 bails
            // out conservatively to `RestartNeeded`.
            let unary_127_a = format!("const X: bool = {}true;", "! ".repeat(127));
            let unary_127_b = format!("const X: bool = {}false;", "! ".repeat(127));
            assert_eq!(check_edit(&unary_127_a, &unary_127_b), GuardOutcome::Compatible);

            let unary_128_a = format!("const X: bool = {}true;", "! ".repeat(128));
            let unary_128_b = format!("const X: bool = {}false;", "! ".repeat(128));
            assert_eq!(
                check_edit(&unary_128_a, &unary_128_b),
                GuardOutcome::RestartNeeded
            );

            let bin_128_a = format!("const X: i32 = 1{};", " + 1".repeat(127));
            let bin_128_b = format!("const X: i32 = 2{};", " + 2".repeat(127));
            assert_eq!(check_edit(&bin_128_a, &bin_128_b), GuardOutcome::Compatible);

            let bin_129_a = format!("const X: i32 = 1{};", " + 1".repeat(128));
            let bin_129_b = format!("const X: i32 = 2{};", " + 2".repeat(128));
            assert_eq!(
                check_edit(&bin_129_a, &bin_129_b),
                GuardOutcome::RestartNeeded
            );

            // Balanced sibling subtrees and wide arrays stay within the height cap and still scrub.
            let half_a = format!("(1{})", " + 1".repeat(63));
            let half_b = format!("(2{})", " + 2".repeat(63));
            let balanced_a = format!("const X: i32 = {half_a} + {half_a};");
            let balanced_b = format!("const X: i32 = {half_b} + {half_b};");
            assert_eq!(check_edit(&balanced_a, &balanced_b), GuardOutcome::Compatible);

            let wide_a = format!("const X: [i32; 500] = [{}];", vec!["1"; 500].join(", "));
            let wide_b = format!("const X: [i32; 500] = [{}];", vec!["2"; 500].join(", "));
            assert_eq!(check_edit(&wide_a, &wide_b), GuardOutcome::Compatible);

            // Unrelated function body edits in the same file as an over-depth const still patch.
            let over_a = format!(
                "const X: bool = {}true; fn view() -> u32 {{ 1 }}",
                "! ".repeat(128)
            );
            let over_b = format!(
                "const X: bool = {}true; fn view() -> u32 {{ 2 }}",
                "! ".repeat(128)
            );
            assert_eq!(check_edit(&over_a, &over_b), GuardOutcome::Compatible);

            // Delimiter nesting boundary: 128 levels patches normally; 129 levels reports a
            // depth-limit `GuardError` and falls back conservatively to `RestartNeeded`.
            let delim_128_a = format!("fn f() {{{}}}", "(".repeat(127) + "1" + &")".repeat(127));
            let delim_128_b = format!("fn f() {{{}}}", "(".repeat(127) + "2" + &")".repeat(127));
            assert!(contract(&delim_128_a).is_ok());
            assert_eq!(check_edit(&delim_128_a, &delim_128_b), GuardOutcome::Compatible);

            let delim_129_a = format!("fn f() {{{}}}", "(".repeat(128) + "1" + &")".repeat(128));
            let delim_129_b = format!("fn f() {{{}}}", "(".repeat(128) + "2" + &")".repeat(128));
            assert!(contract(&delim_129_a).is_err_and(|e| e.is_depth_limit()));
            assert_eq!(
                check_edit(&delim_129_a, &delim_129_b),
                GuardOutcome::RestartNeeded
            );
        })
        .expect("spawn guard depth test thread")
        .join()
        .expect("guard depth test thread panicked");
}
