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

const STEP_BUDGET_BYTES: usize = 2_048;
// Single-quoted test inputs contain no `#[...]` attribute (whose 512-byte scan cap produced the
// looser `2_048 + 520 = 2_568` bound in `tests.rs`). At most one trailing `\u{12345678}` escape
// plus closing `'` (+12 B) or char literal `'\u{12345678}'` (+13 B) crosses `STEP_BUDGET_BYTES`.
const MAX_STEP_BYTES: usize = STEP_BUDGET_BYTES + 16;
// Long-span probe/scan steps record at most 1 op per probed or scanned byte plus outer-loop
// entry, phase-transition, and exit checks (exact peak: 2_051 ops, vs. `2_048 * 8 = 16_384`).
const MAX_LONG_SPAN_STEP_OPS: usize = STEP_BUDGET_BYTES + 16;
// Dense 4-byte `'a '` strings record 7 ops per 5 `(advanced + probe_bytes)` (peaking at 2_870 ops
// per 2_048-byte step); dense 3-byte unclosed `'a ` tokens record 5 ops per 4 (peaking at 2_561).
const MAX_SHORT_QUOTE_STEP_OPS: usize = (STEP_BUDGET_BYTES * 3) / 2;

#[derive(Clone, Copy)]
struct BudgetCase<'a> {
    label: &'a str,
    line: &'a str,
    max_step_ops: usize,
    max_passes: usize,
    expect_probe_yield: bool,
    expected_kind: Option<&'a str>,
}

fn assert_budgeted_single_quote(
    oneshot: &mut Highlighter,
    case: &BudgetCase<'_>,
) -> (usize, usize) {
    let BudgetCase { label, line, max_step_ops, max_passes, expect_probe_yield, expected_kind } =
        *case;
    let _ = take_scan_ops();
    let want = oneshot.highlight(Lang::AUTO, line);
    let oneshot_ops = take_scan_ops();
    let oneshot_cap = line.len() * max_passes + 64;
    assert!(
        oneshot_ops <= oneshot_cap,
        "{label}: oneshot ops {oneshot_ops} exceeded {oneshot_cap} (len={})",
        line.len()
    );
    assert_valid_runs(line, &want);
    match expected_kind {
        Some(kind) => assert!(
            want.iter().any(|(_, t)| t.name() == kind),
            "{label}: missing {kind} run"
        ),
        None => assert!(
            !want.iter().any(|(_, t)| t.name() == "string"),
            "{label}: unexpected string run"
        ),
    }

    let mut session = HighlightSession::with_config(
        Lang::AUTO,
        line,
        SessionConfig::new().with_max_line_bytes(None),
    );
    let _ = take_scan_ops();
    let mut session_ops = 0usize;
    let mut total_bytes = 0usize;
    let mut steps = 0usize;
    let mut saw_probe_yield = false;
    let max_steps = (line.len() * max_passes) / STEP_BUDGET_BYTES + 16;
    while session.is_pending() {
        let r = session.step(0..1, StepBudget::new(1, STEP_BUDGET_BYTES));
        let step_ops = take_scan_ops();
        assert!(
            step_ops <= max_step_ops,
            "{label}: step {steps} performed {step_ops} scan ops (> {max_step_ops})"
        );
        assert!(
            r.bytes_processed <= MAX_STEP_BYTES,
            "{label}: step {steps} processed {} bytes (> {MAX_STEP_BYTES})",
            r.bytes_processed
        );
        if session.is_pending() && r.bytes_processed == 0 {
            saw_probe_yield = true;
        }
        session_ops += step_ops;
        total_bytes += r.bytes_processed;
        steps += 1;
        assert!(steps <= max_steps, "{label}: too many steps ({steps} > {max_steps})");
    }
    let session_cap = line.len() * max_passes + steps * 4 + 64;
    assert!(
        session_ops <= session_cap,
        "{label}: session ops {session_ops} exceeded {session_cap} (len={})",
        line.len()
    );
    let min_steps = line.len() / MAX_STEP_BYTES;
    assert!(steps >= min_steps, "{label}: expected >= {min_steps} budgeted steps, got {steps}");
    assert_eq!(total_bytes, line.len(), "{label}: bytes_processed sum mismatch");
    if expect_probe_yield {
        assert!(saw_probe_yield, "{label}: expected lookahead probe to yield mid-line");
    }
    assert_eq!(session.doc_tokens_in_lines(0..1), want, "{label}: budgeted parity");
    (session_ops, steps)
}

