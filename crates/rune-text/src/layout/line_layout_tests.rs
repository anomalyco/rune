//! Unit tests for per-source-line [`LineLayout`] horizontal offsets (hanging indents / outdents)
//! and per-line `nowrap` control across `Single` and `ParagraphLayout` flows.

use parley::{Alignment, PositionedLayoutItem, layout::Affinity};
use rune_core::tok::{Family, TextStyle};

use crate::{Flow, HangingIndent, LineLayout, TextDir, TextInput, TextLayout, TextSystem};

fn mono() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0).family(Family::Mono)
}

fn spec<'a>(
    content: &'a str,
    line_layouts: &'a [LineLayout],
    dir: TextDir,
    by_paragraph: bool,
) -> TextInput<'a> {
    TextInput {
        line_layouts,
        dir,
        by_paragraph,
        ..TextInput::plain(content, &[], mono())
    }
}

fn line_x0(line: &parley::Line<'_, crate::Ink>) -> f32 {
    let m = line.metrics();
    m.inline_min_coord + m.offset
}

fn line_x1(line: &parley::Line<'_, crate::Ink>) -> f32 {
    let m = line.metrics();
    m.inline_min_coord + m.offset + m.advance - m.hanging_advance
}

fn assert_hit_caret_glyph_selection_parity(laid: &TextLayout, scale: f32) {
    let flow = laid.view();
    let caret_w = 1.5 * scale;
    for piece in flow.pieces() {
        if piece.is_blank() {
            continue;
        }
        for li in piece.line_range() {
            let line = piece.layout.get(li).expect("valid line index");
            let m = line.metrics();
            let mid_y = piece.y + (m.block_min_coord + m.block_max_coord) * 0.5;
            // Verify painted GlyphRun::offset matches line_x0 on the first run.
            if let Some(first_gr) = line.items().find_map(|it| match it {
                PositionedLayoutItem::GlyphRun(gr) => Some(gr),
                _ => None,
            }) {
                assert!(
                    (first_gr.offset() - line_x0(&line)).abs() < 0.05,
                    "painted GlyphRun offset {} must match line_x0 {} on piece {} line {}",
                    first_gr.offset(),
                    line_x0(&line),
                    piece.index,
                    li,
                );
            }
            for run in line.runs() {
                let mut cx = m.inline_min_coord
                    + run
                        .visual_clusters()
                        .next()
                        .and_then(|c| c.visual_offset())
                        .unwrap_or(m.offset);
                for cl in run.visual_clusters() {
                    let adv = cl.advance();
                    if cl.is_hard_line_break() || adv <= 0.0 {
                        cx += adv;
                        continue;
                    }
                    let r = cl.text_range();
                    let cs = piece.content(r.start);
                    let ce = piece.content(r.end);
                    let rtl = cl.is_rtl();
                    // Caret X at leading edge matches cluster visual edge.
                    let bb = flow.caret(cs, Affinity::Downstream, caret_w);
                    let expected_caret_x = if rtl { cx + adv } else { cx };
                    assert!(
                        (bb.x0 as f32 - expected_caret_x).abs() < 0.15,
                        "caret x0 {} != expected {} at byte {cs} (piece {} line {li}, rtl={rtl})",
                        bb.x0,
                        expected_caret_x,
                        piece.index,
                    );
                    // Selection range box covers [cx, cx + adv].
                    let boxes = flow.range_boxes(cs, ce, false);
                    assert_eq!(boxes.len(), 1, "single cluster {cs}..{ce} should yield 1 box");
                    let (sb, _) = boxes[0];
                    assert!(
                        (sb.x0 as f32 - cx).abs() < 0.15 && (sb.x1 as f32 - (cx + adv)).abs() < 0.15,
                        "selection box [{}, {}] != cluster [{}, {}] at {cs}..{ce}",
                        sb.x0,
                        sb.x1,
                        cx,
                        cx + adv,
                    );
                    // Pointer hit-test round-trip on leading/trailing quarters of the cluster.
                    let lead_x = if rtl { cx + adv * 0.75 } else { cx + adv * 0.25 };
                    let trail_x = if rtl { cx + adv * 0.25 } else { cx + adv * 0.75 };
                    let h_lead = flow.hit(lead_x, mid_y);
                    assert_eq!(
                        h_lead.index, cs,
                        "hit leading quarter x={lead_x} y={mid_y} expected byte {cs}, got {}",
                        h_lead.index,
                    );
                    let h_trail = flow.hit(trail_x, mid_y);
                    assert_eq!(
                        h_trail.index, ce,
                        "hit trailing quarter x={trail_x} y={mid_y} expected byte {ce}, got {}",
                        h_trail.index,
                    );
                    cx += adv;
                }
            }
        }
    }
}

