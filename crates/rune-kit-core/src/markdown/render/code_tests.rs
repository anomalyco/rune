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

    // A theme that only weights `Syntax::Heading` still uses compact `ColorSpan`s for Rust
    // (no heading tokens), and returns `None` only when a weighted kind actually appears.
    let style_weighted = MarkdownStyle::neutral(true).syntax_theme(weighted);
    let md_weighted = Markdown::new(rust_doc);
    let r_weighted = test_renderer(&md_weighted, &style_weighted, Rc::new(sources.clone()), Rc::new(tasks.clone()));
    let w_cspans = r_weighted
        .color_syntax_spans(rust_code, Some(&sources[0]))
        .expect("unused Heading weight still uses ColorSpan");
    assert_eq!(w_cspans.as_ref(), cspans.as_ref());

    let style_kw = MarkdownStyle::neutral(true).syntax_theme(unweighted.with_weight(Syntax::Keyword, 700.0));
    let md_kw = Markdown::new(rust_doc);
    let r_kw = test_renderer(&md_kw, &style_kw, Rc::new(sources.clone()), Rc::new(tasks));
    assert!(r_kw.color_syntax_spans(rust_code, Some(&sources[0])).is_none());

    let md_fence = "```markdown\n# Heading Title\nbody text\n```\n";
    let (md_blocks, md_sources, md_tasks, _, _, _) = parse_doc(md_fence, true);
    let crate::markdown::Block::Code(ref inner_md) = md_blocks[0] else {
        panic!("expected markdown code block");
    };
    let md_plain_cfg = Markdown::new(md_fence);
    let r_md_plain = test_renderer(&md_plain_cfg, &style_plain, Rc::new(md_sources.clone()), Rc::new(md_tasks.clone()));
    assert!(r_md_plain.color_syntax_spans(inner_md, Some(&md_sources[0])).is_some());
    let md_weighted_cfg = Markdown::new(md_fence);
    let r_md_weighted = test_renderer(&md_weighted_cfg, &style_weighted, Rc::new(md_sources.clone()), Rc::new(md_tasks));
    assert!(r_md_weighted.color_syntax_spans(inner_md, Some(&md_sources[0])).is_none());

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

    // Settled and streaming `Renderer::code` also take the `ColorSpan` path under `style_weighted`
    // for Rust, while falling through cleanly when a Markdown fence introduces `# Heading`.
    crate::syntax::rest_syntax_cache();
    let _ = r_weighted.code(rust_code, Some(&sources[0]), None, false);
    rune::text::reset_span_proof_stats();
    let w_rc = r_weighted.color_syntax_spans(rust_code, Some(&sources[0])).unwrap();
    assert_eq!(rune::text::reset_span_proof_stats().converted, 0);
    assert_eq!(w_rc.as_ref(), cspans.as_ref());

    let _ = r_md_weighted.code(inner_md, Some(&md_sources[0]), None, false);
    rune::text::reset_span_proof_stats();
    let _ = r_md_weighted.code(inner_md, Some(&md_sources[0]), None, false);
    assert_eq!(rune::text::reset_span_proof_stats().converted, 0);

    let ws1_src = "```rust\nlet w_a = 1;\nlet w_b = 2;\nlet w_cur";
    let (wb1, ws1, wt1, _, _, _) = parse_doc(ws1_src, true);
    let wmd1 = Markdown::new(ws1_src).streaming(true);
    let wr1 = test_renderer(&wmd1, &style_weighted, Rc::new(ws1.clone()), Rc::new(wt1));
    let crate::markdown::Block::Code(ref wc1) = wb1[0] else { panic!("expected open code block") };
    let _ = wr1.code(wc1, Some(&ws1[0]), None, false);
    rune::text::reset_span_proof_stats();
    let w1_rc = wr1.color_syntax_spans(wc1, Some(&ws1[0])).unwrap();
    assert_eq!(rune::text::reset_span_proof_stats().converted, 0);
    assert!(!w1_rc.is_empty());

    let wm1_src = "```markdown\nplain paragraph\ntail";
    let (wmb1, wms1, wmt1, _, _, _) = parse_doc(wm1_src, true);
    let wmmd1 = Markdown::new(wm1_src).streaming(true);
    let wmr1 = test_renderer(&wmmd1, &style_weighted, Rc::new(wms1.clone()), Rc::new(wmt1));
    let crate::markdown::Block::Code(ref wmc1) = wmb1[0] else { panic!("expected open markdown code block") };
    assert!(wmr1.color_syntax_spans(wmc1, Some(&wms1[0])).is_some());

    let wm2_src = "```markdown\nplain paragraph\n# Heading\ntail";
    let (wmb2, wms2, wmt2, _, _, _) = parse_doc(wm2_src, true);
    let wmmd2 = Markdown::new(wm2_src).streaming(true);
    let wmr2 = test_renderer(&wmmd2, &style_weighted, Rc::new(wms2.clone()), Rc::new(wmt2));
    let crate::markdown::Block::Code(ref wmc2) = wmb2[0] else { panic!("expected open markdown code block") };
    assert!(wmr2.color_syntax_spans(wmc2, Some(&wms2[0])).is_none());
    let _ = wmr2.code(wmc2, Some(&wms2[0]), None, false);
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
            super::code_overflows_at(s, None, None, font, width, inset, pad_x, scale)
        })
        .collect();
    assert!(!expected[0] && !expected[3] && expected[4] && !expected[5] && expected[6] && expected[7] && !expected[8]);

    // Replay incrementally without resetting caches; verify parity and zero OverflowCache thrash.
    super::test_rest_code_caches();
    let mut after_seed_overflow_entries = 0usize;
    for (i, (src, want)) in steps.iter().zip(expected.iter()).enumerate() {
        let got = super::code_overflows_at(src, None, None, font, width, inset, pad_x, scale);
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
            assert!(super::code_overflows_at(src, None, None, font, width, inset, pad_x, scale));
            assert_eq!(super::test_overflow_cache_counts().0, ov_before);
        }
    }

    // 5 distinct blocks stay bounded by the 4-slot LRU streaming memo, and rest() clears both.
    for k in 0..5 {
        let blk = format!("// block {k}\nlet v = {k};\n");
        let _ = super::code_overflows_at(&blk, None, None, font, width, inset, pad_x, scale);
    }
    assert!(super::test_overflow_cache_counts().1 <= 4);
    super::test_rest_code_caches();
    assert_eq!(super::test_overflow_cache_counts(), (0, 0));
}

