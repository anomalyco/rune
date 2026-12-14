//! Tests for pass-local sharing of identical plain LTR blank separator layouts.

use std::time::Duration;

use parley::layout::Affinity;

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn note_input<'a>(content: &'a str, style: TextStyle, by_line: bool) -> TextInput<'a> {
    TextInput {
        by_paragraph: true,
        by_line,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        ..TextInput::plain(content, &[], style)
    }
}

fn expect_paragraphs(tl: TextLayout) -> Rc<ParagraphLayout> {
    let TextLayout::Paragraphs(pl) = tl else {
        panic!("expected ParagraphLayout");
    };
    pl
}

fn assert_geometry_equal(actual: &ParagraphLayout, expected: &ParagraphLayout) {
    assert_eq!(actual.paragraphs.len(), expected.paragraphs.len());
    assert_eq!(actual.height.to_bits(), expected.height.to_bits());
    assert_eq!(actual.width.to_bits(), expected.width.to_bits());
    assert_eq!(actual.full_width.to_bits(), expected.full_width.to_bits());
    for (i, (a, b)) in actual.paragraphs.iter().zip(expected.paragraphs.iter()).enumerate() {
        assert_eq!((a.start, a.end), (b.start, b.end), "para {i} byte range");
        assert_eq!(a.y.to_bits(), b.y.to_bits(), "para {i} y");
        assert_eq!(a.y_frac.to_bits(), b.y_frac.to_bits(), "para {i} y_frac");
        assert_eq!(a.height.to_bits(), b.height.to_bits(), "para {i} height");
        assert_eq!(a.widths[0].to_bits(), b.widths[0].to_bits(), "para {i} width");
        assert_eq!(a.widths[1].to_bits(), b.widths[1].to_bits(), "para {i} full_width");
        assert_eq!(a.line_offset, b.line_offset, "para {i} line_offset");
        assert_eq!(a.flow(), b.flow(), "para {i} flow");
    }
}

#[test]
fn blank_separators_share_rc_per_width_and_isolate_retained_snapshots() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0);
    let mut doc = String::new();
    for i in 0..16 {
        if i > 0 {
            doc.push_str("\n\n");
        }
        doc.push_str(&format!("Paragraph {i:02} separated by blank lines"));
    }
    doc.push('\n');

    let pl_wide = expect_paragraphs(ts.layout_text(
        &note_input(&doc, style, true),
        false,
        1.0,
        Some(360.0),
        Alignment::Start,
        None,
    ));
    let wide_blanks: Vec<&Paragraph> = pl_wide.paragraphs.iter().filter(|p| p.start == p.end).collect();
    assert_eq!(wide_blanks.len(), 16);
    let wide_rc = Rc::clone(&wide_blanks[0].layout);
    for p in &wide_blanks {
        assert!(p.is_shaped(), "by_line non-mono blanks must be shaped");
        assert!(Rc::ptr_eq(&wide_rc, &p.layout), "all plain LTR blanks at one width must share one Rc");
    }
    for p in pl_wide.paragraphs.iter().filter(|p| p.start < p.end) {
        assert!(!Rc::ptr_eq(&wide_rc, &p.layout), "non-blank paragraphs must not alias blank Rc");
    }

    // Rebreak into a narrower width while retaining `pl_wide` as a snapshot.
    let pl_narrow = expect_paragraphs(ts.layout_text(
        &note_input(&doc, style, true),
        false,
        1.0,
        Some(200.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&pl_wide))),
    ));
    let narrow_blanks: Vec<&Paragraph> = pl_narrow.paragraphs.iter().filter(|p| p.start == p.end).collect();
    assert_eq!(narrow_blanks.len(), 16);
    let narrow_rc = Rc::clone(&narrow_blanks[0].layout);
    for p in &narrow_blanks {
        assert!(Rc::ptr_eq(&narrow_rc, &p.layout), "rebroken blanks must share one Rc at the new width");
    }
    assert!(
        !Rc::ptr_eq(&wide_rc, &narrow_rc),
        "rebroken width must not alias or mutate retained snapshot's blank Rc",
    );
    assert_eq!(pl_wide.max_width, Some(360.0));
    assert!(pl_wide.paragraphs.iter().filter(|p| p.start == p.end).all(|p| Rc::ptr_eq(&wide_rc, &p.layout)));

    // Incremental splice (`try_splice_paragraphs`) seeds from adjacent blank and shares on insert.
    let base = "alpha\n\nbeta\n\ngamma\n";
    let pl_base = expect_paragraphs(ts.layout_text(
        &note_input(base, style, false),
        true,
        1.0,
        Some(300.0),
        Alignment::Start,
        None,
    ));
    assert!(!pl_base.waiting());
    let base_blank = Rc::clone(&pl_base.paragraphs[1].layout);
    let edited = "alpha\n\nbeta\n\n\ngamma\n";
    let pl_spliced = expect_paragraphs(ts.layout_text(
        &note_input(edited, style, false),
        true,
        1.0,
        Some(300.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&pl_base))),
    ));
    let spliced_blanks: Vec<&Paragraph> = pl_spliced.paragraphs.iter().filter(|p| p.start == p.end).collect();
    assert_eq!(spliced_blanks.len(), 4);
    for p in spliced_blanks {
        assert!(Rc::ptr_eq(&base_blank, &p.layout), "spliced blank should reuse adjacent shared blank Rc");
    }
}

