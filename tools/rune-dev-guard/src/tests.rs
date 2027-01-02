use super::*;

#[test]
fn compatible_bodies_but_not_state_or_boundary_changes() {
    let base = "struct S { a: u32, b: u32 } fn view(s: &S) -> u32 { s.a + 1 } fn main() { let s = S { a: 1, b: 2 }; }";
    assert_eq!(contract(base).unwrap(), contract(&base.replace("s.a + 1", "s.b + 20")).unwrap());
    for edit in [
        base.replace("a: u32, b: u32", "b: u32, a: u32"),
        base.replace("s: &S", "s: &mut S"),
        base.replace("a: 1", "a: 9"),
        base.replace("s.a + 1", "static X: u32 = 3; s.a + X"),
        base.replace("s.a + 1", "mystery!(s)"),
    ] {
        assert_ne!(contract(base).unwrap(), contract(&edit).unwrap());
    }
}

#[test]
fn nested_types_and_impls_cannot_change() {
    let base = "fn view() { struct S { x: u32 } } impl T for S { fn init() -> u32 { 1 } }";
    assert_ne!(contract(base).unwrap(), contract(&base.replace("x: u32", "x: f32")).unwrap());
    assert_ne!(contract(base).unwrap(), contract(&base.replace("{ 1 }", "{ 2 }")).unwrap());
    assert!(contract("fn view( {").is_err());
}

#[test]
fn inherent_method_bodies_patch_but_headers_and_signatures_do_not() {
    let base = "struct S; impl S { const N: usize = 1; fn title(&self) -> &'static str { \"Home\" } } struct Buf([u8; S::N]);";
    assert_eq!(contract(base).unwrap(), contract(&base.replace("\"Home\"", "\"Start\"")).unwrap());
    for edit in [
        base.replace("&self", "&mut self"),
        base.replace("impl S", "impl<X> S"),
        base.replace("N: usize = 1", "N: usize = 2"),
        base.replace("\"Home\"", "{ static X: &str = \"Start\"; X }"),
    ] {
        assert_ne!(contract(base).unwrap(), contract(&edit).unwrap());
    }
    for kept in [
        "impl S { const fn n() -> usize { 1 } }",
        "impl S { #[persistent] fn n() -> usize { 1 } }",
        "#[persistent] impl S { fn n() -> usize { 1 } }",
        "impl T for S { fn n() -> usize { 1 } }",
        "impl T for S { const PAD: f32 = 12.0; }",
    ] {
        assert_ne!(
            contract(kept).unwrap(),
            contract(&kept.replace("{ 1 }", "{ 2 }").replace("12.0", "16.0")).unwrap()
        );
    }
}

#[test]
fn inherent_method_named_main_patches_while_free_main_does_not() {
    let base = "struct Layout; impl Layout { fn main(&self) -> &'static str { \"Home\" } } struct App; impl App { fn main() -> u32 { 1 } } fn main() { let x = 1; }";
    assert_eq!(contract(base).unwrap(), contract(&base.replace("\"Home\"", "\"Start\"")).unwrap());
    assert_eq!(contract(base).unwrap(), contract(&base.replace("{ 1 }", "{ 2 }")).unwrap());
    assert_ne!(contract(base).unwrap(), contract(&base.replace("let x = 1;", "let x = 2;")).unwrap());
    assert_ne!(contract(base).unwrap(), contract(&base.replace("\"Home\"", "{ static X: &str = \"Start\"; X }")).unwrap());
    for kept in [
        "impl Layout { const fn main() -> usize { 1 } }",
        "impl Layout { #[persistent] fn main(&self) -> usize { 1 } }",
        "#[persistent] impl Layout { fn main(&self) -> usize { 1 } }",
        "impl T for Layout { fn main(&self) -> usize { 1 } }",
    ] {
        assert_ne!(contract(kept).unwrap(), contract(&kept.replace("{ 1 }", "{ 2 }")).unwrap());
    }
}

