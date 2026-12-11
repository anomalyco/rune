use super::*;
use parley::layout::Affinity;
use rune_core::color::Color;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn mono_ts() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn nowrap_input<'a>(content: &'a str, spans: &'a [Span], style: TextStyle, by_line: bool, dir: TextDir) -> TextInput<'a> {
    TextInput {
        content,
        spans,
        blocks: &[],
        code_block: crate::CodeBlockLayout::DEFAULT,
        pills: &[],
        span_boxes: &[],
        inline_boxes: &[],
        line_widgets: &[],
        no_wrap_ranges: &[],
        span_styles: &[],
        element_features: &[],
        mono_tab_columns: crate::DEFAULT_MONO_TAB_COLUMNS,
        line_height_mode: crate::LineHeightMode::Relative,
        text_indent: 0.0,
        hanging_indent: crate::HangingIndent::None,
        line_layouts: &[],
        style,
        shape_key: None,
        wrap_anywhere: false,
        pretty: false,
        total_fit: false,
        redacted: false,
        masked_display: false,
        by_line,
        by_paragraph: true,
        dir,
    }
}

fn as_paragraphs(tl: &TextLayout) -> &Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(p) => p,
        TextLayout::Single(_) | TextLayout::Columns(_) | TextLayout::Custom(_) => panic!("expected ParagraphLayout"),
    }
}

