use std::ops::Range;

use crate::{HighlightSession, Highlighter, Lang, SessionConfig, SessionPhase, StepBudget, Token};

use super::{
    CharTailMode, LexCtx, LineState, ScanState, SingleQuoteProbe, lex_line_slice, quotes,
    take_scan_ops,
};

fn assert_valid_runs(src: &str, runs: &[(Range<usize>, Token)]) {
    let mut prev_end = 0usize;
    for (range, tok) in runs {
        assert!(range.start < range.end && range.end <= src.len(), "bad range {range:?}");
        assert!(range.start >= prev_end, "overlapping run {range:?} after {prev_end}");
        assert!(src.is_char_boundary(range.start) && src.is_char_boundary(range.end));
        assert!(!src[range.clone()].contains(['\n', '\r']), "run crossed line end: {range:?}");
        assert_ne!(*tok, Token::NONE);
        prev_end = range.end;
    }
}

fn pairs<'a>(h: &mut Highlighter, src: &'a str) -> Vec<(&'a str, &'static str)> {
    let runs = h.highlight(Lang::AUTO, src);
    assert_valid_runs(src, &runs);
    runs.into_iter().map(|(r, t)| (&src[r], t.name())).collect()
}

fn assert_one_byte_parity(h: &mut Highlighter, src: &str) {
    let want = h.highlight(Lang::AUTO, src);
    assert_valid_runs(src, &want);
    let mut session = HighlightSession::with_config(
        Lang::AUTO,
        src,
        SessionConfig::new().with_max_line_bytes(None),
    );
    while session.is_pending() {
        let _ = session.step(0..session.line_count(), StepBudget::new(1, 1));
    }
    assert_eq!(session.doc_tokens_in_lines(0..session.line_count()), want, "1-byte parity: {src:?}");
}

