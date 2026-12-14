use std::hash::{BuildHasher, RandomState};

use rune::color::hex;
use rune::{Color, Cx, El, Env, Runtime, col};

use crate::tokens::palette::contrast;
use crate::{Kit, Markdown, MarkdownStyle};

const SAMPLE_DIFF: &str = "```diff\n@@ -1,2 +1,2 @@\n context line\n-let old_val = 1; // comment\n+let new_val = 2; // comment\n```\n";

#[test]
fn markdown_diff_fences_hold_every_row_to_contrast_floor_across_modes() {
    struct App {
        style: MarkdownStyle,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().w_full().child(Markdown::new(SAMPLE_DIFF).render(&s.style))
    }

    let low_add = hex("#76c893").unwrap();
    let low_del = hex("#e5989b").unwrap();
    let low_hunk = hex("#8e8e93").unwrap();

    for dark in [false, true] {
        for hc in [false, true] {
            let base_kit = Kit::neutral(dark);
            let k = if hc { base_kit.increased_contrast() } else { base_kit };
            let floor = k.text_floor();
            let variants = [
                ("default", MarkdownStyle::from_kit(&k)),
                ("tinted-0.5", MarkdownStyle::from_kit(&k).diff_text_tint(0.5)),
                ("tinted-1.0", MarkdownStyle::from_kit(&k).diff_text_tint(1.0)),
                (
                    "custom-low-contrast",
                    MarkdownStyle::from_kit(&k)
                        .diff_text(low_add, low_del)
                        .diff_hunk(low_hunk),
                ),
                (
                    "translucent-rows",
                    MarkdownStyle::from_kit(&k)
                        .diff(hex("#22c55e").unwrap().alpha(0.25), hex("#ef4444").unwrap().alpha(0.25))
                        .diff_text_tint(0.75),
                ),
            ];

            for (variant, style) in variants {
                let mut rt = Runtime::new(App { style }, view, (520.0, 260.0), Env::new(dark, 1.0));
                rt.set_srgb_blend(false);
                rt.frame(0.0);

                let els = rt.elements();
                let block_fill = els.iter().find(|e| e.key.as_deref() == Some("b0")).expect("diff card").fill;
                assert_eq!(block_fill.a, 1.0, "dark={dark} hc={hc} {variant}: card fill opaque");

                let row_fill = |key: &str| {
                    let f = els.iter().find(|e| e.key.as_deref() == Some(key)).expect(key).fill;
                    if f.a > 0.0 { f } else { block_fill }
                };
                let text_color = |needle: &str| {
                    els.iter()
                        .find(|e| e.text.as_deref() == Some(needle))
                        .unwrap_or_else(|| panic!("missing line {needle:?}"))
                        .text_color
                        .expect("line text_color")
                };

                let add_fill = row_fill("l3");
                let del_fill = row_fill("l2");
                assert_eq!(add_fill.a, 1.0, "dark={dark} hc={hc} {variant}: add row must be opaque");
                assert_eq!(del_fill.a, 1.0, "dark={dark} hc={hc} {variant}: del row must be opaque");

                for (line_label, needle, bg) in [
                    ("hunk", "@@ -1,2 +1,2 @@", block_fill),
                    ("context", " context line", block_fill),
                    ("removed", "-let old_val = 1; // comment", del_fill),
                    ("added", "+let new_val = 2; // comment", add_fill),
                ] {
                    let fg = text_color(needle);
                    assert_eq!(fg.a, 1.0, "dark={dark} hc={hc} {variant} {line_label}: fg opaque");
                    let ratio = contrast(fg, bg);
                    let target = if variant == "translucent-rows" && matches!(line_label, "removed" | "added") {
                        floor.min(contrast(Color::WHITE, bg).max(contrast(Color::BLACK, bg)))
                    } else {
                        floor
                    };
                    assert!(
                        ratio >= target,
                        "dark={dark} hc={hc} {variant} {line_label}: contrast {ratio} < {target} (floor={floor})",
                    );
                }
            }
        }
    }

    // Toggling increased_contrast updates MarkdownStyle hash even when diff fills are overridden.
    let hasher = RandomState::new();
    let add = hex("#103020").unwrap();
    let del = hex("#301018").unwrap();
    let s_norm = MarkdownStyle::from_kit(&Kit::neutral(true)).diff(add, del);
    let s_hc = MarkdownStyle::from_kit(&Kit::neutral(true).increased_contrast()).diff(add, del);
    assert_ne!(hasher.hash_one(&s_norm), hasher.hash_one(&s_hc));
}