#[test]
fn nowrap_multiline_defers_measures_exact_widest_line_and_reuses_unchanged_paragraphs() {
    let mut lines: Vec<String> = (0..600).map(|i| format!("let line_{i:04} = value_{i};")).collect();
    let wide_line = format!("let widest_unwrapped_line = \"{}\";", "abcdefghij".repeat(14));
    lines[300] = wide_line.clone();
    let content = lines.join("\n");
    let style = TextStyle::new(13.0, 400.0).lh(20.0).mono();
    let scale = 2.0;

    // Reference width of the widest line shaped alone.
    let mut ref_ts = mono_ts();
    let wide_solo = ref_ts.layout_rich(&wide_line, &[], style, scale, None);
    let expected_wide = wide_solo.full_width();

    // Initial nowrap ParagraphLayout defers interior ASCII runs yet reports exact widest width.
    let mut ts = mono_ts();
    let initial = ts.layout_text(&nowrap_input(&content, &[], style, false, TextDir::Auto), true, scale, None, Alignment::Start, None);
    let initial_pl = as_paragraphs(&initial);
    assert!(initial_pl.waiting(), "600-line nowrap input should defer interior ASCII lines");
    assert!(
        (initial_pl.full_width - expected_wide).abs() <= 0.5,
        "deferred nowrap full_width {} must match widest offscreen line {}",
        initial_pl.full_width,
        expected_wide,
    );
    assert!(
        (initial_pl.height - 600.0 * style.line_px() * scale).abs() <= 0.5,
        "deferred nowrap height {} must match 600 * line_h",
        initial_pl.height,
    );

    // Fill all waiting paragraphs without shifting height or widest line width.
    let (filled, moved) = ts
        .fill_paragraphs(initial_pl, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
        .expect("fill waiting nowrap paragraphs");
    assert!(!moved, "filling nowrap runs must not move line heights");
    assert!(!filled.waiting());
    assert_eq!(filled.paragraphs.len(), 600);
    assert!(filled.paragraphs.iter().all(|p| p.layout.len() <= 1), "no nowrap paragraph may soft-wrap");
    assert!((filled.full_width - expected_wide).abs() <= 0.5);

    let prev_tl = TextLayout::Paragraphs(filled.clone());

    // 1. Single-character edit on line 300 (with color-only syntax spans): reshapes <= 2 paragraphs.
    let mut edited_lines = lines.clone();
    edited_lines[300].push('X');
    let edited = edited_lines.join("\n");
    let spans = [Span::new(0, 3).color(Color::WHITE), Span::new(edited.len() - 4, edited.len()).color(Color::WHITE)];
    let shaped_before = ts.shaped;
    let after_edit = ts.layout_text(&nowrap_input(&edited, &spans, style, false, TextDir::Auto), true, scale, None, Alignment::Start, Some(&prev_tl));
    let shaped_delta = ts.shaped - shaped_before;
    assert!(shaped_delta <= 2, "single-character edit must reshape <= 2 paragraphs, shaped {shaped_delta}");
    let after_pl = as_paragraphs(&after_edit);
    assert_eq!(after_pl.paragraphs.len(), 600);
    assert!(Rc::ptr_eq(&after_pl.paragraphs[0].layout, &filled.paragraphs[0].layout), "prefix paragraph 0 reused");
    assert!(Rc::ptr_eq(&after_pl.paragraphs[299].layout, &filled.paragraphs[299].layout), "prefix paragraph 299 reused");
    assert!(Rc::ptr_eq(&after_pl.paragraphs[301].layout, &filled.paragraphs[301].layout), "suffix paragraph 301 reused");
    assert!(Rc::ptr_eq(&after_pl.paragraphs[599].layout, &filled.paragraphs[599].layout), "suffix paragraph 599 reused");
    assert!(after_pl.full_width > filled.full_width, "growing widest line grows full_width");

    // 2. Newline split on line 300: reshapes <= 2 paragraphs.
    let mut split_lines = edited_lines.clone();
    let tail_part = split_lines[300].split_off(20);
    split_lines.insert(301, tail_part);
    let split_doc = split_lines.join("\n");
    let shaped_before = ts.shaped;
    let after_split = ts.layout_text(&nowrap_input(&split_doc, &[], style, false, TextDir::Auto), true, scale, None, Alignment::Start, Some(&after_edit));
    let split_delta = ts.shaped - shaped_before;
    assert!(split_delta <= 2, "newline split must reshape <= 2 paragraphs, shaped {split_delta}");
    let split_pl = as_paragraphs(&after_split);
    assert_eq!(split_pl.paragraphs.len(), 601);
    assert!(Rc::ptr_eq(&split_pl.paragraphs[0].layout, &after_pl.paragraphs[0].layout));
    assert!(Rc::ptr_eq(&split_pl.paragraphs[600].layout, &after_pl.paragraphs[599].layout));

    // 3. Newline join back to 600 lines: reshapes <= 2 paragraphs.
    let shaped_before = ts.shaped;
    let after_join = ts.layout_text(&nowrap_input(&edited, &[], style, false, TextDir::Auto), true, scale, None, Alignment::Start, Some(&after_split));
    let join_delta = ts.shaped - shaped_before;
    assert!(join_delta <= 2, "newline join must reshape <= 2 paragraphs, shaped {join_delta}");
    assert_eq!(as_paragraphs(&after_join).paragraphs.len(), 600);
}

#[test]
fn nowrap_multiline_zero_cumulative_y_drift_over_8000_lines_and_matches_single_geometry() {
    let style = TextStyle::new(13.0, 400.0).lh(19.3).mono();
    let long_doc: String = (0..8000).map(|i| format!("row {i:04}")).collect::<Vec<_>>().join("\n");

    // 8,000-line stacking across fractional scales must keep exact f64 y with zero cumulative drift.
    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let mut ts = mono_ts();
        let tl = ts.layout_text(&nowrap_input(&long_doc, &[], style, false, TextDir::Fixed(Flow::Ltr)), true, scale, None, Alignment::Start, None);
        let pl = as_paragraphs(&tl);
        let line_h = f64::from(style.line_px() * scale);
        let expected_total = (8000.0 * line_h) as f32;
        assert!(
            (pl.height - expected_total).abs() <= 0.5,
            "scale={scale}: 8k-line height {} drifted from exact {}",
            pl.height,
            expected_total,
        );
        let last = pl.paragraphs.last().unwrap();
        let expected_last_y = (7999.0 * line_h).round() as f32;
        assert!(
            (last.y - expected_last_y).abs() <= 1.0,
            "scale={scale}: last line y {} drifted from {}",
            last.y,
            expected_last_y,
        );
    }

    // Compare ParagraphLayout(None) vs Single(None) on mixed content (blank lines, tabs, UTF-8).
    let sample = "first line with some words\n\n\tindented_tab_line_0123456789\ncafé résumé\nlast";
    let scale = 2.0;
    let mut ts = mono_ts();
    let para_tl = ts.layout_text(&nowrap_input(sample, &[], style, false, TextDir::Fixed(Flow::Ltr)), true, scale, None, Alignment::Start, None);
    let mut single_in = nowrap_input(sample, &[], style, false, TextDir::Fixed(Flow::Ltr));
    single_in.by_paragraph = false;
    let single_tl = ts.layout_text(&single_in, true, scale, None, Alignment::Start, None);

    let (pf, sf) = (para_tl.view(), single_tl.view());
    assert!((pf.full_width() - sf.full_width()).abs() <= 0.5);
    assert!((pf.height() - sf.height()).abs() <= 0.5);
    assert_eq!(pf.visual_line(0, Affinity::Downstream), sf.visual_line(0, Affinity::Downstream));
    assert_eq!(pf.visual_line(sample.len(), Affinity::Downstream), sf.visual_line(sample.len(), Affinity::Downstream));

    for byte in [0usize, 10, 27, 28, sample.find("café").unwrap(), sample.len()] {
        let pc = pf.caret(byte, Affinity::Downstream, 2.0);
        let sc = sf.caret(byte, Affinity::Downstream, 2.0);
        assert!((pc.x0 - sc.x0).abs() <= 0.5, "caret x0 mismatch at byte {byte}: {pc:?} vs {sc:?}");
        assert!((pc.y0 - sc.y0).abs() <= 1.0, "caret y0 mismatch at byte {byte}: {pc:?} vs {sc:?}");
        assert_eq!(pf.line_edge(byte, false), sf.line_edge(byte, false), "Home mismatch at byte {byte}");
        assert_eq!(pf.line_edge(byte, true), sf.line_edge(byte, true), "End mismatch at byte {byte}");
    }
    let p_boxes = pf.range_boxes(4, sample.len() - 2, false);
    let s_boxes = sf.range_boxes(4, sample.len() - 2, false);
    assert_eq!(p_boxes.len(), s_boxes.len(), "selection box count matches Single");
}

