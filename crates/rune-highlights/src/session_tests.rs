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
    assert_eq!(report.line_changes, vec![LineChange { old_lines: 0..1, new_lines: 0..1 }]);

    let lc = session.line_count();
    let far_line = lc - 4;
    assert_eq!(session.line_status(far_line), Some(LineStatus::Pending));
    // Untouched pending lines below the edit preserve previous tokens to avoid uncolored flashes;
    // the edited line itself has its previous token record cleared until re-tokenized.
    assert!(session.line_tokens(0).unwrap().runs.is_empty());
    let stale = session.line_tokens(far_line).unwrap();
    assert_eq!(stale.status, LineStatus::Pending);
    assert!(!stale.runs.is_empty());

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
    assert_eq!(
        report.line_changes,
        vec![
            LineChange { old_lines: 2..3, new_lines: 2..3 },
            LineChange { old_lines: 150..151, new_lines: 150..151 },
        ]
    );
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
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        assert_eq!(stamp0.lexer_digest.len(), 64);
        assert_eq!(stamp0.lexer_digest, LEXER_DIGEST);
    }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    assert_ne!(stamp0.lexer_digest, LEXER_DIGEST);
    assert_eq!(stamp0.revision, 0);

    rs.evict();
    assert!(rs.is_evicted());
    assert!(!rs.is_viewport_ready(0..1));
    assert!(!rs.step(0..1, StepBudget::DEFAULT).viewport_ready);
    assert_eq!(rs.line_status(0), None);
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
            "all-lang parity mismatch for {}",
            l.name()
        );
    }
}

#[test]
fn apply_byte_edit_coalesces_newly_formed_crlf_across_live_plain_and_fresh() {
    type CrlfCase<'a> = (&'a str, Range<usize>, &'a str, &'a str, usize, &'a [LineEnding]);
    let cases: &[CrlfCase<'_>] = &[
        ("a\rb", 2..2, "\n", "a\r\nb", 2, &[LineEnding::Crlf, LineEnding::None]),
        ("a\nb", 1..1, "\r", "a\r\nb", 2, &[LineEnding::Crlf, LineEnding::None]),
        ("a\rX\nb", 2..3, "", "a\r\nb", 2, &[LineEnding::Crlf, LineEnding::None]),
        ("a\r\r\nb", 2..3, "", "a\r\nb", 2, &[LineEnding::Crlf, LineEnding::None]),
        ("a\r\n\nb", 2..3, "", "a\r\nb", 2, &[LineEnding::Crlf, LineEnding::None]),
        ("a\rX\nb", 2..3, "\n", "a\r\n\nb", 3, &[LineEnding::Crlf, LineEnding::Lf, LineEnding::None]),
        ("a\rX\nb", 2..3, "\r", "a\r\r\nb", 3, &[LineEnding::Cr, LineEnding::Crlf, LineEnding::None]),
        (
            "a\rX\nb",
            2..3,
            "\n\r",
            "a\r\n\r\nb",
            3,
            &[LineEnding::Crlf, LineEnding::Crlf, LineEnding::None],
        ),
    ];

    for (initial, range, rep, want_text, want_lines, want_endings) in cases {
        let mut live = HighlightSession::new(lang("c"), initial);
        let mut plain = HighlightSession::new(Lang::PLAIN, initial);
        let mut fresh = HighlightSession::new(lang("c"), want_text);
        live.flush();
        fresh.flush();

        let live_rep = live.apply_byte_edit(range.clone(), rep).unwrap();
        let plain_rep = plain.apply_byte_edit(range.clone(), rep).unwrap();
        live.flush();

        assert!(live_rep.changed && plain_rep.changed, "{initial:?} {range:?} -> {rep:?}");
        assert_eq!(live.text(), *want_text, "live text for {initial:?} {range:?}");
        assert_eq!(plain.text(), *want_text, "plain text for {initial:?} {range:?}");
        assert_eq!(live.line_count(), *want_lines, "live line_count for {initial:?} {range:?}");
        assert_eq!(plain.line_count(), *want_lines, "plain line_count for {initial:?} {range:?}");
        assert_eq!(fresh.line_count(), *want_lines);
        assert_eq!(live.byte_len(), want_text.len());
        assert_eq!(plain.byte_len(), want_text.len());
        for (i, &eol) in want_endings.iter().enumerate() {
            assert_eq!(live.line_ending(i), Some(eol), "live eol[{i}] for {initial:?} {range:?}");
            assert_eq!(plain.line_ending(i), Some(eol), "plain eol[{i}] for {initial:?} {range:?}");
            assert_eq!(fresh.line_ending(i), Some(eol));
        }
        assert_eq!(
            live.doc_tokens_in_lines(0..live.line_count()),
            fresh.doc_tokens_in_lines(0..fresh.line_count()),
            "token parity for {initial:?} {range:?}"
        );
    }
}

