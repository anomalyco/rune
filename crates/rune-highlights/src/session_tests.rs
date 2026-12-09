use super::*;

fn lang(name: &str) -> Lang {
    Lang::from_name(name).unwrap()
}

fn step_until_done(session: &mut HighlightSession, viewport: Range<usize>, budget: StepBudget) -> usize {
    let mut calls = 0usize;
    while session.is_pending() {
        let r = session.step(viewport.clone(), budget);
        calls += 1;
        assert!(calls < 500_000, "step loop failed to terminate: {r:?}");
    }
    calls
}

#[test]
fn multiline_parity_matches_whole_source_across_all_five_constructs() {
    let cases: &[(&str, &str)] = &[
        ("c", "/* outer\n * middle ✓ 🎉\n */ int x = 1;\n"),
        (
            "rust",
            "/* outer\n /* nested 🎉\n */ still outer\n */ fn main() { let s = r#\"raw\nline\"#; }\n",
        ),
        (
            "python",
            "def f(x):\n    \"\"\"doc\n    🐍 spans\n    lines\"\"\"\n    return f\"{x!r}\" + '''a\nb'''\n",
        ),
        (
            "typescript",
            "const t = `one ${ a ? `two\n${ {b: 1}.b }` : '😀' }\nthree`;\nlet x: number = 1;\n",
        ),
        ("bash", "cat <<EOF\nhello $USER\nEOF\necho after\n"),
        ("bash", "cat <<'END'\nhello $USER\nEND\necho after\n"),
        ("bash", "cat <<-EOF\n\thello\n\tEOF\necho after\n"),
        ("html", "<script>\nconst s = `a\nb`;\n</script>\n<p>hi</p>\n"),
        ("markdown", "# H1\n```rust\n/* open\nclose */ fn f() {}\n```\nplain\n"),
    ];
    let mut oneshot = Highlighter::new();
    for &(name, src) in cases {
        let l = lang(name);
        let mut session = HighlightSession::new(l, src);
        assert_eq!(session.revision(), 0);
        assert!(session.is_pending());
        assert_eq!(session.line_status(0), Some(LineStatus::Pending));

        step_until_done(&mut session, 0..2, StepBudget::new(1, 64));
        assert!(!session.is_pending());
        assert_eq!(session.phase(), SessionPhase::Ready);
        let got = session.doc_tokens_in_lines(0..session.line_count());
        let want = oneshot.highlight(l, src);
        assert_eq!(got, want, "parity mismatch for {name}");
        assert_eq!(session.text(), src, "text roundtrip mismatch for {name}");
    }
}

#[test]
fn large_documents_past_128_kib_preserve_multiline_color_and_support_viewport_seeks() {
    let pad = "alpha_123456789 beta_123456789 gamma_123456789\n".repeat(3_200); // ~150 KiB
    assert!(pad.len() > 128 * 1024);

    let cases: &[(&str, String)] = &[
        ("c", format!("/* open\n{pad}*/ int after = 42;\n")),
        ("rust", format!("/* outer /* inner\n{pad}*/ still outer\n*/ fn after() -> u32 {{ 42 }}\n")),
        ("python", format!("\"\"\"\n{pad}\"\"\"\ndef after():\n    return 42\n")),
        ("typescript", format!("const tmpl = `\n{pad}${{1 + 2}} done`;\nexport const after = 42;\n")),
        ("bash", format!("cat <<EOF\n{pad}EOF\necho after\n")),
    ];

    let mut oneshot = Highlighter::new();
    for (name, src) in cases {
        let l = lang(name);
        let mut session = HighlightSession::new(l, src);
        let lc = session.line_count();
        assert!(lc > 3_200);

        // Seek straight to a viewport well past 128 KiB with a bounded budget.
        let vp = (lc - 4)..lc;
        assert!(!session.is_viewport_ready(vp.clone()));
        assert_eq!(session.line_status(lc - 2), Some(LineStatus::Pending));

        let mut steps = 0usize;
        while !session.is_viewport_ready(vp.clone()) {
            let r = session.step(vp.clone(), StepBudget::new(256, 32 * 1024));
            steps += 1;
            assert!(r.lines_processed <= 256);
            assert!(steps < 500);
        }
        assert!(steps > 1, "bounded budget should take multiple steps for {name}");
        assert_eq!(session.line_status(lc - 2), Some(LineStatus::Ready));

        // Middle lines inside the >128 KiB multiline construct must be colored identically
        // to whole-source lexing, and lines after the closing delimiter must resume normal code.
        let want = oneshot.highlight(l, src);
        let got = session.doc_tokens_in_lines(0..lc);
        assert_eq!(got, want, "large doc parity failed for {name}");
        assert!(session.memory_bytes() > 0);
    }
}