#[test]
fn nowrap_rtl_multiline_right_aligns_short_lines_to_widest_line() {
    let text = "שלום עולם שורה ארוכה מאוד שלא אמורה להישבר\nקצר\n\nשורה";
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let scale = 2.0;
    let mut ts = TextSystem::default();

    let para_tl = ts.layout_text(&nowrap_input(text, &[], style, false, TextDir::Fixed(Flow::Rtl)), true, scale, None, Alignment::Start, None);
    let mut single_in = nowrap_input(text, &[], style, false, TextDir::Fixed(Flow::Rtl));
    single_in.by_paragraph = false;
    let single_tl = ts.layout_text(&single_in, true, scale, None, Alignment::Start, None);

    let (pf, sf) = (para_tl.view(), single_tl.view());
    let pl = as_paragraphs(&para_tl);
    assert_eq!(pl.paragraphs.len(), 4);

    // Line 1 ("קצר") is much narrower than line 0, so its piece.x shifts it to the right edge.
    let short_start = text.find("קצר").unwrap();
    let short_piece = pf.piece_at(short_start);
    assert!(short_piece.x > 10.0, "short RTL nowrap line must shift right, got x={}", short_piece.x);

    let pc = pf.caret(short_start, Affinity::Downstream, 2.0);
    let sc = sf.caret(short_start, Affinity::Downstream, 2.0);
    assert!((pc.x0 - sc.x0).abs() <= 1.0, "RTL short-line caret x0: {pc:?} vs {sc:?}");
    assert!((pc.y0 - sc.y0).abs() <= 1.0, "RTL short-line caret y0: {pc:?} vs {sc:?}");

    // Hit-testing on the right side of line 1 lands on line 1, matching Single.
    let hit = pf.hit(pc.x0 as f32 - 2.0, (pc.y0 + pc.y1) as f32 * 0.5);
    assert!(hit.index >= short_start && hit.index <= short_start + "קצר".len());
}