#[test]
fn const_function_bodies_are_layout_contracts() {
    for layout in ["struct S { buf: [u8; cap()] }", "const N: usize = cap(); struct S { buf: [u8; N] }"] {
        let base = format!("const fn cap() -> usize {{ 8 }} {layout} fn view() {{}}");
        assert_ne!(contract(&base).unwrap(), contract(&base.replace("{ 8 }", "{ 16 }")).unwrap());
    }
}

#[test]
fn unknown_attributes_keep_bodies_but_inert_attributes_allow_edits() {
    for attribute in ["#[persistent]", "#[some::macro_attr]", "#[cfg_attr(feature = \"x\", persistent)]"] {
        let base = format!("{attribute} fn view() {{ let n = 1; }}");
        assert_ne!(contract(&base).unwrap(), contract(&base.replace("n = 1", "n = 2")).unwrap());
    }
    let base = "#[doc = \"view\"] #[inline(never)] #[cold] #[allow(unused)] fn view() { let n = 1; }";
    assert_eq!(contract(base).unwrap(), contract(&base.replace("n = 1", "n = 2")).unwrap());
    assert_ne!(contract(base).unwrap(), contract(&base.replace("inline(never)", "inline(always)")).unwrap());
}

#[test]
fn macro_arguments_cannot_hide_persistent_contracts() {
    for body in [
        "vec![{ static X: u32 = 1; X }]",
        "format!(\"{}\", { struct S { x: u32 } 1 })",
        "vec![unknown!(1)]",
    ] {
        let base = format!("fn view() {{ {body}; }}");
        assert_ne!(
            contract(&base).unwrap(),
            contract(&base.replace("u32", "f32").replace("unknown!(1)", "unknown!(2)")).unwrap()
        );
    }
    assert_eq!(
        contract("fn view() { vec![1, 2]; }").unwrap(),
        contract("fn view() { vec![3; 4]; }").unwrap()
    );
}

#[test]
fn value_only_const_edits_patch_for_primitives_strings_arrays_tuples_and_constructors() {
    let cases = [
        ("pub const PAD: f32 = 12.0;", "pub const PAD: f32 = 16.0;"),
        ("pub const OFFSET: f32 = 12.0;", "pub const OFFSET: f32 = -8.5;"),
        ("pub const ACCENT: &str = \"#1264A3\";", "pub const ACCENT: &str = \"#E04F5F\";"),
        ("pub const TITLE: &'static str = \"Inbox\";", "pub const TITLE: &'static str = \"Home\";"),
        ("pub const BG: [f32; 4] = [0.1, 0.2, 0.3, 1.0];", "pub const BG: [f32; 4] = [0.9, 0.8, 0.7, 1.0];"),
        ("pub const RGBA: [u8; 4] = [18, 100, 163, 255];", "pub const RGBA: [u8; 4] = [255, 0, 128, 255];"),
        ("pub const TABS: [&str; 3] = [\"A\", \"B\", \"C\"];", "pub const TABS: [&str; 3] = [\"X\", \"Y\", \"Z\"];"),
        ("pub const TAGS: &[&str] = &[\"a\", \"b\"];", "pub const TAGS: &[&str] = &[\"a\", \"b\", \"c\"];"),
        ("pub const SIZE: (f32, f32) = (800.0, 600.0);", "pub const SIZE: (f32, f32) = (1024.0, 720.0);"),
        ("const COLS: usize = 3; fn view() -> usize { COLS }", "const COLS: usize = 4; fn view() -> usize { COLS }"),
        ("const LIMIT: u32 = 10; fn view() -> u32 { LIMIT }", "const LIMIT: u32 = 25; fn view() -> u32 { LIMIT }"),
        ("const ENABLED: bool = true; fn view() -> bool { ENABLED }", "const ENABLED: bool = false; fn view() -> bool { ENABLED }"),
        ("pub const ACCENT: Color = Color::hex(0x1264A3);", "pub const ACCENT: Color = Color::hex(0xFF5500);"),
        ("pub const RED: Color = Color { r: 0.92, g: 0.34, b: 0.34, a: 1.0 };", "pub const RED: Color = Color { r: 0.20, g: 0.80, b: 0.40, a: 1.0 };"),
        ("const STYLE: TextStyle = TextStyle::new(15.0, 640.0).lh(22.0);", "const STYLE: TextStyle = TextStyle::new(18.0, 700.0).lh(26.0);"),
        ("pub const SHIFT: Vec2 = Vec2::new(12.0, -4.0);", "pub const SHIFT: Vec2 = Vec2::new(-8.5, 6.0);"),
        ("pub const PT: Pt = Pt { x: -1, y: 2 };", "pub const PT: Pt = Pt { x: 3, y: -4 };"),
        ("pub const EXPR: Vec2 = Vec2::new(-(1.0 + 2.0), 0.0);", "pub const EXPR: Vec2 = Vec2::new(-(3.0 + 4.0), 1.0);"),
        ("pub const MASK: Flags = Flags(!0x01);", "pub const MASK: Flags = Flags(!0x02);"),
        ("struct Theme; impl Theme { pub const ACCENT: &str = \"#1264A3\"; pub const PAD: f32 = 8.0; }", "struct Theme; impl Theme { pub const ACCENT: &str = \"#00AA88\"; pub const PAD: f32 = 12.0; }"),
        ("fn view() -> f32 { const PAD: f32 = 8.0; PAD }", "fn view() -> f32 { const PAD: f32 = 16.0; PAD }"),
        ("#[doc = \"spacing\"] #[allow(dead_code)] pub const GAP: f32 = 4.0;", "#[doc = \"spacing\"] #[allow(dead_code)] pub const GAP: f32 = 8.0;"),
    ];
    for (before, after) in cases {
        assert_eq!(
            contract(before).unwrap(),
            contract(after).unwrap(),
            "expected value-only const edit to patch:\n  before: {before}\n  after:  {after}"
        );
    }
}