#[test]
fn blank_alignment_parity_against_independent_single_blank_layouts() {
    let style = TextStyle::new(14.0, 400.0);
    let doc = "alpha\n\nbeta\n\n\ngamma\n";
    for align in [Alignment::Start, Alignment::Center, Alignment::End] {
        for max_width in [Some(320.0), None] {
            for scale in [1.0f32, 2.0] {
                let mut ts = local_text_system();
                let mut ref_ts = local_text_system();
                let pl = expect_paragraphs(ts.layout_text(
                    &note_input(doc, style, true),
                    false,
                    scale,
                    max_width,
                    align,
                    None,
                ));
                let ref_pl = expect_paragraphs(ref_ts.layout_text(
                    &note_input("", style, true),
                    false,
                    scale,
                    max_width,
                    align,
                    None,
                ));
                let ref_blank = &ref_pl.paragraphs[0];
                let caret_w = 1.5 * scale;
                let ref_flow = TextFlow::Paragraphs(&ref_pl);
                let ref_caret = ref_flow.caret(0, Affinity::Downstream, caret_w);
                let ref_piece = ref_flow.piece_at(0);
                let ref_blank_start = ref_flow.blank_start(&ref_piece, caret_w);

                let flow = TextFlow::Paragraphs(&pl);
                let blanks: Vec<&Paragraph> = pl.paragraphs.iter().filter(|p| p.start == p.end).collect();
                assert_eq!(blanks.len(), 4);
                let first_rc = &blanks[0].layout;
                for p in blanks {
                    assert!(Rc::ptr_eq(first_rc, &p.layout));
                    assert_eq!(p.height.to_bits(), ref_blank.height.to_bits());
                    assert_eq!(p.widths[0].to_bits(), ref_blank.widths[0].to_bits());
                    assert_eq!(p.widths[1].to_bits(), ref_blank.widths[1].to_bits());
                    assert_eq!(p.layout.len(), ref_blank.layout.len());
                    let c = flow.caret(p.start_byte(), Affinity::Downstream, caret_w);
                    assert_eq!(c.x0.to_bits(), ref_caret.x0.to_bits());
                    assert_eq!(c.x1.to_bits(), ref_caret.x1.to_bits());
                    assert_eq!((c.y1 - c.y0).to_bits(), (ref_caret.y1 - ref_caret.y0).to_bits());
                    let piece = flow.piece_at(p.start_byte());
                    assert_eq!(flow.blank_start(&piece, caret_w).to_bits(), ref_blank_start.to_bits());
                }
            }
        }
    }
}

