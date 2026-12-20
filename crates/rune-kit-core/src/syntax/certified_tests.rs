use rune::text::{SpanProof, reset_span_proof_stats};

use super::*;

#[test]
fn syntax_theme_classifies_actual_emitted_spans_including_heading_weight_and_overlap() {
    let unweighted = SyntaxTheme::neutral(true);
    let weighted_heading = SyntaxTheme::neutral(true).with_weight(Syntax::Heading, 700.0);

    let code_highlights = [
        (0..2, Paint::Kind(Syntax::Keyword)),
        (3..7, Paint::Kind(Syntax::Function)),
        (10..12, Paint::Kind(Syntax::Number)),
    ];

    reset_span_proof_stats();
    let plain_cert = unweighted.certified_spans(&code_highlights, 4);
    let st = reset_span_proof_stats();
    assert_eq!(st.converted, 3);
    assert_eq!(st.classified, 3);
    assert!(plain_cert.is_paint_only_and_disjoint());
    assert_eq!((plain_cert[0].start, plain_cert[0].end), (4, 6));

    // Even when the theme configures Heading = 700, code emitting zero Heading tokens proves
    // paint_only && sorted_disjoint.
    let code_under_weighted = weighted_heading.certified_spans(&code_highlights, 0);
    assert!(
        code_under_weighted.is_paint_only_and_disjoint(),
        "weighted Heading theme must still certify paint_only when no Heading token is emitted",
    );

    // Emitting a single Heading token under Heading = 700 immediately clears paint_only while
    // keeping sorted_disjoint.
    let md_highlights = [(0..12, Paint::Kind(Syntax::Heading)), (13..18, Paint::Kind(Syntax::Keyword))];
    let md_cert = weighted_heading.certified_spans(&md_highlights, 0);
    assert!(!md_cert.is_paint_only(), "emitted Heading=700 token must clear paint_only");
    assert!(md_cert.is_sorted_disjoint(), "ordered disjoint ranges keep sorted_disjoint");
    assert_eq!(md_cert[0].weight, Some(700.0));
    assert_eq!(md_cert[1].weight, None);
    assert_eq!(md_cert.as_slice(), weighted_heading.spans(&md_highlights, 0).as_slice());

    // Overlapping or unsorted raw highlights clear sorted_disjoint while keeping paint_only.
    let overlapping = [(0..6, Paint::Kind(Syntax::Keyword)), (4..9, Paint::Kind(Syntax::String))];
    let ov_cert = unweighted.certified_spans(&overlapping, 0);
    assert!(ov_cert.is_paint_only());
    assert!(!ov_cert.is_sorted_disjoint());

    let unsorted = [(8..12, Paint::Kind(Syntax::Number)), (0..4, Paint::Kind(Syntax::Keyword))];
    let un_cert = unweighted.certified_spans(&unsorted, 0);
    assert!(un_cert.is_paint_only());
    assert!(!un_cert.is_sorted_disjoint());

    // Overflowing `u32::MAX` offset invalidates proof cleanly instead of wrapping silently.
    let overflow_cert = unweighted.certified_spans(&[(1..4, Paint::Kind(Syntax::Keyword))], u32::MAX as usize);
    assert_eq!(overflow_cert.proof(), SpanProof::UNCERTIFIED);
}

#[test]
fn custom_highlighter_tidies_ranges_and_certifies_actual_token_weights() {
    let custom = Highlighter::new(|lang, code| {
        if lang == Some("md-custom") {
            vec![
                (8..code.len().min(14), Paint::Kind(Syntax::Keyword)),
                (0..code.len().min(6), Paint::Kind(Syntax::Heading)),
                (2..5, Paint::Kind(Syntax::String)),
            ]
        } else {
            vec![
                (6..code.len().min(10), Paint::Kind(Syntax::Number)),
                (0..code.len().min(4), Paint::Kind(Syntax::Keyword)),
            ]
        }
    });

    let weighted_theme = SyntaxTheme::neutral(true).with_weight(Syntax::Heading, 700.0);
    let code_spans = custom.certified_spans(Some("code-custom"), "let value = 1;", &weighted_theme, 0);
    assert!(code_spans.is_paint_only_and_disjoint());

    let md_spans = custom.certified_spans(Some("md-custom"), "# head\nkeyword", &weighted_theme, 0);
    assert!(
        !md_spans.is_paint_only(),
        "custom highlighter emitting Heading under Heading=700 theme must clear paint_only",
    );
    assert!(
        md_spans.is_sorted_disjoint(),
        "Highlighter::highlight tidies unsorted/overlapping custom ranges into sorted disjoint order",
    );
}

