//! Regression tests for trimming trailing hanging whitespace from underlines on soft-wrapped lines.

use crate::layout::underline::underline_bounds;
use crate::{
    BreakReason, Direction, LineView, PositionedItem, RichLayoutOptions, Span, TextDecoration,
    TextStyle, TextSystem,
};
use rune_core::color::Color;

const UL: Color = Color { r: 0.1, g: 0.7, b: 0.3, a: 1.0 };

fn raw_glyph_span(line: &LineView<'_>) -> (f32, f32) {
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for item in line.items() {
        if let PositionedItem::GlyphRun(gr) = item {
            let x0 = gr.offset();
            lo = lo.min(x0);
            hi = hi.max(x0 + gr.advance());
        }
    }
    (lo, hi)
}

#[test]
fn wrapped_ltr_underlines_stop_before_trailing_space() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    // Descender-free words so skip-ink keeps one contiguous underline segment per line.
    let src = "the tall name of a link that runs across a few lines";
    let spans = [Span::new(0, src.len()).underline(UL)];
    let layout = ts.layout_rich(src, &spans, style, 1.0, Some(150.0));
    assert!(layout.len() >= 3, "expected >= 3 wrapped lines, got {}", layout.len());

    let mut span_decos = Vec::new();
    ts.decorations_with_rings(&layout, &spans, &[], 0.0, 1.0, [0.0, 0.0], &mut span_decos);

    let mut styled_decos = Vec::new();
    ts.styled_decorations(
        &layout,
        &[],
        &[TextDecoration::underline(0..src.len()).color(UL).skip_ink(false)],
        Color::WHITE,
        1.0,
        [0.0, 0.0],
        &mut styled_decos,
    );

    let mut dbl_decos = Vec::new();
    ts.double_underline_decorations(
        &layout,
        &[],
        &[(0, src.len() as u32, Some(UL))],
        Color::WHITE,
        1.0,
        [0.0, 0.0],
        &mut dbl_decos,
    );

    let mut saw_wrapped = false;
    for (li, line) in layout.lines().enumerate() {
        let (raw_lo, raw_hi) = raw_glyph_span(&line);
        let hang = line.hanging_advance();
        let is_wrapped = matches!(line.break_reason(), BreakReason::Regular | BreakReason::Emergency);
        let want_hi = if is_wrapped {
            assert!(hang > 1.0, "wrapped line {li} should have trailing space advance, got {hang}");
            saw_wrapped = true;
            raw_hi - hang
        } else {
            raw_hi
        };

        let on_span: Vec<_> = span_decos.iter().filter(|d| d.line_index as usize == li).collect();
        assert!(!on_span.is_empty(), "missing Span::underline on line {li}");
        let span_lo = on_span.iter().map(|d| d.rect[0]).fold(f32::INFINITY, f32::min);
        let span_hi = on_span.iter().map(|d| d.rect[0] + d.rect[2]).fold(f32::NEG_INFINITY, f32::max);
        assert!((span_lo - raw_lo.round()).abs() <= 0.01, "line {li} left: {span_lo} vs {raw_lo}");
        assert!((span_hi - want_hi.round()).abs() <= 0.01, "line {li} right: {span_hi} vs {want_hi}");

        let on_styled: Vec<_> = styled_decos.iter().filter(|d| d.line_index as usize == li).collect();
        assert_eq!(on_styled.len(), 1, "expected 1 styled underline on line {li}");
        let st_hi = on_styled[0].rect[0] + on_styled[0].rect[2];
        assert!((st_hi - want_hi).abs() <= 0.05, "line {li} styled right: {st_hi} vs {want_hi}");

        let on_dbl: Vec<_> = dbl_decos.iter().filter(|d| d.line_index as usize == li).collect();
        assert_eq!(on_dbl.len(), 2, "expected 2 double-underline rows on line {li}");
        for row in on_dbl {
            let dbl_hi = row.rect[0] + row.rect[2];
            assert!((dbl_hi - want_hi).abs() <= 0.05, "line {li} double right: {dbl_hi} vs {want_hi}");
        }
    }
    assert!(saw_wrapped);
}

#[test]
fn wrapped_trailing_space_only_span_emits_no_underline() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let src = "alpha   beta   delta   omega";
    let probe = ts.layout_rich(src, &[], style, 1.0, Some(90.0));
    assert!(probe.len() >= 2);
    let l0 = probe.get(0).unwrap();
    let r0 = l0.text_range();
    let trimmed_len = src[r0.clone()].trim_end_matches(' ').len();
    let ws_start = r0.start + trimmed_len;
    assert!(ws_start < r0.end, "line 0 should end with trailing spaces: {:?}", &src[r0]);

    let spans = [Span::new(ws_start, r0.end).underline(UL)];
    let layout = ts.layout_rich(src, &spans, style, 1.0, Some(90.0));
    let mut out = Vec::new();
    ts.decorations(&layout, &spans, 1.0, [0.2, 0.0], &mut out);
    assert!(out.is_empty(), "trailing soft-wrap spaces alone must not emit an underline: {out:?}");

    let mut styled = Vec::new();
    ts.styled_decorations(
        &layout,
        &[],
        &[TextDecoration::underline(ws_start..r0.end).color(UL).skip_ink(false)],
        Color::WHITE,
        1.0,
        [0.2, 0.0],
        &mut styled,
    );
    assert!(styled.is_empty(), "styled underline on trailing soft-wrap spaces must be omitted");
}