#[test]
fn prepare_code_spans_preserves_proof_on_mono_tabs_and_invalidates_on_proportional_tab_shift() {
    let c1 = hex("#c792ea").unwrap();
    let c2 = hex("#82aaff").unwrap();
    let code = "a\tbc\nxy";
    let make_spans = || -> rune::text::CertifiedSpans {
        [rune::Span::new(0, 1).color(c1), rune::Span::new(2, 4).color(c2)]
            .into_iter()
            .collect()
    };

    // Monospace style keeps raw `\t` bytes and preserves `paint_only && sorted_disjoint`.
    let mono = rune::TextStyle::new(13.0, 400.0).mono();
    let (shown_mono, spans_mono, _, uncopied_mono) =
        super::prepare_code_spans(code, make_spans(), Vec::new(), mono);
    assert_eq!(shown_mono.as_ref(), code);
    assert!(uncopied_mono.is_empty());
    assert!(spans_mono.is_paint_only_and_disjoint());

    // Proportional style without tabs also preserves the proof.
    let prop = rune::TextStyle::new(13.0, 400.0);
    let (_, spans_no_tab, _, _) =
        super::prepare_code_spans("a bc\nxy", make_spans(), Vec::new(), prop);
    assert!(spans_no_tab.is_paint_only_and_disjoint());

    // Proportional style with tabs pads to 4-column stops, shifts spans, and invalidates proof.
    let (shown_prop, spans_prop, _, uncopied_prop) =
        super::prepare_code_spans(code, make_spans(), Vec::new(), prop);
    assert_eq!(shown_prop.as_ref(), "a\t  bc\nxy");
    assert_eq!(uncopied_prop, vec![(2, 4)]);
    assert_eq!(spans_prop.proof(), rune::text::SpanProof::UNCERTIFIED);
    assert_eq!((spans_prop[0].start, spans_prop[0].end), (0, 1));
    assert_eq!((spans_prop[1].start, spans_prop[1].end), (4, 6));
}

