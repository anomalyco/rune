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