#[cfg(feature = "syntax")]
#[test]
fn streaming_frontier_reuses_settled_prefix_and_invalidates_on_multiline_or_theme_change() {
    LEXERS.with_borrow_mut(Lexers::rest);
    let (entries_before, bytes_before) = cache_stats();
    let weighted_theme = SyntaxTheme::neutral(true).with_weight(Syntax::Heading, 700.0);
    let plain_theme = SyntaxTheme::neutral(true);

    // 1. Streaming Rust lines: unchanged settled prefix converts 0 spans; appending a new line
    //    converts only the newly settled line's tokens.
    let line1 = "fn first(a: usize) -> usize { a + 1 }\n";
    reset_span_proof_stats();
    let s1 = Highlighter::builtin().certified_spans_streaming(Some("rust"), line1, &weighted_theme, 0);
    let st1 = reset_span_proof_stats();
    assert_eq!(st1.converted, s1.len() as u64);
    assert!(s1.is_paint_only_and_disjoint());

    // Repeated mid-line redraw at the same settled prefix converts 0 highlights.
    let s1_again = Highlighter::builtin().certified_spans_streaming(Some("rust"), line1, &weighted_theme, 0);
    let st_repeat = reset_span_proof_stats();
    assert_eq!(st_repeat.converted, 0, "unchanged settled prefix must convert 0 spans");
    assert_eq!(st_repeat.classified, 0, "unchanged settled prefix must classify 0 spans");
    assert_eq!(s1_again, s1);

    // Appending a second settled line converts strictly the new line's highlights.
    let two_lines = format!("{line1}let second = first(41);\n");
    let s2 = Highlighter::builtin().certified_spans_streaming(Some("rust"), &two_lines, &weighted_theme, 0);
    let st2 = reset_span_proof_stats();
    let delta = s2.len() - s1.len();
    assert!(delta > 0);
    assert_eq!(st2.converted, delta as u64, "streaming append must convert only newly settled tokens");
    let expected_s2 = weighted_theme.certified_spans(&builtin_rc(Some("rust"), &two_lines), 0);
    assert_eq!(s2, expected_s2);

    // 2. Multiline comment edit/replacement before the prior frontier resets and recolours cleanly.
    let commented = "/* multiline open\nfn first(a: usize) -> usize { a + 1 }\n*/\nlet after = 1;\n";
    let s_commented = Highlighter::builtin().certified_spans_streaming(Some("rust"), commented, &weighted_theme, 0);
    let ref_commented = weighted_theme.certified_spans(&builtin_rc(Some("rust"), commented), 0);
    assert_eq!(s_commented, ref_commented, "multiline state change must recolour affected lines");

    // 3. Markdown stream: plain line starts paint_only; appending `# Heading` under Heading=700
    //    flips paint_only to false; switching to unweighted theme restores paint_only.
    let md_l1 = "plain paragraph text\n";
    let md1 = Highlighter::builtin().certified_spans_streaming(Some("markdown"), md_l1, &weighted_theme, 0);
    assert!(md1.is_paint_only_and_disjoint());

    let md_l2 = "plain paragraph text\n# Weighted Heading\n";
    let md2 = Highlighter::builtin().certified_spans_streaming(Some("markdown"), md_l2, &weighted_theme, 0);
    assert!(
        !md2.is_paint_only(),
        "streaming a Heading line under Heading=700 must clear paint_only on the cached stream",
    );
    assert!(md2.is_sorted_disjoint());
    assert!(md2.iter().any(|sp| sp.weight == Some(700.0)));

    let md2_unweighted = Highlighter::builtin().certified_spans_streaming(Some("markdown"), md_l2, &plain_theme, 0);
    assert!(
        md2_unweighted.is_paint_only_and_disjoint(),
        "switching SyntaxTheme on an active stream must invalidate cached themed spans and recompute SpanProof",
    );

    // 4. Gauge accounting includes themed span capacity and `Lexers::rest()` releases it cleanly.
    LEXERS.with_borrow(|l| {
        assert!(!l.streams.is_empty());
        if procwatch::gauges_enabled() {
            let expected: usize = l.whole.heap_bytes()
                + l.streams.iter().map(CachedStream::extra_bytes).sum::<usize>()
                + l.last.iter().map(|(_, s)| s.capacity()).sum::<usize>()
                + l.single_line_bytes();
            assert_eq!(l.gauge.bytes(), expected);
        }
    });

    // Zero settled CACHE entries added by streaming calls.
    assert_eq!(cache_stats(), (entries_before, bytes_before));

    let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
    rt.invalidate();
    rt.frame(0.01);
    rt.invalidate();
    rt.frame(0.01);
    LEXERS.with_borrow_mut(Lexers::rest);
    LEXERS.with_borrow(|l| {
        assert!(l.streams.is_empty());
        if procwatch::gauges_enabled() {
            assert_eq!(l.gauge.bytes(), 0);
        }
    });
}

#[cfg(feature = "syntax")]
#[test]
fn truncating_weighted_unfinished_tail_restores_paint_only_proof_on_settled_prefix() {
    LEXERS.with_borrow_mut(Lexers::rest);
    let hl = Highlighter::builtin();
    let weighted = SyntaxTheme::neutral(true).with_weight(Syntax::Keyword, 700.0);

    // 1. Settled prefix holds only an unweighted comment span (`settled > 0`); the unfinished tail
    //    adds a weighted `fn` keyword.
    let settled_only = hl.certified_spans_streaming(Some("rust"), "// plain comment\n", &weighted, 0);
    assert!(!settled_only.is_empty(), "settled comment line must emit at least one span");
    assert!(settled_only.is_paint_only_and_disjoint());

    let with_tail = "// plain comment\nfn f() {}";
    let s1 = hl.certified_spans_streaming(Some("rust"), with_tail, &weighted, 0);
    assert!(s1.iter().any(|sp| sp.weight == Some(700.0)), "unfinished `fn` must emit a weighted span");
    assert!(!s1.is_paint_only(), "weighted unfinished tail must clear paint_only");
    assert!(s1.is_sorted_disjoint());

    // Replacing the unfinished tail with an unweighted token truncates past `settled > 0` and must
    // recertify `paint_only` back to `true` on the reused stream.
    let plain_tail = "// plain comment\n42";
    let s2 = hl.certified_spans_streaming(Some("rust"), plain_tail, &weighted, 0);
    assert!(s2.len() >= settled_only.len());
    assert!(s2.iter().all(|sp| sp.weight.is_none()));
    assert!(s2.is_paint_only_and_disjoint(), "truncating weighted tail must restore paint_only proof");
    assert_eq!(s2, weighted.certified_spans(&builtin_rc(Some("rust"), plain_tail), 0));
    LEXERS.with_borrow(|l| assert_eq!(l.streams.len(), 1));

    // 2. When a settled line itself contains `fn`, truncating a weighted unfinished tail must keep
    //    `is_paint_only() == false`.
    let kw_with_tail = "fn keep() {}\nfn drop_me() {}";
    let k1 = hl.certified_spans_streaming(Some("rust"), kw_with_tail, &weighted, 0);
    assert!(!k1.is_paint_only());
    assert!(k1.is_sorted_disjoint());

    let kw_plain_tail = "fn keep() {}\n42";
    let k2 = hl.certified_spans_streaming(Some("rust"), kw_plain_tail, &weighted, 0);
    assert!(k2.iter().any(|sp| sp.weight == Some(700.0)), "settled `fn` must remain weighted");
    assert!(!k2.is_paint_only(), "settled `fn` keyword must keep paint_only false after tail truncation");
    assert!(k2.is_sorted_disjoint());
    assert_eq!(k2, weighted.certified_spans(&builtin_rc(Some("rust"), kw_plain_tail), 0));

    LEXERS.with_borrow_mut(Lexers::rest);
}

