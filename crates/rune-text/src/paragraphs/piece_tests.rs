//! Parity tests for zero-alloc [`Piece::spans_into`], [`Piece::for_each_span_color`], and
//! [`Piece::hash_span_colors`] against [`Piece::spans`].

use super::*;
use rune_core::color::Color;

fn color(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn color_bits(c: Color) -> [u32; 4] {
    [c.r.to_bits(), c.g.to_bits(), c.b.to_bits(), c.a.to_bits()]
}

fn hash_reference(
    spans: &[Span],
    mut map_range: impl FnMut(u32, u32) -> (u32, u32),
) -> u64 {
    let mut h = rune_motion::Fx::default();
    spans.len().hash(&mut h);
    for sp in spans {
        let (a, b) = map_range(sp.start, sp.end);
        (a, b, sp.color.map(color_bits)).hash(&mut h);
    }
    h.finish()
}

fn assert_piece_parity(piece: &Piece<'_>, spans: &[Span], scratch: &mut Vec<Span>) {
    let expected = piece.spans(spans);
    let actual = piece.spans_into(spans, scratch);
    assert_eq!(actual, expected.as_ref());
    if piece.is_whole() || spans.is_empty() {
        assert!(
            std::ptr::eq(actual.as_ptr(), spans.as_ptr()),
            "whole piece or empty spans must borrow input slice directly",
        );
    }

    let mut visited = Vec::new();
    let count = piece.for_each_span_color(spans, |start, end, c| visited.push((start, end, c)));
    let expected_colors: Vec<(u32, u32, Option<Color>)> =
        expected.iter().map(|s| (s.start, s.end, s.color)).collect();
    assert_eq!(count, expected_colors.len());
    assert_eq!(visited, expected_colors);

    let mut h_id = rune_motion::Fx::default();
    piece.hash_span_colors(spans, &mut h_id, |a, b| (a, b), color_bits);
    assert_eq!(h_id.finish(), hash_reference(&expected, |a, b| (a, b)));

    let map_elide = |a: u32, b: u32| (a.saturating_add(1), b.saturating_add(2));
    let mut h_mapped = rune_motion::Fx::default();
    piece.hash_span_colors(spans, &mut h_mapped, map_elide, color_bits);
    assert_eq!(h_mapped.finish(), hash_reference(&expected, map_elide));
}

#[test]
fn piece_spans_into_and_hash_span_colors_match_piece_spans() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // 1. Whole single-paragraph layout: borrows input directly for both empty and non-empty spans.
    let single_spans = [
        Span::new(0, 5).color(color(1.0, 0.0, 0.0)),
        Span::new(6, 11).bold().color(color(0.0, 1.0, 0.0)),
    ];
    let single = ts.layout_text(
        &TextInput::plain("hello world", &single_spans, style),
        false,
        1.0,
        Some(240.0),
        Alignment::Start,
        None,
    );
    let mut scratch = Vec::new();
    for piece in single.view().pieces() {
        assert!(piece.is_whole());
        assert_piece_parity(&piece, &[], &mut scratch);
        assert_piece_parity(&piece, &single_spans, &mut scratch);
    }
    assert_eq!(scratch.capacity(), 0, "whole pieces must never allocate scratch");

    // 2. Multi-paragraph layout with pill isolates, blank lines, and >8 disjoint spans (binary-search window).
    let doc = "@tag alpha beta\nplain line without spans\n\ngamma delta epsilon\nzeta eta theta iota";
    let pills = [PillChip {
        start: 0,
        end: 4,
        icon: None,
        icon_anim_rate: None,
        icon_playback: None,
        image: None,
        bg: None,
        fg: None,
        ring: None,
        radius: None,
        pad_x: None,
        margin_x: None,
        bare: None,
    }];
    let disjoint_spans = vec![
        Span::new(0, 4).color(color(0.1, 0.2, 0.3)),
        Span::new(5, 10).color(color(0.2, 0.3, 0.4)),
        Span::new(11, 15).color(color(0.3, 0.4, 0.5)),
        Span::new(42, 47).color(color(0.4, 0.5, 0.6)),
        Span::new(48, 53),
        Span::new(54, 61).color(color(0.5, 0.6, 0.7)),
        Span::new(62, 66).color(color(0.6, 0.7, 0.8)),
        Span::new(67, 70).color(color(0.7, 0.8, 0.9)),
        Span::new(71, 76).color(color(0.8, 0.9, 0.1)),
        Span::new(77, 81).color(color(0.9, 0.1, 0.2)),
    ];
    assert!(disjoint_spans.len() > 8);
    let para_in = TextInput {
        pills: &pills,
        by_paragraph: true,
        by_line: true,
        ..TextInput::plain(doc, &disjoint_spans, style)
    };
    let laid = ts.layout_text(&para_in, false, 1.0, Some(300.0), Alignment::Start, None);
    let pieces: Vec<_> = laid.view().pieces().collect();
    assert_eq!(pieces.len(), 5);
    assert!(pieces.iter().all(|p| !p.is_whole()));

    scratch.reserve(16);
    let ptr_before = scratch.as_ptr();
    let cap_before = scratch.capacity();
    for piece in &pieces {
        assert_piece_parity(piece, &[], &mut scratch);
        assert_piece_parity(piece, &disjoint_spans, &mut scratch);
    }
    assert_eq!(scratch.as_ptr(), ptr_before, "spans_into must reuse scratch buffer");
    assert_eq!(scratch.capacity(), cap_before);

    // 3. Non-disjoint overlapping spans crossing paragraph boundaries.
    let overlapping_spans = vec![
        Span::new(0, 60).color(color(0.2, 0.4, 0.6)),
        Span::new(5, 25).bold().color(color(0.8, 0.2, 0.2)),
        Span::new(40, 81).color(color(0.1, 0.7, 0.3)),
    ];
    let overlap_in = TextInput {
        pills: &pills,
        by_paragraph: true,
        by_line: true,
        ..TextInput::plain(doc, &overlapping_spans, style)
    };
    let laid_overlap = ts.layout_text(&overlap_in, false, 1.0, Some(300.0), Alignment::Start, None);
    for piece in laid_overlap.view().pieces() {
        assert_piece_parity(&piece, &overlapping_spans, &mut scratch);
    }
}