#[test]
fn editing_opener_near_byte_zero_past_128_kib_recolors_entire_document() {
    let body = "int val = 1 + 2; const char *s = \"ok\";\n".repeat(3_600); // ~140 KiB
    assert!(body.len() > 128 * 1024);

    let initial = format!("/*\n{body}*/\nint tail = 9;\n");
    let mut session = HighlightSession::new(lang("c"), &initial);
    session.flush();
    assert_eq!(session.revision(), 0);

    // Replace "/*" at line 0, bytes 0..2 with "//", flipping ~140 KiB of comment back to code.
    let report = session
        .apply_edit(SessionEdit::from_line_bytes(
            LineBytePos::new(0, 0),
            LineBytePos::new(0, 2),
            "//",
        ))
        .unwrap();
    assert!(report.changed);
    assert_eq!(report.revision, 1);
    assert!(report.pending);
    assert_eq!(report.next_pending_line, Some(0));

    let lc = session.line_count();
    let far_line = lc - 4;
    assert_eq!(session.line_status(far_line), Some(LineStatus::Pending));

    // Step only partway first and confirm lines past the cursor remain explicitly Pending.
    let partial = session.step(far_line..lc, StepBudget::lines(100));
    assert!(!partial.viewport_ready);
    assert!(partial.pending);
    assert_eq!(session.line_status(50), Some(LineStatus::Ready));
    assert_eq!(session.line_status(far_line), Some(LineStatus::Pending));

    // Finish and verify exact token parity against whole-source Highlight.
    step_until_done(&mut session, far_line..lc, StepBudget::new(512, 64 * 1024));
    let expected_src = format!("//\n{body}*/\nint tail = 9;\n");
    assert_eq!(session.text(), expected_src);
    let want = Highlighter::new().highlight(lang("c"), &expected_src);
    assert_eq!(session.doc_tokens_in_lines(0..lc), want);

    // Repeat with Rust nested block comments: removing inner "/*" closes the comment early.
    let rust_body = "let count: usize = 7;\n".repeat(6_000); // ~132 KiB
    let rust_init = format!("/* /*\n*/\n{rust_body}*/\nfn end() {{}}\n");
    let mut rs = HighlightSession::new(lang("rust"), &rust_init);
    rs.flush();
    rs.apply_byte_edit(3..5, "  ").unwrap();
    rs.flush();
    let rust_after = format!("/*   \n*/\n{rust_body}*/\nfn end() {{}}\n");
    assert_eq!(rs.text(), rust_after);
    assert_eq!(
        rs.doc_tokens_in_lines(0..rs.line_count()),
        Highlighter::new().highlight(lang("rust"), &rust_after)
    );
}

#[test]
fn disjoint_edits_converge_early_and_viewport_stops_before_background() {
    let mut src = String::new();
    for i in 0..200 {
        src.push_str(&format!("let var_{i} = {i};\n"));
    }
    let mut session = HighlightSession::new(lang("rust"), &src);
    // Prioritize viewport 0..20: stops at line 20 once viewport becomes ready.
    let r1 = session.step(0..20, StepBudget::lines(100));
    assert!(r1.viewport_ready);
    assert!(r1.pending);
    assert_eq!(r1.next_pending_line, Some(20));
    assert_eq!(r1.settled_lines, Some(0..20));

    // Next call sees viewport already ready and advances background lines.
    let r2 = session.step(0..20, StepBudget::lines(50));
    assert!(r2.viewport_ready);
    assert!(r2.pending);
    assert_eq!(r2.next_pending_line, Some(70));

    session.flush();
    assert!(!session.is_pending());

    // Edit line 2 and line 150 without changing multiline state: only 2 lines re-tokenize.
    let report = session
        .apply_edits(&[
            SessionEdit::from_line_bytes(LineBytePos::new(150, 4), LineBytePos::new(150, 7), "foo"),
            SessionEdit::from_line_bytes(LineBytePos::new(2, 4), LineBytePos::new(2, 7), "bar"),
        ])
        .unwrap();
    assert!(report.changed);
    assert_eq!(report.revision, 1);
    assert_eq!(session.line_status(0), Some(LineStatus::Ready));
    assert_eq!(session.line_status(1), Some(LineStatus::Ready));
    assert_eq!(session.line_status(2), Some(LineStatus::Pending));

    let s1 = session.step(0..20, StepBudget::lines(1));
    assert_eq!(s1.lines_processed, 1);
    // Line 2 converged immediately, jumping the pending cursor straight to line 150!
    assert_eq!(s1.next_pending_line, Some(150));
    assert!(s1.viewport_ready);
    assert_eq!(session.line_status(100), Some(LineStatus::Ready));
    assert_eq!(session.line_status(150), Some(LineStatus::Pending));

    let s2 = session.step(0..20, StepBudget::lines(1));
    assert_eq!(s2.lines_processed, 1);
    assert!(!s2.pending);

    let full = session.text();
    assert_eq!(
        session.doc_tokens_in_lines(0..session.line_count()),
        Highlighter::new().highlight(lang("rust"), &full)
    );
}

