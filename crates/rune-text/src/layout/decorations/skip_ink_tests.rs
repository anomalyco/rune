use super::*;
use crate::layout::underline::{auto_underline_offset, auto_underline_thickness, underline_metrics};
use crate::{DecorationStyle, Span, TextDecoration, TextSystem};
use rune_core::color::Color;
use rune_core::tok::TextStyle;

const RED: Color = Color { r: 0.9, g: 0.15, b: 0.15, a: 1.0 };
const BLUE: Color = Color { r: 0.15, g: 0.4, b: 0.95, a: 1.0 };

#[test]
fn underline_geometry_unifies_span_styled_and_double_across_sizes_and_scales() {
    let mut ts = TextSystem::default();
    let src = "ACE";
    let origin = [8.0, 16.0];
    for &scale in &[1.0_f32, 2.0] {
        for &pt in &[13.0_f32, 14.0, 15.0, 20.0, 28.0, 40.0, 64.0] {
            let style = TextStyle::new(pt, 400.0);
            let spans = [Span::new(0, src.len()).underline(RED)];
            let layout = ts.layout_rich(src, &spans, style, scale, None);
            let line = layout.get(0).expect("single line");
            let base = line.metrics().baseline;
            let (want_off, want_h) = underline_metrics(pt * scale, scale, None, None);
            let want_y = (origin[1] + base + want_off).round();

            assert_eq!(want_h, auto_underline_thickness(pt * scale));
            assert_eq!(want_off, auto_underline_offset((pt * scale * 0.1).max(1.0)));

            let mut span_out = Vec::new();
            ts.decorations(&layout, &spans, scale, origin, &mut span_out);
            assert_eq!(span_out.len(), 1, "pt={pt} scale={scale}");
            assert_eq!((span_out[0].rect[1], span_out[0].rect[3]), (want_y, want_h));

            let mut styled_out = Vec::new();
            ts.styled_decorations(&layout, &[], &[TextDecoration::underline(0..src.len()).color(BLUE)], Color::WHITE, scale, origin, &mut styled_out);
            assert_eq!(styled_out.len(), 1, "pt={pt} scale={scale}");
            assert_eq!((styled_out[0].rect[1], styled_out[0].rect[3]), (want_y, want_h));

            let mut dbl_out = Vec::new();
            ts.double_underline_decorations(&layout, &[], &[(0, src.len() as u32, Some(RED))], Color::WHITE, scale, origin, &mut dbl_out);
            assert_eq!(dbl_out.len(), 2, "pt={pt} scale={scale}");
            assert_eq!((dbl_out[0].rect[1], dbl_out[0].rect[3]), (want_y, want_h));
            assert_eq!(dbl_out[1].rect[3], want_h);
            assert!(dbl_out[1].rect[1] >= want_y + want_h + 1.0);
        }
    }
}

#[test]
fn underline_offset_is_baseline_relative_while_strike_and_overline_stay_relative() {
    let mut ts = TextSystem::default();
    let src = "ACE";
    let scale = 2.0;
    let origin = [4.0, 10.0];
    let layout = ts.layout_rich(src, &[], TextStyle::new(28.0, 400.0), scale, None);
    let base = layout.get(0).unwrap().metrics().baseline;

    let mut ul = Vec::new();
    ts.styled_decorations(
        &layout,
        &[],
        &[TextDecoration::underline(0..3).thickness(2.0).offset(4.0).color(RED)],
        Color::WHITE,
        scale,
        origin,
        &mut ul,
    );
    assert_eq!(ul.len(), 1);
    assert_eq!(ul[0].rect[3], 4.0);
    assert_eq!(ul[0].rect[1], (origin[1] + base + 8.0).round());

    let mut st_base = Vec::new();
    let mut st_off = Vec::new();
    ts.styled_decorations(&layout, &[], &[TextDecoration::strikethrough(0..3)], Color::WHITE, scale, origin, &mut st_base);
    ts.styled_decorations(&layout, &[], &[TextDecoration::strikethrough(0..3).offset(3.0)], Color::WHITE, scale, origin, &mut st_off);
    assert_eq!(st_off[0].rect[1] - st_base[0].rect[1], 6.0);

    let mut ov_base = Vec::new();
    let mut ov_off = Vec::new();
    ts.styled_decorations(&layout, &[], &[TextDecoration::overline(0..3).skip_ink(false)], Color::WHITE, scale, origin, &mut ov_base);
    ts.styled_decorations(&layout, &[], &[TextDecoration::overline(0..3).offset(3.0).skip_ink(false)], Color::WHITE, scale, origin, &mut ov_off);
    assert_eq!(ov_off[0].rect[1] - ov_base[0].rect[1], 6.0);
}

