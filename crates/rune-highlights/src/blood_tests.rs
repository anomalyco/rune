//! Unit and incremental-session tests for the dedicated pure-Rust [`Lang::BLOOD`] lexer.

use crate::{
    HighlightSession, Highlighter, LEXER_DIGEST, Lang, LineBytePos, LineEnding, LineStatus,
    SessionConfig, SessionEdit, StepBudget, Utf16Pos, blood,
};

fn lex(src: &str) -> Vec<(&str, &'static str)> {
    let mut h = Highlighter::new();
    let (runs, provisional) = h.highlight_checked(Lang::BLOOD, src);
    assert!(!provisional, "Lang::BLOOD must never be provisional");
    assert_eq!(
        h.heap_bytes(),
        0,
        "Lang::BLOOD must not allocate Wasm linear memory"
    );
    let mut prev_end = 0usize;
    for (r, tok) in &runs {
        assert!(
            r.start < r.end && r.end <= src.len(),
            "bad range {r:?} for len {}",
            src.len()
        );
        assert!(
            r.start >= prev_end,
            "overlapping ranges: prev {prev_end}, cur {r:?}"
        );
        assert!(src.is_char_boundary(r.start) && src.is_char_boundary(r.end));
        assert!(
            !src[r.clone()].contains(['\n', '\r']),
            "run crossed EOL: {r:?}"
        );
        assert_ne!(tok.index(), 0, "Token::NONE must not be emitted");
        prev_end = r.end;
    }
    runs.into_iter().map(|(r, t)| (&src[r], t.name())).collect()
}

#[test]
fn lang_blood_identity_and_resolution() {
    assert!(size_of::<blood::LineState>() <= 2);
    assert_eq!(Lang::BLOOD.name(), "blood");
    assert_ne!(Lang::BLOOD, Lang::PLAIN);
    assert_ne!(Lang::BLOOD, Lang::AUTO);
    assert_eq!(Lang::from_name("blood"), Some(Lang::BLOOD));
    assert_eq!(Lang::from_name("BLOOD"), Some(Lang::BLOOD));
    assert_eq!(Lang::from_name("Blood"), Some(Lang::BLOOD));
    assert_eq!(Lang::from_name(" blood "), None);
    assert_eq!(Lang::from_name_or_auto("blood"), Lang::BLOOD);
    assert_eq!(Lang::from_name_or_auto("BLOOD"), Lang::BLOOD);
    assert_eq!(Lang::from_name_or_auto("  blood\t"), Lang::BLOOD);
    assert!(!Lang::all().any(|l| l == Lang::BLOOD));
    assert!(!Lang::aliases().any(|(_, l)| l == Lang::BLOOD));
}

#[test]
fn shebang_comments_and_no_block_comments() {
    let src =
        "#!/usr/bin/env blood\n/// doc\n// line\n#!/not/shebang\n/* not a comment */ let x = 1;\n";
    let got = lex(src);
    assert!(
        got.contains(&("#!/usr/bin/env blood", "comment")),
        "{got:?}"
    );
    assert!(got.contains(&("/// doc", "comment.doc")), "{got:?}");
    assert!(got.contains(&("// line", "comment")), "{got:?}");
    assert!(
        !got.iter()
            .any(|(s, t)| s.contains("not/shebang") && *t == "comment"),
        "{got:?}"
    );
    assert!(
        !got.iter()
            .any(|(s, t)| s.contains("not a comment") && t.starts_with("comment")),
        "{got:?}"
    );
    assert!(got.contains(&("/*", "operator")), "{got:?}");
    assert!(got.contains(&("*/", "operator")), "{got:?}");
    assert!(got.contains(&("let", "keyword")), "{got:?}");
    assert!(got.contains(&("1", "number")), "{got:?}");

    // Shebang does not match after leading whitespace on line 0.
    let indented = lex(" #!/usr/bin/env blood\n");
    assert!(
        !indented.iter().any(|(_, t)| t.starts_with("comment")),
        "{indented:?}"
    );
}

