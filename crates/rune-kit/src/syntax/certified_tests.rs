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