#[test]
fn zero_default_trailing_default_and_non_finite_match_plain_parity() {
    let mut ts = TextSystem::default();
    let sample = "alpha beta gamma delta epsilon zeta\nsecond line of prose wrapping here";
    let scale = 2.0;
    let max_w = Some(220.0 * scale);
    let variants: &[&[LineLayout]] = &[
        &[],
        &[LineLayout::default()],
        &[LineLayout::default(), LineLayout::default(), LineLayout::default()],
        &[LineLayout { first_line_x: -0.0, wrap_x: f32::NAN, nowrap: false }],
        &[LineLayout { first_line_x: f32::INFINITY, wrap_x: f32::NEG_INFINITY, nowrap: false }],
    ];
    for by_para in [false, true] {
        let base_key = crate::mix_line_layouts(0x1234_5678_9abc_def0, &[]);
        let base = ts.layout_text(&spec(sample, &[], TextDir::Fixed(Flow::Ltr), by_para), true, scale, max_w, Alignment::Start, None);
        for &v in variants {
            assert_eq!(
                crate::mix_line_layouts(0x1234_5678_9abc_def0, v),
                base_key,
                "default/non-finite variant {v:?} must not perturb cache key",
            );
            let got = ts.layout_text(&spec(sample, v, TextDir::Fixed(Flow::Ltr), by_para), true, scale, max_w, Alignment::Start, None);
            assert_eq!(got.address(), base.address(), "by_para={by_para}: variant {v:?} must reuse exact cached layout");
        }
    }
}

#[test]
fn per_line_hanging_indent_outdent_and_consistent_right_edge() {
    let mut ts = TextSystem::default();
    let sample = concat!(
        "prefix: first source line has a negative outdent into the left gutter and wraps onto continuation lines.\n",
        "label: second source line starts flush at zero and wraps with a positive hanging indent on continuations.\n",
        "third source line exceeds layouts.len() so it uses LineLayout::default() everywhere when wrapping here.",
    );
    let layouts = [
        LineLayout { first_line_x: -48.0, wrap_x: 0.0, nowrap: false },
        LineLayout { first_line_x: 0.0, wrap_x: 36.0, nowrap: false },
    ];
    let scale = 1.5;
    let max_w = 240.0 * scale;

    for by_para in [false, true] {
        let laid = ts.layout_text(&spec(sample, &layouts, TextDir::Fixed(Flow::Ltr), by_para), true, scale, Some(max_w), Alignment::Start, None);
        let flow = laid.view();
        let all_lines: Vec<(f32, f32, f32)> = flow
            .pieces()
            .flat_map(|p| {
                p.line_range().filter_map(move |li| {
                    let ln = p.layout.get(li)?;
                    Some((line_x0(&ln), line_x1(&ln), ln.metrics().inline_max_coord))
                })
            })
            .collect();
        assert!(all_lines.len() >= 6, "by_para={by_para}: expected all 3 lines to wrap, got {}", all_lines.len());

        // Line 0 (outdented first line) starts at -48 * scale = -72 px; right box edge stays at max_w.
        assert!((all_lines[0].0 - (-72.0)).abs() < 0.05, "by_para={by_para}: outdent x0={}", all_lines[0].0);
        assert!((all_lines[0].2 - max_w).abs() < 0.5, "by_para={by_para}: outdent right edge {} != {max_w}", all_lines[0].2);
        // Line 0 continuation aligns at 0.
        assert!(all_lines[1].0.abs() < 0.05, "by_para={by_para}: line 0 cont x0={}", all_lines[1].0);

        // Verify every visual line's inline_max_coord stays aligned at max_w.
        for (idx, &(_, x1, imax)) in all_lines.iter().enumerate() {
            assert!((imax - max_w).abs() < 0.5, "by_para={by_para}: line {idx} inline_max_coord {imax} != {max_w}");
            assert!(x1 <= max_w + 1.0, "by_para={by_para}: line {idx} content x1 {x1} exceeds {max_w}");
        }

        // Paragraph 1 checks on ParagraphLayout directly.
        if let TextLayout::Paragraphs(pl) = &laid {
            let p1 = &pl.paragraphs[1].layout;
            assert!(p1.len() >= 2, "paragraph 1 must wrap");
            assert!(line_x0(&p1.get(0).unwrap()).abs() < 0.05, "p1 line 0 must start at 0");
            assert!((line_x0(&p1.get(1).unwrap()) - 54.0).abs() < 0.05, "p1 continuation must start at 36*1.5=54");
            let p2 = &pl.paragraphs[2].layout;
            assert!(p2.len() >= 2, "paragraph 2 must wrap");
            for ln in p2.lines() {
                assert!(line_x0(&ln).abs() < 0.05, "default line beyond layouts.len() must start at 0");
            }
        }

        // Full hit-test / caret / selection / painted GlyphRun round-trip parity.
        assert_hit_caret_glyph_selection_parity(&laid, scale);
    }
}