#[test]
fn const_type_visibility_signature_and_layout_changes_still_restart() {
    let cases = [
        // Type, visibility, name, or array-length changes
        ("const PAD: f32 = 12.0;", "const PAD: f64 = 12.0;"),
        ("const PAD: f32 = 12.0;", "pub const PAD: f32 = 12.0;"),
        ("const PAD: f32 = 12.0;", "const GAP: f32 = 12.0;"),
        ("pub const BG: [f32; 4] = [0.0; 4];", "pub const BG: [f32; 3] = [0.0; 3];"),
        // Array length and const-generic uses in types
        ("const N: usize = 8; struct S { buf: [u8; N] }", "const N: usize = 16; struct S { buf: [u8; N] }"),
        ("const N: usize = 8; struct S { items: ArrayVec<u8, N> }", "const N: usize = 16; struct S { items: ArrayVec<u8, N> }"),
        ("const N: usize = 8; fn make() -> [u8; N] { [0; N] }", "const N: usize = 16; fn make() -> [u8; N] { [0; N] }"),
        // Transitive const chain into a layout
        ("const A: usize = 4; const B: usize = A * 2; struct S { buf: [u8; B] }", "const A: usize = 8; const B: usize = A * 2; struct S { buf: [u8; B] }"),
        // Enum discriminants and #[repr]
        ("const TAG: u8 = 1; #[repr(u8)] enum E { A = TAG, B = 2 }", "const TAG: u8 = 3; #[repr(u8)] enum E { A = TAG, B = 2 }"),
        ("#[repr(align(8))] struct S { x: u32 }", "#[repr(align(16))] struct S { x: u32 }"),
        // Used in const fn, static, or main()
        ("const N: usize = 8; const fn cap() -> usize { N }", "const N: usize = 16; const fn cap() -> usize { N }"),
        ("const PAD: f32 = 12.0; static DEFAULT: f32 = PAD;", "const PAD: f32 = 16.0; static DEFAULT: f32 = PAD;"),
        ("const W: f32 = 800.0; fn main() { let _ = W; }", "const W: f32 = 900.0; fn main() { let _ = W; }"),
        // Local const used in local struct layout inside fn body
        ("fn view() { const N: usize = 4; struct Local { buf: [u8; N] } }", "fn view() { const N: usize = 8; struct Local { buf: [u8; N] } }"),
        // Non-pure initializer or unknown attribute or unnamed const
        ("const PAD: f32 = 12.0;", "const PAD: f32 = { static X: u32 = 1; 12.0 };"),
        ("#[cfg(feature = \"a\")] const PAD: f32 = 12.0;", "#[cfg(feature = \"a\")] const PAD: f32 = 16.0;"),
        ("const _: usize = 1;", "const _: usize = 2;"),
        // Constructor call changed (not just literal leaf) or repeat length changed
        ("pub const ACCENT: Color = Color::hex(0x1264A3);", "pub const ACCENT: Color = Color::rgb(1.0, 0.0, 0.0);"),
        ("pub const S: Holder = Holder { buf: [0u8; 4] };", "pub const S: Holder = Holder { buf: [0u8; 8] };"),
        ("pub const MASK: Flags = Flags(!0x01);", "pub const MASK: Flags = Flags(0x01);"),
        // Visible const-generic scalar in single-file mode (could be used in [T; N] in another file)
        ("pub const MAX_ITEMS: usize = 8;", "pub const MAX_ITEMS: usize = 16;"),
        ("pub const TAG: u8 = 1;", "pub const TAG: u8 = 2;"),
        ("mod child; const MAX_ITEMS: usize = 8;", "mod child; const MAX_ITEMS: usize = 16;"),
        // Static edits always restart
        ("static PAD: f32 = 12.0;", "static PAD: f32 = 16.0;"),
    ];
    for (before, after) in cases {
        assert_ne!(
            contract(before).unwrap(),
            contract(after).unwrap(),
            "expected const/layout edit to require restart:\n  before: {before}\n  after:  {after}"
        );
    }
}