#[cfg(feature = "syntax")]
#[test]
fn stale_provisional_flag_clears_on_cache_hit_plain_empty_and_faulted_multiline_stream_evicts() {
    LEXERS.with_borrow_mut(Lexers::rest);
    CACHE.with_borrow_mut(Budget::rest);
    SHARED_SPAN_CACHE.with_borrow_mut(Budget::rest);

    let arm_stale = || {
        LEXERS.with_borrow_mut(|l| l.set_last_provisional_for_test(true));
        assert!(Highlighter::last_builtin_provisional());
    };

    let hl = Highlighter::builtin();
    let plain_theme = SyntaxTheme::neutral(true);
    let weighted_theme = SyntaxTheme::neutral(true).with_weight(Syntax::Keyword, 700.0);

    // 1. Built-in `CACHE` hit clears a stale flag; custom highlighters leave it untouched.
    let sample = "let cached_val = 42;";
    let _ = hl.highlight(Some("rust"), sample);
    assert!(cache_contains(Some("rust"), sample));

    arm_stale();
    let custom = Highlighter::new(|_, code| vec![(0..code.len(), Paint::Kind(Syntax::Comment))]);
    let _ = custom.highlight(Some("rust"), sample);
    assert!(Highlighter::last_builtin_provisional(), "custom highlighter must not clear builtin provisional flag");
    let _ = custom.highlight(Some("rust"), sample);
    assert!(Highlighter::last_builtin_provisional(), "custom cache hit must not clear builtin provisional flag");

    let _ = hl.highlight(Some("rust"), sample);
    assert!(!Highlighter::last_builtin_provisional(), "builtin CACHE hit must clear stale provisional flag");

    // 2. Plain/empty/>128 KiB single-line early returns clear stale flag across all built-in paths.
    let huge_single_line = "a".repeat(MAX_SOURCE + 16);
    for (lang, code) in [
        (None, "let x = 1;"),
        (Some("plain"), "let x = 1;"),
        (Some("text"), "let x = 1;"),
        (Some("rust"), ""),
        (Some("ts"), huge_single_line.as_str()),
    ] {
        arm_stale();
        let _ = hl.highlight(lang, code);
        assert!(!Highlighter::last_builtin_provisional(), "highlight({lang:?}) must clear stale flag");

        arm_stale();
        let _ = hl.highlight_streaming(lang, code);
        assert!(!Highlighter::last_builtin_provisional(), "highlight_streaming({lang:?}) must clear stale flag");

        arm_stale();
        let _ = hl.certified_spans_streaming(lang, code, &weighted_theme, 0);
        assert!(
            !Highlighter::last_builtin_provisional(),
            "certified_spans_streaming({lang:?}) must clear stale flag",
        );

        arm_stale();
        let _ = hl.color_spans_streaming(lang, code, &plain_theme, 0);
        assert!(!Highlighter::last_builtin_provisional(), "color_spans_streaming({lang:?}) must clear stale flag");
    }

    // `shared_spans` and `shared_color_spans` cache hits and plain/empty early returns.
    let _ = hl.shared_spans(Some("rust"), sample, &weighted_theme, 0);
    let _ = hl.shared_color_spans(Some("rust"), sample, &plain_theme, 0);
    for (lang, code) in [(Some("rust"), sample), (Some("plain"), "let x = 1;"), (Some("rust"), "")] {
        arm_stale();
        let _ = hl.shared_spans(lang, code, &weighted_theme, 0);
        assert!(!Highlighter::last_builtin_provisional(), "shared_spans({lang:?}) must clear stale flag");

        arm_stale();
        let _ = hl.shared_color_spans(lang, code, &plain_theme, 0);
        assert!(!Highlighter::last_builtin_provisional(), "shared_color_spans({lang:?}) must clear stale flag");
    }

    // 3. Faulted multiline stream in `with_multiline_stream` sets provisional and evicts itself.
    LEXERS.with_borrow_mut(Lexers::rest);
    let _ = hl.certified_spans_streaming(Some("rust"), "let a = 1;\n", &weighted_theme, 0);
    assert!(!Highlighter::last_builtin_provisional());
    LEXERS.with_borrow_mut(|l| {
        assert_eq!(l.streams.len(), 1);
        l.streams[0].fault_on_next_update = true;
    });

    let faulted = hl.certified_spans_streaming(Some("rust"), "let a = 1;\nlet b = 2;\n", &weighted_theme, 0);
    assert!(faulted.is_empty(), "faulted stream must return empty spans");
    assert!(Highlighter::last_builtin_provisional(), "faulted multiline stream must set last_builtin_provisional");
    LEXERS.with_borrow(|l| assert!(l.streams.is_empty(), "faulted multiline stream must be evicted from LRU"));

    let recovered = hl.certified_spans_streaming(Some("rust"), "let a = 1;\nlet b = 2;\n", &weighted_theme, 0);
    assert!(!recovered.is_empty());
    assert!(!Highlighter::last_builtin_provisional(), "subsequent clean call must clear last_builtin_provisional");
    LEXERS.with_borrow(|l| assert_eq!(l.streams.len(), 1));

    // Also verify `color_spans_streaming` continuation fault eviction.
    LEXERS.with_borrow_mut(|l| l.streams[0].fault_on_next_update = true);
    let faulted_color = hl
        .color_spans_streaming(Some("rust"), "let a = 1;\nlet b = 2;\nlet c = 3;\n", &plain_theme, 0)
        .unwrap();
    assert!(faulted_color.is_empty());
    assert!(Highlighter::last_builtin_provisional());
    LEXERS.with_borrow(|l| assert!(l.streams.is_empty()));

    // Also verify the `reset` branch in `with_multiline_stream` pops a faulted recycled slot.
    for i in 0..MAX_STREAMS {
        let _ = hl.certified_spans_streaming(Some("rust"), &format!("let slot_{i} = {i};\n"), &weighted_theme, 0);
    }
    let before_reset = LEXERS.with_borrow_mut(|l| {
        assert!(!l.streams.is_empty());
        for s in &mut l.streams {
            s.fault_on_next_update = true;
        }
        l.streams.len()
    });
    let faulted_reset = hl.certified_spans_streaming(Some("rust"), "let reset_trigger = 99;\n", &weighted_theme, 0);
    assert!(faulted_reset.is_empty());
    assert!(Highlighter::last_builtin_provisional());
    LEXERS.with_borrow(|l| assert_eq!(l.streams.len(), before_reset - 1, "faulted reset slot must be popped"));

    let _ = hl.highlight(Some("plain"), "");
    assert!(!Highlighter::last_builtin_provisional());
    LEXERS.with_borrow_mut(Lexers::rest);
    CACHE.with_borrow_mut(Budget::rest);
    SHARED_SPAN_CACHE.with_borrow_mut(Budget::rest);
}