#[test]
fn negative_outdent_widens_first_line_available_advance() {
    let mut ts = TextSystem::default();
    let sample = "123456 word1 word2 word3 word4 word5";
    let scale = 1.0;
    let max_w = 180.0;
    let plain = ts.layout_text(&spec(sample, &[], TextDir::Fixed(Flow::Ltr), false), false, scale, Some(max_w), Alignment::Start, None);
    let outdent = ts.layout_text(
        &spec(sample, &[LineLayout { first_line_x: -60.0, wrap_x: 0.0, nowrap: false }], TextDir::Fixed(Flow::Ltr), false),
        false,
        scale,
        Some(max_w),
        Alignment::Start,
        None,
    );
    let plain_end = plain.single().unwrap().get(0).unwrap().text_range().end;
    let out_end = outdent.single().unwrap().get(0).unwrap().text_range().end;
    assert!(
        out_end > plain_end,
        "negative first_line_x must fit more text on line 0 (plain_end={plain_end}, out_end={out_end})",
    );
}

#[test]
fn per_line_nowrap_mixed_with_wrapped_lines_and_all_alignments() {
    let mut ts = TextSystem::default();
    let wide = "COL_A     COL_B     COL_C     COL_D     COL_E     COL_F     COL_G     COL_H";
    let sample = format!(
        "Paragraph zero wraps normally inside the narrow prose column width here.\n{wide}\nParagraph two also wraps normally inside the narrow prose column width here."
    );
    let layouts = [
        LineLayout::default(),
        LineLayout { first_line_x: 16.0, wrap_x: 0.0, nowrap: true },
        LineLayout { first_line_x: 0.0, wrap_x: 20.0, nowrap: false },
    ];
    let scale = 1.0;
    let max_w = 200.0;

    for by_para in [false, true] {
        for align in [Alignment::Start, Alignment::Center, Alignment::End] {
            let laid = ts.layout_text(&spec(&sample, &layouts, TextDir::Fixed(Flow::Ltr), by_para), true, scale, Some(max_w), align, None);
            let flow = laid.view();
            assert!(
                flow.full_width() > max_w + 150.0,
                "by_para={by_para} align={align:?}: wide nowrap line must expand full_width (got {})",
                flow.full_width(),
            );
            for p in flow.pieces() {
                for li in p.line_range() {
                    let ln = p.layout.get(li).unwrap();
                    let m = ln.metrics();
                    assert!(
                        m.offset.is_finite() && m.inline_min_coord.is_finite() && m.inline_max_coord.is_finite() && m.inline_max_coord < 1e6,
                        "by_para={by_para} align={align:?}: non-finite or huge metrics {m:?}",
                    );
                }
            }
            if let TextLayout::Paragraphs(pl) = &laid {
                assert!(pl.paragraphs[0].layout.len() >= 2, "p0 wraps");
                assert_eq!(pl.paragraphs[1].layout.len(), 1, "p1 nowrap stays 1 visual line");
                assert!((line_x0(&pl.paragraphs[1].layout.get(0).unwrap()) - 16.0).abs() < 0.05);
                assert!(pl.paragraphs[2].layout.len() >= 2, "p2 wraps");
                if align == Alignment::Start {
                    assert!((line_x0(&pl.paragraphs[2].layout.get(1).unwrap()) - 20.0).abs() < 0.05);
                }
            }
            assert_hit_caret_glyph_selection_parity(&laid, scale);
        }
    }
}

