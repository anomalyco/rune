use crate::guard::{GuardOutcome, check_edit, contract};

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