#[test]
fn lifetimes_do_not_pair_with_comment_or_double_quoted_apostrophes() {
    let mut h = Highlighter::new();

    // Multiple lifetime parameters with trailing comment apostrophes (including no space before `//`).
    for (src, comment) in [
        ("pub fn f<'a, 'b>() {} // don't break 'here'", "// don't break 'here'"),
        ("pub fn f<'a, 'b>()//' !", "//' !"),
    ] {
        let p = pairs(&mut h, src);
        assert!(p.contains(&("'a", "label")), "{src}: {p:?}");
        assert!(p.contains(&("'b", "label")), "{src}: {p:?}");
        assert!(p.contains(&(comment, "comment")), "{src}: {p:?}");
        assert!(!p.iter().any(|&(_, k)| k == "string"), "{src}: unexpected string in {p:?}");
        assert_one_byte_parity(&mut h, src);
    }

    // Lifetime bounds inside `<...>` preserve `in_lifetime_params` across `:` and `+`.
    let bounded = "pub fn f<'a: 'b + 'c>(x: &'a str) {} // '!";
    let bp = pairs(&mut h, bounded);
    assert_eq!(bp.iter().filter(|&&t| t == ("'a", "label")).count(), 2, "{bp:?}");
    assert_eq!(bp.iter().filter(|&&t| t == ("'b", "label")).count(), 1, "{bp:?}");
    assert_eq!(bp.iter().filter(|&&t| t == ("'c", "label")).count(), 1, "{bp:?}");
    assert!(bp.contains(&("// '!", "comment")), "{bp:?}");
    assert!(!bp.iter().any(|&(_, k)| k == "string"), "{bp:?}");

    // `where` clause lifetimes stay labels when followed by `{` and double-quoted apostrophes.
    let where_src = r#"pub fn f<T>() where T: 'a + 'static { println!("'!"); }"#;
    let wp = pairs(&mut h, where_src);
    assert!(wp.contains(&("'a", "label")), "{wp:?}");
    assert!(wp.contains(&("'static", "label")), "{wp:?}");
    assert!(wp.contains(&(r#""'!""#, "string")), "{wp:?}");
    assert_eq!(wp.iter().filter(|&&(_, k)| k == "string").count(), 1, "{wp:?}");
    assert_one_byte_parity(&mut h, where_src);

    // Blockers reject pairing `'ident` with a later `'` across `;`, `//`, `/*`, `` ` ``, `--`, `#`.
    for (src, label, expected_tail, tail_kind) in [
        ("break 'outer; // ' !", "'outer", "// ' !", "comment"),
        ("break 'outer // ' !", "'outer", "// ' !", "comment"),
        ("let x: Foo<T: 'a> = f() /* ' ! */", "'a", "/* ' ! */", "comment"),
        ("let x = 'a, `'`", "'a", "`'`", "string"),
        ("break 'outer -- ' !", "'outer", "-- ' !", "comment"),
        ("break 'outer # ' !", "'outer", "# ' !", "comment"),
    ] {
        let p = pairs(&mut h, src);
        assert!(p.contains(&(label, "label")), "{src}: {p:?}");
        assert!(p.contains(&(expected_tail, tail_kind)), "{src}: {p:?}");
        if tail_kind != "string" {
            assert!(!p.iter().any(|&(_, k)| k == "string"), "{src}: {p:?}");
        }
        assert_one_byte_parity(&mut h, src);
    }

    // Closing `>` exits `in_lifetime_params` so subsequent single-quoted strings still lex normally.
    let after_gt = "pub fn f<'a>() {} let msg = 'hello world';";
    let ap = pairs(&mut h, after_gt);
    assert!(ap.contains(&("'a", "label")), "{ap:?}");
    assert!(ap.contains(&("'hello world'", "string")), "{ap:?}");

    // Valid single-quoted strings remain strings (including `://`, `--` without whitespace, `:`/`+`
    // prefixes, escaped quotes, and `\u{...}` escapes).
    for (src, expected) in [
        ("let a = 'hello world';", "'hello world'"),
        ("let b = 'http://example.com/';", "'http://example.com/'"),
        ("let s = 'https://example.com/a?b=1#c';", "'https://example.com/a?b=1#c'"),
        ("let c = 'foo--bar';", "'foo--bar'"),
        ("let m = { k: 'hello world' };", "'hello world'"),
        ("let z = x + 'hello world';", "'hello world'"),
        ("['hello world','foo']", "'hello world'"),
        ("['a b','foo']", "'a b'"),
        ("['hello!',';']", "'hello!'"),
    ] {
        let p = pairs(&mut h, src);
        assert!(p.contains(&(expected, "string")), "{src}: {p:?}");
        assert!(!p.iter().any(|&(_, k)| k == "label"), "{src}: {p:?}");
        assert_one_byte_parity(&mut h, src);
    }

    // Loop labels (`'outer:`) remain labels even alongside URL strings on the same line.
    let loop_src = "'outer: loop { break 'outer; }";
    let lp = pairs(&mut h, loop_src);
    assert_eq!(lp.iter().filter(|&&t| t == ("'outer", "label")).count(), 2, "{lp:?}");
    assert!(!lp.iter().any(|&(_, k)| k == "string"), "{lp:?}");
    assert_one_byte_parity(&mut h, loop_src);

    let url_and_loop = "let u = 'http://example.com/'; 'outer: loop { break 'outer; }";
    let ulp = pairs(&mut h, url_and_loop);
    assert!(ulp.contains(&("'http://example.com/'", "string")), "{ulp:?}");
    assert_eq!(ulp.iter().filter(|&&t| t == ("'outer", "label")).count(), 2, "{ulp:?}");
    assert_one_byte_parity(&mut h, url_and_loop);

    let label_comment = "'outer: // ' !";
    let lcp = pairs(&mut h, label_comment);
    assert!(lcp.contains(&("'outer", "label")), "{lcp:?}");
    assert!(lcp.contains(&("// ' !", "comment")), "{lcp:?}");
    assert_one_byte_parity(&mut h, label_comment);

    let escaped = r#"let d = 'a\"b c'; let u = 'hello \u{41} world';"#;
    let ep = pairs(&mut h, escaped);
    assert!(ep.contains(&("'a", "string")), "{ep:?}");
    assert!(ep.contains(&(r#"\""#, "string.escape")), "{ep:?}");
    assert!(ep.contains(&("b c'", "string")), "{ep:?}");
    assert!(ep.contains(&("'hello ", "string")), "{ep:?}");
    assert!(ep.contains(&(r"\u{41}", "string.escape")), "{ep:?}");
    assert!(ep.contains(&(" world'", "string")), "{ep:?}");
    assert!(!ep.iter().any(|&(_, k)| k == "label"), "{ep:?}");

    // Cached blocker lookup stays accurate after an intermediate escaped quote and `O(n)` at scale.
    let mixed = r"let x = 'a { \'b ';";
    let mp = pairs(&mut h, mixed);
    assert!(mp.contains(&("'a", "label")), "{mp:?}");
    assert!(mp.contains(&("'b '", "string")), "{mp:?}");
    assert_one_byte_parity(&mut h, mixed);

    let adv = format!("{}{{ '", r"'a \'b ".repeat(14_000));
    let _ = take_scan_ops();
    let want = h.highlight(Lang::AUTO, &adv);
    let oneshot_ops = take_scan_ops();
    assert!(oneshot_ops <= adv.len() * 6, "oneshot ops={oneshot_ops} len={}", adv.len());
    assert_valid_runs(&adv, &want);

    let mut session = HighlightSession::with_config(
        Lang::AUTO,
        &adv,
        SessionConfig::new().with_max_line_bytes(None),
    );
    let _ = take_scan_ops();
    let mut session_ops = 0usize;
    while session.is_pending() {
        let _ = session.step(0..1, StepBudget::new(1, 2_048));
        let step_ops = take_scan_ops();
        assert!(step_ops <= 2_048 * 8, "adv step ops={step_ops} (> 16384)");
        session_ops += step_ops;
    }
    assert!(session_ops <= adv.len() * 6, "session ops={session_ops} len={}", adv.len());
    assert_eq!(session.doc_tokens_in_lines(0..1), want);
}

#[test]
fn single_quoted_strings_preempt_within_step_byte_budget_and_match_oneshot() {
    assert!(size_of::<LineState>() <= 2);
    assert_eq!(ScanState::SingleLineSingleQuote { close: 10 }.finish_line(), LineState::Normal);
    assert_eq!(
        ScanState::SingleLineSingleQuoteProbe(SingleQuoteProbe::Ident { probe: 4 }).finish_line(),
        LineState::Normal
    );
    assert_eq!(
        ScanState::SingleLineSingleQuoteProbe(SingleQuoteProbe::CharTail {
            ident_end: 2,
            close: 4,
            last_blocker: u32::MAX,
            probe: 7,
            mode: CharTailMode::Normal,
        })
        .finish_line(),
        LineState::Normal
    );
    assert_eq!(ScanState::SingleLineLabel { end: 10 }.finish_line(), LineState::Normal);

    let cases = [
        ("ident_sq", format!("let a = '{}';", "a".repeat(100_000)), "string"),
        ("multi_sq", format!("let b = 'hello {}';", "word ".repeat(20_000)), "string"),
        ("non_ident_sq", format!("let c = '{}';", "1234\\n".repeat(16_500)), "string"),
        ("escaped_ident_sq", format!("let d = 'prefix {}';", "a\\'".repeat(33_000)), "string"),
        ("unclosed_long_ident", format!("let e = '{}", "a".repeat(100_000)), "label"),
        ("char_tail_sq", format!("let f = 'a ','{}", " ".repeat(100_000)), "label"),
    ];

    let mut oneshot = Highlighter::new();
    for (label, line, expected_kind) in &cases {
        let _ = take_scan_ops();
        let want = oneshot.highlight(Lang::AUTO, line);
        let oneshot_ops = take_scan_ops();
        assert!(
            oneshot_ops <= line.len() * 6,
            "{label}: oneshot ops {oneshot_ops} exceeded 6 * {}",
            line.len()
        );
        assert_valid_runs(line, &want);
        assert!(
            want.iter().any(|(_, t)| t.name() == *expected_kind),
            "{label}: missing {expected_kind} run"
        );

        let mut session = HighlightSession::with_config(
            Lang::AUTO,
            line,
            SessionConfig::new().with_max_line_bytes(None),
        );
        let _ = take_scan_ops();
        let mut session_ops = 0usize;
        let mut steps = 0usize;
        while session.is_pending() {
            let r = session.step(0..1, StepBudget::new(1, 2_048));
            let step_ops = take_scan_ops();
            assert!(
                step_ops <= 2_048 * 8,
                "{label}: step {steps} performed {step_ops} scan ops (> 16384)"
            );
            session_ops += step_ops;
            assert!(
                r.bytes_processed <= 2_048 + 520,
                "{label}: step {steps} processed {} bytes (> budget)",
                r.bytes_processed
            );
            steps += 1;
            assert!(steps <= (line.len() / 1_024) + 8, "{label}: too many steps ({steps})");
        }
        assert!(
            session_ops <= line.len() * 6,
            "{label}: session ops {session_ops} exceeded 6 * {}",
            line.len()
        );
        assert!(steps >= 40, "{label}: expected >= 40 budgeted steps, got {steps}");
        assert_eq!(session.doc_tokens_in_lines(0..1), want, "{label}: budgeted parity");
    }

    // 1-byte stepping across UTF-8 characters and escapes preserves exact char boundaries and runs.
    let utf8 = r"let s = 'héllo 🎉 \'world\' \u{1F389}\n'; let k = 'ident_only'; let n = '123\t456'; pub fn after() {}";
    let mut session = HighlightSession::new(Lang::AUTO, utf8);
    let mut saw_mid_line = false;
    while session.is_pending() {
        let _ = session.step(0..1, StepBudget::new(1, 1));
        if matches!(session.phase(), SessionPhase::Pending { mid_line: true, .. }) {
            saw_mid_line = true;
        }
    }
    assert!(saw_mid_line, "expected mid-line preemption on 1-byte budget");
    let want_utf8 = oneshot.highlight(Lang::AUTO, utf8);
    assert_valid_runs(utf8, &want_utf8);
    assert_eq!(session.doc_tokens_in_lines(0..1), want_utf8);

    // `close` at or beyond `line.len()` terminates cleanly at `line.len()`.
    let mut runs = Vec::new();
    let (end, st) = quotes::scan_single_quote("'abc", 1, 1, 99, 0, None, &mut Some(&mut runs));
    assert_eq!((end, st), (4, ScanState::Line(LineState::Normal)));
    runs.clear();
    let (end, st, _) = lex_line_slice(
        "'abc",
        1,
        ScanState::SingleLineSingleQuote { close: 99 },
        LexCtx::default(),
        Some(1),
        Some(&mut runs),
    );
    assert_eq!((end, st), (2, ScanState::SingleLineSingleQuote { close: 4 }));
    runs.clear();
    let (end, st) = quotes::scan_single_quote("'abc'", 4, 4, 4, 4, Some(1), &mut Some(&mut runs));
    assert_eq!((end, st), (5, ScanState::Line(LineState::Normal)));
}

#[test]
fn hash_attributes_handle_bracket_char_literals_raw_strings_and_comments() {
    let mut h = Highlighter::new();

    let closed_attrs = [
        "#[sep(']')]",
        "#[sep('[')]",
        r#"#[sep('"')]"#,
        r"#[sep('\'')]",
        r#"#[sep('\"')]"#,
        r"#[sep('\u{005d}')]",
        "#[sep(b']')]",
        "#[sep('é')]",
        "#![sep(']')]",
        "#[bound('a)]",
        "#[bound('a: 'b)]",
        r##"#[doc = r"C:\dir\"]"##,
        r###"#[doc = r#"has ] and " quote"#]"###,
        r####"#[doc = r##"has "# and ]"##]"####,
        r###"#[bytes = br#"raw ] byte"#]"###,
        r###"#[cstr = cr#"raw ] cstr"#]"###,
        "#[cfg(r#type)]",
        r##"#[bar"\""]"##,
        r##"#[abr"\""]"##,
        r##"#[xcr"\""]"##,
        "#[cfg(/* ] */ unix)]",
        "#[cfg(/* [ */ unix)]",
        "#[cfg(/* outer /* ] */ inner ] */ unix)]",
        r#"#[cfg(/* " */ unix)]"#,
        "#[cfg(/**/ unix)]",
    ];
    for attr in closed_attrs {
        let src = format!("{attr} pub fn ok() {{}}");
        let p = pairs(&mut h, &src);
        assert!(p.contains(&(attr, "attribute")), "{src}: {p:?}");
        assert!(p.contains(&("pub", "keyword")), "{src}: {p:?}");
        assert!(p.contains(&("ok", "function")), "{src}: {p:?}");
    }

    // More than 255 `#` delimiters after `r` is not a Rust raw string.
    let too_many_hashes = format!("#[attr = r{}\"]\" ]", "#".repeat(256));
    let tp = pairs(&mut h, &too_many_hashes);
    assert!(tp.contains(&(too_many_hashes.as_str(), "attribute")), "{tp:?}");

    // Unclosed line comment, block comment, and raw string inside `#[...]` fall back to `#[ident`.
    for (src, head, tail, tail_kind) in [
        ("#[allow( // ]", "#[allow", "// ]", "comment"),
        ("#[cfg(/* ]", "#[cfg", "/* ]", "comment"),
        ("#[cfg(/* /* */ ]", "#[cfg", "/* /* */ ]", "comment"),
        ("#[cfg(/*/]", "#[cfg", "/*/]", "comment"),
        (r###"#[doc = r#"open ]"###, "#[doc", r###"r#"open ]"###, "string"),
    ] {
        let p = pairs(&mut h, src);
        assert!(p.contains(&(head, "attribute")), "{src}: {p:?}");
        assert!(p.contains(&(tail, tail_kind)), "{src}: {p:?}");
        assert!(!p.contains(&(src, "attribute")), "{src}: must not close at {tail_kind}: {p:?}");
    }

    // 1-byte step parity across combined multi-line attributes.
    let combined = format!(
        "{}\n#[allow( // ]\n{}\n",
        closed_attrs.join("\n"),
        r###"#[doc = r#"open ]"#] #[sep(']')]"###,
    );
    assert_one_byte_parity(&mut h, &combined);
}