#[test]
fn cache_key_isolation_and_rebreak_without_reshaping() {
    let mut ts = TextSystem::default();
    let sample = "line zero wraps smoothly across multiple lines in the box.\nline one also wraps smoothly across multiple lines here.\nline two untouched text.";
    let scale = 1.0;
    let max_w = Some(190.0);

    // Single layout rebreaks without reshaping.
    let shaped0 = ts.shaped;
    let l0 = ts.layout_text(&spec(sample, &[], TextDir::Fixed(Flow::Ltr), false), false, scale, max_w, Alignment::Start, None);
    let l1 = ts.layout_text(
        &spec(sample, &[LineLayout { first_line_x: 0.0, wrap_x: 28.0, nowrap: false }], TextDir::Fixed(Flow::Ltr), false),
        false,
        scale,
        max_w,
        Alignment::Start,
        None,
    );
    let l2 = ts.layout_text(
        &spec(sample, &[LineLayout { first_line_x: -20.0, wrap_x: 28.0, nowrap: false }], TextDir::Fixed(Flow::Ltr), false),
        false,
        scale,
        max_w,
        Alignment::Start,
        None,
    );
    let l3 = ts.layout_text(
        &spec(sample, &[LineLayout { first_line_x: -20.0, wrap_x: 28.0, nowrap: true }], TextDir::Fixed(Flow::Ltr), false),
        false,
        scale,
        max_w,
        Alignment::Start,
        None,
    );
    assert_eq!(ts.shaped - shaped0, 1, "changing LineLayout on Single must rebreak without reshaping");
    assert_ne!(l0.address(), l1.address());
    assert_ne!(l1.address(), l2.address());
    assert_ne!(l2.address(), l3.address());

    // ParagraphLayout rebreaks only the changed paragraph without reshaping any paragraph.
    let p_base = ts.layout_text(&spec(sample, &[], TextDir::Fixed(Flow::Ltr), true), true, scale, max_w, Alignment::Start, None);
    let shaped_after_base = ts.shaped;
    let p_mod = ts.layout_text(
        &spec(
            sample,
            &[LineLayout::default(), LineLayout { first_line_x: 12.0, wrap_x: 32.0, nowrap: false }],
            TextDir::Fixed(Flow::Ltr),
            true,
        ),
        true,
        scale,
        max_w,
        Alignment::Start,
        Some(&p_base),
    );
    assert_eq!(ts.shaped, shaped_after_base, "changing LineLayout on ParagraphLayout must rebreak without reshaping");
    assert_ne!(p_base.address(), p_mod.address());
    let (TextLayout::Paragraphs(pb), TextLayout::Paragraphs(pm)) = (&p_base, &p_mod) else {
        panic!("expected ParagraphLayout");
    };
    assert!(std::rc::Rc::ptr_eq(&pb.paragraphs[0].layout, &pm.paragraphs[0].layout), "untouched p0 kept verbatim");
    assert!(!std::rc::Rc::ptr_eq(&pb.paragraphs[1].layout, &pm.paragraphs[1].layout), "modified p1 rebroken");
    assert!(std::rc::Rc::ptr_eq(&pb.paragraphs[2].layout, &pm.paragraphs[2].layout), "untouched p2 kept verbatim");
}