#[test]
fn paragraph_layout_id_is_monotonic_cached_when_unchanged_and_bumped_on_fill_or_change() {
    const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let style = TextStyle::new(13.0, 400.0).mono();
    let doc = "fn main() {\n    println!(\"hello\");\n}";

    fn make<'a>(content: &'a str, spans: &'a [Span], st: TextStyle) -> TextInput<'a> {
        TextInput {
            by_paragraph: true,
            by_line: true,
            ..TextInput::plain(content, spans, st)
        }
    }
    let unwrap_pl = |tl: &TextLayout| match tl {
        TextLayout::Paragraphs(p) => p.clone(),
        TextLayout::Single(_) | TextLayout::Columns(_) | TextLayout::Custom(_) => {
            panic!("expected ParagraphLayout")
        }
    };

    // Unchanged cache hit preserves the exact same ParagraphLayoutId.
    let pl0 = unwrap_pl(&ts.layout_text(&make(doc, &[], style), false, 1.0, Some(300.0), Alignment::Start, None));
    assert!(!pl0.waiting());
    let pl1 = unwrap_pl(&ts.layout_text(&make(doc, &[], style), false, 1.0, Some(300.0), Alignment::Start, None));
    assert_eq!(pl0.id(), pl1.id(), "cache hit on identical input must keep ParagraphLayoutId");

    // Width, content, and style changes stamp strictly greater ids.
    let pl_w = unwrap_pl(&ts.layout_text(&make(doc, &[], style), false, 1.0, Some(160.0), Alignment::Start, None));
    assert!(pl_w.id() > pl0.id(), "width change must bump ParagraphLayoutId");
    let pl_text = unwrap_pl(&ts.layout_text(&make("fn main() {\n    println!(\"bye\");\n}", &[], style), false, 1.0, Some(300.0), Alignment::Start, None));
    assert!(pl_text.id() > pl_w.id(), "text change must bump ParagraphLayoutId");
    let pl_style = unwrap_pl(&ts.layout_text(&make(doc, &[], TextStyle::new(16.0, 400.0).mono()), false, 1.0, Some(300.0), Alignment::Start, None));
    assert!(pl_style.id() > pl_text.id(), "style change must bump ParagraphLayoutId");

    // Cache hit that updates SpanProof (`with_span_proof`) stamps a fresh id.
    let overlapping = [
        Span::new(0, 8).color(color(0.9, 0.2, 0.2)),
        Span::new(2, 6).color(color(0.2, 0.8, 0.2)),
    ];
    let pl_reproven = unwrap_pl(&ts.layout_text(&make(doc, &overlapping, style), false, 1.0, Some(300.0), Alignment::Start, None));
    assert!(pl_reproven.id() > pl_style.id(), "with_span_proof must bump ParagraphLayoutId");

    // Deferred waiting layout bumps id monotonically when `fill_paragraphs` fills lines.
    let long_doc: String = (0..220).map(|i| format!("let line_{i:03} = {i};")).collect::<Vec<_>>().join("\n");
    let waiting = unwrap_pl(&ts.layout_text(&make(&long_doc, &[], style), false, 1.0, Some(480.0), Alignment::Start, None));
    assert!(waiting.waiting(), "220-line mono by_line layout should start waiting");
    let (filled, _) = ts
        .fill_paragraphs(&waiting, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
        .expect("fill_paragraphs should fill waiting lines");
    assert!(!filled.waiting());
    assert!(filled.id() > waiting.id(), "fill_paragraphs must stamp a fresh ParagraphLayoutId");
}

#[test]
fn by_line_defers_all_eligible_lines_on_commit_above_lazy_min_with_exact_geometry() {
    const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let style = TextStyle::new(13.0, 400.0).mono();
    fn make<'a>(content: &'a str, st: TextStyle) -> TextInput<'a> {
        TextInput {
            by_paragraph: true,
            by_line: true,
            ..TextInput::plain(content, &[], st)
        }
    }
    let unwrap_pl = |tl: &TextLayout| match tl {
        TextLayout::Paragraphs(p) => p.clone(),
        _ => panic!("expected ParagraphLayout"),
    };

    // <= LAZY_MIN (8 lines): shapes eagerly.
    let small_doc: String = (0..8)
        .map(|i| format!("let small_{i} = {i};"))
        .collect::<Vec<_>>()
        .join("\n");
    let small_pl = unwrap_pl(&ts.layout_text(&make(&small_doc, style), false, 1.0, Some(480.0), Alignment::Start, None));
    assert!(!small_pl.waiting(), "8-line by_line block stays eager at LAZY_MIN = 8");
    assert_eq!(small_pl.paragraphs.len(), 8);

    // > LAZY_MIN (16 lines): read-only by_line keeps only the final line eager (for streaming
    // stream_height_lag) and defers the preceding 15 eligible ASCII lines.
    let doc16: String = (0..16)
        .map(|i| format!("let line_{i:02} = compute({i});"))
        .collect::<Vec<_>>()
        .join("\n");
    // Prime AsciiLine once so we can verify commit shapes only the 1 tail line.
    let _ = ts.ascii_line_with(style, 1.0, false, &[]);
    let shaped_before = ts.shaped;
    let lazy_pl = unwrap_pl(&ts.layout_text(&make(&doc16, style), false, 1.0, Some(480.0), Alignment::Start, None));
    assert!(lazy_pl.waiting(), "16-line mono by_line block must defer on commit");
    assert_eq!(
        lazy_pl.paragraphs.iter().filter(|p| p.is_shaped()).count(),
        1,
        "read-only by_line commit must keep only the final line eager",
    );
    assert!(
        lazy_pl.paragraphs.last().is_some_and(Paragraph::is_shaped),
        "final line must stay shaped for stream_height_lag",
    );
    assert_eq!(ts.shaped, shaped_before + 1, "offscreen by_line commit must shape only 1 tail line");

    // Editable input with by_line=true must keep (EAGER_START, EAGER_END) eager lines so frame 0
    // is never blank (fill_visible_by_line skips inputs).
    let doc40: String = (0..40)
        .map(|i| format!("let editable_{i:02} = {i};"))
        .collect::<Vec<_>>()
        .join("\n");
    let input_pl = unwrap_pl(&ts.layout_text(&make(&doc40, style), true, 1.0, Some(480.0), Alignment::Start, None));
    assert!(input_pl.waiting(), "40-line editable input defers interior lines past (4, 24)");
    assert!(input_pl.paragraphs[0].is_shaped(), "editable input must shape leading lines eagerly");
    assert_eq!(
        input_pl.paragraphs.iter().filter(|p| p.is_shaped()).count(),
        EAGER_START + EAGER_END,
    );

    // Filling every waiting line preserves exact Taffy height and width with zero movement.
    let (filled, moved) = ts
        .fill_paragraphs(&lazy_pl, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
        .expect("fill all waiting lines");
    assert!(!moved, "AsciiLine dimensions must match shaped lines with zero height shift");
    assert!(!filled.waiting());
    assert_eq!(filled.paragraphs.len(), 16);
    assert_eq!(filled.height, lazy_pl.height);
    assert!((filled.width - lazy_pl.width).abs() <= 0.5);

    // Mixed non-ASCII line inside a 20-line by_line block shapes only the non-ASCII line + tail eagerly.
    let mut mixed_lines: Vec<String> = (0..20).map(|i| format!("let row_{i:02} = {i};")).collect();
    mixed_lines[10] = "let emoji = \"λ café\";".to_owned();
    let mixed_doc = mixed_lines.join("\n");
    let shaped_before_mixed = ts.shaped;
    let mixed_pl = unwrap_pl(&ts.layout_text(&make(&mixed_doc, style), false, 1.0, Some(480.0), Alignment::Start, None));
    assert!(mixed_pl.waiting());
    assert_eq!(
        mixed_pl.paragraphs.iter().filter(|p| p.is_shaped()).count(),
        2,
        "only the non-ASCII line and final line shape eagerly while the 18 ASCII lines stay deferred",
    );
    assert_eq!(ts.shaped, shaped_before_mixed + 2);

    // Narrow positive definite width (< line height) must NOT use narrowest() min-content estimate;
    // it breaks eagerly so narrow code blocks keep exact wrapped height. Likewise wrap_anywhere
    // at Some(0.0) must not use space-separated narrowest().
    let narrow_pos = unwrap_pl(&ts.layout_text(&make(&doc16, style), false, 1.0, Some(8.0), Alignment::Start, None));
    assert!(!narrow_pos.waiting(), "definite positive narrow width must break eagerly, not defer");
    assert_eq!(narrow_pos.paragraphs.len(), 16);

    let mut anywhere_spec = make(&doc16, style);
    anywhere_spec.wrap_anywhere = true;
    let anywhere_min = unwrap_pl(&ts.layout_text(&anywhere_spec, false, 1.0, Some(0.0), Alignment::Start, None));
    assert!(!anywhere_min.waiting(), "wrap_anywhere at Some(0.0) must not use word-based narrowest()");
}