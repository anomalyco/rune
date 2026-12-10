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