#[cfg(feature = "syntax")]
#[test]
fn certified_syntax_spans_handles_weighted_heading_theme_and_reuses_streaming_frontier() {
    use std::rc::Rc;

    use crate::markdown::parser::parse_doc;
    use crate::markdown::render::test_renderer;
    use crate::syntax::{Syntax, SyntaxTheme};

    let weighted = SyntaxTheme::neutral(true).with_weight(Syntax::Heading, 700.0);
    let style = MarkdownStyle::neutral(true).syntax_theme(weighted);

    // Closed Rust fence emits zero Heading tokens, staying paint-only and disjoint even under
    // a theme that bolds `Syntax::Heading`.
    let rust_doc = "```rust\nfn add(a: i32, b: i32) -> i32 { a + b }\n```\n";
    let (blocks, sources, tasks, _, _, _) = parse_doc(rust_doc, true);
    let md = Markdown::new(rust_doc);
    let renderer = test_renderer(&md, &style, Rc::new(sources.clone()), Rc::new(tasks));
    let crate::markdown::Block::Code(ref rust_code) = blocks[0] else {
        panic!("expected code block");
    };
    let rust_spans = renderer.certified_syntax_spans(rust_code, Some(&sources[0]));
    assert!(!rust_spans.is_empty());
    assert!(rust_spans.is_paint_only_and_disjoint());

    // Closed Markdown fence with `# Heading` emits a weighted span, clearing `paint_only`.
    let md_fence = "```markdown\n# Heading Title\nbody text\n```\n";
    let (md_blocks, md_sources, md_tasks, _, _, _) = parse_doc(md_fence, true);
    let md_cfg = Markdown::new(md_fence);
    let md_renderer = test_renderer(&md_cfg, &style, Rc::new(md_sources.clone()), Rc::new(md_tasks));
    let crate::markdown::Block::Code(ref inner_md) = md_blocks[0] else {
        panic!("expected markdown code block");
    };
    let heading_spans = md_renderer.certified_syntax_spans(inner_md, Some(&md_sources[0]));
    assert!(!heading_spans.is_empty());
    assert!(!heading_spans.is_paint_only(), "weighted Markdown heading inside fence must clear paint_only");
    assert!(heading_spans.is_sorted_disjoint());

    // Open streaming Rust fence converts 0 spans on mid-line tokens when `coloured` is steady.
    let open_mid_1 = "```rust\nlet first = 1;\nlet sec";
    let (ob1, os1, ot1, _, _, _) = parse_doc(open_mid_1, true);
    let omd1 = Markdown::new(open_mid_1).streaming(true);
    let or1 = test_renderer(&omd1, &style, Rc::new(os1.clone()), Rc::new(ot1));
    let crate::markdown::Block::Code(ref oc1) = ob1[0] else {
        panic!("expected open code block");
    };
    let first_stream = or1.certified_syntax_spans(oc1, Some(&os1[0]));
    assert!(first_stream.is_paint_only_and_disjoint());

    rune::text::reset_span_proof_stats();
    let open_mid_2 = "```rust\nlet first = 1;\nlet second = 2";
    let (ob2, os2, ot2, _, _, _) = parse_doc(open_mid_2, true);
    let omd2 = Markdown::new(open_mid_2).streaming(true);
    let or2 = test_renderer(&omd2, &style, Rc::new(os2.clone()), Rc::new(ot2));
    let crate::markdown::Block::Code(ref oc2) = ob2[0] else {
        panic!("expected open code block");
    };
    let second_stream = or2.certified_syntax_spans(oc2, Some(&os2[0]));
    let mid_stats = rune::text::reset_span_proof_stats();
    assert_eq!(mid_stats.converted, 0, "mid-line streaming token with unchanged settled prefix must convert 0 spans");
    assert_eq!(second_stream, first_stream);
}