#[test]
fn syntax_theme_with_weight_ignores_non_finite_values() {
    let base = SyntaxTheme::neutral(true);
    assert_eq!(base.weight(Syntax::Keyword), None);
    assert!(!base.has_weights());

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let unchanged = base.with_weight(Syntax::Keyword, bad);
        assert_eq!(unchanged.weight(Syntax::Keyword), None);
        assert!(!unchanged.has_weights());
    }

    let weighted = base.with_weight(Syntax::Keyword, 600.0);
    assert_eq!(weighted.weight(Syntax::Keyword), Some(600.0));
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let preserved = weighted.with_weight(Syntax::Keyword, bad);
        assert_eq!(preserved.weight(Syntax::Keyword), Some(600.0));
        assert!(preserved.has_weights());
    }

    assert_eq!(base.with_weight(Syntax::Keyword, -10.0).weight(Syntax::Keyword), Some(1.0));
    assert_eq!(base.with_weight(Syntax::Keyword, 0.0).weight(Syntax::Keyword), Some(1.0));
    assert_eq!(base.with_weight(Syntax::Keyword, 1500.0).weight(Syntax::Keyword), Some(1000.0));
}

#[cfg(feature = "syntax")]
#[test]
fn uncached_and_builtin_early_returns_clear_stale_provisional_flag() {
    LEXERS.with_borrow_mut(Lexers::rest);
    let huge_single_line = "a".repeat(MAX_SOURCE + 16);
    let cases = [
        (None, "let x = 1;"),
        (Some("plain"), "let x = 1;"),
        (Some("rust"), ""),
        (Some("rust"), huge_single_line.as_str()),
    ];

    for (lang, code) in cases {
        LEXERS.with_borrow_mut(|l| l.set_last_provisional_for_test(true));
        assert!(Highlighter::last_builtin_provisional());
        assert!(lex_builtin_uncached(lang, code).is_empty());
        assert!(
            !Highlighter::last_builtin_provisional(),
            "lex_builtin_uncached({lang:?}) early return must clear stale provisional flag",
        );

        let bounded = coloured_prefix(code);
        LEXERS.with_borrow_mut(|l| l.set_last_provisional_for_test(true));
        assert!(Highlighter::last_builtin_provisional());
        assert!(builtin_rc(lang, bounded).is_empty());
        assert!(
            !Highlighter::last_builtin_provisional(),
            "builtin_rc({lang:?}) early return must clear stale provisional flag",
        );
    }

    LEXERS.with_borrow_mut(Lexers::rest);
}

#[test]
fn syntax_theme_has_weights_in_and_shared_color_spans_check_used_kinds() {
    rest_syntax_cache();
    let unweighted = SyntaxTheme::neutral(true);
    let heading = unweighted.with_weight(Syntax::Heading, 700.0);
    let var = unweighted.with_weight(Syntax::Variable, 600.0);

    assert_eq!(unweighted.weight_mask(), 0);
    assert_eq!(unweighted.with_weight(Syntax::Heading, f32::NAN).weight_mask(), 0);
    assert_eq!(heading.weight_mask(), 1u32 << (Syntax::Heading as usize));
    assert_eq!(var.weight_mask(), 1u32 << (Syntax::Variable as usize));

    let code_hl = [(0..2, Paint::Kind(Syntax::Keyword)), (3..6, Paint::Color(Color::WHITE))];
    assert!(!unweighted.has_weights_in(&code_hl));
    assert!(!heading.has_weights_in(&code_hl));
    assert!(var.has_weights_in(&[(0..1, Paint::Kind(Syntax::Variable))]));

    let shared = heading.color_spans_shared(&code_hl, 4).expect("unused Heading weight keeps ColorSpan");
    let expected = heading.spans(&code_hl, 4);
    assert_eq!(shared.len(), expected.len());
    for (c, s) in shared.iter().zip(expected.iter()) {
        assert_eq!(c.to_span(), *s);
    }

    let md_hl = [(0..5, Paint::Kind(Syntax::Heading))];
    assert!(heading.has_weights_in(&md_hl));
    assert!(heading.color_spans_shared(&md_hl, 0).is_none());

    // Custom highlighters also cache ColorSpans only when no tidied token is weighted, and
    // distinct theme hashes keep weighted callers isolated from cached unweighted entries.
    let custom = Highlighter::new(|lang, code| match lang {
        Some("md") => vec![(0..code.len(), Paint::Kind(Syntax::Heading))],
        Some("overlap") => vec![(0..5, Paint::Kind(Syntax::Keyword)), (1..3, Paint::Kind(Syntax::Heading))],
        _ => vec![(0..3, Paint::Kind(Syntax::Keyword)), (4..5, Paint::Color(Color::WHITE))],
    });
    assert!(custom.shared_color_spans(Some("md"), "# hdr", &unweighted, 0).is_some());
    assert!(
        custom.shared_color_spans(Some("md"), "# hdr", &heading, 0).is_none(),
        "weighted Heading theme must not hit unweighted ColorSpan cache entry",
    );
    let c1 = custom
        .shared_color_spans(Some("code"), "let x", &heading, 0)
        .expect("custom highlighter without weighted kind uses ColorSpan");
    reset_span_proof_stats();
    let c2 = custom.shared_color_spans(Some("code"), "let x", &heading, 0).unwrap();
    assert_eq!(reset_span_proof_stats().converted, 0);
    assert!(Rc::ptr_eq(&c1, &c2));
    assert!(custom.color_spans_streaming(Some("code"), "let x", &heading, 0).is_some());
    assert!(custom.color_spans_streaming(Some("md"), "# hdr", &heading, 0).is_none());
    assert!(custom.shared_color_spans(Some("overlap"), "let x = 1;", &heading, 0).is_some());

    assert!(Highlighter::builtin().shared_color_spans(Some("plain"), "let x = 1;", &heading, 0).unwrap().is_empty());
    assert!(Highlighter::builtin().shared_color_spans(Some("rust"), "", &heading, 0).unwrap().is_empty());
    rest_syntax_cache();
}