#[test]
fn attributes_and_arguments() {
    let got = lex("@derive(Clone, abi.C) @#inner @a.b.c(max = 0, \"hi\", true) @ @123 @a.");
    assert!(got.contains(&("@derive", "attribute")), "{got:?}");
    assert!(got.contains(&("@#inner", "attribute")), "{got:?}");
    assert!(got.contains(&("@a.b.c", "attribute")), "{got:?}");
    assert!(got.contains(&("@a", "attribute")), "{got:?}");
    assert!(got.contains(&("Clone", "type")), "{got:?}");
    assert!(got.contains(&(".C", "variant")), "{got:?}");
    assert!(got.contains(&("0", "number")), "{got:?}");
    assert!(got.contains(&("\"hi\"", "string")), "{got:?}");
    assert!(got.contains(&("true", "boolean")), "{got:?}");
    assert!(
        !got.iter().any(|(s, t)| *s == "@" && *t == "attribute"),
        "{got:?}"
    );
    assert!(
        !got.iter().any(|(s, t)| *s == "@123" && *t == "attribute"),
        "{got:?}"
    );
}

#[test]
fn raw_strings_are_verbatim_multiline_and_reject_br_cr() {
    let src = "let a = r\"\\n $x ${y}\";\nlet b = r#\"line1 \"quote\"\nline2 \\t $z\"#;\nlet c = r##\"a\"#b\"##;\nlet d = 1;\n";
    let got = lex(src);
    assert!(got.contains(&("r\"\\n $x ${y}\"", "string")), "{got:?}");
    assert!(got.contains(&("r#\"line1 \"quote\"", "string")), "{got:?}");
    assert!(got.contains(&("line2 \\t $z\"#", "string")), "{got:?}");
    assert!(got.contains(&("r##\"a\"#b\"##", "string")), "{got:?}");
    assert!(
        !got.iter()
            .any(|(_, t)| *t == "string.escape" || *t == "punctuation.special"),
        "{got:?}"
    );
    assert!(got.contains(&("1", "number")), "{got:?}");

    // `br"..."` and `cr"..."` are NOT raw strings: `br`/`cr` stay plain, string keeps escapes.
    let br = lex("br\"\\n\" cr\"$x\"");
    assert!(br.contains(&("\\n", "string.escape")), "{br:?}");
    assert!(br.contains(&("$x", "variable")), "{br:?}");
    assert!(
        !br.iter()
            .any(|(s, _)| s.starts_with("br") || s.starts_with("cr")),
        "{br:?}"
    );
}

#[test]
fn block_strings_line_alignment_escapes_and_interpolation() {
    let src = "let s = \"\"\"  \n  hi \\n $$ $name ${1 + 2}\n  not closer \"\"\"\n  \"\"\"\"four quotes\n  \"\"\"\nlet after = true;\n";
    let got = lex(src);
    assert!(got.contains(&("\"\"\"  ", "string")), "{got:?}");
    assert!(got.contains(&("\\n", "string.escape")), "{got:?}");
    assert!(got.contains(&("$$", "string.escape")), "{got:?}");
    assert!(got.contains(&("$name", "variable")), "{got:?}");
    assert!(got.contains(&("${", "punctuation.special")), "{got:?}");
    assert!(got.contains(&("1", "number")), "{got:?}");
    assert!(got.contains(&("}", "punctuation.special")), "{got:?}");
    assert!(got.contains(&("  not closer \"\"\"", "string")), "{got:?}");
    assert!(
        got.contains(&("  \"\"\"\"four quotes", "string")),
        "{got:?}"
    );
    assert!(got.contains(&("  \"\"\"", "string")), "{got:?}");
    assert!(got.contains(&("true", "boolean")), "{got:?}");

    // `b"""` and `c"""` are NOT block strings or byte/C strings.
    let b_triple = lex("b\"\"\"\n\"\nlet ok = 1;\n");
    assert!(b_triple.contains(&("1", "number")), "{b_triple:?}");
    assert!(
        !b_triple.iter().any(|(s, _)| s.starts_with("b\"")),
        "{b_triple:?}"
    );

    // Inline `"""` (not ending its line) is NOT a block string opener.
    let inline = lex("let x = \"\"\"hi\"\"\"; let y = 2;");
    assert!(inline.contains(&("2", "number")), "{inline:?}");
}