#[test]
fn skip_ink_breaks_around_descenders_and_respects_defaults_and_overrides() {
    let mut ts = TextSystem::default();
    let src = "aa g aa";
    let scale = 2.0;
    let origin = [0.0, 0.0];
    let spans = [Span::new(0, src.len()).underline(RED)];
    let layout = ts.layout_rich(src, &spans, TextStyle::new(20.0, 400.0), scale, None);

    // Span::underline breaks around 'g'.
    let mut span_out = Vec::new();
    ts.decorations(&layout, &spans, scale, origin, &mut span_out);
    assert!(span_out.len() >= 2, "expected gap around 'g', got {span_out:?}");
    assert!(span_out[0].rect[0] + span_out[0].rect[2] < span_out[1].rect[0]);

    // Solid, dotted, and dashed break by default; skip_ink(false) keeps them whole.
    for style in [DecorationStyle::Solid, DecorationStyle::Dotted, DecorationStyle::Dashed] {
        let mut broken = Vec::new();
        ts.styled_decorations(&layout, &[], &[TextDecoration::underline(0..src.len()).style(style)], Color::WHITE, scale, origin, &mut broken);
        assert!(broken.len() >= 2, "{style:?} should break around 'g'");
        if let (Some(p0), Some(p1)) = (broken[0].pattern, broken[1].pattern) {
            let dx = broken[1].rect[0] - broken[0].rect[0];
            let want_phase = (p0.phase + dx).rem_euclid(p0.period);
            assert!((p1.phase - want_phase).abs() < 1e-4, "{style:?} phase mismatch: {} vs {want_phase}", p1.phase);
        }

        let mut whole = Vec::new();
        ts.styled_decorations(&layout, &[], &[TextDecoration::underline(0..src.len()).style(style).skip_ink(false)], Color::WHITE, scale, origin, &mut whole);
        assert_eq!(whole.len(), 1, "{style:?} with skip_ink(false) must stay whole");
    }

    // Double underline breaks at least the upper stroke around 'g'.
    let mut dbl = Vec::new();
    ts.styled_decorations(&layout, &[], &[TextDecoration::underline(0..src.len()).double()], Color::WHITE, scale, origin, &mut dbl);
    assert!(dbl.len() >= 3, "double underline should split around 'g', got {}", dbl.len());

    // Wavy stays whole by default, and breaks when skip_ink(true) is set.
    let mut wavy_default = Vec::new();
    ts.styled_decorations(&layout, &[], &[TextDecoration::underline(0..src.len()).wavy()], Color::WHITE, scale, origin, &mut wavy_default);
    assert_eq!(wavy_default.len(), 1, "wavy underline defaults to unbroken");

    let mut wavy_skip = Vec::new();
    ts.styled_decorations(&layout, &[], &[TextDecoration::underline(0..src.len()).wavy().skip_ink(true)], Color::WHITE, scale, origin, &mut wavy_skip);
    assert!(wavy_skip.len() >= 2, "wavy underline with skip_ink(true) should break around 'g'");

    // Strikethrough never skips ink, even if skip_ink(true) is requested.
    let st_deco = TextDecoration::strikethrough(0..src.len()).skip_ink(true);
    assert!(!st_deco.skips_ink());
    let mut strike = Vec::new();
    ts.styled_decorations(&layout, &[], &[st_deco], Color::WHITE, scale, origin, &mut strike);
    assert_eq!(strike.len(), 1, "strikethrough must stay unbroken");
}