#[cfg(feature = "syntax")]
#[test]
fn color_spans_streaming_and_shared_respect_used_weights_and_tail_truncation() {
    rest_syntax_cache();
    let hl = Highlighter::builtin();
    let plain = SyntaxTheme::neutral(true);
    let heading = plain.with_weight(Syntax::Heading, 700.0);
    let kw = plain.with_weight(Syntax::Keyword, 700.0);

    // Settled `shared_color_spans` isolation between unweighted and weighted themes.
    let md_src = "# Heading Title\nbody\n";
    let md_plain = hl.shared_color_spans(Some("markdown"), md_src, &plain, 0).expect("unweighted markdown uses ColorSpan");
    assert!(!md_plain.is_empty());
    assert!(
        hl.shared_color_spans(Some("markdown"), md_src, &heading, 0).is_none(),
        "weighted Heading must not reuse unweighted cache entry",
    );

    let rust_src = "fn add(a: i32, b: i32) -> i32 { a + b }\n";
    let r_plain = hl.shared_color_spans(Some("rust"), rust_src, &plain, 0).unwrap();
    let r_head_1 = hl
        .shared_color_spans(Some("rust"), rust_src, &heading, 0)
        .expect("Rust with unused Heading weight uses ColorSpan");
    assert_eq!(r_head_1.as_ref(), r_plain.as_ref());
    assert!(!Rc::ptr_eq(&r_plain, &r_head_1));
    reset_span_proof_stats();
    let r_head_2 = hl.shared_color_spans(Some("rust"), rust_src, &heading, 0).unwrap();
    assert_eq!(reset_span_proof_stats().converted, 0);
    assert!(Rc::ptr_eq(&r_head_1, &r_head_2));

    // Single-line streaming uses `has_weights_in` on the one-shot result.
    assert!(hl.color_spans_streaming(Some("rust"), "let x = 1;", &heading, 0).is_some());
    assert!(hl.color_spans_streaming(Some("rust"), "42", &kw, 0).is_some());
    assert!(hl.color_spans_streaming(Some("rust"), "fn f() {}", &kw, 0).is_none());

    // Plain early return with a weighted theme still clears a stale provisional flag.
    LEXERS.with_borrow_mut(|l| l.set_last_provisional_for_test(true));
    assert!(hl.shared_color_spans(Some("plain"), "let x = 1;", &heading, 0).unwrap().is_empty());
    assert!(!Highlighter::last_builtin_provisional());

    // Multiline stream: weighted unfinished tail drops to `None`, and truncating it back to the
    // unweighted settled prefix restores `ColorSpan` in O(1) across `Color -> Full -> Color`.
    let c0 = hl.color_spans_streaming(Some("rust"), "// plain comment\n", &kw, 0).expect("comment has no keyword");
    assert!(!c0.is_empty());
    assert!(hl.color_spans_streaming(Some("rust"), "// plain comment\nfn f() {}", &kw, 0).is_none());
    let full = hl.certified_spans_streaming(Some("rust"), "// plain comment\nfn f() {}", &kw, 0);
    assert!(full.iter().any(|sp| sp.weight == Some(700.0)));
    let c1 = hl
        .color_spans_streaming(Some("rust"), "// plain comment\n42", &kw, 0)
        .expect("truncating weighted tail restores ColorSpan");
    let ref1 = kw.certified_spans(&builtin_rc(Some("rust"), "// plain comment\n42"), 0);
    assert_eq!(c1.len(), ref1.len());
    for (c, s) in c1.iter().zip(ref1.iter()) {
        assert_eq!(c.to_span(), *s);
    }

    // A weighted token in a settled line keeps `color_spans_streaming` at `None` after tail change.
    assert!(hl.color_spans_streaming(Some("rust"), "fn keep() {}\nfn drop_me() {}", &kw, 0).is_none());
    assert!(hl.color_spans_streaming(Some("rust"), "fn keep() {}\n42", &kw, 0).is_none());

    // Markdown stream: plain -> heading -> switching to an unweighted theme.
    assert!(hl.color_spans_streaming(Some("markdown"), "plain paragraph text\n", &heading, 0).is_some());
    assert!(
        hl.color_spans_streaming(Some("markdown"), "plain paragraph text\n# Weighted Heading\n", &heading, 0).is_none()
    );
    assert!(
        hl.color_spans_streaming(Some("markdown"), "plain paragraph text\n# Weighted Heading\n", &plain, 0).is_some()
    );

    // Gauge stays exact after switching stream span buffers between `Color` and `Full`.
    LEXERS.with_borrow(|l| {
        if procwatch::gauges_enabled() {
            let expected: usize = l.whole.heap_bytes()
                + l.streams.iter().map(CachedStream::extra_bytes).sum::<usize>()
                + l.last.iter().map(|(_, s)| s.capacity()).sum::<usize>()
                + l.single_line_bytes();
            assert_eq!(l.gauge.bytes(), expected);
        }
    });

    // Recycling a stream slot whose previous code held a weighted token clears the syntax mask.
    LEXERS.with_borrow_mut(Lexers::rest);
    for i in 0..MAX_STREAMS {
        let src = format!("fn slot_{i}() {{}}\n");
        assert!(hl.color_spans_streaming(Some("rust"), &src, &kw, 0).is_none());
    }
    assert!(hl.color_spans_streaming(Some("rust"), "// recycled without keyword\n42\n", &kw, 0).is_some());

    rest_syntax_cache();
}