#[test]
fn blank_exclusions_preserve_rtl_indented_block_span_and_line_layout_parity() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0f32;
    let max_w = 320.0f32;
    let caret_w = 1.5 * scale;

    // 1. RTL blank excluded from LTR shared blank and matches independent RTL blank caret.
    let rtl_doc = "hello\n\nשלום\n\nworld\n\n";
    let pl_rtl = expect_paragraphs(ts.layout_text(&note_input(rtl_doc, style, true), false, scale, Some(max_w), Alignment::Start, None));
    assert_eq!(pl_rtl.paragraphs[1].flow(), Flow::Ltr);
    assert_eq!(pl_rtl.paragraphs[3].flow(), Flow::Rtl);
    assert_eq!(pl_rtl.paragraphs[5].flow(), Flow::Ltr);
    assert!(Rc::ptr_eq(&pl_rtl.paragraphs[1].layout, &pl_rtl.paragraphs[5].layout));
    assert!(Rc::ptr_eq(&pl_rtl.paragraphs[1].layout, &pl_rtl.paragraphs[6].layout));
    assert!(!Rc::ptr_eq(&pl_rtl.paragraphs[1].layout, &pl_rtl.paragraphs[3].layout));
    let mut ref_ts = local_text_system();
    let ref_rtl = expect_paragraphs(ref_ts.layout_text(
        &TextInput { dir: TextDir::Fixed(Flow::Rtl), ..note_input("", style, true) },
        false,
        scale,
        Some(max_w),
        Alignment::Start,
        None,
    ));
    let rtl_caret = TextFlow::Paragraphs(&pl_rtl).caret(pl_rtl.paragraphs[3].start_byte(), Affinity::Downstream, caret_w);
    let ref_rtl_caret = TextFlow::Paragraphs(&ref_rtl).caret(0, Affinity::Downstream, caret_w);
    assert_eq!(rtl_caret.x0.to_bits(), ref_rtl_caret.x0.to_bits());

    // 2. First-paragraph text_indent excluded from subsequent plain blanks.
    let pl_ind = expect_paragraphs(ts.layout_text(
        &TextInput { text_indent: 24.0, ..note_input("\n\nhello\n\n", style, true) },
        false,
        scale,
        Some(max_w),
        Alignment::Start,
        None,
    ));
    assert!(!Rc::ptr_eq(&pl_ind.paragraphs[0].layout, &pl_ind.paragraphs[1].layout));
    assert!(Rc::ptr_eq(&pl_ind.paragraphs[1].layout, &pl_ind.paragraphs[3].layout));
    assert!(Rc::ptr_eq(&pl_ind.paragraphs[1].layout, &pl_ind.paragraphs[4].layout));

    // 3. Non-paragraph block excluded and keeps its block indent caret.
    let blocks = [Block::Paragraph, Block::Bullet(0), Block::Paragraph, Block::Paragraph, Block::Paragraph, Block::Paragraph, Block::Paragraph];
    let pl_blk = expect_paragraphs(ts.layout_text(
        &TextInput { blocks: &blocks, ..note_input("a\n\nb\n\nc\n\n", style, true) },
        false,
        scale,
        Some(max_w),
        Alignment::Start,
        None,
    ));
    assert!(!Rc::ptr_eq(&pl_blk.paragraphs[1].layout, &pl_blk.paragraphs[3].layout));
    assert!(Rc::ptr_eq(&pl_blk.paragraphs[3].layout, &pl_blk.paragraphs[5].layout));
    let bullet_x = TextFlow::Paragraphs(&pl_blk).caret(2, Affinity::Downstream, caret_w).x0 as f32;
    assert_eq!(bullet_x, (Block::Bullet(0).indent_pt(style.size) * scale).round());

    // 4. Crossing layout Span and SpanStyle exclude the crossed blank while uncrossed blanks share.
    let spans = [Span::new(0, 4).size(26.0)];
    let pl_span = expect_paragraphs(ts.layout_text(
        &TextInput { spans: &spans, ..note_input("a\n\nb\n\n", style, true) },
        false,
        scale,
        Some(max_w),
        Alignment::Start,
        None,
    ));
    assert!(!Rc::ptr_eq(&pl_span.paragraphs[1].layout, &pl_span.paragraphs[3].layout));
    assert!(Rc::ptr_eq(&pl_span.paragraphs[3].layout, &pl_span.paragraphs[4].layout));

    let span_styles = [SpanStyle::new(0, 4).letter_spacing(2.0)];
    let pl_ss = expect_paragraphs(ts.layout_text(
        &TextInput { span_styles: &span_styles, ..note_input("a\n\nb\n\n", style, true) },
        false,
        scale,
        Some(max_w),
        Alignment::Start,
        None,
    ));
    assert!(!Rc::ptr_eq(&pl_ss.paragraphs[1].layout, &pl_ss.paragraphs[3].layout));
    assert!(Rc::ptr_eq(&pl_ss.paragraphs[3].layout, &pl_ss.paragraphs[4].layout));

    // 5. LineLayout override and LineWidgetRun exclude only the targeted blank.
    let lls = [LineLayout::default(), LineLayout { first_line_x: 18.0, wrap_x: 0.0, nowrap: false }];
    let pl_ll = expect_paragraphs(ts.layout_text(
        &TextInput { line_layouts: &lls, ..note_input("a\n\nb\n\n", style, true) },
        false,
        scale,
        Some(max_w),
        Alignment::Start,
        None,
    ));
    assert!(!Rc::ptr_eq(&pl_ll.paragraphs[1].layout, &pl_ll.paragraphs[3].layout));
    assert!(Rc::ptr_eq(&pl_ll.paragraphs[3].layout, &pl_ll.paragraphs[4].layout));
    assert_eq!(TextFlow::Paragraphs(&pl_ll).caret(2, Affinity::Downstream, caret_w).x0 as f32, (18.0 * scale).round());

    let widgets = [LineWidgetRun { at: 2, height: 16.0, child: 0, auto: false }];
    let pl_w = expect_paragraphs(ts.layout_text(
        &TextInput { line_widgets: &widgets, ..note_input("a\n\nb\n\n", style, true) },
        false,
        scale,
        Some(max_w),
        Alignment::Start,
        None,
    ));
    assert!(!Rc::ptr_eq(&pl_w.paragraphs[1].layout, &pl_w.paragraphs[3].layout));
    assert!(Rc::ptr_eq(&pl_w.paragraphs[3].layout, &pl_w.paragraphs[4].layout));
    assert_eq!(pl_w.line_widgets.len(), 1);
    assert_eq!(pl_w.line_widgets[0].height, 16.0 * scale);
}