#[test]
fn same_line_multi_edits_merge_and_noop_edits_do_not_bump_revision() {
    let mut session = HighlightSession::new(lang("rust"), "let alpha = beta;\n");
    session.flush();

    let noop = session
        .apply_edit(SessionEdit::from_line_bytes(
            LineBytePos::new(0, 4),
            LineBytePos::new(0, 9),
            "alpha",
        ))
        .unwrap();
    assert!(!noop.changed);
    assert_eq!(noop.revision, 0);

    let empty_batch = session.apply_edits(&[]).unwrap();
    assert!(!empty_batch.changed);
    assert_eq!(empty_batch.revision, 0);

    let merged = session
        .apply_edits(&[
            SessionEdit::from_line_bytes(LineBytePos::new(0, 12), LineBytePos::new(0, 16), "two"),
            SessionEdit::from_line_bytes(LineBytePos::new(0, 4), LineBytePos::new(0, 9), "one"),
        ])
        .unwrap();
    assert!(merged.changed);
    assert_eq!(merged.revision, 1);
    session.flush();
    assert_eq!(session.text(), "let one = two;\n");
    assert_eq!(
        session.doc_tokens_in_lines(0..session.line_count()),
        Highlighter::new().highlight(lang("rust"), "let one = two;\n")
    );
}

#[test]
fn utf8_multibyte_emoji_surrogate_pairs_and_validation_errors() {
    // 'é' = 2B / 1 u16, '日' = 3B / 1 u16, '🎉' = 4B / 2 u16, '😀' = 4B / 2 u16.
    let src = "let s = \"é日🎉\";\nlet t = \"😀\";\n";
    let mut session = HighlightSession::new(lang("rust"), src);
    session.flush();

    assert_eq!(
        session.doc_tokens_in_lines(0..session.line_count()),
        Highlighter::new().highlight(lang("rust"), src)
    );

    // Byte offsets on line 0: `let s = "` = 9, 'é' = 9..11, '日' = 11..14, '🎉' = 14..18, `";` = 18..20.
    // UTF-16 units on line 0: 9, 'é' = 9..10, '日' = 10..11, '🎉' = 11..13, `";` = 13..15.
    assert_eq!(session.line_byte_len(0), Some(20));
    assert_eq!(session.line_utf16_len(0), Some(15));
    assert_eq!(session.utf8_to_utf16(LineBytePos::new(0, 14)), Ok(Utf16Pos::new(0, 11)));
    assert_eq!(session.utf8_to_utf16(LineBytePos::new(0, 18)), Ok(Utf16Pos::new(0, 13)));
    assert_eq!(session.utf16_to_utf8(Utf16Pos::new(0, 11)), Ok(LineBytePos::new(0, 14)));
    assert_eq!(session.utf16_to_utf8(Utf16Pos::new(0, 13)), Ok(LineBytePos::new(0, 18)));

    // Mid-surrogate-pair UTF-16 offset must be rejected rather than producing WTF-8.
    assert_eq!(
        session.utf16_to_utf8(Utf16Pos::new(0, 12)),
        Err(EditError::SplitsSurrogatePair { line: 0, unit: 12 })
    );
    assert_eq!(
        session.apply_edit(SessionEdit::from_utf16(
            Utf16Pos::new(0, 12),
            Utf16Pos::new(0, 13),
            "x",
        )),
        Err(EditError::SplitsSurrogatePair { line: 0, unit: 12 })
    );

    // Mid-UTF-8-scalar byte offsets must be rejected.
    assert_eq!(
        session.utf8_to_utf16(LineBytePos::new(0, 15)),
        Err(EditError::InvalidCharBoundary { offset: 15 })
    );
    assert_eq!(
        session.apply_byte_edit(15..18, "x"),
        Err(EditError::InvalidCharBoundary { offset: 15 })
    );

    // Bounds, inverted ranges, and overlapping edits.
    assert_eq!(
        session.apply_edit(SessionEdit::from_line_bytes(
            LineBytePos::new(99, 0),
            LineBytePos::new(99, 0),
            "x",
        )),
        Err(EditError::LineOutOfBounds { line: 99, line_count: 3 })
    );
    assert_eq!(
        session.apply_edit(SessionEdit::from_line_bytes(
            LineBytePos::new(0, 5),
            LineBytePos::new(0, 2),
            "x",
        )),
        Err(EditError::InvertedRange)
    );
    assert_eq!(
        session.apply_edits(&[
            SessionEdit::from_line_bytes(LineBytePos::new(0, 0), LineBytePos::new(0, 4), "a"),
            SessionEdit::from_line_bytes(LineBytePos::new(0, 3), LineBytePos::new(0, 5), "b"),
        ]),
        Err(EditError::OverlappingEdits)
    );
    assert_eq!(
        session.apply_edits(&[
            SessionEdit::from_line_bytes(LineBytePos::new(0, 2), LineBytePos::new(0, 2), "a"),
            SessionEdit::from_line_bytes(LineBytePos::new(0, 2), LineBytePos::new(0, 2), "b"),
        ]),
        Err(EditError::OverlappingEdits)
    );

    // Replace the emoji via UTF-16 positions and verify parity.
    session
        .apply_edit(SessionEdit::from_utf16(Utf16Pos::new(0, 11), Utf16Pos::new(0, 13), "🐍"))
        .unwrap();
    session.flush();
    let expected = "let s = \"é日🐍\";\nlet t = \"😀\";\n";
    assert_eq!(session.text(), expected);
    assert_eq!(
        session.doc_tokens_in_lines(0..session.line_count()),
        Highlighter::new().highlight(lang("rust"), expected)
    );
}