#[test]
fn h5_h6_heading_styles_and_margins_cascade_override_estimate_and_hash() {
    use crate::markdown::parser::parse_doc;
    use crate::markdown::render::{estimate_top_block_height, style_estimates_digest};

    let base = MarkdownStyle::neutral(false);
    assert_eq!(base.headings.len(), 6);
    assert_eq!(base.headings[3], base.headings[2]);
    assert_eq!(base.headings[4], base.headings[2]);
    assert_eq!(base.headings[5], base.headings[2]);
    assert_eq!(
        base.heading_margin,
        [[28.0, 12.0], [24.0, 10.0], [20.0, 8.0], [20.0, 8.0], [20.0, 8.0], [20.0, 8.0]],
    );

    let f3 = rune::TextStyle { size: 16.0, weight: 600.0, line_height: 22.0, ..base.body };
    let f4 = rune::TextStyle { size: 14.5, weight: 600.0, line_height: 20.0, ..base.body };
    let f5 = rune::TextStyle { size: 12.5, weight: 500.0, line_height: 18.0, ..base.body };
    let f6 = rune::TextStyle { size: 11.0, weight: 500.0, line_height: 16.0, ..base.body };
    let f1 = rune::TextStyle { size: 22.0, weight: 700.0, line_height: 28.0, ..base.body };

    // H3 cascades to H4..H6; H4 cascades to H5..H6; H5 and H6 override independently.
    let from_h3 = base.clone().heading_font(3, f3).heading_margin(3, 18.0, 6.0);
    assert_eq!(from_h3.headings[2..6], [f3, f3, f3, f3]);
    assert_eq!(from_h3.heading_margin[2..6], [[18.0, 6.0]; 4]);

    let from_h4 = from_h3.clone().heading_font(4, f4).heading_margin(4, 15.0, 5.0);
    assert_eq!(from_h4.headings[2], f3);
    assert_eq!(from_h4.headings[3..6], [f4, f4, f4]);
    assert_eq!(from_h4.heading_margin[2], [18.0, 6.0]);
    assert_eq!(from_h4.heading_margin[3..6], [[15.0, 5.0]; 3]);

    let distinct = from_h4
        .clone()
        .heading_font(5, f5)
        .heading_margin(5, 13.0, 4.0)
        .heading_font(6, f6)
        .heading_margin(6, 9.0, 2.0);
    assert_eq!(distinct.headings[3], f4);
    assert_eq!(distinct.headings[4], f5);
    assert_eq!(distinct.headings[5], f6);
    assert_eq!(distinct.heading_margin[3], [15.0, 5.0]);
    assert_eq!(distinct.heading_margin[4], [13.0, 4.0]);
    assert_eq!(distinct.heading_margin[5], [9.0, 2.0]);

    // Out-of-range heading levels clamp to 1..=6 without clobbering H4/H5.
    let clamped = distinct
        .clone()
        .heading_font(0, f1)
        .heading_font(7, f4)
        .heading_margin(0, 30.0, 12.0)
        .heading_margin(9, 7.0, 1.0);
    assert_eq!(clamped.headings[0], f1);
    assert_eq!(clamped.headings[4], f5);
    assert_eq!(clamped.headings[5], f4);
    assert_eq!(clamped.heading_margin[0], [30.0, 12.0]);
    assert_eq!(clamped.heading_margin[4], [13.0, 4.0]);
    assert_eq!(clamped.heading_margin[5], [7.0, 1.0]);

    // Style hash and estimate digests reflect H5/H6 font and margin overrides.
    let hasher = RandomState::new();
    assert_ne!(hasher.hash_one(&base), hasher.hash_one(base.clone().heading_font(5, f5)));
    assert_ne!(hasher.hash_one(&base), hasher.hash_one(base.clone().heading_font(6, f6)));
    assert_ne!(hasher.hash_one(&base), hasher.hash_one(base.clone().heading_margin(5, 13.0, 4.0)));
    assert_ne!(hasher.hash_one(&base), hasher.hash_one(base.clone().heading_margin(6, 9.0, 2.0)));

    const DOC: &str = "#### Four\n\n##### Five\n\n###### Six\n";
    let md = Markdown::new(DOC);
    let (blocks, _, _, _, _, maps) = parse_doc(DOC, true);
    let big_h5 = base.clone().heading_font(5, rune::TextStyle { size: 28.0, weight: 600.0, line_height: 36.0, ..base.body });
    let big_h6 = base.clone().heading_font(6, rune::TextStyle { size: 32.0, weight: 600.0, line_height: 44.0, ..base.body });
    assert_ne!(style_estimates_digest(&md, &base), style_estimates_digest(&md, &big_h5));
    assert_ne!(style_estimates_digest(&md, &base), style_estimates_digest(&md, &big_h6));
    assert!(
        estimate_top_block_height(&blocks[1], &maps[1], 0.0, false, &md, &big_h5)
            > estimate_top_block_height(&blocks[1], &maps[1], 0.0, false, &md, &base) + 10.0,
    );
    assert!(
        estimate_top_block_height(&blocks[2], &maps[2], 0.0, false, &md, &big_h6)
            > estimate_top_block_height(&blocks[2], &maps[2], 0.0, false, &md, &base) + 18.0,
    );

    // Headless render uses distinct H4/H5/H6 fonts and collapsed margins.
    let mut rt = Runtime::new(
        distinct,
        |st: &MarkdownStyle, _: &mut Cx<MarkdownStyle>| {
            col().w(480.0).child(Markdown::new(DOC).render(st).key("md"))
        },
        (480.0, 400.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let els = rt.elements();
    let heading_el = |needle: &str| {
        els.iter()
            .find(|e| e.text.as_deref() == Some(needle))
            .unwrap_or_else(|| panic!("missing heading {needle:?}"))
    };
    let h4 = heading_el("Four");
    let h5 = heading_el("Five");
    let h6 = heading_el("Six");
    assert_eq!(h4.text_style.as_ref().expect("h4 style").size, 14.5);
    assert_eq!(h5.text_style.as_ref().expect("h5 style").size, 12.5);
    assert_eq!(h6.text_style.as_ref().expect("h6 style").size, 11.0);
    // H4 bottom (5.0) vs H5 top (13.0) collapses to 13.0; H5 bottom (4.0) vs H6 top (9.0) to 9.0.
    assert!(((h5.rect[1] - (h4.rect[1] + h4.rect[3])) - 13.0).abs() < 0.5);
    assert!(((h6.rect[1] - (h5.rect[1] + h5.rect[3])) - 9.0).abs() < 0.5);
}

#[test]
fn table_radius_applies_across_outlined_framed_scroll_wide_hover_and_plan() {
    const TABLE: &str = concat!(
        "| Col A | Col B | Col C |\n",
        "|---|---|---|\n",
        "| Alpha | Beta | Gamma |\n",
        "| Delta | Epsilon | Zeta |\n",
    );
    const WIDE_TABLE: &str = concat!(
        "| Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
        "|---|---|---|\n",
        "| Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
    );

    let hover = Color { r: 0.25, g: 0.45, b: 0.75, a: 1.0 };
    let frame_fill = Color { r: 0.14, g: 0.16, b: 0.20, a: 1.0 };
    let body_fill = Color { r: 0.08, g: 0.09, b: 0.11, a: 1.0 };
    let ring = Color { r: 0.45, g: 0.48, b: 0.55, a: 1.0 };

    let base = MarkdownStyle::neutral(true);
    assert_eq!(base.table_radius, 6.0);
    for bad in [-3.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(base.clone().table_radius(bad).table_radius, 0.0);
    }
    let hasher = RandomState::new();
    assert_ne!(hasher.hash_one(&base), hasher.hash_one(base.clone().table_radius(0.0)));
    assert_ne!(hasher.hash_one(&base), hasher.hash_one(base.clone().table_radius(10.0)));

    for radius in [0.0f32, 10.0] {
        // 1. Outlined table + last-row hover bottom corner clip.
        let outlined = MarkdownStyle::neutral(true)
            .table_row_hover(Some(hover))
            .table_radius(radius);
        let mut rt = Runtime::new(
            outlined,
            |st: &MarkdownStyle, _: &mut Cx<MarkdownStyle>| {
                col().w(480.0).child(Markdown::new(TABLE).render(st).key("md"))
            },
            (480.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.set_srgb_blend(false);
        rt.frame(0.0);
        let els = rt.elements();
        let outer = els.iter().find(|e| e.role == "table").expect("outlined table");
        assert_eq!(outer.radius, radius, "outlined outer radius for {radius}");
        let r1 = els.iter().find(|e| e.path.ends_with("/r1")).expect("last row r1").rect;
        rt.pointer_move(r1[0] + 10.0, r1[1] + r1[3] * 0.5);
        rt.frame(3.0 / 60.0);
        let want_hover = hover.premul(1.0);
        let r1_inst = rt
            .instances
            .iter()
            .find(|i| {
                i.params[1] == rune::render::KIND_RECT
                    && i.fill.iter().zip(want_hover).all(|(a, b)| (a - b).abs() < 1e-3)
                    && (i.rect[1] - r1[1]).abs() < 1.0
            })
            .expect("hovered last row instance");
        // Outlined tables draw `border(0.5, ring)`, which snaps to 1.0 device px at 1x scale;
        // nested rounded-clip collapse (#9381) propagates the trimmed outer clip onto `r1`.
        let want_inner = (radius - 1.0).max(0.0);
        assert_eq!(
            rune::render::unpack_clip_radii(r1_inst.fade[3]),
            [0.0, 0.0, want_inner, want_inner],
            "last-row hover bottom clip for table_radius({radius})",
        );

        // 2. Framed + table_body + scroll_wide: outer frame takes table_radius, inner body keeps 4.0.
        let framed = MarkdownStyle::neutral(true)
            .table_frame(frame_fill, ring, 2.0)
            .table_body(body_fill, 4.0, &[])
            .table_radius(radius)
            .text_width(300.0);
        let mut rt_wide = Runtime::new(
            framed,
            |st: &MarkdownStyle, _: &mut Cx<MarkdownStyle>| {
                col().w(300.0).child(Markdown::new(WIDE_TABLE).scroll_wide(true).render(st).key("md"))
            },
            (320.0, 400.0),
            Env::new(true, 1.0),
        );
        rt_wide.set_srgb_blend(false);
        rt_wide.frame(0.0);
        let wide_els = rt_wide.elements();
        let decor = wide_els.iter().find(|e| e.role == "table").expect("wide framed table");
        assert_eq!(decor.radius, radius, "scroll_wide framed decor radius for {radius}");
        let body_card = wide_els.iter().find(|e| e.path.ends_with("/tb")).expect("inner table_body card");
        assert_eq!(body_card.radius, 4.0, "inner table_body card radius must stay intact");

        // 3. TablePlan header and last body row corners match table_radius.
        let plan_style = MarkdownStyle::neutral(true)
            .table_frame(frame_fill, ring, 2.0)
            .table_radius(radius);
        let plan = Markdown::new(TABLE).table_plan(0, &plan_style).expect("table plan");
        let mut rt_plan = Runtime::new(
            plan,
            |p: &crate::markdown::TablePlan, _: &mut Cx<crate::markdown::TablePlan>| {
                let rows = col()
                    .child(p.render_header())
                    .child(p.render_body_row(0))
                    .child(p.render_body_row(1));
                col().w(480.0).child(p.wrap_rows(rows))
            },
            (480.0, 400.0),
            Env::new(true, 1.0),
        );
        rt_plan.set_srgb_blend(false);
        rt_plan.frame(0.0);
        let want_frame = frame_fill.premul(1.0);
        let frame_radii: Vec<[f32; 4]> = rt_plan
            .instances
            .iter()
            .filter(|i| {
                i.params[1] == rune::render::KIND_RECT
                    && i.fill.iter().zip(want_frame).all(|(a, b)| (a - b).abs() < 1e-3)
            })
            .map(|i| i.radii)
            .collect();
        assert_eq!(
            frame_radii,
            vec![[radius, radius, 0.0, 0.0], [0.0; 4], [0.0, 0.0, radius, radius]],
            "TablePlan row frame radii for table_radius({radius})",
        );
    }
}

#[test]
fn code_scroll_bar_attaches_horizontal_bar_and_keeps_wrap_toggle_stable() {
    const LONG_LINE: &str =
        "const HORIZONTAL_SCROLL_BAR_TEST: &str = \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\";";
    let doc = format!("```\n{LONG_LINE}\n```\n");

    let base = MarkdownStyle::neutral(true);
    let bar_a = crate::ScrollBarStyle::neutral(true).always_visible();
    let bar_b = bar_a.thumb(hex("#ff4444").unwrap());
    let hasher = RandomState::new();
    assert_ne!(hasher.hash_one(&base), hasher.hash_one(base.clone().code_scroll_bar(bar_a)));
    assert_ne!(
        hasher.hash_one(base.clone().code_scroll_bar(bar_a)),
        hasher.hash_one(base.clone().code_scroll_bar(bar_b)),
    );

    // Without code_scroll_bar, the tree mounts no scroll-area wrapper or scroll bar.
    let mut rt_none = Runtime::new(
        doc.clone(),
        |src: &String, _: &mut Cx<String>| {
            let st = MarkdownStyle::neutral(true);
            col().w(260.0).child(Markdown::new(src.as_str()).scroll_wide(true).render(&st).key("md"))
        },
        (260.0, 240.0),
        Env::new(true, 1.0),
    );
    rt_none.frame(0.0);
    let none_els = rt_none.elements();
    assert!(!none_els.iter().any(|e| e.key.as_deref() == Some("scroll-scroll-area")));
    assert!(!none_els.iter().any(|e| e.key.as_deref() == Some("scroll-bar")));

    // With code_scroll_bar, unwrapped mounts a horizontal bar and toggling wrap preserves body's
    // path and active selection without remounting.
    struct State {
        src: String,
        wrap: bool,
        style: MarkdownStyle,
    }
    let mut rt = Runtime::new(
        State { src: doc, wrap: false, style: base.code_scroll_bar(bar_a) },
        |s: &State, _: &mut Cx<State>| {
            col().w(260.0).child(
                Markdown::new(s.src.as_str())
                    .selectable(true)
                    .scroll_wide(true)
                    .wrap_code(s.wrap)
                    .render(&s.style)
                    .key("md"),
            )
        },
        (260.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let els0 = rt.elements();
    assert!(els0.iter().any(|e| !e.exiting && e.key.as_deref() == Some("scroll-scroll-area")));
    let bar_el = els0
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("scroll-bar"))
        .expect("unwrapped code block with code_scroll_bar mounts horizontal scroll-bar");
    assert!(
        bar_el.rect[2] > bar_el.rect[3],
        "code scroll bar must be horizontal: {:?}",
        bar_el.rect,
    );
    let scroll0 = els0.iter().find(|e| !e.exiting && e.key.as_deref() == Some("scroll")).expect("scroll viewport");
    assert_eq!(scroll0.scroll_axes, [true, false]);

    rt.update(|_, tx| tx.select_all_text("md"));
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.selected_text().as_deref(), Some(LONG_LINE));
    let body_path0 = rt
        .elements()
        .into_iter()
        .find(|e| !e.exiting && e.text.as_deref() == Some(LONG_LINE))
        .expect("code body text")
        .path;
    assert!(body_path0.contains("/scroll-scroll-area/scroll/"), "unexpected path: {body_path0}");

    // Toggle wrap on: bar unmounts, scroll-scroll-area wrapper and body NodeId/selection stay intact.
    rt.update(|s, _| s.wrap = true);
    rt.frame(3.0 / 60.0);
    let els1 = rt.elements();
    assert!(els1.iter().any(|e| !e.exiting && e.key.as_deref() == Some("scroll-scroll-area")));
    assert!(!els1.iter().any(|e| !e.exiting && e.key.as_deref() == Some("scroll-bar")));
    let scroll1 = els1.iter().find(|e| !e.exiting && e.key.as_deref() == Some("scroll")).expect("wrapped viewport");
    assert_eq!(scroll1.scroll_axes, [false, false]);
    let body_path1 = els1
        .iter()
        .find(|e| !e.exiting && e.text.as_deref() == Some(LONG_LINE))
        .expect("wrapped code body text")
        .path
        .clone();
    assert_eq!(body_path1, body_path0, "toggling wrap must keep body path identical");
    assert_eq!(
        rt.selected_text().as_deref(),
        Some(LONG_LINE),
        "toggling wrap must not remount body or drop active selection",
    );

    // Toggle wrap back off: horizontal bar remounts while body path and selection stay intact.
    rt.update(|s, _| s.wrap = false);
    rt.frame(4.0 / 60.0);
    let els2 = rt.elements();
    assert!(els2.iter().any(|e| !e.exiting && e.key.as_deref() == Some("scroll-bar")));
    let body_path2 = els2
        .iter()
        .find(|e| !e.exiting && e.text.as_deref() == Some(LONG_LINE))
        .expect("re-unwrapped code body text")
        .path
        .clone();
    assert_eq!(body_path2, body_path0);
    assert_eq!(rt.selected_text().as_deref(), Some(LONG_LINE));
}

#[test]
fn crlf_diff_fence_highlights_clamp_to_stripped_lines_and_skip_empty_cr_rows() {
    use std::rc::Rc;

    use crate::markdown::render::test_renderer;
    use crate::markdown::{Highlight, SpanMap};

    const CRLF_DIFF: &str = "+alpha\r\n\r\n+beta";
    assert_eq!(&CRLF_DIFF[6..7], "\r");
    assert_eq!(&CRLF_DIFF[8..9], "\r");
    assert_eq!(&CRLF_DIFF[11..15], "beta");

    let mut rt = Runtime::new(
        MarkdownStyle::neutral(true),
        |style: &MarkdownStyle, _: &mut Cx<MarkdownStyle>| {
            let mut map = SpanMap::default();
            map.push(0..CRLF_DIFF.len(), 0..CRLF_DIFF.len());
            let md = Markdown::new(CRLF_DIFF).highlights([
                (0..CRLF_DIFF.len(), Highlight::new().key("whole")),
                (6..7, Highlight::new().key("cr-only")),
                (8..9, Highlight::new().key("blank-cr")),
                (11..15, Highlight::new().key("beta")),
            ]);
            let r = test_renderer(&md, style, Rc::new(Vec::new()), Rc::new(Vec::new()));
            col().w(360.0).child(r.diff(CRLF_DIFF, false, Some(&map)))
        },
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let marks: Vec<(String, String, String)> = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "mark")
        .map(|e| (e.path, e.key.unwrap_or_default(), e.label.unwrap_or_default()))
        .collect();

    assert!(
        !marks.iter().any(|(_, k, _)| k == "cr-only" || k == "blank-cr"),
        "CR-only highlights must not emit marks on stripped or blank rows: {marks:?}",
    );
    assert!(
        !marks.iter().any(|(p, _, _)| p.contains("/l1/")),
        "empty CRLF row placeholder ' ' must not receive a highlight mark: {marks:?}",
    );
    let keyed: Vec<(&str, &str)> = marks.iter().map(|(_, k, l)| (k.as_str(), l.as_str())).collect();
    assert_eq!(
        keyed,
        vec![("whole", "+alpha"), ("whole", "+beta"), ("beta", "beta")],
        "CRLF diff highlights must clamp to stripped lines and preserve raw line offsets: {marks:?}",
    );
}

#[test]
fn fenced_code_blocks_wrap_trimmed_language_in_named_group_without_labeling_code() {
    use std::rc::Rc;

    use rune::rune_json::{Value, parse_owned};

    use crate::markdown::Source;
    use crate::markdown::render::test_renderer;

    const DOC: &str = "```rust\nlet x = 1;\n```\n\n```ts,ignore\nconst y = 2;\n```\n\n```\nplain\n```\n";

    fn collect_text(v: &Value, out: &mut String) {
        if v["role"].as_str() == Some("label")
            && let Some(t) = v["name"].as_str()
        {
            out.push_str(t);
        }
        if let Some(children) = v["children"].as_array() {
            for c in children {
                collect_text(c, out);
            }
        }
    }

    fn collect_code(v: &Value, group_name: Option<&str>, out: &mut Vec<(Option<String>, Option<String>, String)>) {
        let role = v["role"].as_str();
        let name = v["name"].as_str();
        if role == Some("code") {
            let mut body = String::new();
            collect_text(v, &mut body);
            out.push((group_name.map(str::to_owned), name.map(str::to_owned), body));
            return;
        }
        let next_group = if role == Some("group") && name.is_some() { name } else { group_name };
        if let Some(children) = v["children"].as_array() {
            for c in children {
                collect_code(c, next_group, out);
            }
        }
    }

    fn has_ancestor(items: &[Value], mut idx: usize, target: usize) -> bool {
        while let Some(p) = items[idx]["a"].as_u64() {
            let p = p as usize;
            if p == target {
                return true;
            }
            idx = p;
        }
        false
    }

    for scroll_wide in [false, true] {
        for framed in [false, true] {
            let mut rt = Runtime::new(
                (MarkdownStyle::neutral(true), scroll_wide, framed),
                |(style, wide, framed): &(MarkdownStyle, bool, bool), _: &mut Cx<(MarkdownStyle, bool, bool)>| {
                    let mut md = Markdown::new(DOC).scroll_wide(*wide);
                    if *framed {
                        md = md.code_frame(|card, c| col().key(format!("code-{}", c.index)).w_full().child(card));
                    }
                    col().w(360.0).child(md.render(style).key("md"))
                },
                (400.0, 300.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);

            let els = rt.elements();
            if framed {
                let cards: Vec<_> = els.iter().filter(|e| !e.exiting && e.key.as_deref() == Some("card")).collect();
                assert_eq!(cards.len(), 3);
                assert!(cards.iter().all(|e| e.role == "code" && e.label.is_none()));
                if scroll_wide { assert!(els.iter().any(|e| !e.exiting && e.path.ends_with("md/b0/code-0/card/scroll"))); }
            } else if scroll_wide {
                assert!(els.iter().any(|e| !e.exiting && e.path.ends_with("md/b0/scroll")));
            }

            let mut a11y = Vec::new();
            collect_code(&rt.accessibility_json(), None, &mut a11y);
            assert_eq!(a11y, vec![(Some("rust".into()), None, "let x = 1;".into()), (Some("ts".into()), None, "const y = 2;".into()), (None, None, "plain".into())], "scroll_wide={scroll_wide} framed={framed}");

            let items = parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();
            let mut web = Vec::new();
            for (ci, item) in items.iter().enumerate() {
                if item["o"].as_str() != Some("code") {
                    continue;
                }
                assert!(item["t"].as_str().is_none_or(str::is_empty), "role=code must not carry aria-label: {item}");
                let (mut grp, mut cur) = (None, ci);
                while let Some(p) = items[cur]["a"].as_u64() {
                    let p = p as usize;
                    if items[p]["o"].as_str() == Some("group")
                        && let Some(t) = items[p]["t"].as_str().filter(|t| !t.is_empty())
                    {
                        grp = Some(t.to_owned());
                        break;
                    }
                    cur = p;
                }
                let mut body = String::new();
                for (ti, it) in items.iter().enumerate() {
                    if ti != ci && it["k"].as_str() == Some("text") && has_ancestor(&items, ti, ci) {
                        if let Some(t) = it["t"].as_str().filter(|t| !t.is_empty()) {
                            body.push_str(t);
                        } else if let Some(runs) = it["u"].as_array() {
                            for r in runs {
                                if let Some(t) = r["t"].as_str() {
                                    body.push_str(t);
                                }
                            }
                        }
                    }
                }
                web.push((grp, body));
            }
            assert_eq!(
                web,
                vec![(Some("rust".into()), "let x = 1;".into()), (Some("ts".into()), "const y = 2;".into()), (None, "plain".into())],
                "web mirror scroll_wide={scroll_wide} framed={framed}",
            );
        }
    }

    let mut rt = Runtime::new(
        MarkdownStyle::neutral(true),
        |style: &MarkdownStyle, _: &mut Cx<MarkdownStyle>| {
            let md = Markdown::new("");
            let r = test_renderer(&md, style, Rc::new(Vec::new()), Rc::new(Vec::new()));
            let padded = Source { lang: Some("  py  ".into()), len: 1, coloured: 1, open: false, verbatim: false };
            let blank = Source { lang: Some("   ".into()), len: 1, coloured: 1, open: false, verbatim: false };
            col()
                .w(360.0)
                .child(r.code("x", Some(&padded), None, false))
                .child(r.code("y", Some(&blank), None, false))
                .child(r.code("z", None, None, false))
        },
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut direct = Vec::new();
    collect_code(&rt.accessibility_json(), None, &mut direct);
    assert_eq!(direct, vec![(Some("py".into()), None, "x".into()), (None, None, "y".into()), (None, None, "z".into())]);

    for scroll_wide in [false, true] {
        let mut rt = Runtime::new(
            (MarkdownStyle::neutral(true), scroll_wide, true),
            |(style, wide, framed): &(MarkdownStyle, bool, bool), _: &mut Cx<(MarkdownStyle, bool, bool)>| {
                let md = Markdown::new("```rust\nlet x = 1;\n```\n").scroll_wide(*wide);
                let md = if *framed { md.code_frame(|card, c| col().key(format!("code-{}", c.index)).w_full().child(card)) } else { md.code_wrap(|_, _| false) };
                col().w(360.0).child(md.render(style).key("md"))
            },
            (400.0, 200.0), Env::new(true, 1.0),
        );
        for (step, framed) in [true, false, true].into_iter().enumerate() {
            if step > 0 { rt.update(|s, _| s.2 = framed); }
            rt.frame(step as f64 / 60.0);
            let els = rt.elements();
            assert_eq!(els.iter().any(|e| !e.exiting && e.path.ends_with("md/b0/code-0/card") && e.role == "code" && e.label.is_none()), framed);
            assert_eq!(els.iter().any(|e| !e.exiting && e.key.as_deref() == Some("card")), framed);
            assert_eq!(els.iter().any(|e| !e.exiting && e.path.ends_with("md/b0/scroll")), !framed && scroll_wide);
            assert_eq!(els.iter().filter(|e| !e.exiting && e.role == "group" && e.label.as_deref() == Some("rust")).count(), 1);
            assert_eq!(els.iter().filter(|e| !e.exiting && e.role == "code" && e.label.is_none()).count(), 1);
            assert!(rt.duplicate_keys().is_empty());
        }
    }
}