#[cfg(feature = "syntax")]
#[test]
fn unweighted_theme_uses_compact_color_spans_and_weighted_falls_back_to_certified_spans() {
    use std::rc::Rc;

    use crate::markdown::parser::parse_doc;
    use crate::markdown::render::test_renderer;
    use crate::syntax::{Syntax, SyntaxTheme};

    let unweighted = SyntaxTheme::neutral(true);
    assert!(!unweighted.has_weights());
    let weighted = unweighted.with_weight(Syntax::Heading, 700.0);
    assert!(weighted.has_weights());

    let rust_doc = "```rust\nfn add(a: i32, b: i32) -> i32 { a + b }\n```\n";
    let (blocks, sources, tasks, _, _, _) = parse_doc(rust_doc, true);
    let crate::markdown::Block::Code(ref rust_code) = blocks[0] else {
        panic!("expected code block");
    };

    // Unweighted theme emits compact 24 B ColorSpans matching certified Span ranges and colours.
    let style_plain = MarkdownStyle::neutral(true).syntax_theme(unweighted);
    let md_plain = Markdown::new(rust_doc);
    let r_plain = test_renderer(&md_plain, &style_plain, Rc::new(sources.clone()), Rc::new(tasks.clone()));
    let cspans = r_plain.color_syntax_spans(rust_code, Some(&sources[0])).expect("unweighted theme uses ColorSpan");
    let full = r_plain.certified_syntax_spans(rust_code, Some(&sources[0]));
    assert!(!cspans.is_empty());
    assert_eq!(cspans.len(), full.len());
    for (c, s) in cspans.iter().zip(full.iter()) {
        assert_eq!(c.to_span(), *s);
    }

    // Weighted theme returns `None` for `color_syntax_spans`, falling back to `CertifiedSpans`.
    let style_weighted = MarkdownStyle::neutral(true).syntax_theme(weighted);
    let md_weighted = Markdown::new(rust_doc);
    let r_weighted = test_renderer(&md_weighted, &style_weighted, Rc::new(sources.clone()), Rc::new(tasks));
    assert!(r_weighted.color_syntax_spans(rust_code, Some(&sources[0])).is_none());

    // End-to-end through `Renderer::code`: settled rebuilds hit `Rc::ptr_eq` with 0 conversions.
    let _ = r_plain.code(rust_code, Some(&sources[0]), None, false);
    let first_rc = r_plain.color_syntax_spans(rust_code, Some(&sources[0])).unwrap();
    rune::text::reset_span_proof_stats();
    let _ = r_plain.code(rust_code, Some(&sources[0]), None, false);
    let second_rc = r_plain.color_syntax_spans(rust_code, Some(&sources[0])).unwrap();
    assert_eq!(
        rune::text::reset_span_proof_stats().converted,
        0,
        "settled Renderer::code rebuild must convert 0 ColorSpans on cache hit"
    );
    assert!(Rc::ptr_eq(&first_rc, &second_rc), "settled ColorSpans must share Rc::ptr_eq");

    // End-to-end streaming through `Renderer::code` under an unweighted theme:
    // mid-line tokens convert 0 spans, and settling a new line converts ONLY the new line.
    let s1_src = "```rust\nlet alpha = 1;\nlet beta = 2;\nlet cur";
    let (sb1, ss1, st1, _, _, _) = parse_doc(s1_src, true);
    let smd1 = Markdown::new(s1_src).streaming(true);
    let sr1 = test_renderer(&smd1, &style_plain, Rc::new(ss1.clone()), Rc::new(st1));
    let crate::markdown::Block::Code(ref sc1) = sb1[0] else { panic!("expected open code block") };
    let _ = sr1.code(sc1, Some(&ss1[0]), None, false);
    let s1_rc = sr1.color_syntax_spans(sc1, Some(&ss1[0])).unwrap();
    let s1_len = s1_rc.len();
    assert!(s1_len > 0);

    // Mid-line token with unchanged settled prefix: 0 conversions and Rc::ptr_eq hit.
    rune::text::reset_span_proof_stats();
    let s2_src = "```rust\nlet alpha = 1;\nlet beta = 2;\nlet current = 3";
    let (sb2, ss2, st2, _, _, _) = parse_doc(s2_src, true);
    let smd2 = Markdown::new(s2_src).streaming(true);
    let sr2 = test_renderer(&smd2, &style_plain, Rc::new(ss2.clone()), Rc::new(st2));
    let crate::markdown::Block::Code(ref sc2) = sb2[0] else { panic!("expected open code block") };
    let _ = sr2.code(sc2, Some(&ss2[0]), None, false);
    let s2_rc = sr2.color_syntax_spans(sc2, Some(&ss2[0])).unwrap();
    assert_eq!(
        rune::text::reset_span_proof_stats().converted,
        0,
        "mid-line streaming Renderer::code must convert 0 ColorSpans"
    );
    assert!(Rc::ptr_eq(&s1_rc, &s2_rc));

    // Newline settles line 3: converts ONLY newly settled tokens, never the prior prefix.
    rune::text::reset_span_proof_stats();
    let s3_src = "```rust\nlet alpha = 1;\nlet beta = 2;\nlet current = 3;\nlet next";
    let (sb3, ss3, st3, _, _, _) = parse_doc(s3_src, true);
    let smd3 = Markdown::new(s3_src).streaming(true);
    let sr3 = test_renderer(&smd3, &style_plain, Rc::new(ss3.clone()), Rc::new(st3));
    let crate::markdown::Block::Code(ref sc3) = sb3[0] else { panic!("expected open code block") };
    let _ = sr3.code(sc3, Some(&ss3[0]), None, false);
    let delta_converted = rune::text::reset_span_proof_stats().converted;
    let s3_rc = sr3.color_syntax_spans(sc3, Some(&ss3[0])).unwrap();
    assert!(s3_rc.len() > s1_len);
    assert_eq!(
        delta_converted as usize,
        s3_rc.len() - s1_len,
        "settling a new streaming line must convert only the delta tokens, never the settled prefix"
    );
}