fn glyph_ids_of(layout: &Layout<Ink>) -> Vec<u32> {
    let mut ids = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            if let parley::PositionedLayoutItem::GlyphRun(gr) = item {
                ids.extend(gr.glyphs().map(|g| g.id));
            }
        }
    }
    ids
}

#[test]
fn lazy_paragraph_fill_preserves_element_features() {
    let lines: Vec<String> = (0..200).map(|i| format!("0111 item {i:03}")).collect();
    let content = lines.join("\n");
    let line100 = &lines[100];
    let line100_start = content.find(line100).unwrap();
    let style = TextStyle::new(16.0, 400.0).lh(22.0);
    let feat = [(*b"zero", 1u16), (*b"tnum", 1u16)];
    let scale = 1.0;

    for max_w in [None, Some(400.0)] {
        let mut ts = mono_ts();
        let mut spec = nowrap_input(&content, &[], style, false, TextDir::Fixed(Flow::Ltr));
        spec.element_features = &feat;
        let initial = ts.layout_text(&spec, true, scale, max_w, Alignment::Start, None);
        let pl0 = as_paragraphs(&initial);
        assert!(pl0.waiting(), "max_w={max_w:?}: 200-line input should defer interior ASCII lines");
        assert!(
            !pl0.paragraphs.iter().any(|p| p.is_shaped() && p.start_byte() == line100_start),
            "max_w={max_w:?}: line 100 must begin unshaped so fill_paragraphs shapes it lazily",
        );

        let (filled, _) = ts
            .fill_paragraphs(pl0, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
            .expect("fill waiting paragraphs");
        assert!(!filled.waiting());
        assert_eq!(filled.paragraphs.len(), 200);

        let mut ref_ts = mono_ts();
        let eager_feat_in = TextInput { element_features: &feat, dir: TextDir::Fixed(Flow::Ltr), ..TextInput::plain(line100, &[], style) };
        let eager_feat = ref_ts.layout_for_spec(&eager_feat_in, scale, max_w, Alignment::Start);
        let eager_plain_in = TextInput { dir: TextDir::Fixed(Flow::Ltr), ..TextInput::plain(line100, &[], style) };
        let eager_plain = ref_ts.layout_for_spec(&eager_plain_in, scale, max_w, Alignment::Start);

        let lazy_p = &filled.paragraphs[100];
        assert_eq!(
            glyph_ids_of(&lazy_p.layout),
            glyph_ids_of(&eager_feat),
            "max_w={max_w:?}: lazily filled paragraph must preserve element_features glyph IDs",
        );
        assert!(
            (lazy_p.widths[0] - eager_feat.width()).abs() <= 1e-3,
            "max_w={max_w:?}: lazily filled width {} must match eager width {}",
            lazy_p.widths[0],
            eager_feat.width(),
        );
        assert_ne!(
            glyph_ids_of(&lazy_p.layout),
            glyph_ids_of(&eager_plain),
            "max_w={max_w:?}: slashed zero feature must alter glyph IDs relative to plain shaping",
        );
        assert!(
            lazy_p.widths[0] > eager_plain.width() + 0.5,
            "max_w={max_w:?}: tabular numerals must widen '0111 item 100' (feat={}, plain={})",
            lazy_p.widths[0],
            eager_plain.width(),
        );
    }
}

#[test]
fn paragraph_line_offset_and_visual_line_match_cumulative_counts() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(
        std::mem::size_of::<Paragraph>(),
        64,
        "Paragraph must stay packed to one 64-byte cache line",
    );
    assert!(
        std::mem::size_of::<Paragraph>() <= 64,
        "Paragraph must stay <= 64 bytes on all pointer widths (size={})",
        std::mem::size_of::<Paragraph>(),
    );

    let style = TextStyle::new(14.0, 400.0).lh(20.0).mono();
    let wrapped_doc = "short\nthis line is intentionally long enough to soft wrap into multiple visual lines at narrow width\n\nfinal wrapped line with plenty of words to wrap again";
    let mut ts = mono_ts();
    let tl = ts.layout_text(&nowrap_input(wrapped_doc, &[], style, false, TextDir::Fixed(Flow::Ltr)), true, 1.0, Some(160.0), Alignment::Start, None);
    let pl = as_paragraphs(&tl);
    let flow = tl.view();

    let mut expected = 0usize;
    for (k, q) in pl.paragraphs.iter().enumerate() {
        assert_eq!(pl.paragraph_line_offset(k), expected, "paragraph {k} line_offset mismatch");
        let (vl, total) = flow.visual_line(q.start_byte(), Affinity::Downstream);
        assert_eq!(vl, expected, "visual_line at paragraph {k} start");
        assert_eq!(total, pl.paragraph_line_offset(pl.paragraphs.len()));
        expected += flow::para_visual_lines(q);
    }
    assert_eq!(pl.paragraph_line_offset(pl.paragraphs.len()), expected);
    assert!(expected > pl.paragraphs.len(), "wrapped fixture must span multiple visual lines");

    // Deferred 200-line layout: offsets stay exact before and after fill_paragraphs.
    let deferred_doc: String = (0..200).map(|i| format!("line {i:03}")).collect::<Vec<_>>().join("\n");
    let tl_def = ts.layout_text(&nowrap_input(&deferred_doc, &[], style, false, TextDir::Fixed(Flow::Ltr)), true, 1.0, None, Alignment::Start, None);
    let pl_def = as_paragraphs(&tl_def);
    assert!(pl_def.waiting());
    let mut acc = 0usize;
    for (k, q) in pl_def.paragraphs.iter().enumerate() {
        assert_eq!(pl_def.paragraph_line_offset(k), acc);
        acc += flow::para_visual_lines(q);
    }
    assert_eq!(acc, 200);
    assert_eq!(pl_def.paragraph_line_offset(pl_def.paragraphs.len()), 200);
    let line100_at = deferred_doc.find("line 100").unwrap();
    assert_eq!(tl_def.view().visual_line(line100_at, Affinity::Downstream), (100, 200));

    let (filled, _) = ts
        .fill_paragraphs(pl_def, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
        .expect("fill deferred paragraphs");
    assert_eq!(filled.paragraphs.len(), 200);
    for k in 0..=200 {
        assert_eq!(filled.paragraph_line_offset(k), k);
    }
    assert_eq!(TextFlow::Paragraphs(&filled).visual_line(line100_at, Affinity::Downstream), (100, 200));
}

#[test]
fn packed_paragraph_flags_extra_isolates_and_pad_parity() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Paragraph>(), 64);
    #[cfg(target_pointer_width = "32")]
    assert_eq!(std::mem::size_of::<Paragraph>(), 56);
    assert!(std::mem::size_of::<Paragraph>() <= 64);

    // Exhaustive round-trip of all 8 packed `(flow, shaped, run)` bitflag combinations.
    let empty_layout = Rc::new(Layout::<Ink>::default());
    for flow in [Flow::Ltr, Flow::Rtl] {
        for shaped in [false, true] {
            for run in [false, true] {
                let mut p = Paragraph {
                    key: 0,
                    layout: empty_layout.clone(),
                    extra: Paragraph::pack_extra(Box::default(), [0.0, 0.0]),
                    start: Paragraph::sat_u32(12),
                    end: Paragraph::sat_u32(34),
                    y: 0.0,
                    y_frac: 0.0,
                    height: 20.0,
                    widths: [0.0, 0.0],
                    lines: 1,
                    line_offset: 0,
                    flags: Paragraph::pack_flags(flow, shaped, run),
                };
                assert!(p.extra.is_none(), "plain paragraph must not heap-allocate ParagraphExtra");
                assert_eq!(p.flow(), flow);
                assert_eq!(p.is_shaped(), shaped);
                assert_eq!(p.is_run(), run);
                assert_eq!(p.start_byte(), 12);
                assert_eq!(p.end_byte(), 34);
                assert!(p.isolates().is_empty());
                assert_eq!(p.pad(), [0.0, 0.0]);

                p.set_shaped(!shaped);
                assert_eq!((p.flow(), p.is_shaped(), p.is_run()), (flow, !shaped, run));
                p.set_run(!run);
                assert_eq!((p.flow(), p.is_shaped(), p.is_run()), (flow, !shaped, !run));
            }
        }
    }

    // Real paragraphs: plain stays extra=None; pill isolates & indented blocks populate extra cleanly.
    let style = TextStyle::new(14.0, 400.0);
    let content = "hello @file.rs\nquoted line\nمرحبا";
    let pill_start = content.find("@file.rs").unwrap() as u32;
    let pill_end = pill_start + "@file.rs".len() as u32;
    let pills = [PillChip {
        start: pill_start,
        end: pill_end,
        icon: None,
        icon_anim_rate: None,
        icon_playback: None,
        image: None,
        bg: Some(Color::BLACK),
        fg: None,
        ring: None,
        radius: None,
        pad_x: None,
        margin_x: None,
        bare: None,
    }];
    let blocks = [Block::Paragraph, Block::Quote, Block::Paragraph];
    let mut ts = mono_ts();
    let spec = TextInput {
        pills: &pills,
        blocks: &blocks,
        ..nowrap_input(content, &[], style, false, TextDir::Plaintext(None))
    };
    let tl = ts.layout_text(&spec, true, 1.0, Some(320.0), Alignment::Start, None);
    let pl = as_paragraphs(&tl);
    assert_eq!(pl.paragraphs.len(), 3);

    // Paragraph 0: pill isolate present, pad zero, LTR, shaped.
    let p0 = &pl.paragraphs[0];
    assert!(p0.extra.is_some());
    assert_eq!(p0.isolates(), &[(pill_start, pill_end)]);
    assert_eq!(p0.pad(), [0.0, 0.0]);
    assert_eq!((p0.flow(), p0.is_shaped(), p0.is_run()), (Flow::Ltr, true, false));

    // Paragraph 1: Block::Quote non-zero left pad, empty isolates, LTR, shaped.
    let p1 = &pl.paragraphs[1];
    assert!(p1.extra.is_some());
    assert!(p1.isolates().is_empty());
    assert!(p1.pad()[0] > 0.0);
    assert_eq!(p1.pad()[1], 0.0);
    assert_eq!((p1.flow(), p1.is_shaped(), p1.is_run()), (Flow::Ltr, true, false));

    // Paragraph 2: plain RTL paragraph has extra=None (zero heap alloc), flow=Rtl, shaped.
    let p2 = &pl.paragraphs[2];
    assert!(p2.extra.is_none());
    assert!(p2.isolates().is_empty());
    assert_eq!(p2.pad(), [0.0, 0.0]);
    assert_eq!((p2.flow(), p2.is_shaped(), p2.is_run()), (Flow::Rtl, true, false));
}

