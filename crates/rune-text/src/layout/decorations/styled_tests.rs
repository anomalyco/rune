use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use super::*;
use rune_core::tok::TextStyle;

const RED: Color = Color { r: 0.95, g: 0.18, b: 0.18, a: 1.0 };
const BLUE: Color = Color { r: 0.2, g: 0.45, b: 0.95, a: 1.0 };
const GREEN: Color = Color { r: 0.18, g: 0.8, b: 0.35, a: 1.0 };

fn hash_of<T: Hash>(v: &T) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

#[test]
fn text_decoration_builder_is_copy_hash_and_sanitizes_floats() {
    let base = TextDecoration::underline(2..8).wavy().color(RED).thickness(1.5).offset(2.0);
    let copy: TextDecoration = base;
    assert_eq!(base, copy);
    assert_eq!(base.range(), 2..8);
    assert_eq!(base.decoration_line(), DecorationLine::Underline);
    assert_eq!(base.decoration_style(), DecorationStyle::Wavy);
    assert_eq!(base.decoration_color(), Some(RED));
    assert_eq!(base.decoration_thickness(), Some(1.5));
    assert_eq!(base.decoration_offset(), Some(2.0));

    // -0.0 and +0.0 canonicalize identically.
    let neg_zero = TextDecoration::underline(0..4).offset(-0.0);
    let pos_zero = TextDecoration::underline(0..4).offset(0.0);
    assert_eq!(neg_zero, pos_zero);
    assert_eq!(hash_of(&neg_zero), hash_of(&pos_zero));

    // Invalid thickness/offset reset to None.
    assert_eq!(base.thickness(0.0).decoration_thickness(), None);
    assert_eq!(base.thickness(-2.0).decoration_thickness(), None);
    assert_eq!(base.thickness(f32::NAN).decoration_thickness(), None);
    assert_eq!(base.thickness(f32::INFINITY).decoration_thickness(), None);
    assert_eq!(base.offset(f32::NAN).decoration_offset(), None);
    assert_eq!(base.offset(f32::NEG_INFINITY).decoration_offset(), None);

    // Shorthand helpers & with_range.
    assert_eq!(TextDecoration::overline(0..1).dotted().decoration_style(), DecorationStyle::Dotted);
    assert_eq!(TextDecoration::strikethrough(0..1).dashed().decoration_style(), DecorationStyle::Dashed);
    assert_eq!(TextDecoration::underline(0..1).double().decoration_style(), DecorationStyle::Double);
    assert_eq!(TextDecoration::underline(0..1).wavy().solid().decoration_style(), DecorationStyle::Solid);
    assert_eq!(base.with_range(5..9).range(), 5..9);
}

#[test]
#[allow(clippy::reversed_empty_ranges)]
fn styled_decorations_emit_single_quad_patterns_double_pairs_and_custom_metrics() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(22.0);
    let scale = 2.0;
    let origin = [10.0, 20.0];
    let src = "hello world";
    let spans = vec![Span::new(0, 5).color(BLUE)];
    let layout = ts.layout_rich(src, &spans, style, scale, None);

    // Solid: 1 rect, no pattern, inherits covering span colour when color is None.
    let mut solid = Vec::new();
    ts.styled_decorations(&layout, &spans, &[TextDecoration::underline(0..5)], Color::WHITE, scale, origin, &mut solid);
    assert_eq!(solid.len(), 1);
    assert!(solid[0].pattern.is_none());
    assert_eq!(solid[0].color, BLUE);

    // Double: 2 parallel rects, no pattern, separated by >= 1 px gap.
    let mut dbl = Vec::new();
    ts.styled_decorations(&layout, &spans, &[TextDecoration::underline(0..5).double().color(RED)], Color::WHITE, scale, origin, &mut dbl);
    assert_eq!(dbl.len(), 2);
    assert!(dbl[0].pattern.is_none() && dbl[1].pattern.is_none());
    assert!(dbl[1].rect[1] >= dbl[0].rect[1] + dbl[0].rect[3] + 1.0);

    // Dotted, Dashed, Wavy: each emits exactly 1 PaintedDeco with matching DecoPattern mode.
    for (deco_style, want_mode) in [
        (DecorationStyle::Dotted, DecoPattern::DOTTED),
        (DecorationStyle::Dashed, DecoPattern::DASHED),
        (DecorationStyle::Wavy, DecoPattern::WAVY),
    ] {
        let mut out = Vec::new();
        ts.styled_decorations(
            &layout,
            &spans,
            &[TextDecoration::underline(0..11).style(deco_style).color(RED)],
            Color::WHITE,
            scale,
            origin,
            &mut out,
        );
        assert_eq!(out.len(), 1, "{deco_style:?} must emit 1 quad");
        let pat = out[0].pattern.expect("analytic pattern");
        assert_eq!(pat.mode, want_mode);
        assert!(pat.period >= 2.0);
        assert!(pat.thickness >= 1.0);
        if deco_style == DecorationStyle::Wavy {
            assert!(out[0].rect[3] > pat.thickness, "wavy quad includes amplitude headroom");
        }
    }

    // Custom thickness and positive-downward CSS text-underline-offset.
    let mut shifted = Vec::new();
    ts.styled_decorations(
        &layout,
        &spans,
        &[TextDecoration::underline(0..5).thickness(3.0).offset(4.0).color(GREEN)],
        Color::WHITE,
        scale,
        origin,
        &mut shifted,
    );
    assert_eq!(shifted.len(), 1);
    assert!((shifted[0].rect[3] - 6.0).abs() < 1e-3, "3pt at 2x = 6px, got {}", shifted[0].rect[3]);
    assert!((shifted[0].rect[1] - (solid[0].rect[1] + 8.0)).abs() <= 1.0, "4pt down at 2x = +8px");

    // Empty, inverted, and zero-alpha decorations are skipped.
    let mut skipped = Vec::new();
    ts.styled_decorations(
        &layout,
        &spans,
        &[
            TextDecoration::underline(3..3).color(RED),
            TextDecoration::underline(6..2).color(RED),
            TextDecoration::underline(0..5).color(Color::TRANSPARENT),
        ],
        Color::WHITE,
        scale,
        origin,
        &mut skipped,
    );
    assert!(skipped.is_empty());
}

#[test]
fn styled_decorations_order_overline_above_strike_above_underline_and_wrap() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(24.0);
    let src = "wrap this styled decoration across multiple lines";
    let layout = ts.layout_rich(src, &[], style, 1.0, Some(120.0));

    let mut out = Vec::new();
    ts.styled_decorations(
        &layout,
        &[],
        &[
            TextDecoration::overline(0..4).wavy().color(RED),
            TextDecoration::strikethrough(0..4).dashed().color(GREEN),
            TextDecoration::underline(0..4).dotted().color(BLUE),
        ],
        Color::WHITE,
        1.0,
        [0.0, 0.0],
        &mut out,
    );
    assert_eq!(out.len(), 3);
    assert!(out[0].rect[1] < out[1].rect[1], "overline above strike");
    assert!(out[1].rect[1] < out[2].rect[1], "strike above underline");

    let mut wrapped = Vec::new();
    ts.styled_decorations(&layout, &[], &[TextDecoration::underline(0..src.len()).wavy()], Color::WHITE, 1.0, [0.0, 0.0], &mut wrapped);
    assert!(wrapped.len() >= 2, "wrapped range emits 1 quad per visual line, got {}", wrapped.len());
}
