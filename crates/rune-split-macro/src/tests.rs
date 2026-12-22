use crate::expand::{expand_split, split_symbol_name};
use crate::tokens::{CachedTemplate, Delim, SpanId, Tok, format_toks, lex_str};

fn expand_str(attr: &str, item: &str) -> Result<String, String> {
    let attr_toks = lex_str(attr).expect("test attr lex");
    let item_toks = lex_str(item).expect("test item lex");
    let tokens = expand_split(&attr_toks, &item_toks).map_err(|e| e.to_string())?;
    let rendered = format_toks(&tokens);
    // Re-lex rendered output to confirm delimiters and literals stay balanced and valid.
    lex_str(&rendered).expect("generated split expansion must re-lex cleanly");
    Ok(rendered)
}

fn sym_for(
    logical: &str,
    override_sym: Option<&str>,
    fn_ident: &str,
    args: &[&str],
    ret: &str,
) -> String {
    let parsed_args: Vec<Vec<Tok>> = args.iter().map(|s| lex_str(s).unwrap()).collect();
    let arg_refs: Vec<&[Tok]> = parsed_args.iter().map(Vec::as_slice).collect();
    let parsed_ret = lex_str(ret).unwrap();
    split_symbol_name(logical, override_sym, fn_ident, &arg_refs, &parsed_ret)
}

#[test]
fn default_logical_name_uses_fn_ident_and_deterministic_hash() {
    let sym = sym_for("open_editor", None, "open_editor", &["u32"], "String");
    assert!(sym.starts_with("__rune_split_impl_open_editor_open_editor_"));
    assert_eq!(
        sym.len(),
        "__rune_split_impl_open_editor_open_editor_".len() + 8
    );

    let out = expand_str(
        "",
        r#"
        pub async fn open_editor(id: u32) -> String {
            format!("{id}")
        }
        "#,
    )
    .expect("expansion should succeed");

    assert!(out.contains("Result < String , :: rune :: split :: SplitError >"));
    assert!(out.contains(":: rune :: split :: hook :: dispatch (\"open_editor\""));
    assert!(out.contains(".rune_split_points"));
    assert!(out.contains("__rune_split_guard_"));
    assert!(out.contains(&sym));
    assert!(out.contains(&format!("b\"{sym}\\topen_editor\\n\"")));
    assert!(out.contains(
        ":: rune :: split :: loader :: __call_async_split_args ::< (u32 ,) , String > (\"open_editor\""
    ));
}

#[test]
fn explicit_logical_name_and_unit_return() {
    let sym = sym_for("feature/charts", None, "build_chart", &[], "()");
    assert!(sym.starts_with("__rune_split_impl_feature_charts_build_chart_"));

    let out = expand_str("\"feature/charts\"", "async fn build_chart() {}")
        .expect("expansion should succeed");

    assert!(out.contains("Result < () , :: rune :: split :: SplitError >"));
    assert!(out.contains(&sym));
    assert!(out.contains(&format!("b\"{sym}\\tfeature/charts\\n\"")));
    assert!(out.contains(":: rune :: split :: hook :: dispatch (\"feature/charts\""));
}

#[test]
fn explicit_symbol_option_disambiguates_same_chunk_same_fn() {
    let sym_a = sym_for("shared", Some("mod_a::open"), "open", &[], "()");
    let sym_b = sym_for("shared", Some("mod_b::open"), "open", &[], "()");
    assert_ne!(sym_a, sym_b);
    assert!(sym_a.starts_with("__rune_split_impl_shared_mod_a_open_"));
    assert!(sym_b.starts_with("__rune_split_impl_shared_mod_b_open_"));

    let out_a = expand_str("\"shared\", symbol = \"mod_a::open\"", "async fn open() {}")
        .expect("expansion should succeed");
    let out_b = expand_str("\"shared\", symbol = \"mod_b::open\"", "async fn open() {}")
        .expect("expansion should succeed");
    assert!(out_a.contains(&sym_a));
    assert!(out_b.contains(&sym_b));
    assert!(out_a.contains(":: rune :: split :: hook :: dispatch (\"shared\""));

    let sym_only = expand_str("symbol = \"custom_open\"", "async fn open() {}")
        .expect("expansion should succeed");
    assert!(sym_only.contains("__rune_split_impl_open_custom_open_"));
    assert!(sym_only.contains(":: rune :: split :: hook :: dispatch (\"open\""));
}