#[test]
fn resize_with_controlled_fill_budget_matches_fresh_layout_geometry() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0);
    let mut doc = String::new();
    for i in 0..40 {
        if i > 0 {
            doc.push_str("\n\n");
        }
        if i % 2 == 0 {
            doc.push_str(&format!("Short note {i:02}"));
        } else {
            doc.push_str(&format!("Paragraph {i:02}: wrapped editable note line for lazy resize parity."));
        }
    }
    doc.push('\n');

    let mut pl = expect_paragraphs(ts.layout_text(
        &note_input(&doc, style, false),
        true,
        1.0,
        Some(640.0),
        Alignment::Start,
        None,
    ));
    assert!(pl.waiting(), "large editable note must start with waiting lazy runs");
    for _ in 0..4 {
        if let Some((next, _)) = ts.fill_paragraphs(&pl, Duration::ZERO, (0.0, f32::INFINITY), f32::INFINITY) {
            pl = next;
        }
    }
    assert!(pl.waiting(), "controlled single-step fills must leave remaining paragraphs waiting");
    let partial_blank_rc = pl
        .paragraphs
        .iter()
        .find(|p| p.is_shaped() && p.start == p.end)
        .map(|p| Rc::clone(&p.layout))
        .expect("at least one eager shaped blank");

    // Resize partially-filled layout to a narrow width, then drain under controlled budgets.
    let mut resized = expect_paragraphs(ts.layout_text(
        &note_input(&doc, style, false),
        true,
        1.0,
        Some(180.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&pl))),
    ));
    let resized_blanks: Vec<&Paragraph> = resized
        .paragraphs
        .iter()
        .filter(|p| p.is_shaped() && p.start == p.end)
        .collect();
    assert!(!resized_blanks.is_empty());
    let resized_blank_rc = Rc::clone(&resized_blanks[0].layout);
    assert!(!Rc::ptr_eq(&partial_blank_rc, &resized_blank_rc));
    for p in resized_blanks {
        assert!(Rc::ptr_eq(&resized_blank_rc, &p.layout));
    }

    for _ in 0..3 {
        if let Some((next, _)) = ts.fill_paragraphs(&resized, Duration::ZERO, (0.0, f32::INFINITY), f32::INFINITY) {
            resized = next;
        }
    }
    if resized.waiting() {
        resized = ts
            .fill_paragraphs(&resized, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
            .expect("remaining waiting paragraphs fill")
            .0;
    }
    assert!(!resized.waiting());

    let mut fresh_ts = local_text_system();
    let mut fresh = expect_paragraphs(fresh_ts.layout_text(
        &note_input(&doc, style, false),
        true,
        1.0,
        Some(180.0),
        Alignment::Start,
        None,
    ));
    if fresh.waiting() {
        fresh = fresh_ts
            .fill_paragraphs(&fresh, Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
            .expect("fresh waiting paragraphs fill")
            .0;
    }
    assert!(!fresh.waiting());
    assert_geometry_equal(&resized, &fresh);
}

#[test]
fn multi_blank_splice_cache_cost_deduplicates_all_distinct_blank_pointers() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0);
    let doc1 = "head\n\nleft\nmid\nright\n\ntail\n";
    let pl1 = expect_paragraphs(ts.layout_text(
        &note_input(doc1, style, false),
        true,
        1.0,
        Some(300.0),
        Alignment::Start,
        None,
    ));
    assert!(!pl1.waiting());
    let blank_a = Rc::clone(&pl1.paragraphs[1].layout);
    assert!(Rc::ptr_eq(&blank_a, &pl1.paragraphs[5].layout));
    assert!(Rc::ptr_eq(&blank_a, &pl1.paragraphs[7].layout));

    // Splice 6 new blank lines between nonblank `left` and `right` (< LAZY_MIN newlines so
    // `try_splice_paragraphs` runs with no adjacent blank seed and allocates a second shared blank).
    let doc2 = "head\n\nleft\nmid1\n\n\n\n\n\n\nmid2\nright\n\ntail\n";
    let pl2 = expect_paragraphs(ts.layout_text(
        &note_input(doc2, style, false),
        true,
        1.0,
        Some(300.0),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&pl1))),
    ));
    assert_eq!(pl2.paragraphs.len(), 15);
    let blank_b = Rc::clone(&pl2.paragraphs[4].layout);
    assert!(
        !Rc::ptr_eq(&blank_a, &blank_b),
        "middle splice bounded by nonblank lines must produce a second distinct shared blank Rc",
    );
    for idx in [1, 12, 14] {
        assert!(Rc::ptr_eq(&blank_a, &pl2.paragraphs[idx].layout));
    }
    for idx in 4..10 {
        assert!(Rc::ptr_eq(&blank_b, &pl2.paragraphs[idx].layout));
    }

    // `cache_cost` must charge 6 nonblank paragraphs + 2 distinct blank pointers (8 total, not 15).
    let bytes: usize = pl2.paragraphs.iter().map(|p| p.end_byte() - p.start_byte()).sum();
    let meta_bytes = pl2.paragraphs.len() * std::mem::size_of::<Paragraph>();
    let expected_cost = bytes + (8usize - 1) * 32 + meta_bytes.div_ceil(64);
    assert_eq!(
        pl2.cache_cost(),
        expected_cost,
        "multi-blank splice must deduplicate every distinct shared blank Rc in cache_cost",
    );
}