#[test]
fn line_endings_crlf_cr_lf_and_mid_crlf_byte_edits() {
    // CRLF parity matches one-shot Highlighter verbatim.
    let crlf = "/* open\r\n * 🎉\r\n */ int x = 1;\r\n";
    let mut s_crlf = HighlightSession::new(lang("c"), crlf);
    s_crlf.flush();
    assert_eq!(s_crlf.line_ending(0), Some(LineEnding::Crlf));
    assert_eq!(s_crlf.line_ending(1), Some(LineEnding::Crlf));
    assert_eq!(s_crlf.line_ending(2), Some(LineEnding::Crlf));
    assert_eq!(s_crlf.line_ending(3), Some(LineEnding::None));
    assert_eq!(s_crlf.text(), crlf);
    assert_eq!(
        s_crlf.doc_tokens_in_lines(0..s_crlf.line_count()),
        Highlighter::new().highlight(lang("c"), crlf)
    );

    // Lone CR is normalized to LF for the lexer while preserving LineEnding::Cr and byte offsets.
    let cr = "/*\rabc */ int x;\r";
    let mut s_cr = HighlightSession::new(lang("c"), cr);
    s_cr.flush();
    assert_eq!(s_cr.line_ending(0), Some(LineEnding::Cr));
    assert_eq!(s_cr.line_ending(1), Some(LineEnding::Cr));
    assert_eq!(s_cr.line_ending(2), Some(LineEnding::None));
    assert_eq!(s_cr.text(), cr);
    assert_eq!(
        s_cr.doc_tokens_in_lines(0..s_cr.line_count()),
        Highlighter::new().highlight(lang("c"), &cr.replace('\r', "\n"))
    );

    // All mid-CRLF byte edit cases on "a\r\nb" (bytes: 'a'=0, '\r'=1, '\n'=2, 'b'=3).
    let cases: &[(Range<usize>, &str, &str)] = &[
        (1..2, "", "a\nb"),
        (2..3, "", "a\rb"),
        (2..2, "X", "a\rX\nb"),
        (0..2, "Z", "Z\nb"),
        (2..4, "Z", "a\rZ"),
        (1..3, "", "ab"),
        (2..2, "", "a\r\nb"),
    ];
    for (range, rep, expected) in cases {
        let mut s = HighlightSession::new(lang("c"), "a\r\nb");
        let report = s.apply_byte_edit(range.clone(), rep).unwrap();
        assert_eq!(report.changed, *expected != "a\r\nb", "range {range:?} rep {rep:?}");
        assert_eq!(s.text(), *expected, "range {range:?} rep {rep:?}");
        assert_eq!(s.byte_len(), expected.len());
    }
}