#[test]
fn flush_through_and_mid_line_step_report_accurate_bytes_processed() {
    let src = "let alpha = 1;\nlet beta = 2;\nlet gamma = 3;\n";
    let mut s = HighlightSession::new(lang("rust"), src);
    let r = s.flush_through(2);
    assert_eq!(r.lines_processed, 2);
    assert_eq!(r.bytes_processed, "let alpha = 1;\nlet beta = 2;\n".len());
    let rest = s.flush();
    assert_eq!(rest.bytes_processed, "let gamma = 3;\n".len());

    // Mid-line scan resumed via flush_through sums to the actual line bytes without double-counting.
    let long_line = format!("int x = {}0;\n", "1 + ".repeat(2_000));
    let mut ls = HighlightSession::new(lang("c"), &long_line);
    let s1 = ls.step(0..1, StepBudget::new(1, 2_048));
    assert_eq!(s1.bytes_processed, 2_048);
    assert_eq!(ls.phase(), SessionPhase::Pending { next_line: 0, mid_line: true });
    let s2 = ls.flush_through(1);
    assert_eq!(s1.bytes_processed + s2.bytes_processed, long_line.len());

    // Resuming mid-line via step() stays strictly budgeted (never switches to byte_budget = 0).
    // On 8,011 bytes with a 2,048-unit cap, switching to 0 once scanned_bytes >= len would finish
    // in 4 calls; staying budgeted yields ~10 slices and identical token output.
    let mut bounded = HighlightSession::new(lang("c"), &long_line);
    let mut slices = 0usize;
    while bounded.line_status(0) == Some(LineStatus::Pending) {
        let r = bounded.step(0..1, StepBudget::new(8, 2_048));
        assert!(r.bytes_processed <= 2_048);
        slices += 1;
        assert!(slices < 100);
    }
    assert!(slices > 4, "expected strictly bounded sub-line slices (> 4), got {slices}");
    bounded.flush();
    assert_eq!(
        bounded.doc_tokens_in_lines(0..bounded.line_count()),
        Highlighter::new().highlight(lang("c"), &long_line)
    );
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn delete_all_and_paste_delete_churn_reclaim_linear_memory() {
    let chunk = "let alpha_beta = 12345 + gamma;\n".repeat(16_384); // 512 KiB
    let mut s = HighlightSession::new(lang("rust"), &chunk);
    s.flush();
    let baseline = s.memory_bytes();
    assert!(baseline > 2 * 1024 * 1024, "expected >2 MiB live memory, got {baseline}");

    // Deleting the entire multi-MiB document triggers compaction back to minimal capacity.
    let len = s.byte_len();
    let report = s.apply_byte_edit(0..len, "").unwrap();
    assert!(report.changed);
    assert_eq!(s.text(), "");
    assert_eq!(s.line_count(), 1);
    assert!(
        s.memory_bytes() < baseline / 2,
        "expected delete-all compaction below half of {baseline}, got {}",
        s.memory_bytes()
    );
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn token_dense_file_settles_without_compaction_livelock_and_skips_rebuild_on_small_edit() {
    // Long JSON lines (~2 KiB each) where packed token buffers grow capacity nearly 3x above init.
    let line = format!("{}\n", "1,".repeat(1_000));
    let src = format!("[{}0]\n", line.repeat(350)); // ~700 KiB, ~350k tokens
    let mut s = HighlightSession::new(lang("json"), &src);
    let mut steps = 0usize;
    while s.is_pending() {
        let _ = s.step(0..s.line_count(), StepBudget::lines(32));
        // Simulates a tight pool calling compact_if_bloated() between every incremental slice:
        // must never restart tokenization while token storage is still populating.
        assert!(
            !s.compact_if_bloated(),
            "compact_if_bloated must not livelock while tokenizing (step {steps})"
        );
        steps += 1;
        assert!(steps < 64, "too many steps ({steps})");
    }
    assert_eq!(s.phase(), SessionPhase::Ready);
    assert_eq!(s.revision(), 0);
    assert!(!s.compact_if_bloated(), "settled floor must prevent rebuilding right after settle");

    let settled_mem = s.memory_bytes();
    assert!(settled_mem > 2 * 1024 * 1024, "expected >2 MiB settled memory, got {settled_mem}");

    // A 1-byte edit on line 0 must NOT rebuild the entire session (only line 0 changes).
    let rep = s.apply_byte_edit(1..2, "2").unwrap();
    assert!(rep.changed);
    assert_eq!(rep.line_changes, vec![LineChange { old_lines: 0..1, new_lines: 0..1 }]);
    s.flush();
    assert_eq!(s.phase(), SessionPhase::Ready);

    // Deleting the entire document still compacts immediately.
    let len = s.byte_len();
    let del = s.apply_byte_edit(0..len, "").unwrap();
    assert!(del.changed);
    assert_eq!(s.text(), "");
    assert!(
        s.memory_bytes() < settled_mem / 2,
        "expected delete-all compaction below half of {settled_mem}, got {}",
        s.memory_bytes()
    );
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn freeze_if_ready_matches_live_tokens_and_slashes_memory_bytes() {
    let mut src = String::from(
        "/* block\r\n   comment ✓ */\r\nfn main() {\n\n    let s = \"é日🎉\";\r\n    let raw = r#\"a\nb\"#;\r    // tail\n}\n",
    );
    for i in 0..40 {
        src.push_str(&format!("let v_{i} = compute(alpha_{i}, \"é🎉\") + {i};\n"));
    }

    // Plain sessions and pending live sessions do not freeze.
    let mut plain = HighlightSession::new(Lang::PLAIN, &src);
    assert!(!plain.freeze_if_ready());
    assert!(!plain.is_compact());

    let mut session = HighlightSession::new(lang("rust"), &src);
    assert!(session.is_pending());
    assert!(!session.freeze_if_ready());
    assert!(!session.is_compact());

    session.flush();
    assert_eq!(session.phase(), SessionPhase::Ready);
    let live_bytes = session.memory_bytes();
    let lc = session.line_count();
    let stamp_before = session.stamp();
    let full_doc_before = session.doc_tokens_in_lines(0..lc);
    let mut per_line_before = Vec::with_capacity(lc);
    let mut scratch = Vec::new();
    for line in 0..lc {
        let status = session.line_tokens_into(line, &mut scratch).unwrap();
        per_line_before.push((
            status,
            scratch.clone(),
            session.line_text(line).unwrap().to_owned(),
            session.line_ending(line).unwrap(),
            session.line_byte_len(line).unwrap(),
            session.line_utf16_len(line).unwrap(),
            session.line_byte_offset(line).unwrap(),
        ));
    }

    assert!(session.freeze_if_ready());
    assert!(session.is_compact());
    assert!(!session.freeze_if_ready(), "second freeze_if_ready must be a no-op");
    assert_eq!(session.phase(), SessionPhase::Ready);
    assert!(!session.is_pending());
    assert_eq!(session.stamp(), stamp_before, "freezing must preserve revision and stamp");
    assert_eq!(session.line_count(), lc);
    assert_eq!(session.byte_len(), src.len());
    assert!(session.is_viewport_ready(0..lc));
    assert!(session.step(0..lc, StepBudget::DEFAULT).viewport_ready);
    assert!(session.flush().viewport_ready);

    let compact_bytes = session.memory_bytes();
    assert!(
        compact_bytes * 5 < live_bytes,
        "expected >80% memory drop on freeze (live={live_bytes}, compact={compact_bytes})"
    );

    assert_eq!(session.text(), src);
    assert_eq!(session.doc_tokens_in_lines(0..lc), full_doc_before);
    for (line, want) in per_line_before.iter().enumerate() {
        assert_eq!(session.line_status(line), Some(want.0), "status line {line}");
        let status = session.line_tokens_into(line, &mut scratch).unwrap();
        assert_eq!(status, want.0, "tokens status line {line}");
        assert_eq!(scratch, want.1, "tokens mismatch on line {line}");
        assert_eq!(session.line_text(line), Some(want.2.as_str()), "text line {line}");
        assert_eq!(session.line_ending(line), Some(want.3), "ending line {line}");
        assert_eq!(session.line_byte_len(line), Some(want.4), "byte_len line {line}");
        assert_eq!(session.line_utf16_len(line), Some(want.5), "utf16_len line {line}");
        assert_eq!(session.line_byte_offset(line), Some(want.6), "byte_offset line {line}");
    }

    // Unicode UTF-8 <-> UTF-16 conversion parity on the multibyte line (`    let s = "é日🎉";`).
    let uni_line = 4usize;
    let emoji_start = session.line_text(uni_line).unwrap().find('🎉').unwrap();
    let u16_pos = session.utf8_to_utf16(LineBytePos::new(uni_line, emoji_start)).unwrap();
    assert_eq!(session.utf16_to_utf8(u16_pos), Ok(LineBytePos::new(uni_line, emoji_start)));
    assert_eq!(
        session.utf16_to_utf8(Utf16Pos::new(uni_line, u16_pos.unit + 1)),
        Err(EditError::SplitsSurrogatePair { line: uni_line, unit: u16_pos.unit + 1 })
    );

    // Language switch and evict work cleanly from Compact.
    session.set_lang(lang("typescript"));
    assert!(!session.is_compact());
    assert_eq!(session.revision(), 1);
    session.flush();
    assert!(session.freeze_if_ready());
    session.evict();
    assert!(session.is_evicted());
    assert_eq!(session.memory_bytes(), 0);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn apply_edits_on_compact_session_rehydrates_live_and_highlights_identically() {
    let initial = "/*\r\nlet alpha = \"é🎉\";\r\n*/\r\nfn tail() -> i32 { 1 }\r\n";
    let mut session = HighlightSession::new(lang("rust"), initial);
    session.flush();
    assert!(session.freeze_if_ready());
    assert!(session.is_compact());

    // Empty edit batch leaves compact state untouched.
    let empty = session.apply_edits(&[]).unwrap();
    assert!(!empty.changed);
    assert_eq!(empty.revision, 0);
    assert!(session.is_compact());

    // Editing a frozen session transparently re-hydrates Engine::Live and updates highlights.
    let rep = session.apply_byte_edit(0..2, "//").unwrap();
    assert!(rep.changed);
    assert_eq!(rep.revision, 1);
    assert!(!session.is_compact());
    session.flush();
    let after_first = "//\r\nlet alpha = \"é🎉\";\r\n*/\r\nfn tail() -> i32 { 1 }\r\n";
    assert_eq!(session.text(), after_first);
    assert_eq!(
        session.doc_tokens_in_lines(0..session.line_count()),
        Highlighter::new().highlight(lang("rust"), after_first)
    );

    // Subsequent edits stay live and highlight identically, and the session can freeze again.
    let rep2 = session
        .apply_edit(SessionEdit::from_line_bytes(
            LineBytePos::new(1, 4),
            LineBytePos::new(1, 9),
            "beta",
        ))
        .unwrap();
    assert!(rep2.changed);
    assert_eq!(rep2.revision, 2);
    session.flush();
    let after_second = "//\r\nlet beta = \"é🎉\";\r\n*/\r\nfn tail() -> i32 { 1 }\r\n";
    assert_eq!(session.text(), after_second);
    assert_eq!(
        session.doc_tokens_in_lines(0..session.line_count()),
        Highlighter::new().highlight(lang("rust"), after_second)
    );
    assert!(session.freeze_if_ready());
    assert!(session.is_compact());
    assert_eq!(
        session.doc_tokens_in_lines(0..session.line_count()),
        Highlighter::new().highlight(lang("rust"), after_second)
    );
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn freeze_if_ready_handles_lines_over_65535_bytes_without_truncation() {
    let payload = "a".repeat(68_000);
    let long_src = format!("let s = \"{payload}\"; let tail = 42;\nfn after() -> u32 {{ 7 }}\n");
    let first_line_len = long_src.find('\n').unwrap();
    assert!(first_line_len > usize::from(u16::MAX));

    let mut reference = HighlightSession::with_config(
        lang("rust"),
        &long_src,
        SessionConfig::new().with_max_line_bytes(None),
    );
    reference.flush();
    let mut want_l0 = Vec::new();
    let mut want_l1 = Vec::new();
    assert_eq!(reference.line_tokens_into(0, &mut want_l0), Some(LineStatus::Ready));
    assert_eq!(reference.line_tokens_into(1, &mut want_l1), Some(LineStatus::Ready));
    assert!(
        want_l0.last().is_some_and(|(r, _)| r.end > usize::from(u16::MAX)),
        "expected tokens past u16::MAX bytes on line 0"
    );

    // Freeze under default 20 KiB line cutoff: line 0 reports Plain, line 1 reports Ready.
    let mut session = HighlightSession::new(lang("rust"), &long_src);
    session.flush();
    assert!(session.freeze_if_ready());
    assert!(session.is_compact());
    assert_eq!(session.line_byte_len(0), Some(first_line_len));
    assert_eq!(session.line_byte_offset(1), Some(first_line_len + 1));
    assert_eq!(session.text(), long_src);

    let mut got = Vec::new();
    assert_eq!(session.line_tokens_into(0, &mut got), Some(LineStatus::Plain));
    assert!(got.is_empty());
    assert_eq!(session.line_tokens_into(1, &mut got), Some(LineStatus::Ready));
    assert_eq!(got, want_l1);

    // Disabling max_line_bytes exposes line 0's untruncated tokens past byte 65,535.
    session.set_config(SessionConfig::new().with_max_line_bytes(None));
    assert_eq!(session.line_tokens_into(0, &mut got), Some(LineStatus::Ready));
    assert_eq!(got, want_l0);
    assert_eq!(
        session.doc_tokens_in_lines(0..session.line_count()),
        Highlighter::new().highlight(lang("rust"), &long_src)
    );
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn compact_invalid_and_noop_edits_stay_compact_and_real_edits_preserve_untouched_lines() {
    let src = "let a = \"é🎉\";\r\nlet b = 2;\r\nlet c = 3;\r\nlet d = 4;\r\nlet e = 5;\r\n";
    let mut session = HighlightSession::new(lang("rust"), src);
    session.flush();
    let before_l0 = session.line_tokens(0).unwrap().runs;
    let before_l1 = session.line_tokens(1).unwrap().runs;
    let before_l3 = session.line_tokens(3).unwrap().runs;
    let before_l4 = session.line_tokens(4).unwrap().runs;
    assert!(!before_l3.is_empty() && !before_l4.is_empty());

    assert!(session.freeze_if_ready());
    let compact_bytes = session.memory_bytes();
    let emoji_byte = session.line_text(0).unwrap().find('🎉').unwrap();
    let emoji_u16 = session.utf8_to_utf16(LineBytePos::new(0, emoji_byte)).unwrap().unit;

    let lb = LineBytePos::new;
    let u16p = Utf16Pos::new;
    // Invalid edits return exact errors without leaving Engine::Compact or losing tokens.
    assert_eq!(
        session.apply_edit(SessionEdit::from_line_bytes(lb(99, 0), lb(99, 0), "x")),
        Err(EditError::LineOutOfBounds { line: 99, line_count: 6 })
    );
    assert_eq!(
        session.apply_edit(SessionEdit::from_line_bytes(lb(1, 99), lb(1, 99), "x")),
        Err(EditError::ColumnOutOfBounds { line: 1, column: 99, line_len: 10 })
    );
    assert_eq!(
        session.apply_edit(SessionEdit::from_line_bytes(lb(0, emoji_byte + 1), lb(0, emoji_byte + 1), "x")),
        Err(EditError::InvalidCharBoundary { offset: emoji_byte + 1 })
    );
    assert_eq!(
        session.apply_edit(SessionEdit::from_utf16(u16p(0, emoji_u16 + 1), u16p(0, emoji_u16 + 1), "x")),
        Err(EditError::SplitsSurrogatePair { line: 0, unit: emoji_u16 + 1 })
    );
    assert_eq!(
        session.apply_edit(SessionEdit::from_line_bytes(lb(1, 5), lb(1, 2), "x")),
        Err(EditError::InvertedRange)
    );
    assert_eq!(
        session.apply_edits(&[
            SessionEdit::from_line_bytes(lb(1, 0), lb(1, 4), "x"),
            SessionEdit::from_line_bytes(lb(1, 3), lb(1, 5), "y"),
        ]),
        Err(EditError::OverlappingEdits)
    );
    assert!(session.is_compact() && session.phase() == SessionPhase::Ready && session.revision() == 0);
    assert_eq!(session.memory_bytes(), compact_bytes);

    // Non-empty no-op batches (empty replace, identical text, mid-CRLF no-op) stay compact.
    let crlf_mid = session.line_byte_len(0).unwrap() + 1;
    for r in [
        session.apply_edit(SessionEdit::from_line_bytes(lb(0, 0), lb(0, 0), "")).unwrap(),
        session.apply_edit(SessionEdit::from_line_bytes(lb(1, 0), lb(1, 3), "let")).unwrap(),
        session.apply_byte_edit(crlf_mid..crlf_mid, "").unwrap(),
    ] {
        assert!(!r.changed && !r.pending && r.revision == 0);
    }
    assert!(session.is_compact() && session.memory_bytes() == compact_bytes);

    // A real edit on line 2 re-hydrates settled pre-edit tokens so lines above stay Ready and
    // untouched lines below preserve their previous settled tokens BEFORE flush().
    let rep = session.apply_edit(SessionEdit::from_line_bytes(lb(2, 4), lb(2, 5), "cc")).unwrap();
    assert!(rep.changed && rep.revision == 1 && rep.next_pending_line == Some(2) && !session.is_compact());

    let l0 = session.line_tokens(0).unwrap();
    let l1 = session.line_tokens(1).unwrap();
    let l2 = session.line_tokens(2).unwrap();
    let l3 = session.line_tokens(3).unwrap();
    let l4 = session.line_tokens(4).unwrap();
    assert_eq!((l0.status, l0.runs), (LineStatus::Ready, before_l0));
    assert_eq!((l1.status, l1.runs), (LineStatus::Ready, before_l1));
    assert_eq!(l2.status, LineStatus::Pending);
    assert!(l2.runs.is_empty());
    assert_eq!((l3.status, l3.runs), (LineStatus::Pending, before_l3));
    assert_eq!((l4.status, l4.runs), (LineStatus::Pending, before_l4));

    session.flush();
    let expected = "let a = \"é🎉\";\r\nlet b = 2;\r\nlet cc = 3;\r\nlet d = 4;\r\nlet e = 5;\r\n";
    assert_eq!(session.text(), expected);
    assert_eq!(
        session.doc_tokens_in_lines(0..session.line_count()),
        Highlighter::new().highlight(lang("rust"), expected)
    );
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn freeze_if_ready_edge_docs_and_max_packed_offset_boundary() {
    for src in ["", "\r", "let x = 1;\r\n", "let a = 1;\r\nlet b = 2;"] {
        let mut s = HighlightSession::new(lang("rust"), src);
        s.flush();
        let lc = s.line_count();
        let want_doc = s.doc_tokens_in_lines(0..lc);
        let want_lines: Vec<_> = (0..lc)
            .map(|i| {
                (
                    s.line_tokens(i).unwrap(),
                    s.line_text(i).unwrap().to_owned(),
                    s.line_ending(i).unwrap(),
                    s.line_byte_offset(i).unwrap(),
                )
            })
            .collect();
        assert!(s.freeze_if_ready(), "expected edge doc {src:?} to freeze");
        assert!(s.is_compact());
        assert_eq!(s.text(), src);
        assert_eq!(s.doc_tokens_in_lines(0..lc), want_doc);
        for (i, (toks, txt, eol, off)) in want_lines.iter().enumerate() {
            assert_eq!(s.line_tokens(i).unwrap(), *toks, "doc {src:?} line {i}");
            assert_eq!(s.line_text(i), Some(txt.as_str()));
            assert_eq!(s.line_ending(i), Some(*eol));
            assert_eq!(s.line_byte_offset(i), Some(*off));
        }
    }

    // 24-bit packed offset boundary: 0x00ff_ffff freezes without truncation; 0x0100_0000 rejects.
    let mut bytes = vec![b'a'; 0x0100_0000];
    bytes[0] = b'/';
    bytes[1] = b'/';
    let over = String::from_utf8(bytes).unwrap();

    let mut at_max = HighlightSession::with_config(
        lang("rust"),
        &over[..0x00ff_ffff],
        SessionConfig::new().with_max_line_bytes(None),
    );
    at_max.flush();
    assert!(at_max.freeze_if_ready(), "0x00ff_ffff-byte line must freeze");
    assert!(at_max.is_compact());
    let mut runs = Vec::new();
    assert_eq!(at_max.line_tokens_into(0, &mut runs), Some(LineStatus::Ready));
    assert_eq!(runs.last().map(|(r, _)| r.end), Some(0x00ff_ffff));
    drop(at_max);

    let mut over_max = HighlightSession::new(lang("rust"), &over);
    over_max.flush();
    assert!(!over_max.freeze_if_ready(), "0x0100_0000-byte line must decline freeze");
    assert!(!over_max.is_compact());
    assert!(!over_max.freeze_if_ready(), "repeated freeze stays O(1) blocked at same revision");
    assert_eq!(over_max.line_byte_len(0), Some(0x0100_0000));
}