#[test]
fn deleting_first_paragraph_under_text_indent_reindents_promoted_blank() {
    let mut ts = local_text_system();
    let style = TextStyle::new(14.0, 400.0);
    let scale = 2.0f32;
    let max_w = 320.0f32;
    let caret_w = 1.5 * scale;
    let indent_pt = 24.0f32;

    let pl1 = expect_paragraphs(ts.layout_text(
        &TextInput { text_indent: indent_pt, ..note_input("hello\n\nworld\n\n", style, true) },
        false,
        scale,
        Some(max_w),
        Alignment::Start,
        None,
    ));
    let unindented_rc = Rc::clone(&pl1.paragraphs[1].layout);
    assert!(Rc::ptr_eq(&unindented_rc, &pl1.paragraphs[3].layout));
    assert!(Rc::ptr_eq(&unindented_rc, &pl1.paragraphs[4].layout));

    // Delete paragraph 0 (`hello\n`), promoting the former unindented blank at index 1 to index 0.
    let pl2 = expect_paragraphs(ts.layout_text(
        &TextInput { text_indent: indent_pt, ..note_input("\nworld\n\n", style, true) },
        false,
        scale,
        Some(max_w),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&pl1))),
    ));
    assert_eq!(pl2.paragraphs.len(), 4);
    assert!(!Rc::ptr_eq(&pl2.paragraphs[0].layout, &unindented_rc));
    assert!(!Rc::ptr_eq(&pl2.paragraphs[0].layout, &pl2.paragraphs[2].layout));
    assert!(Rc::ptr_eq(&pl2.paragraphs[2].layout, &pl2.paragraphs[3].layout));
    assert_eq!(
        TextFlow::Paragraphs(&pl2).caret(0, Affinity::Downstream, caret_w).x0 as f32,
        (indent_pt * scale).round(),
    );

    let mut fresh_ts = local_text_system();
    let fresh = expect_paragraphs(fresh_ts.layout_text(
        &TextInput { text_indent: indent_pt, ..note_input("\nworld\n\n", style, true) },
        false,
        scale,
        Some(max_w),
        Alignment::Start,
        None,
    ));
    assert_geometry_equal(&pl2, &fresh);

    // Inserting a new paragraph 0 demotes the indented blank to index 1, dropping first-line indent.
    let pl3 = expect_paragraphs(ts.layout_text(
        &TextInput { text_indent: indent_pt, ..note_input("inserted\n\nworld\n\n", style, true) },
        false,
        scale,
        Some(max_w),
        Alignment::Start,
        Some(&TextLayout::Paragraphs(Rc::clone(&pl2))),
    ));
    assert!(!Rc::ptr_eq(&pl3.paragraphs[1].layout, &pl2.paragraphs[0].layout));
    assert!(Rc::ptr_eq(&pl3.paragraphs[3].layout, &pl3.paragraphs[4].layout));
    assert_eq!(
        TextFlow::Paragraphs(&pl3)
            .caret(pl3.paragraphs[1].start_byte(), Affinity::Downstream, caret_w)
            .x0 as f32,
        0.0,
    );
    let fresh3 = expect_paragraphs(fresh_ts.layout_text(
        &TextInput { text_indent: indent_pt, ..note_input("inserted\n\nworld\n\n", style, true) },
        false,
        scale,
        Some(max_w),
        Alignment::Start,
        None,
    ));
    assert_geometry_equal(&pl3, &fresh3);
}