#[test]
fn shared_span_cache_unifies_weighted_and_unweighted_lookups() {
    use std::cell::Cell;

    rest_syntax_cache();
    let calls = Rc::new(Cell::new(0usize));
    let calls_cl = Rc::clone(&calls);
    let hl = Highlighter::new(move |lang, code| {
        calls_cl.set(calls_cl.get() + 1);
        match lang {
            Some("md") => vec![(0..code.len(), Paint::Kind(Syntax::Heading))],
            _ => vec![(0..code.len().min(3), Paint::Kind(Syntax::Keyword))],
        }
    });
    let plain = SyntaxTheme::neutral(true);
    let heading = plain.with_weight(Syntax::Heading, 700.0);

    // Weighted snippet: `shared_color_spans` populates `Full` so repeated lookups and
    // `shared_spans` hit `SHARED_SPAN_CACHE` without re-highlighting even after `CACHE` rests.
    assert!(hl.shared_color_spans(Some("md"), "# title", &heading, 0).is_none());
    assert_eq!(calls.get(), 1);
    CACHE.with_borrow_mut(Budget::rest);
    assert!(hl.shared_color_spans(Some("md"), "# title", &heading, 0).is_none());
    let f1 = hl.shared_spans(Some("md"), "# title", &heading, 0);
    let f2 = hl.shared_spans(Some("md"), "# title", &heading, 0);
    assert_eq!(calls.get(), 1);
    assert!(Rc::ptr_eq(&f1, &f2));
    assert_eq!(f1[0].weight, Some(700.0));

    // Weighted snippet queried via `shared_spans` first: `shared_color_spans` returns `None`
    // directly from the cached `Full` entry without re-highlighting.
    let _ = hl.shared_spans(Some("md"), "# other", &heading, 0);
    assert_eq!(calls.get(), 2);
    CACHE.with_borrow_mut(Budget::rest);
    assert!(hl.shared_color_spans(Some("md"), "# other", &heading, 0).is_none());
    assert_eq!(calls.get(), 2);

    // Unweighted snippets preserve both `Color` and `Full` `Rc` identity in either call order.
    let u_full = hl.shared_spans(Some("rs"), "let x", &heading, 0);
    assert_eq!(calls.get(), 3);
    CACHE.with_borrow_mut(Budget::rest);
    let u_col = hl.shared_color_spans(Some("rs"), "let x", &heading, 0).expect("unused weight stays ColorSpan");
    assert_eq!(calls.get(), 3);
    assert!(Rc::ptr_eq(&u_full, &hl.shared_spans(Some("rs"), "let x", &heading, 0)));
    assert!(Rc::ptr_eq(&u_col, &hl.shared_color_spans(Some("rs"), "let x", &heading, 0).unwrap()));
    assert_eq!(u_col[0].to_span(), u_full[0]);

    let p_col = hl.shared_color_spans(Some("rs"), "let y", &plain, 0).unwrap();
    assert_eq!(calls.get(), 4);
    CACHE.with_borrow_mut(Budget::rest);
    let p_full = hl.shared_spans(Some("rs"), "let y", &plain, 0);
    assert_eq!(calls.get(), 4);
    assert!(Rc::ptr_eq(&p_col, &hl.shared_color_spans(Some("rs"), "let y", &plain, 0).unwrap()));
    assert!(Rc::ptr_eq(&p_full, &hl.shared_spans(Some("rs"), "let y", &plain, 0)));
    assert_eq!(p_col[0].to_span(), p_full[0]);

    // Distinct themes colliding on `theme_hash` and bucket key must never hit via hash alone.
    let kw_bold = plain.with_weight(Syntax::Keyword, 700.0);
    let cache_id = cache_id_with_web_gen(hl.id);
    let collide_hash = hash_of(kw_bold);
    let collide_key = hash_of((cache_id, Some("rs"), collide_hash, 0usize, "let z"));
    let poisoned_color: Rc<[rune::ColorSpan]> = Rc::from([rune::ColorSpan::new(0, 3, Color::WHITE)]);
    SHARED_SPAN_CACHE.with_borrow_mut(|c| {
        c.insert_with_weights(
            collide_key,
            ThemedSpanEntry {
                id: cache_id,
                lang: Some("rs".into()),
                theme_hash: collide_hash,
                theme: plain,
                offset: 0,
                src: SharedSource::new("let z"),
                spans: CachedThemedSpans::Color(poisoned_color),
            },
            512,
            512,
        );
    });
    assert!(
        hl.shared_color_spans(Some("rs"), "let z", &kw_bold, 0).is_none(),
        "colliding theme_hash for unweighted theme must not hit for weighted theme",
    );
    assert_eq!(calls.get(), 5);

    let alt = plain.with(Syntax::Keyword, Color::WHITE);
    let alt_hash = hash_of(alt);
    let alt_key = hash_of((cache_id, Some("rs"), alt_hash, 0usize, "let w"));
    let poisoned_full: Rc<[rune::Span]> = Rc::from(plain.spans(&[(0..3, Paint::Kind(Syntax::Keyword))], 0));
    SHARED_SPAN_CACHE.with_borrow_mut(|c| {
        c.insert_with_weights(
            alt_key,
            ThemedSpanEntry {
                id: cache_id,
                lang: Some("rs".into()),
                theme_hash: alt_hash,
                theme: plain,
                offset: 0,
                src: SharedSource::new("let w"),
                spans: CachedThemedSpans::Full { spans: poisoned_full, weighted: false },
            },
            512,
            512,
        );
    });
    let real_alt = hl.shared_spans(Some("rs"), "let w", &alt, 0);
    assert_eq!(real_alt[0].color, Some(Color::WHITE));
    assert_eq!(calls.get(), 6);
    // `SyntaxTheme` counts toward the eviction budget without double-counting in `gauge_payload_bytes`
    // (inline `Slot<ThemedSpanEntry>` storage is already tracked by `table_bytes()`).
    rest_syntax_cache();
    let _ = hl.shared_color_spans(Some("rs"), "let x", &plain, 0).unwrap();
    let (budget, gauge_payload, table_bytes) =
        SHARED_SPAN_CACHE.with_borrow(|c| (c.bytes(), c.gauge_payload_bytes(), c.table_bytes()));
    assert_eq!(budget, gauge_payload + "let x".len() + size_of::<SyntaxTheme>());
    assert!(table_bytes >= size_of::<SyntaxTheme>());

    rest_syntax_cache();
}