#[test]
fn byte_c_and_regular_strings_escapes_and_nested_interpolation() {
    let bc = lex("b\"\\x41\\0 $x ${y} $$\" c\"hi\\n$z\"");
    assert!(bc.contains(&("\\x41\\0", "string.escape")), "{bc:?}");
    assert!(bc.contains(&("\\n", "string.escape")), "{bc:?}");
    assert!(
        !bc.iter()
            .any(|(_, t)| *t == "variable" || *t == "punctuation.special"),
        "{bc:?}"
    );
    assert!(bc.contains(&(" $x ${y} $$\"", "string")), "{bc:?}");

    let reg = lex(
        "\"\\\"\\'\\\\\\n\\r\\t\\0\\x4f\\u{1f600}\\u{+41} \\$ $$ $foo ${f(\"in ${ { let k = 1; k } }\")} tail\"",
    );
    assert!(reg.contains(&("$$", "string.escape")), "{reg:?}");
    assert!(reg.contains(&("$foo", "variable")), "{reg:?}");
    assert!(reg.contains(&("f", "function")), "{reg:?}");
    assert!(reg.contains(&("let", "keyword")), "{reg:?}");
    assert!(reg.contains(&("1", "number")), "{reg:?}");
    assert!(reg.contains(&("{", "punctuation.bracket")), "{reg:?}");
    assert!(reg.contains(&("}", "punctuation.bracket")), "{reg:?}");
    assert!(reg.contains(&(" tail\"", "string")), "{reg:?}");
    // `\$` is refused in Blood; it must stay plain string text, not `string.escape`.
    assert!(
        reg.iter().any(|(s, t)| s.contains("\\$") && *t == "string"),
        "{reg:?}"
    );
    assert!(
        !reg.iter()
            .any(|(s, t)| s.contains("\\$") && *t == "string.escape"),
        "{reg:?}"
    );
}

#[test]
fn char_literals_raw_identifiers_and_quote_holes() {
    let chars = lex("'a' '\\n' '\\x41' '\\u{1f600}' '\\u{+41}' 'é' '🎉' 'ab' '' '\\q' '");
    for lit in [
        "'a'",
        "'\\n'",
        "'\\x41'",
        "'\\u{1f600}'",
        "'\\u{+41}'",
        "'é'",
        "'🎉'",
    ] {
        assert!(
            chars.contains(&(lit, "string")),
            "missing {lit} in {chars:?}"
        );
    }
    assert!(
        !chars.iter().any(|(s, t)| *s == "'ab'" && *t == "string"),
        "{chars:?}"
    );
    assert!(
        !chars.iter().any(|(s, t)| *s == "''" && *t == "string"),
        "{chars:?}"
    );

    let raw_ids = lex("r#fn r#requires r#test r#fn()");
    assert_eq!(
        raw_ids,
        vec![
            ("r#fn", "variable"),
            ("r#requires", "variable"),
            ("r#test", "variable"),
            ("r#fn", "variable"),
            ("()", "punctuation.bracket"),
        ]
    );

    let holes = lex("quote { $x + $(name) + ${1 + { 2 }} }");
    assert!(holes.contains(&("quote", "keyword")), "{holes:?}");
    assert!(holes.contains(&("$x", "variable")), "{holes:?}");
    assert!(holes.contains(&("$(name)", "variable")), "{holes:?}");
    assert!(holes.contains(&("${", "punctuation.special")), "{holes:?}");
    assert!(holes.contains(&("1", "number")), "{holes:?}");
    assert!(holes.contains(&("2", "number")), "{holes:?}");
    assert!(holes.contains(&("}", "punctuation.special")), "{holes:?}");
}