#[test]
fn parley_engine_shaped_cluster_is_16_bytes_and_handles_combining_clusters() {
    use std::sync::Arc;
    use parley::fontique::{Blob, Synthesis};
    use parley_engine::itemize::{Item, Segment};
    use parley_engine::shape::{CharCluster, ShapedCluster};
    use parley_engine::{
        Analysis, AnalysisOptions, Analyzer, FontData, FontInstance, FontInstanceRef, FontSelector,
        ShapeOptions, ShapedText, Shaper,
    };

    assert_eq!(std::mem::size_of::<ShapedCluster>(), 16);

    struct SingleFont(FontInstance);
    impl FontSelector for SingleFont {
        fn select_font(
            &mut self,
            _segment: &Segment,
            _options: &ShapeOptions<'_>,
            _cluster: &mut CharCluster,
        ) -> Option<FontInstanceRef<'_>> {
            Some(self.0.as_ref())
        }
    }

    let font = FontInstance {
        font: FontData::new(Blob::new(Arc::new(INTER)), 0),
        synthesis: Synthesis::default(),
    };
    let mut analyzer = Analyzer::new();
    let mut analysis = Analysis::new();
    let mut shaper = Shaper::default();
    let mut shaped = ShapedText::new();

    // Exercise combining-mark sequences crossing 0, 255, 256, 511, and >511 (600) marks.
    // Trailing U+0323 (ccc=220) after U+0301 (ccc=230) triggers canonical mark reordering in
    // HarfRust, merging the mark sequence into a single shaped cluster that our packer must
    // represent losslessly up to 511 chars and split contiguously past 511.
    for mark_count in [0usize, 1, 254, 255, 256, 510, 511, 600] {
        let mut text = String::with_capacity(1 + mark_count * 2 + 2);
        text.push('x');
        if mark_count > 0 {
            for _ in 0..mark_count - 1 {
                text.push('\u{0301}');
            }
            text.push('\u{0323}');
        }
        let total_chars = text.chars().count();
        analyzer.analyze(&text, &AnalysisOptions::default(), &mut analysis);
        let styles = vec![0u16; total_chars];
        let items = [Item {
            char_end: u32::try_from(total_chars).expect("test text fits in u32"),
            options: ShapeOptions {
                font_size: 16.0,
                language: None,
                features: &[],
                variations: &[],
            },
        }];
        shaper.shape_text(
            &text,
            &analysis,
            &styles,
            items,
            SingleFont(font.clone()),
            &mut shaped,
        );

        assert_eq!(shaped.runs().len(), 1, "mark_count={mark_count}: single Latin run");
        let clusters = shaped.shaped_clusters();
        assert!(!clusters.is_empty(), "mark_count={mark_count}: clusters non-empty");
        let mut cursor = 0u32;
        for (idx, c) in clusters.iter().enumerate() {
            let r = c.chars_range();
            assert_eq!(r.start, cursor, "mark_count={mark_count}: contiguous start");
            assert_eq!(c.char_len(), r.end - r.start, "mark_count={mark_count}: char_len matches range");
            assert!(c.char_len() <= 511, "mark_count={mark_count}: cluster len <= 511, got {}", c.char_len());
            // Continuation chunks split from a >511-char cluster carry zero glyphs and zero advance.
            if idx > 0 && clusters[idx - 1].char_len() == 511 && !c.is_grapheme_start() {
                assert_eq!(c.glyph_len(), 0, "mark_count={mark_count}: continuation chunk has 0 glyphs");
                assert_eq!(c.advance, 0.0, "mark_count={mark_count}: continuation chunk has 0 advance");
            }
            cursor = r.end;
        }
        assert_eq!(cursor as usize, total_chars, "mark_count={mark_count}: full coverage");

        // Verify forward AND backward Atom/Grapheme traversal match exactly over wide/split clusters.
        let slice = shaped.run_slice(0);
        let fwd_atoms: Vec<_> = slice.atoms_start().map(|a| a.char_range()).collect();
        let mut rev_atoms: Vec<_> = slice.atoms_end().rev().map(|a| a.char_range()).collect();
        rev_atoms.reverse();
        assert_eq!(fwd_atoms.last().map_or(0, |r| r.end) as usize, total_chars, "mark_count={mark_count}: atoms cover text");
        assert_eq!(fwd_atoms, rev_atoms, "mark_count={mark_count}: forward/backward atoms match");

        let fwd_graphemes: Vec<_> = slice.graphemes_start().map(|g| g.char_range()).collect();
        let mut rev_graphemes = Vec::new();
        let mut g_cur = slice.graphemes_end();
        while let Some(g) = g_cur.prev() {
            rev_graphemes.push(g.char_range());
        }
        rev_graphemes.reverse();
        assert_eq!(fwd_graphemes.last().map_or(0, |r| r.end) as usize, total_chars, "mark_count={mark_count}: graphemes cover text");
        assert_eq!(fwd_graphemes, rev_graphemes, "mark_count={mark_count}: forward/backward graphemes match");
    }
}