#[test]
fn skip_ink_breaks_overline_when_intersecting_ascender() {
    let mut ts = TextSystem::default();
    let src = "aa h aa";
    let layout = ts.layout_rich(src, &[], TextStyle::new(24.0, 400.0), 1.0, None);
    // Shift overline down from the ascent into the stem of 'h' (above x-height of 'a').
    let mut broken = Vec::new();
    ts.styled_decorations(&layout, &[], &[TextDecoration::overline(0..src.len()).offset(8.0)], Color::WHITE, 1.0, [0.0, 0.0], &mut broken);
    assert!(broken.len() >= 2, "overline crossing 'h' ascender should break, got {}", broken.len());

    let mut whole = Vec::new();
    ts.styled_decorations(&layout, &[], &[TextDecoration::overline(0..src.len()).offset(8.0).skip_ink(false)], Color::WHITE, 1.0, [0.0, 0.0], &mut whole);
    assert_eq!(whole.len(), 1);
}

#[test]
fn skip_ink_keeps_slashes_underscores_cjk_and_emoji_unbroken() {
    let mut ts = TextSystem::default();
    for src in ["a/b\\c_d", "漢字かな", "a🦀b"] {
        let layout = ts.layout_rich(src, &[], TextStyle::new(20.0, 400.0), 2.0, None);
        let mut out = Vec::new();
        ts.styled_decorations(&layout, &[], &[TextDecoration::underline(0..src.len())], Color::WHITE, 2.0, [0.0, 0.0], &mut out);
        assert_eq!(out.len(), 1, "{src:?} should keep an unbroken underline, got {}", out.len());
    }
}

#[test]
fn skip_ink_drops_slivers_narrower_than_threshold() {
    let mut gaps = [(2.0, 10.0), (10.5, 18.0), (20.0, 25.0), (29.2, 30.0)];
    let mut segs = Vec::new();
    // pad = 4.0 -> min_piece = max(1.0, 2.0) = 2.0.
    // Surviving candidates: [0, 2] (2.0 keep), [10, 10.5] (0.5 drop), [18, 20] (2.0 keep), [25, 29.2] (4.2 keep).
    emit_without_gaps(0.0, 30.0, 4.0, &mut gaps, &mut |a, b| segs.push((a, b)));
    assert_eq!(segs, vec![(0.0, 2.0), (18.0, 20.0), (25.0, 29.2)]);

    // pad = 1.0 -> min_piece = 1.0; [0, 0.8] dropped, [5, 6] kept.
    let mut gaps2 = [(0.8, 5.0)];
    segs.clear();
    emit_without_gaps(0.0, 6.0, 1.0, &mut gaps2, &mut |a, b| segs.push((a, b)));
    assert_eq!(segs, vec![(5.0, 6.0)]);
}

#[test]
fn skip_ink_caches_intercepts_across_color_and_scroll_and_clears_on_rest() {
    clear_cache();
    let mut ts = TextSystem::default();
    let src = "agpyq";
    let layout = ts.layout_rich(src, &[], TextStyle::new(18.0, 400.0), 2.0, None);

    let _ = take_outline_evals();
    let mut out = Vec::new();
    ts.styled_decorations(&layout, &[], &[TextDecoration::underline(0..src.len()).color(RED)], Color::WHITE, 2.0, [0.0, 0.0], &mut out);
    let first_evals = take_outline_evals();
    assert!(first_evals > 0, "first pass should inspect glyph outlines");
    assert!(cache_len_for_test() > 0);

    // Different colour and integer-pixel scroll offset hit the cache with zero new outline reads.
    out.clear();
    ts.styled_decorations(&layout, &[], &[TextDecoration::underline(0..src.len()).color(BLUE)], Color::WHITE, 2.0, [24.0, 120.0], &mut out);
    assert_eq!(take_outline_evals(), 0, "colour and scroll changes must reuse cached intercepts");

    ts.rest();
    assert_eq!(cache_len_for_test(), 0, "TextSystem::rest must clear skip-ink cache");
}