#[test]
fn keywords_types_variants_calls_and_operators() {
    for kw in [
        "fn",
        "struct",
        "enum",
        "trait",
        "impl",
        "service",
        "layer",
        "bundle",
        "type",
        "test",
        "prop",
        "namespace",
    ] {
        assert_eq!(lex(kw), vec![(kw, "keyword.declaration")], "{kw}");
    }
    for kw in [
        "pub",
        "priv",
        "mut",
        "move",
        "view",
        "linear",
        "shareable",
        "extern",
        "default",
        "dyn",
        "let",
        "const",
        "requires",
        "ensures",
        "needs",
        "fails",
        "where",
        "from",
        "is",
        "assert",
        "fail",
        "quote",
    ] {
        assert_eq!(lex(kw), vec![(kw, "keyword")], "{kw}");
    }
    for kw in [
        "if", "else", "match", "loop", "while", "for", "in", "continue", "return", "break", "try",
        "catch", "defer", "errdefer", "provide",
    ] {
        assert_eq!(lex(kw), vec![(kw, "keyword.control")], "{kw}");
    }
    assert_eq!(
        lex("true false"),
        vec![("true", "boolean"), ("false", "boolean")]
    );
    assert_eq!(
        lex("self Self"),
        vec![("self", "variable.special"), ("Self", "variable.special")]
    );

    for ty in [
        "bool", "str", "u8", "u16", "u32", "u64", "i8", "i16", "i32", "i64", "f16", "f32", "f64",
    ] {
        assert_eq!(lex(ty), vec![(ty, "type.builtin")], "{ty}");
        let dotted = format!("x.{ty}");
        assert_eq!(
            lex(&dotted),
            vec![(".", "operator")],
            "dotted {dotted} must not be scalar type"
        );
    }
    let simd_buf = lex("simd<f32, 4> buf <u8> simd buf");
    assert_eq!(
        simd_buf
            .iter()
            .filter(|(_, t)| *t == "type.builtin")
            .map(|(s, _)| *s)
            .collect::<Vec<_>>(),
        vec!["simd", "f32", "buf", "u8"]
    );

    let misc = lex("foo(x) .Some(1) .Ok Option 0..Max a -> b => c ?? d ..= e ... f <<= g >>= h");
    assert!(misc.contains(&("foo", "function")), "{misc:?}");
    assert!(misc.contains(&(".Some", "variant")), "{misc:?}");
    assert!(misc.contains(&(".Ok", "variant")), "{misc:?}");
    assert!(misc.contains(&("Option", "type")), "{misc:?}");
    assert!(misc.contains(&("..", "operator")), "{misc:?}");
    assert!(misc.contains(&("Max", "type")), "{misc:?}");
    for op in ["->", "=>", "??", "..=", "...", "<<=", ">>="] {
        assert!(misc.contains(&(op, "operator")), "missing {op} in {misc:?}");
    }
}

#[test]
fn contextual_concurrency_and_condition_heads() {
    let active = lex(
        "scope { } scope(max_concurrency = 4) { } with_timeout(10) fork { } all { } race_ok { } race { }",
    );
    let ctrls: Vec<&str> = active
        .iter()
        .filter(|(_, t)| *t == "keyword.control")
        .map(|(s, _)| *s)
        .collect();
    assert_eq!(
        ctrls,
        vec![
            "scope",
            "scope",
            "with_timeout",
            "fork",
            "all",
            "race_ok",
            "race"
        ]
    );

    // Non-keyword contexts: missing `{`/`(`, wrong arg, preceded by `.`/`#`/`$`.
    let inactive = lex(
        "let x = scope; scope(other) scope(max_concurrency_x = 1) x.scope { } #fork { } $race { } x.with_timeout(1)",
    );
    assert!(
        !inactive.iter().any(|(_, t)| *t == "keyword.control"),
        "{inactive:?}"
    );
    assert!(inactive.contains(&("scope", "function")), "{inactive:?}");
    assert!(
        inactive.contains(&("with_timeout", "function")),
        "{inactive:?}"
    );

    // Bare condition heads suppress contextual concurrency words until `{`, `;`, `=>`, or `=`,
    // while nested `(...)` / `[...]` re-enable them.
    let cond = lex(
        "if scope { fork { } }\nwhile all { }\nmatch race { _ => scope { } }\nfor x in race_ok { }\nrequires scope { }\nensures with_timeout(1) { }\nif (scope { 1 }) { }\nif [all { 1 }] { }\nif let x = scope { 1 }\nif a == scope { }\n",
    );
    let cond_ctrls: Vec<&str> = cond
        .iter()
        .filter(|(_, t)| *t == "keyword.control")
        .map(|(s, _)| *s)
        .collect();
    assert_eq!(
        cond_ctrls,
        vec![
            "if", "fork", "while", "match", "scope", "for", "in", "if", "scope", "if", "all", "if",
            "scope", "if",
        ],
        "{cond:?}"
    );
}