#[test]
fn trailing_spaces_at_eof_and_before_newline_keep_underline() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let src = "one   \ntwo   ";
    let spans = [Span::new(0, src.len()).underline(UL)];
    let layout = ts.layout_rich(src, &spans, style, 1.0, Some(200.0));
    assert_eq!(layout.len(), 2);
    assert_eq!(layout.get(0).unwrap().break_reason(), BreakReason::Explicit);
    assert_eq!(layout.get(1).unwrap().break_reason(), BreakReason::None);

    let mut out = Vec::new();
    ts.decorations_with_rings(&layout, &spans, &[], 0.0, 1.0, [0.0, 0.0], &mut out);
    for (li, line) in layout.lines().enumerate() {
        let (raw_lo, raw_hi) = raw_glyph_span(&line);
        let on_line: Vec<_> = out.iter().filter(|d| d.line_index as usize == li).collect();
        assert!(!on_line.is_empty(), "missing underline on line {li}");
        let lo = on_line.iter().map(|d| d.rect[0]).fold(f32::INFINITY, f32::min);
        let hi = on_line.iter().map(|d| d.rect[0] + d.rect[2]).fold(f32::NEG_INFINITY, f32::max);
        assert!((lo - raw_lo.round()).abs() <= 0.01, "line {li} left: {lo} vs {raw_lo}");
        assert!((hi - raw_hi.round()).abs() <= 0.01, "line {li} right: {hi} vs {raw_hi}");
    }
}

#[test]
fn wrapped_rtl_underlines_trim_left_trailing_space() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let src = "مرحبا بالعالم هذا رابط طويل جدا هنا";
    let spans = [Span::new(0, src.len()).underline(UL)];
    let opts = RichLayoutOptions::new().direction(Direction::Rtl);
    let full = ts.layout_rich_with(src, &spans, style, 1.0, None, opts);
    assert!(full.is_rtl());
    let wrap_w = (full.full_width() * 0.55).max(40.0);
    let layout = ts.layout_rich_with(src, &spans, style, 1.0, Some(wrap_w), opts);
    assert!(layout.len() >= 2, "expected RTL text to wrap, got {} lines", layout.len());

    let mut span_decos = Vec::new();
    ts.decorations_with_rings(&layout, &spans, &[], 0.0, 1.0, [0.0, 0.0], &mut span_decos);
    let mut styled_decos = Vec::new();
    ts.styled_decorations(
        &layout,
        &[],
        &[TextDecoration::underline(0..src.len()).color(UL).skip_ink(false)],
        Color::WHITE,
        1.0,
        [0.0, 0.0],
        &mut styled_decos,
    );

    let mut saw_wrapped = false;
    for (li, line) in layout.lines().enumerate() {
        if !matches!(line.break_reason(), BreakReason::Regular | BreakReason::Emergency) {
            continue;
        }
        let hang = line.hanging_advance();
        if hang <= 1.0 {
            continue;
        }
        saw_wrapped = true;
        let (raw_lo, raw_hi) = raw_glyph_span(&line);
        let want_lo = raw_lo + hang;
        let (trimmed_lo, trimmed_hi) = underline_bounds(&line).trim(raw_lo, raw_hi).unwrap();
        assert!((trimmed_lo - want_lo).abs() <= 0.01, "line {li} bounds lo: {trimmed_lo} vs {want_lo}");
        assert!((trimmed_hi - raw_hi).abs() <= 0.01, "line {li} bounds hi: {trimmed_hi} vs {raw_hi}");

        let on_styled: Vec<_> = styled_decos.iter().filter(|d| d.line_index as usize == li).collect();
        assert!(!on_styled.is_empty(), "missing RTL styled underline on line {li}");
        let st_lo = on_styled.iter().map(|d| d.rect[0]).fold(f32::INFINITY, f32::min);
        let st_hi = on_styled.iter().map(|d| d.rect[0] + d.rect[2]).fold(f32::NEG_INFINITY, f32::max);
        assert!((st_lo - want_lo).abs() <= 0.05, "line {li} RTL styled left: {st_lo} vs {want_lo}");
        assert!((st_hi - raw_hi).abs() <= 0.05, "line {li} RTL styled right: {st_hi} vs {raw_hi}");

        let on_span: Vec<_> = span_decos.iter().filter(|d| d.line_index as usize == li).collect();
        assert!(!on_span.is_empty(), "missing RTL Span::underline on line {li}");
        let sp_lo = on_span.iter().map(|d| d.rect[0]).fold(f32::INFINITY, f32::min);
        assert!(
            sp_lo >= want_lo.round() - 0.01,
            "line {li} RTL Span::underline ran into left hanging space: {sp_lo} < {}",
            want_lo.round()
        );
    }
    assert!(saw_wrapped, "expected at least one wrapped RTL line with hanging whitespace");
}