#[test]
fn long_line_cutoff_reports_plain_without_corrupting_downstream_multiline_state() {
    let long_opener = format!("int x = {}0; /* open\nstill comment */ int y = 2;\n", "1 + ".repeat(8_000));
    assert!(long_opener.len() > SessionConfig::DEFAULT_MAX_LINE_BYTES);

    let mut session = HighlightSession::new(lang("c"), &long_opener);
    // Small byte budget forces sub-line preemption on line 0.
    let first = session.step(0..3, StepBudget::new(8, 2_048));
    assert!(first.pending);
    assert_eq!(session.phase(), SessionPhase::Pending { next_line: 0, mid_line: true });
    assert_eq!(session.line_status(0), Some(LineStatus::Pending));
    assert_eq!(session.line_status(1), Some(LineStatus::Pending));

    step_until_done(&mut session, 0..3, StepBudget::new(8, 4_096));
    assert_eq!(session.phase(), SessionPhase::Ready);

    // Line 0 exceeds default 20 KiB cutoff -> explicitly Plain with empty runs.
    let l0 = session.line_tokens(0).unwrap();
    assert_eq!(l0.status, LineStatus::Plain);
    assert!(l0.runs.is_empty());

    // Line 1 MUST still be Ready and recognize "still comment */" as a comment token!
    let l1 = session.line_tokens(1).unwrap();
    assert_eq!(l1.status, LineStatus::Ready);
    assert!(!l1.runs.is_empty());
    assert_eq!(l1.runs[0].1.name(), "comment");
    // Highlights folds the trailing ASCII space into the preceding run.
    assert_eq!(l1.runs[0].0, 0.."still comment */ ".len());

    // Disabling the cutoff reveals line 0's already-tokenized runs without re-lexing.
    session.set_config(SessionConfig::new().with_max_line_bytes(None));
    assert!(!session.is_pending());
    assert_eq!(
        session.doc_tokens_in_lines(0..session.line_count()),
        Highlighter::new().highlight(lang("c"), &long_opener)
    );
}

#[test]
fn plain_evict_reset_set_lang_and_all_80_languages_parity() {
    // Plain session allocates no Wasm instance and edits accurately.
    let mut plain = HighlightSession::new(Lang::PLAIN, "one\r\ntwo\n");
    assert!(!plain.is_pending());
    assert_eq!(plain.phase(), SessionPhase::Ready);
    assert_eq!(plain.line_status(0), Some(LineStatus::Plain));
    assert!(plain.memory_bytes() < 4096);
    plain.apply_byte_edit(0..3, "1").unwrap();
    assert_eq!(plain.text(), "1\r\ntwo\n");

    // Evict releases all backing memory; edits return Evicted until reset().
    let mut rs = HighlightSession::new(lang("rust"), "fn main() {}\n");
    assert!(rs.memory_bytes() > 0);
    let stamp0 = rs.stamp();
    assert_eq!(stamp0.lexer_digest.len(), 64);
    assert_eq!(stamp0.lexer_digest, LEXER_DIGEST);
    assert_eq!(stamp0.revision, 0);

    rs.evict();
    assert!(rs.is_evicted());
    assert_eq!(rs.memory_bytes(), 0);
    assert_eq!(rs.line_count(), 0);
    assert_eq!(rs.revision(), 1);
    assert_eq!(rs.apply_byte_edit(0..0, "x"), Err(EditError::Evicted));

    rs.reset("let a = 1;\n");
    assert!(!rs.is_evicted());
    assert_eq!(rs.revision(), 2);
    rs.flush();
    assert_eq!(rs.line_status(0), Some(LineStatus::Ready));

    rs.set_lang(Lang::PLAIN);
    assert_eq!(rs.revision(), 3);
    assert_eq!(rs.line_status(0), Some(LineStatus::Plain));
    assert_eq!(rs.text(), "let a = 1;\n");

    // Every registered lexer matches whole-source Highlighter on multiline + CRLF text.
    let sample = "/* a\nb */\n\"x\ny\"\nfoo = 123 # comment\r\nbar = 456\r\n";
    let mut oneshot = Highlighter::new();
    for l in Lang::all() {
        let mut s = HighlightSession::new(l, sample);
        s.flush();
        assert_eq!(
            s.doc_tokens_in_lines(0..s.line_count()),
            oneshot.highlight(l, sample),
            "80-lang parity mismatch for {}",
            l.name()
        );
    }
}