#[test]
fn code_overflows_at_streaming_prefix_memo_matches_fresh_scan_across_append_edit_shrink_and_rest() {
    let font = rune::TextStyle::new(13.0, 400.0).mono();
    let width = Some(260.0);
    let (inset, pad_x, scale) = (0.0, 12.0, 1.0);
    let wide_line = "let wide = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\";";

    let steps = vec![
        "let a = 1;\n".to_owned(),
        "let a = 1;\nlet b = 2;".to_owned(),
        "let a = 1;\nlet b = 2;\nlet c = 3;".to_owned(),
        "let a = 1;\nlet b = 2;\nlet c = 3;\nlet d = 4;\n".to_owned(),
        format!("let a = 1;\nlet b = 2;\nlet c = 3;\nlet d = 4;\n{wide_line}"),
        "let a = 1;\nlet b = 2;\nlet c = 3;\nlet d = 4;\nlet short = 5;".to_owned(),
        format!("let a = 1;\nlet b = 2;\nlet c = 3;\nlet d = 4;\n{wide_line}\nlet tail = 1;"),
        format!("let a = 1;\nlet b = 2;\nlet c = 3;\nlet d = 4;\n{wide_line}\nlet tail = 1;\nlet more = 2;"),
        "let a = 1;\nlet b = 2;\nlet c = 3;\nlet d = 4;\nlet wide = \"x\";\nlet tail = 1;\nlet more = 2;".to_owned(),
        "let a = 1;\nlet b = 2;\n".to_owned(),
        format!("short\r\n{wide_line}\r\nend"),
        format!("short\r\nshort2\r{wide_line}"),
    ];

    // Collect ground truth from fresh uncached scans first.
    let expected: Vec<bool> = steps
        .iter()
        .map(|s| {
            super::test_rest_code_caches();
            super::code_overflows_at(s, None, font, width, inset, pad_x, scale)
        })
        .collect();
    assert!(!expected[0] && !expected[3] && expected[4] && !expected[5] && expected[6] && expected[7] && !expected[8]);

    // Replay incrementally without resetting caches; verify parity and zero OverflowCache thrash.
    super::test_rest_code_caches();
    let mut after_seed_overflow_entries = 0usize;
    for (i, (src, want)) in steps.iter().zip(expected.iter()).enumerate() {
        let got = super::code_overflows_at(src, None, font, width, inset, pad_x, scale);
        assert_eq!(got, *want, "step {i} mismatch for {src:?}");
        if i == 0 {
            after_seed_overflow_entries = super::test_overflow_cache_counts().0;
        } else if i <= 4 {
            let (ov_len, stream_len) = super::test_overflow_cache_counts();
            assert_eq!(ov_len, after_seed_overflow_entries, "growing streaming step {i} must not thrash OverflowCache");
            assert_eq!(stream_len, 1);
        } else if i == 7 {
            // Settled `digest: None` redraw after `prefix_overflows` skips OverflowCache::insert.
            let ov_before = super::test_overflow_cache_counts().0;
            assert!(super::code_overflows_at(src, None, font, width, inset, pad_x, scale));
            assert_eq!(super::test_overflow_cache_counts().0, ov_before);
        }
    }

    // 5 distinct blocks stay bounded by the 4-slot LRU streaming memo, and rest() clears both.
    for k in 0..5 {
        let blk = format!("// block {k}\nlet v = {k};\n");
        let _ = super::code_overflows_at(&blk, None, font, width, inset, pad_x, scale);
    }
    assert!(super::test_overflow_cache_counts().1 <= 4);
    super::test_rest_code_caches();
    assert_eq!(super::test_overflow_cache_counts(), (0, 0));
}