fn assert_one_byte_parity(h: &mut Highlighter, src: &str) {
    assert_one_byte_parity_bounded(h, src, None);
}

fn assert_one_byte_parity_bounded(h: &mut Highlighter, src: &str, max_step_ops: Option<usize>) {
    let want = h.highlight(Lang::AUTO, src);
    assert_valid_runs(src, &want);
    let mut session = HighlightSession::with_config(
        Lang::AUTO,
        src,
        SessionConfig::new().with_max_line_bytes(None),
    );
    let _ = take_scan_ops();
    let mut steps = 0usize;
    let mut saw_mid_line = false;
    while session.is_pending() {
        let _ = session.step(0..session.line_count(), StepBudget::new(1, 1));
        let step_ops = take_scan_ops();
        if let Some(limit) = max_step_ops {
            assert!(
                step_ops <= limit,
                "1-byte step {steps} performed {step_ops} ops (> {limit}, len={})",
                src.len()
            );
        }
        if matches!(session.phase(), SessionPhase::Pending { mid_line: true, .. }) {
            saw_mid_line = true;
        }
        steps += 1;
    }
    if max_step_ops.is_some() && src.len() > STEP_BUDGET_BYTES {
        assert!(saw_mid_line, "expected mid-line preemption on len={}", src.len());
        // `CharTail` `FindQuote` + `Close` + `SingleLineSingleQuote` stays within 3 passes.
        assert!(
            steps <= src.len() * 3 + 16,
            "1-byte stepping took {steps} steps for {} B",
            src.len()
        );
    }
    if src.len() <= 256 {
        assert_eq!(
            session.doc_tokens_in_lines(0..session.line_count()),
            want,
            "1-byte parity: {src:?}"
        );
    } else {
        assert_eq!(
            session.doc_tokens_in_lines(0..session.line_count()),
            want,
            "1-byte parity (len={})",
            src.len()
        );
    }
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

    // Cached blocker lookup stays `O(n)` across 16 KiB, 32 KiB, and 98 KiB (an unbudgeted
    // quadratic scan scales ~4x from 16 KiB to 32 KiB and ~9x from 32 KiB to 98 KiB).
    let adv_16k = format!("{}{{ '", r"'a \'b ".repeat(2_341));
    let adv_32k = format!("{}{{ '", r"'a \'b ".repeat(4_681));
    let adv_98k = format!("{}{{ '", r"'a \'b ".repeat(14_000));
    let mut run_adv = |label: &str, line: &str| {
        assert_budgeted_single_quote(
            &mut h,
            &BudgetCase {
                label,
                line,
                max_step_ops: MAX_LONG_SPAN_STEP_OPS,
                max_passes: 2,
                expect_probe_yield: false,
                expected_kind: Some("label"),
            },
        )
    };
    let (ops_16k, steps_16k) = run_adv("adv_16k", &adv_16k);
    let (ops_32k, steps_32k) = run_adv("adv_32k", &adv_32k);
    let (ops_98k, steps_98k) = run_adv("adv_98k", &adv_98k);
    assert!(ops_32k <= ops_16k * 3, "expected linear ops: 16k={ops_16k}, 32k={ops_32k}");
    assert!(ops_98k <= ops_32k * 4, "expected linear ops: 32k={ops_32k}, 98k={ops_98k}");
    assert!(steps_32k <= steps_16k * 3, "expected linear steps: 16k={steps_16k}, 32k={steps_32k}");
    assert!(steps_98k <= steps_32k * 4, "expected linear steps: 32k={steps_32k}, 98k={steps_98k}");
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
        (
            "ident_sq",
            format!("let a = '{}';", "a".repeat(100_000)),
            MAX_LONG_SPAN_STEP_OPS,
            2,
            true,
            Some("string"),
        ),
        (
            "multi_sq",
            format!("let b = 'hello {}';", "word ".repeat(20_000)),
            MAX_LONG_SPAN_STEP_OPS,
            2,
            true,
            Some("string"),
        ),
        (
            "non_ident_sq",
            format!("let c = '{}';", "1234\\n".repeat(16_500)),
            MAX_LONG_SPAN_STEP_OPS,
            2,
            true,
            Some("string"),
        ),
        (
            "escaped_ident_sq",
            format!("let d = 'prefix {}';", "a\\'".repeat(33_000)),
            MAX_LONG_SPAN_STEP_OPS,
            2,
            true,
            Some("string"),
        ),
        (
            "unicode_escape_sq",
            format!("let u = 'prefix {}';", r"\u{12345678}".repeat(9_000)),
            MAX_LONG_SPAN_STEP_OPS,
            2,
            true,
            Some("string"),
        ),
        (
            "unclosed_long_ident",
            format!("let e = '{}", "a".repeat(100_000)),
            MAX_LONG_SPAN_STEP_OPS,
            2,
            true,
            Some("label"),
        ),
        (
            "unclosed_non_ident",
            format!("let g = ' {}", "x ".repeat(50_000)),
            MAX_LONG_SPAN_STEP_OPS,
            2,
            true,
            None,
        ),
        (
            "char_tail_sq",
            format!("let f = 'a ','{}", " ".repeat(100_000)),
            MAX_LONG_SPAN_STEP_OPS,
            2,
            true,
            Some("label"),
        ),
        // `CharTail` `FindQuote` scans the trailing `'111...'`, then `Close` and
        // `SingleLineSingleQuote` scan it to emit the string (3 passes total).
        (
            "char_tail_find_quote",
            format!("let h = 'a ',' '{}'", "1".repeat(100_000)),
            MAX_LONG_SPAN_STEP_OPS,
            3,
            true,
            Some("string"),
        ),
        (
            "repeated_short_sq_32k",
            "'a '".repeat(8_192),
            MAX_SHORT_QUOTE_STEP_OPS,
            2,
            false,
            Some("string"),
        ),
    ];

    let mut oneshot = Highlighter::new();
    for (label, line, max_step_ops, max_passes, expect_probe_yield, expected_kind) in &cases {
        assert_budgeted_single_quote(
            &mut oneshot,
            &BudgetCase {
                label,
                line,
                max_step_ops: *max_step_ops,
                max_passes: *max_passes,
                expect_probe_yield: *expect_probe_yield,
                expected_kind: *expected_kind,
            },
        );
    }

    // Repeated unclosed `'ident` tokens also stay strictly linear between 16 KiB and 32 KiB.
    let rep_16k = "'a ".repeat(5_462);
    let rep_32k = "'a ".repeat(10_923);
    let (rep_ops_16k, rep_steps_16k) = assert_budgeted_single_quote(
        &mut oneshot,
        &BudgetCase {
            label: "repeated_unclosed_ident_16k",
            line: &rep_16k,
            max_step_ops: MAX_SHORT_QUOTE_STEP_OPS,
            max_passes: 2,
            expect_probe_yield: false,
            expected_kind: Some("label"),
        },
    );
    let (rep_ops_32k, rep_steps_32k) = assert_budgeted_single_quote(
        &mut oneshot,
        &BudgetCase {
            label: "repeated_unclosed_ident_32k",
            line: &rep_32k,
            max_step_ops: MAX_SHORT_QUOTE_STEP_OPS,
            max_passes: 2,
            expect_probe_yield: false,
            expected_kind: Some("label"),
        },
    );
    assert!(rep_ops_32k <= rep_ops_16k * 3, "repeated ops: 16k={rep_ops_16k}, 32k={rep_ops_32k}");
    assert!(
        rep_steps_32k <= rep_steps_16k * 3,
        "repeated steps: 16k={rep_steps_16k}, 32k={rep_steps_32k}"
    );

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
fn single_quoted_large_inputs_match_oneshot_under_one_byte_steps() {
    let mut h = Highlighter::new();
    let inputs = [
        format!("let a = '{}';", "a".repeat(4_200)),
        format!("let b = 'hello {}🎉 {}';", r"word \'é ".repeat(480), r"\u{1F389}"),
        format!("let c = '{}", "a".repeat(4_200)),
        format!("let d = ' {}", r"x \' ".repeat(840)),
        format!("let e = 'a ',' '{}'", "1".repeat(4_200)),
        "'a ".repeat(1_400),
        format!("{}{{ '", r"'a \'b ".repeat(600)),
    ];
    for src in &inputs {
        assert!(
            src.len() > STEP_BUDGET_BYTES,
            "expected > {STEP_BUDGET_BYTES} B, got {}",
            src.len()
        );
        assert_one_byte_parity_bounded(&mut h, src, Some(16));
    }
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