#[test]
fn numbers_radices_underscores_and_suffixes() {
    for n in [
        "0",
        "42",
        "1_000_000",
        "0x0",
        "0Xdead_BEEFu64",
        "0o7_55i32",
        "0O10",
        "0b1010_0101u8",
        "0B1",
        "3.14",
        "1_0.2_5",
        "1e10",
        "1E-3",
        "2.5e+4",
        "1f32",
        "1_f32",
        "1.0f64",
        "1.0_f64",
        "1e2_f32",
        "7u8",
        "7u16",
        "7u32",
        "7u64",
        "7i8",
        "7i16",
        "7i32",
        "7i64",
    ] {
        assert_eq!(lex(n), vec![(n, "number")], "{n}");
    }
    // `f16` literal suffix is refused and must not highlight `f16` as a scalar type.
    assert_eq!(lex("1f16"), vec![]);
    assert_eq!(lex("1.0f16"), vec![("1", "number"), (".", "operator")]);
    assert_eq!(lex("0x1g"), vec![]);
    assert_eq!(lex("1_"), vec![]);
    assert_eq!(
        lex("0..10"),
        vec![("0", "number"), ("..", "operator"), ("10", "number")]
    );
}

#[test]
fn session_byte_stepping_crlf_utf16_and_incremental_edits_match_oneshot() {
    let sample = concat!(
        "#!/usr/bin/env blood\n",
        "/// Greets a caller 🎉\n",
        "@repr(C, nopad)\n",
        "pub fn greet(name: str, n: u32) -> Option<str> {\n",
        "    let raw = r#\"hello\n",
        "    \"world\" $name \\n\"#;\n",
        "    let blk = \"\"\"\n",
        "      hi $name ${ { let x = \"é ${n}\"; x } } $$\n",
        "      \"\"\"\n",
        "    if scope { return .None; }\n",
        "    scope { .Some(raw) }\n",
        "}\n",
    );
    let mut oneshot = Highlighter::new();
    let want = oneshot.highlight(Lang::BLOOD, sample);
    assert_eq!(oneshot.heap_bytes(), 0);

    // 1-byte sub-line step preemption matches one-shot identically.
    let mut stepped = HighlightSession::new(Lang::BLOOD, sample);
    assert_eq!(stepped.stamp().lexer_digest, LEXER_DIGEST);
    assert_eq!(stepped.stamp().lang, Lang::BLOOD);
    while stepped.is_pending() {
        stepped.step(0..stepped.line_count(), StepBudget::new(1, 1));
    }
    assert_eq!(stepped.doc_tokens_in_lines(0..stepped.line_count()), want);
    assert_eq!(stepped.text(), sample);

    // CRLF and lone-CR parity.
    for sep in ["\r\n", "\r"] {
        let converted = sample.replace('\n', sep);
        let mut s = HighlightSession::new(Lang::BLOOD, &converted);
        s.flush();
        assert_eq!(
            s.doc_tokens_in_lines(0..s.line_count()),
            oneshot.highlight(Lang::BLOOD, &converted),
            "parity mismatch for {sep:?}"
        );
    }

    // Inserting a line before line 0 demotes the shebang; deleting it restores the shebang.
    let mut s = HighlightSession::new(Lang::BLOOD, sample);
    s.flush();
    s.apply_edits(&[SessionEdit::from_line_bytes(
        LineBytePos::new(0, 0),
        LineBytePos::new(0, 0),
        "\n",
    )])
    .unwrap();
    s.flush();
    assert_eq!(
        s.doc_tokens_in_lines(0..s.line_count()),
        oneshot.highlight(Lang::BLOOD, &s.text())
    );
    assert!(
        !s.doc_tokens_in_lines(1..2)
            .iter()
            .any(|(_, t)| t.name() == "comment")
    );

    s.apply_edits(&[SessionEdit::from_line_bytes(
        LineBytePos::new(0, 0),
        LineBytePos::new(1, 0),
        "",
    )])
    .unwrap();
    s.flush();
    assert_eq!(s.doc_tokens_in_lines(0..s.line_count()), want);

    // UTF-16 edit across a surrogate pair and CRLF coalescing.
    let mut u = HighlightSession::new(Lang::BLOOD, "let a = \"🎉\";\rX\nlet b = 1;");
    u.flush();
    u.apply_edits(&[SessionEdit::from_utf16(
        Utf16Pos::new(0, 9),
        Utf16Pos::new(0, 11),
        "é",
    )])
    .unwrap();
    u.apply_edits(&[SessionEdit::from_line_bytes(
        LineBytePos::new(1, 0),
        LineBytePos::new(1, 1),
        "",
    )])
    .unwrap();
    u.flush();
    assert_eq!(u.line_ending(0), Some(LineEnding::Crlf));
    assert_eq!(
        u.doc_tokens_in_lines(0..u.line_count()),
        oneshot.highlight(Lang::BLOOD, &u.text())
    );

    // Oversized line reports Plain while still propagating multiline raw-string state.
    let long = format!(
        "let r = r#\"{}\nstill raw\"#; let ok = true;\n",
        "a".repeat(200)
    );
    let mut cfg_s = HighlightSession::with_config(
        Lang::BLOOD,
        &long,
        SessionConfig::new().with_max_line_bytes(Some(64)),
    );
    cfg_s.flush();
    assert_eq!(cfg_s.line_status(0), Some(LineStatus::Plain));
    assert_eq!(cfg_s.line_status(1), Some(LineStatus::Ready));
    let l1 = cfg_s.doc_tokens_in_lines(1..2);
    assert!(
        l1.iter()
            .any(|(r, t)| &long[r.clone()] == "still raw\"#" && t.name() == "string")
    );
    assert!(
        l1.iter()
            .any(|(r, t)| &long[r.clone()] == "true" && t.name() == "boolean")
    );
}

