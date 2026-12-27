//! Tests for deferring LTR fixed-pitch lines whose active substitutions preserve glyph advances.

#![forbid(unsafe_code)]

use std::rc::Rc;
use std::sync::Arc;

use super::super::*;
use super::AsciiFastBreak;

const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

#[test]
fn ltr_substitutions_keep_advances_skips_can_shape_only_for_ltr() {
    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let base = ts
        .ascii_line_with(TextStyle::new(14.0, 400.0), 1.0, false, &[])
        .expect("inter ascii");
    let base_sp = base.shape_plan.as_ref().expect("shape_plan");
    let table = Arc::new(base_sp.table.clone_with_overrides(&[], &[]));
    let synth = AsciiLine {
        advance: [8.0; 95],
        widest: 8.0,
        height: base.height,
        line_height: base.line_height,
        over: base.over,
        empty_line_height: base.empty_line_height,
        box_bounds: base.box_bounds,
        caret_bounds: base.caret_bounds,
        kern: None,
        shape_plan: None,
        fast_break: AsciiFastBreak::Guarded(table),
        fixed_pitch: true,
        all_positive: true,
        has_letter_spacing: false,
        ltr_substitutions_keep_advances: true, extents: base.extents, span_cells: Default::default(),
        empty: Rc::clone(&base.empty),
    };
    // LTR skips `can_shape` and returns the exact fixed-pitch sum (including exact-width mode).
    assert_eq!(
        synth.one_line_with_pairs_dir("a->b", Some(1_000.0), 0.0, false, None, true, true),
        Some((base.height, 32.0)),
    );
    // Non-printable bytes are still rejected.
    assert!(synth.one_line_with_pairs_dir("a\tb", Some(1_000.0), 0.0, false, None, false, true).is_none());
    // RTL still routes through `can_shape`, rejecting the guarded `->` sequence with no fallback plan.
    assert!(synth.one_line_with_pairs_dir("a->b", Some(1_000.0), 0.0, false, None, true, false).is_none());
}

#[test]
fn bold_and_italic_fixed_pitch_lines_wait_and_keep_exact_height() {
    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let lines: Vec<String> = (0..200).map(|i| format!("let v{i:03} = a + b; // note {i:03}")).collect();
    let content = lines.join("\n");
    let mut spans = Vec::with_capacity(lines.len() * 2);
    let mut starts = Vec::with_capacity(lines.len());
    let mut at = 0usize;
    for l in &lines {
        starts.push((at, at + l.len()));
        spans.push(Span::new(at, at + 3).weight(700.0));
        let c = l.find("//").expect("comment");
        spans.push(Span::new(at + c, at + l.len()).italic());
        at += l.len() + 1;
    }
    let style = TextStyle::new(13.0, 400.0).mono();
    let spec = TextInput { by_line: true, by_paragraph: true, ..TextInput::plain(&content, &spans, style) };
    let tl = ts.layout_text(&spec, false, 2.0, Some(1_200.0), Alignment::Start, None);
    let TextLayout::Paragraphs(pl) = &tl else { panic!("expected Paragraphs") };
    assert!(pl.waiting(), "fixed-pitch bold/italic lines should stay deferred");
    let (s100, e100) = starts[100];
    assert!(
        pl.resolved_paragraphs().any(|p| !p.is_shaped() && p.start_byte() <= s100 && e100 <= p.end_byte()),
        "interior bold/italic line should wait",
    );
    let expected_height = pl.height;
    let (filled, moved) = ts
        .fill_paragraphs(pl, std::time::Duration::MAX, (0.0, f32::INFINITY), f32::INFINITY)
        .expect("fill");
    assert!(!moved, "filling deferred bold/italic lines must not shift layout");
    assert_eq!(filled.height.to_bits(), expected_height.to_bits());
}