#[cfg(feature = "syntax")]
#[test]
fn verified_themed_spans_streaming_skips_prefix_rehash_reuses_full_rc_and_rechecks_on_invalidation() {
    let key = |source_id, epoch, src_start, flags| VerifiedSyntaxStream {
        source_id,
        epoch,
        src_start,
        flags,
    };
    let expect_full = |t: ThemedSpans| -> Rc<[rune::Span]> {
        match t {
            ThemedSpans::Full(r) => r,
            ThemedSpans::Color(_) => panic!("expected Full spans"),
        }
    };
    let expect_color = |t: ThemedSpans| -> Rc<[rune::ColorSpan]> {
        match t {
            ThemedSpans::Color(r) => r,
            ThemedSpans::Full(_) => panic!("expected Color spans"),
        }
    };
    let fresh_spans = |lang: &str, code: &str, theme: &SyntaxTheme| -> Vec<rune::Span> {
        let raw = lex_builtin_uncached(Some(lang), code);
        let mut hl = Vec::new();
        let mut capped = false;
        push_highlights(&mut hl, &mut capped, &raw);
        theme.spans(&hl, 0)
    };

    let hl = Highlighter::builtin();
    let plain = SyntaxTheme::neutral(true);
    let kw_bold = plain.with_weight(Syntax::Keyword, 700.0);
    let heading_bold = plain.with_weight(Syntax::Heading, 700.0);

    // 1. Weighted Rust stream with multiline comment, multiline string, and raw string:
    //    exact parity with fresh uncached highlight, zero prefix re-hashes on verified appends,
    //    Rc::ptr_eq reuse on unchanged prefixes, and delta-only span conversion on new lines.
    rest_syntax_cache();
    let k1 = key(101, 1, 8, 1);
    let rust_chunks = [
        "/* open block\n   comment */\nlet s = \"multi\nline\";\n",
        "let r = r#\"raw\n",
        "string\"#;\nlet x = ",
        "42;\n",
    ];
    let mut live = String::new();
    let mut prev_full: Option<Rc<[rune::Span]>> = None;
    for (idx, chunk) in rust_chunks.iter().enumerate() {
        live.push_str(chunk);
        reset_stream_prefix_hash_calls();
        let got = expect_full(hl.themed_spans_streaming(Some("rust"), &live, &kw_bold, 0, Some(k1)));
        if idx > 0 {
            assert_eq!(reset_stream_prefix_hash_calls(), 0, "verified append {idx} must skip prefix rehash");
        }
        assert_eq!(got.as_ref(), fresh_spans("rust", &live, &kw_bold).as_slice(), "parity at chunk {idx}");

        // Unchanged prefix (mid-line steady `coloured`) hits Rc::ptr_eq with 0 conversions & 0 hashes.
        reset_span_proof_stats();
        reset_stream_prefix_hash_calls();
        let again = expect_full(hl.themed_spans_streaming(Some("rust"), &live, &kw_bold, 0, Some(k1)));
        assert!(Rc::ptr_eq(&got, &again), "unchanged weighted prefix must reuse Rc<[Span]>");
        assert_eq!(reset_span_proof_stats().converted, 0);
        assert_eq!(reset_stream_prefix_hash_calls(), 0);
        prev_full = Some(got);
    }
    let before_new_line = prev_full.unwrap();
    live.push_str("let y = x + 1;\n");
    reset_span_proof_stats();
    reset_stream_prefix_hash_calls();
    let after_new_line = expect_full(hl.themed_spans_streaming(Some("rust"), &live, &kw_bold, 0, Some(k1)));
    assert_eq!(reset_stream_prefix_hash_calls(), 0);
    assert_eq!(
        reset_span_proof_stats().converted as usize,
        after_new_line.len() - before_new_line.len(),
        "new line must convert only delta weighted spans",
    );
    // Gauge accounts for cached Full Rc<[Span]> bytes immediately, before `fresh_spans` re-syncs it.
    LEXERS.with_borrow(|l| {
        if procwatch::gauges_enabled() {
            let expected: usize = l.whole.heap_bytes()
                + l.streams.iter().map(CachedStream::extra_bytes).sum::<usize>()
                + l.last.iter().map(|(_, s)| s.capacity()).sum::<usize>()
                + l.single_line_bytes();
            assert_eq!(l.gauge.bytes(), expected);
        }
    });
    assert_eq!(after_new_line.as_ref(), fresh_spans("rust", &live, &kw_bold).as_slice());

    // 2. Unused weight stays ColorSpan; adding a weighted tail switches to Full; replacing it reverts.
    rest_syntax_cache();
    let km = key(102, 1, 12, 1);
    let c0 = expect_color(hl.themed_spans_streaming(Some("markdown"), "plain text\n", &heading_bold, 0, Some(km)));
    reset_stream_prefix_hash_calls();
    let c0_again = expect_color(hl.themed_spans_streaming(Some("markdown"), "plain text\n", &heading_bold, 0, Some(km)));
    assert!(Rc::ptr_eq(&c0, &c0_again));
    assert_eq!(reset_stream_prefix_hash_calls(), 0);

    let f_head = expect_full(hl.themed_spans_streaming(Some("markdown"), "plain text\n# Title", &heading_bold, 0, Some(km)));
    assert!(f_head.iter().any(|sp| sp.weight == Some(700.0)));
    assert_eq!(reset_stream_prefix_hash_calls(), 0);
    let f_head_again = expect_full(hl.themed_spans_streaming(Some("markdown"), "plain text\n# Title", &heading_bold, 0, Some(km)));
    assert!(Rc::ptr_eq(&f_head, &f_head_again));
    assert_eq!(reset_stream_prefix_hash_calls(), 0);

    // Reverting to a shorter/unweighted tail re-checks via full prefix hash and returns ColorSpan.
    let c_reverted = expect_color(hl.themed_spans_streaming(Some("markdown"), "plain text\nok", &heading_bold, 0, Some(km)));
    assert!(reset_stream_prefix_hash_calls() > 0, "shorter tail must fall back to prefix hash");
    assert_eq!(
        c_reverted.iter().copied().map(rune::ColorSpan::to_span).collect::<Vec<_>>(),
        fresh_spans("markdown", "plain text\nok", &heading_bold),
    );

    // 3. Same-length mid-prefix rewrite (beyond 64-byte head/tail sentinels) is caught on src_start,
    //    epoch, flags change, or after an unverified interleaved extension.
    let head = "// head_segment ".repeat(6);
    let tail = "// tail_segment ".repeat(6);
    let mid_a = "let val = 1111;\n".repeat(6);
    let mid_b = "//  val = 1111;\n".repeat(6);
    assert_eq!(mid_a.len(), mid_b.len());
    let base_a = format!("{head}\n{mid_a}{tail}\n");
    let grown_a = format!("{base_a}let tail_a = 1;\n");
    let edited_b = format!("{head}\n{mid_b}{tail}\nlet tail_a = 1;\n");
    let want_a = fresh_spans("rust", &grown_a, &kw_bold);
    let want_b = fresh_spans("rust", &edited_b, &kw_bold);
    assert_ne!(want_a, want_b);

    for (label, next_key) in [
        ("src_start", key(200, 1, 99, 1)),
        ("epoch", key(200, 2, 8, 1)),
        ("flags", key(200, 1, 8, 2)),
    ] {
        rest_syntax_cache();
        let seed_key = key(200, 1, 8, 1);
        drop(hl.themed_spans_streaming(Some("rust"), &base_a, &kw_bold, 0, Some(seed_key)));
        reset_stream_prefix_hash_calls();
        let got_a = expect_full(hl.themed_spans_streaming(Some("rust"), &grown_a, &kw_bold, 0, Some(seed_key)));
        assert_eq!(reset_stream_prefix_hash_calls(), 0);
        assert_eq!(got_a.as_ref(), want_a.as_slice());

        reset_stream_prefix_hash_calls();
        let got_b = expect_full(hl.themed_spans_streaming(Some("rust"), &edited_b, &kw_bold, 0, Some(next_key)));
        assert!(reset_stream_prefix_hash_calls() > 0, "{label} change must re-verify prefix hash");
        assert_eq!(got_b.as_ref(), want_b.as_slice(), "{label} change must re-highlight edited prefix");
    }

    // Unverified continuation clears `verified` so a later call with the old key re-hashes.
    rest_syntax_cache();
    let k_u = key(300, 1, 8, 1);
    let seed_short = format!("{head}\n");
    drop(hl.themed_spans_streaming(Some("rust"), &seed_short, &kw_bold, 0, Some(k_u)));
    reset_stream_prefix_hash_calls();
    drop(hl.themed_spans_streaming(Some("rust"), &grown_a, &kw_bold, 0, None));
    assert!(reset_stream_prefix_hash_calls() > 0, "unverified extension must hash prefix");
    reset_stream_prefix_hash_calls();
    let mutated = format!("{edited_b}let extra = 2;\n");
    let got_mut = expect_full(hl.themed_spans_streaming(Some("rust"), &mutated, &kw_bold, 0, Some(k_u)));
    assert!(reset_stream_prefix_hash_calls() > 0, "old key after unverified update must re-verify");
    assert_eq!(got_mut.as_ref(), fresh_spans("rust", &mutated, &kw_bold).as_slice());

    // 4. CRLF parity across verified appends, bounded LRU, and rest_syntax_cache() cleanup.
    rest_syntax_cache();
    let k_crlf = key(400, 1, 0, 1);
    let crlf1 = format!("{head}\r\nlet a = 1;\r\n");
    let crlf2 = format!("{crlf1}let b = \"hi\";\r\n");
    drop(hl.themed_spans_streaming(Some("rust"), &crlf1, &plain, 0, Some(k_crlf)));
    reset_stream_prefix_hash_calls();
    let crlf_got = expect_color(hl.themed_spans_streaming(Some("rust"), &crlf2, &plain, 0, Some(k_crlf)));
    assert_eq!(reset_stream_prefix_hash_calls(), 0);
    assert_eq!(
        crlf_got.iter().copied().map(rune::ColorSpan::to_span).collect::<Vec<_>>(),
        fresh_spans("rust", &crlf2, &plain),
    );

    for i in 0..(MAX_STREAMS + 2) {
        let src = format!("// distinct stream {i}\nlet v = {i};\n");
        drop(hl.themed_spans_streaming(Some("rust"), &src, &plain, 0, Some(key(500 + i as u64, 1, 0, 1))));
    }
    LEXERS.with_borrow(|l| assert!(l.streams.len() <= MAX_STREAMS));
    rest_syntax_cache();
    LEXERS.with_borrow(|l| {
        assert!(l.streams.is_empty());
        if procwatch::gauges_enabled() {
            assert_eq!(l.gauge.bytes(), 0);
        }
    });
}