#[test]
fn rtl_mirrors_offsets_and_keeps_nowrap_finite() {
    let mut ts = TextSystem::default();
    let arabic_wrap = "مرحبا بالعالم هذه رسالة عربية طويلة تلتف إلى السطر الثاني مع مسافة بادئة";
    let arabic_wide = "هذا سطر عربي طويل جدا لا يلتف أبدا ويبقى على سطر مرئي واحد حتى لو تجاوز العرض المتاح";
    let sample = format!("{arabic_wrap}\n{arabic_wide}");
    let layouts = [
        LineLayout { first_line_x: -36.0, wrap_x: 40.0, nowrap: false },
        LineLayout { first_line_x: 0.0, wrap_x: 0.0, nowrap: true },
    ];
    let scale = 1.0;
    let max_w = 220.0;

    let laid = ts.layout_text(&spec(&sample, &layouts, TextDir::Fixed(Flow::Rtl), true), true, scale, Some(max_w), Alignment::Start, None);
    let TextLayout::Paragraphs(pl) = &laid else { panic!("expected ParagraphLayout") };
    let p0 = &pl.paragraphs[0].layout;
    assert!(p0.len() >= 2, "RTL paragraph 0 must wrap");
    let rtl_right = |ln: parley::Line<'_, crate::Ink>| {
        let m = ln.metrics();
        m.inline_min_coord + m.offset + m.advance
    };
    let r0 = rtl_right(p0.get(0).unwrap());
    let r1 = rtl_right(p0.get(1).unwrap());
    // Line 0 outdented +36px past right edge (220 + 36 = 256); line 1 indented -40px inward (220 - 40 = 180).
    assert!((r0 - (max_w + 36.0)).abs() < 2.0, "RTL line 0 right edge {r0} != {}", max_w + 36.0);
    assert!((r1 - (max_w - 40.0)).abs() < 2.0, "RTL line 1 right edge {r1} != {}", max_w - 40.0);

    let p1 = &pl.paragraphs[1].layout;
    assert_eq!(p1.len(), 1, "RTL nowrap line stays on 1 visual line");
    let p1_line0 = p1.get(0).unwrap();
    let m1 = p1_line0.metrics();
    assert!(m1.offset.is_finite() && m1.inline_max_coord.is_finite() && m1.inline_max_coord < 1e6);
    assert_hit_caret_glyph_selection_parity(&laid, scale);
}

#[test]
fn empty_and_blank_paragraphs_and_oversized_indents() {
    let mut ts = TextSystem::default();
    let scale = 2.0;
    let max_w = 180.0 * scale;

    // Empty single-line input with non-zero first_line_x stays on ParagraphLayout for blank_start caret.
    let empty_ll = [LineLayout { first_line_x: 24.0, wrap_x: 0.0, nowrap: false }];
    let empty = ts.layout_text(&spec("", &empty_ll, TextDir::Fixed(Flow::Ltr), true), true, scale, Some(max_w), Alignment::Start, None);
    let bb = empty.view().caret(0, Affinity::Downstream, 1.5 * scale);
    assert!((bb.x0 as f32 - 48.0).abs() < 0.05, "empty line caret x0={} != 48.0", bb.x0);

    // Interior blank paragraph with negative outdent.
    let multi = "top\n\nbottom";
    let multi_ll = [
        LineLayout::default(),
        LineLayout { first_line_x: -18.0, wrap_x: 0.0, nowrap: false },
        LineLayout { first_line_x: 12.0, wrap_x: 0.0, nowrap: false },
    ];
    let laid = ts.layout_text(&spec(multi, &multi_ll, TextDir::Fixed(Flow::Ltr), true), true, scale, Some(max_w), Alignment::Start, None);
    let blank_caret = laid.view().caret(4, Affinity::Downstream, 1.5 * scale);
    assert!((blank_caret.x0 as f32 - (-36.0)).abs() < 0.05, "blank line 1 caret x0={} != -36.0", blank_caret.x0);
    // Oversized indent never panics or yields non-finite metrics (even combined with HangingIndent::Chars).
    let huge = TextInput {
        line_layouts: &[LineLayout { first_line_x: 9999.0, wrap_x: 9999.0, nowrap: false }],
        hanging_indent: HangingIndent::chars(4),
        dir: TextDir::Fixed(Flow::Ltr),
        ..TextInput::plain("word1 word2 word3", &[], mono())
    };
    let hl = ts.layout_text(&huge, true, scale, Some(max_w), Alignment::Start, None);
    for p in hl.view().pieces() {
        for ln in p.layout.lines() {
            let m = ln.metrics();
            assert!(m.offset.is_finite() && m.advance.is_finite() && m.inline_min_coord.is_finite());
        }
    }
}