#[test]
fn symbol_hashes_prevent_collisions_and_are_deterministic() {
    let a1 = sym_for("a/b", None, "open", &["u32"], "()");
    let a2 = sym_for("a/b", None, "open", &["u32"], "()");
    let b = sym_for("a_b", None, "open", &["u32"], "()");
    let diff_sig = sym_for("a/b", None, "open", &["i64"], "()");
    let diff_ret = sym_for("a/b", None, "open", &["u32"], "String");

    assert_eq!(a1, a2, "symbol generation must be deterministic");
    assert_ne!(a1, b, "raw logical_name differences must hash distinctly");
    assert_ne!(a1, diff_sig, "parameter type differences must hash distinctly");
    assert_ne!(a1, diff_ret, "return type differences must hash distinctly");
}

#[test]
fn handles_mut_destructured_wildcard_and_attr_params() {
    let out = expand_str(
        "\"math\",",
        r#"
        #[doc = "sums"]
        #[inline]
        pub(crate) async fn sum_pair(
            mut acc: i32,
            (a, b): (i32, i32),
            _: u8,
            #[allow(unused)] ref tag: String,
        ) -> i32 {
            acc += a + b;
            acc
        }
        "#,
    )
    .expect("expansion should succeed");

    assert!(out.contains("# [doc = \"sums\"] # [inline]"));
    assert!(out.contains("pub (crate) async fn sum_pair"));
    assert!(out.contains("acc : i32 , __rune_split_arg_1 : (i32 , i32) , __rune_split_arg_2 : u8"));
    assert!(out.contains("# [allow (unused)] __rune_split_arg_3 : String"));
    assert!(out.contains("let mut acc = acc ;"));
    assert!(out.contains("let (a , b) = __rune_split_arg_1 ;"));
    assert!(out.contains("let _ = __rune_split_arg_2 ;"));
    assert!(out.contains("let ref tag = __rune_split_arg_3 ;"));
}