#[test]
fn adversarial_inputs_terminate_and_match_session() {
    let inputs = [
        "",
        "\n",
        "\r\n",
        "\r",
        "\0",
        "\x0b",
        "\x0c",
        "#!",
        "#!\n",
        "///",
        "//",
        "/*",
        "*/",
        "@",
        "@#",
        "@.",
        "r",
        "r#",
        "r##",
        "r\"",
        "r#\"",
        "b\"",
        "c\"",
        "b\"\"\"",
        "c\"\"\"",
        "\"\"\"",
        "\"\"\"   \n  \"\"\"\"\n  \"\"\"",
        "\"\\",
        "\"\\u{",
        "\"\\u{+",
        "\"\\x4",
        "\"${",
        "\"${\"${\"${\"${\"${\"${\"${\"${\"${x}\"}",
        "$",
        "$(",
        "$(a",
        "$$",
        "'",
        "'\\",
        "''",
        "0x",
        "0o",
        "0b",
        "1e",
        "1e+",
        "1.",
        "1..",
        "1...",
        "1..=",
        "é",
        "😀",
    ];
    let mut h = Highlighter::new();
    for src in inputs {
        let want = h.highlight(Lang::BLOOD, src);
        let mut s = HighlightSession::new(Lang::BLOOD, src);
        while s.is_pending() {
            s.step(0..s.line_count(), StepBudget::new(1, 1));
        }
        assert_eq!(
            s.doc_tokens_in_lines(0..s.line_count()),
            want,
            "input {src:?}"
        );
    }
    assert_eq!(h.heap_bytes(), 0);
}