#[test]
fn setup_fn_body_edits_patch_while_main_edits_restart() {
    let base = "const ACCENT: &str = \"#1264A3\"; fn setup(s: &mut State, _wake: Waker) { s.accent = ACCENT; s.font_size = 14.0; } fn main() { let mut spec = AppSpec::new(\"App\", (800.0, 600.0), State::default, view); spec.setup = Some(setup); }";
    assert_eq!(
        contract(base).unwrap(),
        contract(&base.replace("14.0", "16.0")).unwrap(),
        "setup() body edit should hot-patch"
    );
    assert_eq!(
        contract(base).unwrap(),
        contract(&base.replace("#1264A3", "#E04F5F")).unwrap(),
        "const used only by setup() should hot-patch"
    );
    assert_ne!(
        contract(base).unwrap(),
        contract(&base.replace("800.0", "900.0")).unwrap(),
        "main() startup edit must still restart"
    );
}

#[test]
fn crate_context_allows_safe_pub_integer_consts_and_blocks_cross_file_layouts() {
    let before = "pub const ACCENT_HEX: u32 = 0x1264A3; pub const MAX_ITEMS: usize = 8;";
    let edit_accent = before.replace("0x1264A3", "0xFF5500");
    let edit_max = before.replace("= 8;", "= 16;");

    let view_rs = "fn view() -> u32 { crate::theme::ACCENT_HEX }";
    let state_rs = "pub struct State { pub buf: [u8; crate::theme::MAX_ITEMS] }";

    assert_eq!(
        contract_in_crate(before, [view_rs, state_rs]).unwrap(),
        contract_in_crate(&edit_accent, [view_rs, state_rs]).unwrap(),
        "pub integer const used only in fn bodies should patch with crate context"
    );
    assert_ne!(
        contract_in_crate(before, [view_rs, state_rs]).unwrap(),
        contract_in_crate(&edit_max, [view_rs, state_rs]).unwrap(),
        "pub usize const used in another file's array length must restart"
    );

    // Cross-file static initializer referencing a pub float const must also restart.
    let theme_before = "pub const PAD: f32 = 12.0;";
    let theme_after = "pub const PAD: f32 = 16.0;";
    let other_static = "static DEFAULT_PAD: f32 = crate::theme::PAD;";
    assert_ne!(
        contract_in_crate(theme_before, [other_static]).unwrap(),
        contract_in_crate(theme_after, [other_static]).unwrap(),
        "pub float const used in another file's static must restart"
    );
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("rune-dev-guard-test-{}-{}-{id}", label, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
#[test]
fn sibling_walk_skips_symlink_cycles_and_dangling_links_without_duplicating_or_failing_open() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("symlink-cycles");
    let crate_dir = tmp.path().join("crate");
    std::fs::create_dir_all(&crate_dir).unwrap();

    let theme_before = crate_dir.join("theme.rs");
    let theme_after = tmp.path().join("theme_after.rs");
    let other_rs = crate_dir.join("other.rs");
    std::fs::write(&theme_before, "pub const PAD: f32 = 12.0;\n").unwrap();
    std::fs::write(&theme_after, "pub const PAD: f32 = 16.0;\n").unwrap();
    std::fs::write(&other_rs, "static DEFAULT_PAD: f32 = crate::theme::PAD;\n").unwrap();

    // Two ancestor-pointing directory symlinks (would hang 2^D previously) plus a dangling .rs symlink.
    symlink(&crate_dir, crate_dir.join("l1")).unwrap();
    symlink(&crate_dir, crate_dir.join("l2")).unwrap();
    symlink(tmp.path().join("nonexistent.rs"), crate_dir.join("broken.rs")).unwrap();
    symlink(&other_rs, crate_dir.join("other_link.rs")).unwrap();

    let mut siblings = Vec::new();
    collect_sibling_rs_files(&crate_dir, Some(&theme_before), &mut siblings)
        .expect("symlinks should be skipped cleanly");
    assert_eq!(siblings.len(), 1, "only the real non-edited sibling .rs file should be collected once");

    // Cross-file static pinning PAD must still trigger a restart (no silent fail-open).
    assert!(matches!(
        run_guard(&theme_before, &theme_after, Some(&crate_dir), Some(&theme_before)),
        GuardDecision::RestartNeeded(_)
    ));

    // Unrelated compatible edit in the same symlink-cyclic crate dir still succeeds.
    assert_eq!(
        run_guard(&theme_before, &theme_before, Some(&crate_dir), Some(&theme_before)),
        GuardDecision::Compatible
    );
}

#[test]
fn crate_dir_errors_and_depth_limit_fail_closed_while_skip_dirs_and_syntax_errors_work() {
    let tmp = TempDir::new("fail-closed");
    let crate_dir = tmp.path().join("crate");
    std::fs::create_dir_all(crate_dir.join("target")).unwrap();

    let theme_before = crate_dir.join("theme.rs");
    let theme_after = tmp.path().join("theme_after.rs");
    let invalid_after = tmp.path().join("invalid_after.rs");
    std::fs::write(&theme_before, "pub const PAD: f32 = 12.0;\n").unwrap();
    std::fs::write(&theme_after, "pub const PAD: f32 = 16.0;\n").unwrap();
    std::fs::write(&invalid_after, "pub const PAD: f32 = ;\n").unwrap();
    // Ignored directories (`target`, `.git`, `node_modules`) must still be skipped even if they hold bad syntax.
    std::fs::write(crate_dir.join("target/generated.rs"), "fn broken( {").unwrap();

    assert_eq!(
        run_guard(&theme_before, &theme_after, Some(&crate_dir), Some(&theme_before)),
        GuardDecision::Compatible,
        "target/ must be skipped and unpinned pub f32 const edit should patch"
    );

    // Nonexistent --crate-dir must fail closed rather than silently dropping crate_pinned to None.
    let missing_dir = tmp.path().join("does-not-exist");
    assert!(matches!(
        run_guard(&theme_before, &theme_after, Some(&missing_dir), Some(&theme_before)),
        GuardDecision::RestartNeeded(reason) if reason.contains("failed to scan crate dir")
    ));

    // Syntax error in the edited file still reports EditNotReady even if --crate-dir is missing.
    assert!(matches!(
        run_guard(&theme_before, &invalid_after, Some(&missing_dir), Some(&theme_before)),
        GuardDecision::EditNotReady(_)
    ));

    // Unparseable sibling .rs file must fail closed rather than silently falling back to single-file mode.
    let bad_sibling_dir = tmp.path().join("bad-sibling");
    std::fs::create_dir_all(&bad_sibling_dir).unwrap();
    let bad_before = bad_sibling_dir.join("theme.rs");
    std::fs::write(&bad_before, "pub const PAD: f32 = 12.0;\n").unwrap();
    std::fs::write(bad_sibling_dir.join("broken.rs"), "fn nope( {").unwrap();
    assert!(matches!(
        run_guard(&bad_before, &theme_after, Some(&bad_sibling_dir), Some(&bad_before)),
        GuardDecision::RestartNeeded(reason) if reason.contains("failed to parse sibling source")
    ));

    // Nested directory at exactly MAX_SIBLING_DIR_DEPTH succeeds; one deeper fails closed.
    let depth_root = tmp.path().join("depth");
    let mut deepest = depth_root.clone();
    for _ in 0..MAX_SIBLING_DIR_DEPTH {
        deepest = deepest.join("d");
    }
    std::fs::create_dir_all(&deepest).unwrap();
    std::fs::write(deepest.join("leaf.rs"), "static X: f32 = crate::theme::PAD;\n").unwrap();

    let mut siblings = Vec::new();
    collect_sibling_rs_files(&depth_root, None, &mut siblings)
        .expect("depth equal to MAX_SIBLING_DIR_DEPTH should succeed");
    assert_eq!(siblings.len(), 1);

    std::fs::create_dir_all(deepest.join("too_deep")).unwrap();
    let mut overflow = Vec::new();
    assert!(
        collect_sibling_rs_files(&depth_root, None, &mut overflow).is_err(),
        "depth exceeding MAX_SIBLING_DIR_DEPTH must error"
    );
    assert!(matches!(
        run_guard(&theme_before, &theme_after, Some(&depth_root), Some(&theme_before)),
        GuardDecision::RestartNeeded(reason) if reason.contains("directory depth limit")
    ));
}

#[test]
fn deeply_nested_inputs_are_rejected_without_stack_overflow() {
    let cases = [
        format!("m!({}x{});\n", "(".repeat(50_000), ")".repeat(50_000)),
        format!("#[a({}x{})] fn f() {{}}\n", "(".repeat(50_000), ")".repeat(50_000)),
        format!("{}fn f() {{}}{}\n", "mod m { ".repeat(5_000), " }".repeat(5_000)),
        format!("const X: i32 = {}1{};\n", "(".repeat(5_000), ")".repeat(5_000)),
    ];
    for src in &cases {
        let err = contract(src).expect_err("pathological nesting must be rejected");
        assert!(err.to_string().contains("delimiter nesting"), "got: {err}");
    }

    // Delimiters inside comments, strings, raw strings, and char literals do not count.
    let many_parens = "(".repeat(depth::MAX_DELIMITER_DEPTH + 64);
    let harmless = format!(
        "// {many_parens}\n/* {many_parens} */\nconst S: &str = \"{many_parens}\";\nconst R: &str = r#\"{many_parens}\"#;\nconst C: char = '(';\nfn f<'a>(x: &'a str) -> &'a str {{ x }}\n"
    );
    assert!(contract(&harmless).is_ok());

    // Exactly at MAX_DELIMITER_DEPTH succeeds; one deeper is rejected.
    let at_limit = format!(
        "const X: i32 = {}1{};\n",
        "(".repeat(depth::MAX_DELIMITER_DEPTH),
        ")".repeat(depth::MAX_DELIMITER_DEPTH),
    );
    assert!(contract(&at_limit).is_ok());
    let over_limit = format!(
        "const X: i32 = {}1{};\n",
        "(".repeat(depth::MAX_DELIMITER_DEPTH + 1),
        ")".repeat(depth::MAX_DELIMITER_DEPTH + 1),
    );
    assert!(contract(&over_limit).is_err());

    // Iterative token-stream ident collection handles nested groups directly.
    let mut idents = HashSet::new();
    collect_token_stream_idents(quote::quote!(a(b[c { d }])), &mut idents);
    for name in ["a", "b", "c", "d"] {
        assert!(idents.contains(name), "missing {name}");
    }
}