#[test]
fn preserves_body_span_and_supports_raw_strings_and_empty_generics() {
    let body_span = SpanId(42);
    let item = vec![
        Tok::Ident("async".into(), SpanId(1)),
        Tok::Ident("fn".into(), SpanId(2)),
        Tok::Ident("run".into(), SpanId(3)),
        Tok::Punct('<', true, SpanId(4)),
        Tok::Punct('>', false, SpanId(5)),
        Tok::Group(Delim::Paren, Vec::new(), SpanId(6)),
        Tok::Group(Delim::Brace, vec![Tok::Lit("7".into(), SpanId(7))], body_span),
    ];
    let attr = lex_str(r##"r#"lazy/chunk"#, symbol = "k""##).unwrap();
    let expanded = expand_split(&attr, &item).expect("empty generics and raw string should work");
    fn has_span(toks: &[Tok], target: SpanId) -> bool {
        toks.iter().any(|t| {
            t.span() == target || matches!(t, Tok::Group(_, inner, _) if has_span(inner, target))
        })
    }
    assert!(has_span(&expanded, body_span));
    assert!(has_span(&expanded, SpanId(7)));
}

#[test]
fn rejects_non_async_const_unsafe_extern_and_variadic_fns() {
    let err = expand_str("", "fn sync_fn() -> u32 { 1 }").expect_err("non-async fn must fail");
    assert!(err.contains("async fn"));

    let err = expand_str("", "const async fn c() {}").expect_err("const fn must fail");
    assert!(err.contains("const fn"));

    let err = expand_str("", "async unsafe fn u() {}").expect_err("unsafe fn must fail");
    assert!(err.contains("unsafe fn"));

    let err = expand_str("", "async extern \"C\" fn e() {}").expect_err("extern fn must fail");
    assert!(err.contains("extern"));

    let err = expand_str("", "async fn v(x: i32, ...) {}").expect_err("variadic fn must fail");
    assert!(err.contains("variadic"));
}

#[test]
fn rejects_generics_and_where_clauses() {
    let err = expand_str("", "async fn gen<T>(x: T) -> T { x }").expect_err("generic fn must fail");
    assert!(err.contains("generic"));

    let err = expand_str("", "async fn bounded() where u32: Copy {}")
        .expect_err("where clause must fail");
    assert!(err.contains("generic"));
}

#[test]
fn rejects_impl_trait_param_and_return() {
    let err = expand_str("", "async fn f(x: impl Clone) {}").expect_err("impl Trait param must fail");
    assert!(err.contains("impl Trait"));

    let err = expand_str("", "async fn f2(x: Option<Vec<impl Clone>>) {}")
        .expect_err("nested impl Trait param must fail");
    assert!(err.contains("impl Trait"));

    let err = expand_str("", "async fn g() -> impl Clone { 1_u8 }")
        .expect_err("impl Trait return must fail");
    assert!(err.contains("impl Trait"));
}

#[test]
fn rejects_self_receiver_and_bad_attr_args() {
    for sig in [
        "async fn m(&self) {}",
        "async fn m(&mut self) {}",
        "async fn m(&'a self) {}",
        "async fn m(self) {}",
        "async fn m(mut self) {}",
        "async fn m(self: Box<Self>) {}",
    ] {
        let err = expand_str("", sig).expect_err("self receiver must fail");
        assert!(err.contains("self"), "{sig}: {err}");
    }

    for bad_attr in [
        r#""""#,
        r#""bad\nname""#,
        r#"123"#,
        r#""a", "b""#,
        r#""a", unknown = "x""#,
        r#""a", symbol = """#,
        r#""a", symbol = "has space""#,
        r#""a", symbol = "x", symbol = "y""#,
        r#""a" "b""#,
        r#"b"bytes""#,
    ] {
        assert!(
            expand_str(bad_attr, "async fn ok() {}").is_err(),
            "invalid attribute must fail: {bad_attr}"
        );
    }
}

#[test]
fn handles_generic_param_commas_and_braced_const_generic_return() {
    let out = expand_str(
        "\"net\"",
        "pub async fn fetch(x: Result<u32, String>, y: HashMap<String, Vec<u8>>) -> Buf<{4}> { Buf::new() }",
    )
    .expect("generic commas and braced const generic return must succeed");
    assert!(
        out.contains("x : Result < u32 , String >, y : HashMap < String , Vec < u8 >>"),
        "unexpected expansion: {out}"
    );
    assert!(out.contains("Result < Buf < { 4 } > , :: rune :: split :: SplitError >"));
    assert!(out.contains("Buf :: new ()"));

    // Braced const generic in a `where` clause still triggers the generic-fn error cleanly.
    let err = expand_str("", "async fn f() where Foo<{4}>: Bar {}")
        .expect_err("where clause with braced const generic must fail");
    assert!(err.contains("generic"));
}

#[test]
fn canonical_type_spacing_produces_identical_symbol_hashes() {
    let compact = sym_for("c", None, "f", &["Vec<Vec<u8>>", "&&'static str"], "fn(u32)->&str");
    let spaced = sym_for(
        "c",
        None,
        "f",
        &["Vec < Vec < u8 > >", "& & 'static str"],
        "fn (u32) -> & str",
    );
    assert_eq!(compact, spaced);

    let buf_compact = sym_for("c", None, "f", &["Result<u32,String>"], "Buf<{4}>");
    let buf_spaced = sym_for("c", None, "f", &["Result<u32, String>"], "Buf<{ 4 }>");
    assert_eq!(buf_compact, buf_spaced);

    // Distinct nested const generic values still hash distinctly.
    let buf_other = sym_for("c", None, "f", &["Result<u32, String>"], "Buf<{ 8 }>");
    assert_ne!(buf_spaced, buf_other);

    // Multi-byte UTF-8 inside comments/strings in the lexer never panics.
    assert!(lex_str("/* café 🦀 */ async fn f() { let _ = \"naïve\"; }").is_ok());
}

#[test]
fn compile_error_tokens_end_with_semicolon() {
    let err = crate::tokens::MacroError::new(SpanId(9), "boom");
    let toks = crate::tokens::compile_error_tokens(&err);
    assert_eq!(format_toks(&toks), ":: core :: compile_error ! (\"boom\") ;");
    assert!(toks.iter().all(|t| t.span() == SpanId(9)));
}

#[test]
fn omits_redundant_async_braces_and_preserves_body_span_and_inner_attr_safety() {
    let simple = expand_str(
        "\"dashboard\"",
        "pub async fn load() -> PageModule { build_module() }",
    )
    .expect("simple expansion should succeed");
    assert_eq!(simple.matches("async move { build_module () }").count(), 1);
    assert_eq!(
        simple
            .matches("fn __rune_split_body () -> PageModule { build_module () }")
            .count(),
        1
    );
    assert!(!simple.contains("async move { {"));

    let rebind = expand_str("", "async fn add((a, b): (i32, i32)) -> i32 { a + b }")
        .expect("rebind expansion should succeed");
    assert_eq!(
        rebind
            .matches("async move { let (a , b) = __rune_split_arg_0 ; a + b }")
            .count(),
        1
    );
    assert_eq!(
        rebind
            .matches("fn __rune_split_body (__rune_split_arg_0 : (i32 , i32)) -> i32 { let (a , b) = __rune_split_arg_0 ; a + b }")
            .count(),
        1
    );
    assert!(!rebind.contains("async move { {"));

    let inner_attr_no_rebind = expand_str("", "async fn bare() -> i32 { #![allow(unused)] 1 }")
        .expect("inner attr without rebind should succeed");
    assert_eq!(
        inner_attr_no_rebind
            .matches("async move { #! [allow (unused)] 1 }")
            .count(),
        2
    );

    let inner_attr_rebind = expand_str(
        "",
        "async fn with_attr(mut x: i32) -> i32 { #![allow(unused)] x += 1; x }",
    )
    .expect("inner attr with rebind should succeed");
    assert_eq!(
        inner_attr_rebind
            .matches("async move { let mut x = x ; { #! [allow (unused)] x += 1 ; x } }")
            .count(),
        2
    );

    let item_rebind = expand_str(
        "",
        "async fn with_item(mut x: i32) -> i32 { fn x() -> i32 { 1 } x() }",
    )
    .expect("item with rebind should succeed");
    assert_eq!(
        item_rebind
            .matches("async move { let mut x = x ; { fn x () -> i32 { 1 } x () } }")
            .count(),
        1
    );
    assert_eq!(
        item_rebind
            .matches("fn __rune_split_body (x : i32) -> i32 { let mut x = x ; { fn x () -> i32 { 1 } x () } }")
            .count(),
        1
    );

    let const_expr = expand_str("", "async fn with_const(mut x: i32) -> i32 { const { 1 } + x }")
        .expect("const expr with rebind should succeed");
    assert_eq!(
        const_expr
            .matches("async move { let mut x = x ; const { 1 } + x }")
            .count(),
        1
    );
    assert_eq!(
        const_expr
            .matches("fn __rune_split_body (x : i32) -> i32 { let mut x = x ; const { 1 } + x }")
            .count(),
        1
    );

    let weak_kw = expand_str("", "async fn with_union(mut union: i32) -> u32 { union as u32 }")
        .expect("weak keyword with rebind should succeed");
    assert_eq!(
        weak_kw
            .matches("async move { let mut union = union ; union as u32 }")
            .count(),
        1
    );
    assert_eq!(
        weak_kw
            .matches("fn __rune_split_body (union : i32) -> u32 { let mut union = union ; union as u32 }")
            .count(),
        1
    );

    let body_span = SpanId(99);
    let item = vec![
        Tok::Ident("async".into(), SpanId(1)),
        Tok::Ident("fn".into(), SpanId(2)),
        Tok::Ident("run".into(), SpanId(3)),
        Tok::Group(Delim::Paren, Vec::new(), SpanId(4)),
        Tok::Group(Delim::Brace, lex_str("build_module()").unwrap(), body_span),
    ];
    let expanded = expand_split(&[], &item).expect("span expansion should succeed");
    fn count_flat_span_bodies(toks: &[Tok], target: SpanId) -> usize {
        let mut count = 0;
        for tok in toks {
            if let Tok::Group(Delim::Brace, inner, sid) = tok
                && *sid == target
                && !matches!(inner.as_slice(), [Tok::Group(Delim::Brace, _, _)])
            {
                count += 1;
            }
            if let Tok::Group(_, inner, _) = tok {
                count += count_flat_span_bodies(inner, target);
            }
        }
        count
    }
    assert_eq!(count_flat_span_bodies(&expanded, body_span), 2);
}

#[test]
fn cached_template_reuses_lexed_tokens_and_is_send_sync() {
    fn assert_send_sync<T: Send + Sync + 'static>() {}
    assert_send_sync::<CachedTemplate>();
    assert_send_sync::<std::sync::OnceLock<Vec<Tok>>>();

    static TMPL: CachedTemplate = CachedTemplate::new("let $name = $val;");
    let first = TMPL.tokens();
    let second = TMPL.tokens();
    assert!(core::ptr::eq(first.as_ptr(), second.as_ptr()));
    assert_eq!(first.len(), second.len());

    let a = TMPL.expand(&[
        ("name", &[Tok::Ident("x".into(), SpanId::default())]),
        ("val", &[Tok::Lit("1".into(), SpanId::default())]),
    ]);
    let b = TMPL.expand(&[
        ("name", &[Tok::Ident("y".into(), SpanId::default())]),
        ("val", &[Tok::Lit("2".into(), SpanId::default())]),
    ]);
    assert_eq!(format_toks(&a), "let x = 1 ;");
    assert_eq!(format_toks(&b), "let y = 2 ;");
}

#[test]
fn preserves_inner_block_for_qualified_fn_and_macros_after_rebinds() {
    let cases = [
        (
            "async fn f(mut x: i32) -> i32 { async unsafe fn x() -> i32 { 1 } unsafe { x().await } }",
            "async move { let mut x = x ; { async unsafe fn x () -> i32 { 1 } unsafe { x () . await } } }",
        ),
        (
            r#"async fn f(mut x: i32) -> i32 { async extern "Rust" fn x() -> i32 { 1 } x().await }"#,
            r#"async move { let mut x = x ; { async extern "Rust" fn x () -> i32 { 1 } x () . await } }"#,
        ),
        (
            r#"async fn f(mut x: i32) -> i32 { async unsafe extern "C" fn x() -> i32 { 1 } unsafe { x().await } }"#,
            r#"async move { let mut x = x ; { async unsafe extern "C" fn x () -> i32 { 1 } unsafe { x () . await } } }"#,
        ),
        (
            "async fn f(mut x: i32) -> i32 { define_x!(); x }",
            "async move { let mut x = x ; { define_x ! () ; x } }",
        ),
        (
            "async fn f(mut x: i32) -> i32 { ::pkg::define_x! {} x }",
            "async move { let mut x = x ; { :: pkg :: define_x ! {} x } }",
        ),
        (
            r#"async fn f((x, _): (i32, i32)) -> String { format!("{x}") }"#,
            r#"async move { let (x , _) = __rune_split_arg_0 ; { format ! ("{x}") } }"#,
        ),
        (
            "async fn f(mut x: i32) -> bool { x != 0 }",
            "async move { let mut x = x ; x != 0 }",
        ),
    ];
    for (item, expected) in cases {
        let out = expand_str("", item).expect("expansion should succeed");
        assert_eq!(out.matches(expected).count(), 2, "for item: {item}\n{out}");
    }

    let macro_no_rebind = expand_str("", r#"async fn f(id: u32) -> String { format!("{id}") }"#)
        .expect("tail macro without rebind should succeed");
    assert_eq!(
        macro_no_rebind
            .matches(r#"async move { format ! ("{id}") }"#)
            .count(),
        2
    );
    assert!(!macro_no_rebind.contains("async move { {"));

    let sync_qualified = expand_str(
        "",
        r#"async fn f(mut x: i32) -> i32 { const extern "C" fn x() -> i32 { 1 } x() }"#,
    )
    .expect("sync qualified fn should succeed");
    assert_eq!(
        sync_qualified
            .matches(
                r#"async move { let mut x = x ; { const extern "C" fn x () -> i32 { 1 } x () } }"#,
            )
            .count(),
        1
    );
    assert_eq!(
        sync_qualified
            .matches(
                r#"fn __rune_split_body (x : i32) -> i32 { let mut x = x ; { const extern "C" fn x () -> i32 { 1 } x () } }"#,
            )
            .count(),
        1
    );
}

#[test]
fn sync_macro_free_bodies_use_direct_out_pointer_abi() {
    let zero = expand_str(
        "\"dashboard\"",
        "pub async fn load() -> PageModule { build_module() }",
    )
    .expect("zero-arg sync expansion should succeed");
    assert!(zero.contains("__rune_split_out : * mut :: core :: ffi :: c_void"));
    assert!(zero.contains("-> * mut :: core :: ffi :: c_void"));
    assert!(
        zero.contains("__rune_split_out . cast ::< PageModule > () . write (__rune_split_val)")
    );
    assert!(zero.contains(":: rune :: split :: loader :: __call_sync_split ::< PageModule >"));
    assert!(!zero.contains("__call_sync_split_args"));
    assert!(!zero.contains("Box :: pin"));
    assert!(!zero.contains("Box :: from_raw"));
    assert!(zero.contains("__rune_split_body ()"));
    assert!(!zero.contains("move || ->"));
    assert!(!zero.contains("dyn :: core :: future :: Future"));

    let unit = expand_str("\"init\"", "async fn init() { register(); }")
        .expect("unit sync expansion should succeed");
    assert!(unit.contains("fn __rune_split_body () { register () ; }"));
    assert!(!unit.contains("fn __rune_split_body () -> ()"));
    assert!(unit.contains(":: rune :: split :: loader :: __call_sync_split ::< () >"));
    assert!(!unit.contains("Box :: pin"));

    let single = expand_str("\"math\"", "async fn inc(x: i32) -> i32 { x + 1 }")
        .expect("single-arg sync expansion should succeed");
    assert!(single.contains("__rune_split_args : * mut :: core :: ffi :: c_void"));
    assert!(single.contains("__SyncSplitFrame < (i32 ,) , i32 >>"));
    assert!(
        single.contains("(& raw const (* __rune_split_frame) . args) . read () . assume_init ()")
    );
    assert!(single.contains("(& raw mut (* __rune_split_frame) . out) . write"));
    assert!(
        single.contains(":: rune :: split :: loader :: __call_sync_split_args ::< (i32 ,) , i32 >")
    );
    assert!(!single.contains("Box :: pin"));
    assert!(single.contains("let (__rune_split_arg_0 ,) : (i32 ,) = unsafe"));
    assert!(single.contains("__rune_split_body (__rune_split_arg_0 ,)"));
    assert!(!single.contains("Box :: new"));

    let multi = expand_str("\"math\"", "async fn add(a: i32, b: i32) -> i32 { a + b }")
        .expect("multi-arg sync expansion should succeed");
    assert!(multi.contains("__call_sync_split_args ::< (i32 , i32 ,) , i32 >"));
    assert!(!multi.contains("Box :: pin"));

    for item in [
        "async fn pick(flag: bool) -> i32 { if flag { return 1; } 2 }",
        "async fn make() -> fn(i32) -> i32 { let _ = async { 42 }; |x| { return x + 1; } }",
        r#"async fn label() -> &'static str { "not.await!really" }"#,
        "async fn raw_field(s: Foo) -> u32 { s.r#await }",
        "async fn unary_not(flag: bool) -> bool { !flag }",
        "async fn if_not_call() -> bool { if !foo() { true } else { false } }",
        "async fn if_not_group(a: bool, b: bool) -> bool { if !(a && b) { true } else { false } }",
        "async fn return_not_block(x: bool) -> bool { return !{ x }; }",
        "async fn not_eq(a: u32, b: u32) -> bool { a != b }",
        "async fn leading_not_group(a: bool, b: bool) -> bool { !(a && b) }",
        "async fn bool_or_not(a: bool, b: bool) -> bool { a || !b }",
    ] {
        let out = expand_str("\"c\"", item).expect("sync edge case should succeed");
        assert!(out.contains("__call_sync_split"), "expected sync ABI for: {item}\n{out}");
        assert!(!out.contains("Box :: pin"), "unexpected Box::pin for: {item}\n{out}");
    }
}

#[test]
fn await_macro_and_never_return_bodies_keep_boxed_future_abi() {
    for item in [
        "async fn direct() -> u32 { fetch().await }",
        "async fn nested() -> u32 { ({ [fetch().await][0] }) }",
        "async fn inner_async() -> u32 { let _ = async { fetch().await }; 1 }",
        r#"async fn mac(id: u32) -> String { format!("{id}") }"#,
        "async fn nested_mac() -> Vec<u32> { (vec![1, 2]) }",
        "async fn vec_mac() -> Vec<u32> { vec![1] }",
        "async fn call_mac(x: u32) -> u32 { foo!(x) }",
        "async fn spaced_mac(x: u32) -> u32 { foo ! (x) }",
        "async fn path_mac(x: u32) -> u32 { a::b!(x) }",
        "async fn decl_mac() -> u32 { macro_rules! m { () => {} } 1 }",
        "async fn inner_attr() -> u32 { #![allow(dead_code)] 1 }",
        "async fn raw_kw_mac(x: u32) -> u32 { r#if!(x) }",
        "async fn try_mac(x: u32) -> u32 { try!(x) }",
        "async fn halt() -> ! { loop {} }",
    ] {
        let out = expand_str("\"c\"", item).expect("async fallback should succeed");
        assert!(out.contains("Box :: pin"), "expected boxed ABI for: {item}\n{out}");
        assert!(out.contains("__call_async_split"), "expected async ABI for: {item}\n{out}");
        assert!(!out.contains("__call_sync_split"), "unexpected sync ABI for: {item}\n{out}");
        assert!(!out.contains("fn __rune_split_body"), "unexpected sync helper fn for: {item}\n{out}");
        assert!(out.contains("fn __rune_split_async_body"), "missing async helper fn for: {item}\n{out}");
        assert!(!out.contains("Box :: new"), "unexpected outer Box::new for: {item}\n{out}");
        assert!(!out.contains("Box :: into_raw"), "unexpected Box::into_raw for: {item}\n{out}");
        assert!(!out.contains("Box :: from_raw"), "unexpected Box::from_raw for: {item}\n{out}");
    }
}

#[test]
fn sync_split_isolates_param_names_unsafe_lint_and_lifetimes() {
    let shadowed = expand_str(
        "\"c\"",
        "async fn f(__rune_split_frame: u32, __rune_split_out: u32, __rune_split_import: u32) -> u32 { __rune_split_frame }",
    )
    .expect("shadowed param names should expand cleanly");
    let body_pos = shadowed
        .find("fn __rune_split_body")
        .expect("missing sibling body helper");
    let extern_pos = shadowed
        .find("pub unsafe extern \"C\" fn __rune_split_impl_")
        .expect("missing exported shim");
    assert!(body_pos < extern_pos, "body helper must be a sibling before the unsafe shim");
    // Ensure the attribute block immediately ahead of `fn __rune_split_body` does not allow unsafe.
    let guard_end = shadowed[..body_pos]
        .rfind("static __RUNE_SPLIT_UNIQUE_GUARD")
        .expect("missing unique guard");
    assert!(!shadowed[guard_end..body_pos].contains("unsafe_code"));
    // Unpacking inside the unsafe shim must use strictly positional synthetic bindings.
    let shim = &shadowed[extern_pos..];
    assert!(shim.contains("let (__rune_split_arg_0 , __rune_split_arg_1 , __rune_split_arg_2 ,)"));
    assert!(shim.contains("__rune_split_body (__rune_split_arg_0 , __rune_split_arg_1 , __rune_split_arg_2 ,)"));
    assert!(!shim.contains("let (__rune_split_frame"));
    assert!(!shim.contains("let (__rune_split_out"));
    // Import block in the wrapper stays scoped to the 3rd arg so `(__rune_split_import,)` binds param.
    assert!(shadowed.contains("(__rune_split_frame , __rune_split_out , __rune_split_import ,) , { unsafe extern \"C\""));

    let zero = expand_str("\"c\"", "async fn g() -> u32 { 7 }")
        .expect("zero-arg isolation should succeed");
    let z_body = zero.find("fn __rune_split_body () -> u32 { 7 }").expect("missing 0-arg helper");
    let z_extern = zero.find("pub unsafe extern \"C\" fn").expect("missing 0-arg shim");
    assert!(z_body < z_extern);
    let z_guard = zero[..z_body].rfind("static __RUNE_SPLIT_UNIQUE_GUARD").unwrap();
    assert!(!zero[z_guard..z_body].contains("unsafe_code"));

    let borrowed = expand_str("\"c\"", "async fn borrow(x: &str) -> &str { x }")
        .expect("elided lifetime signature should succeed");
    assert!(borrowed.contains("fn __rune_split_body (x : & str) -> & str { x }"));
}

#[test]
fn invisible_group_before_bang_stays_boxed_and_macro_rules_ne_stays_sync() {
    let (attr, sp) = (lex_str("\"c\"").expect("attr lex"), SpanId::default());
    let mut item = lex_str("async fn forwarded() -> u32").expect("header lex");
    let path_frag = Tok::Group(Delim::None, lex_str("foo").expect("path lex"), sp);
    item.push(Tok::Group(Delim::Brace, vec![path_frag, Tok::Punct('!', false, sp), Tok::Group(Delim::Paren, Vec::new(), sp)], sp));
    let expanded = format_toks(&expand_split(&attr, &item).expect("forwarded expansion"));
    assert!(expanded.contains("Box :: pin"), "expected boxed ABI:\n{expanded}");
    assert!(!expanded.contains("__call_sync_split"), "unexpected sync ABI:\n{expanded}");

    let mut ne_item = lex_str("async fn forwarded_ne(v: u32) -> bool").expect("header lex");
    let expr_frag = Tok::Group(Delim::None, lex_str("v").expect("expr lex"), sp);
    ne_item.push(Tok::Group(Delim::Brace, vec![expr_frag, Tok::Punct('!', true, sp), Tok::Punct('=', false, sp), Tok::Lit("0".to_owned(), sp)], sp));
    let ne_out = format_toks(&expand_split(&attr, &ne_item).expect("ne expansion"));
    assert!(ne_out.contains("__call_sync_split"), "expected sync ABI:\n{ne_out}");

    let kw_ne = expand_str("\"c\"", "async fn mr(macro_rules: u32, value: u32) -> bool { macro_rules != value }")
        .expect("macro_rules != value should succeed");
    assert!(kw_ne.contains("__call_sync_split"), "expected sync ABI:\n{kw_ne}");
}

#[test]
fn async_bodies_use_stack_frames_shared_futures_and_isolated_helper() {
    let zero = expand_str("\"page\"", "pub async fn fetch_page() -> PageModule { load().await }")
        .expect("zero-arg async expansion should succeed");
    assert!(zero.contains("__rune_split_out : * mut :: core :: ffi :: c_void"));
    assert!(zero.contains("-> * mut :: core :: ffi :: c_void"));
    assert!(zero.contains(
        "fn __rune_split_async_body () -> :: rune :: split :: loader :: __BoxedSplitFuture < PageModule > { :: std :: boxed :: Box :: pin (async move { load () . await }) }"
    ));
    assert!(zero.contains(
        "__rune_split_out . cast ::< :: rune :: split :: loader :: __BoxedSplitFuture < PageModule > > () . write (__rune_split_val)"
    ));
    assert!(zero.contains(":: rune :: split :: loader :: __call_async_split ::< PageModule > (\"page\""));
    assert!(!zero.contains("__call_async_split_args"));
    assert!(!zero.contains("Box :: new"));
    assert!(!zero.contains("Box :: into_raw"));
    assert!(!zero.contains("Box :: from_raw"));
    assert!(!zero.contains("ensure_loaded"));
    assert!(!zero.contains("as * mut"));

    let unit = expand_str("\"sync\"", "async fn sync_now() { flush().await; }")
        .expect("unit async expansion should succeed");
    assert!(unit.contains(
        "fn __rune_split_async_body () -> :: rune :: split :: loader :: __BoxedSplitFuture < () > { :: std :: boxed :: Box :: pin (async move { flush () . await ; }) }"
    ));
    assert!(unit.contains(":: rune :: split :: loader :: __call_async_split ::< () > (\"sync\""));

    let single = expand_str("\"items\"", "async fn load_item(id: u32) -> String { format!(\"{id}\") }")
        .expect("single-arg async expansion should succeed");
    assert!(single.contains("__rune_split_args : * mut :: core :: ffi :: c_void"));
    assert!(single.contains(
        "__SyncSplitFrame < (u32 ,) , :: rune :: split :: loader :: __BoxedSplitFuture < String > >>"
    ));
    assert!(
        single.contains("(& raw const (* __rune_split_frame) . args) . read () . assume_init ()")
    );
    assert!(single.contains("(& raw mut (* __rune_split_frame) . out) . write"));
    assert!(single.contains("let (__rune_split_arg_0 ,) : (u32 ,) = unsafe"));
    assert!(single.contains("__rune_split_async_body (__rune_split_arg_0 ,)"));
    assert!(single.contains(
        ":: rune :: split :: loader :: __call_async_split_args ::< (u32 ,) , String > (\"items\""
    ));
    assert!(!single.contains("Box :: new"));
    assert!(!single.contains("Box :: into_raw"));
    assert!(!single.contains("Box :: from_raw"));
    assert!(!single.contains("as * mut"));

    let multi = expand_str(
        "\"math\"",
        "async fn combine(mut a: i32, b: String) -> i32 { a += step().await; a + b.len() as i32 }",
    )
    .expect("multi-arg mut async expansion should succeed");
    assert!(multi.contains(
        "fn __rune_split_async_body (a : i32 , b : String) -> :: rune :: split :: loader :: __BoxedSplitFuture < i32 >"
    ));
    assert!(multi.contains("let mut a = a ;"));
    assert!(multi.contains("__call_async_split_args ::< (i32 , String ,) , i32 >"));
    assert!(multi.contains("__rune_split_async_body (__rune_split_arg_0 , __rune_split_arg_1 ,)"));

    let shadowed = expand_str(
        "\"c\"",
        "async fn f(__rune_split_frame: u32, __rune_split_out: u32, __rune_split_args: u32, __rune_split_import: u32) -> u32 { step().await; __rune_split_frame }",
    )
    .expect("shadowed async param names should expand cleanly");
    let body_pos = shadowed
        .find("fn __rune_split_async_body")
        .expect("missing async sibling body helper");
    let extern_pos = shadowed
        .find("pub unsafe extern \"C\" fn __rune_split_impl_")
        .expect("missing exported async shim");
    assert!(body_pos < extern_pos, "async helper must precede the unsafe shim");
    let guard_end = shadowed[..body_pos]
        .rfind("static __RUNE_SPLIT_UNIQUE_GUARD")
        .expect("missing unique guard");
    assert!(!shadowed[guard_end..body_pos].contains("unsafe_code"));
    let shim = &shadowed[extern_pos..];
    assert!(shim.contains(
        "let (__rune_split_arg_0 , __rune_split_arg_1 , __rune_split_arg_2 , __rune_split_arg_3 ,)"
    ));
    assert!(shim.contains(
        "__rune_split_async_body (__rune_split_arg_0 , __rune_split_arg_1 , __rune_split_arg_2 , __rune_split_arg_3 ,)"
    ));
    assert!(!shim.contains("let (__rune_split_frame"));
    assert!(!shim.contains("let (__rune_split_out"));
    assert!(!shim.contains("let (__rune_split_args"));
    assert!(shadowed.contains(
        "(__rune_split_frame , __rune_split_out , __rune_split_args , __rune_split_import ,) , { unsafe extern \"C\""
    ));
}
