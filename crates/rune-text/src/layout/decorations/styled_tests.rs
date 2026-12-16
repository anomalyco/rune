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

fn painted_bits(out: &[PaintedDeco]) -> Vec<([u32; 4], [u32; 4], u32, u32, u32, u32, Option<[u32; 5]>)> {
    out.iter()
        .map(|d| {
            (
                d.rect.map(f32::to_bits),
                [d.color.r.to_bits(), d.color.g.to_bits(), d.color.b.to_bits(), d.color.a.to_bits()],
                d.byte,
                d.start_byte,
                d.end_byte,
                d.line_index,
                d.pattern.map(|p| [p.mode.to_bits(), p.thickness.to_bits(), p.period.to_bits(), p.aux.to_bits(), p.phase.to_bits()]),
            )
        })
        .collect()
}

#[test]
fn range_box_cache_and_styled_line_are_linear_and_bit_exact_across_bidi_images_and_paragraphs() {
    use crate::layout::rich::TextInput;
    use crate::{BareIcon, Flow, PillChip, Replace, TextDir, TextHighlight};
    use crate::Alignment;

    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(22.0);
    let scale = 2.0;
    let origin = [6.0, 12.0];

    // 1. Long single line with 120 decorations: linear cluster & run visits, 0-ULP parity vs uncached.
    let mut long_src = String::new();
    let mut decos = Vec::new();
    for i in 0..120 {
        if i > 0 { long_src.push(' '); }
        let a = long_src.len();
        long_src.push_str("token");
        let b = long_src.len();
        decos.push(TextDecoration::underline(a..b).wavy().color(if i % 2 == 0 { RED } else { BLUE }));
    }
    let long_layout = ts.layout_rich(&long_src, &[], style, scale, None);
    let _ = crate::layout::cursor::take_range_box_cluster_visits();
    let _ = crate::layout::decorations::take_styled_run_visits();
    let mut got_long = Vec::new();
    ts.styled_decorations(&long_layout, &[], &decos, Color::WHITE, scale, origin, &mut got_long);
    let cl_visits = crate::layout::cursor::take_range_box_cluster_visits();
    let run_visits = crate::layout::decorations::take_styled_run_visits();
    assert!(cl_visits <= long_src.len() * 3, "expected linear cluster visits for len={}, got {cl_visits}", long_src.len());
    assert!(run_visits <= decos.len() * 8 + 64, "expected linear styled run visits, got {run_visits}");

    let mut exp_long = Vec::new();
    for d in &decos {
        ts.styled_decorations(&long_layout, &[], std::slice::from_ref(d), Color::WHITE, scale, origin, &mut exp_long);
    }
    assert_eq!(painted_bits(&got_long), painted_bits(&exp_long), "long LTR styled_decorations must be 0-ULP bit-exact");

    // 2. RTL + mixed bidi + replaced inline images: styled, strike, and highlights stay 0-ULP bit-exact.
    let bidi_src = "hello مرحبا img1 world שלום img2 end";
    let img1 = bidi_src.find("img1").unwrap() as u32;
    let img2 = bidi_src.find("img2").unwrap() as u32;
    let rep = Replace { width: 18.0, ascent: 12.0, descent: 4.0, rise: 0.0, bleed: 0.0 };
    let mk_img = |s: u32, e: u32| PillChip {
        start: s, end: e, icon: None, icon_anim_rate: None, icon_playback: None, image: None,
        bg: None, fg: None, ring: None, radius: None, pad_x: None, margin_x: None,
        bare: Some(Box::new(BareIcon { size: 16.0, gap: 0.0, radius: 0.0, image: None, replace: Some(rep), label: None, help: None })),
    };
    let pills = [mk_img(img1, img1 + 4), mk_img(img2, img2 + 4)];
    let spans = [Span::new(0, 5).size(22.0), Span::new(img1 as usize, bidi_src.len()).color(GREEN)];
    for dir in [TextDir::Fixed(Flow::Ltr), TextDir::Fixed(Flow::Rtl)] {
        let input = TextInput {
            content: bidi_src, spans: &spans, blocks: &[], code_block: crate::CodeBlockLayout::DEFAULT,
            pills: &pills, span_boxes: &[], inline_boxes: &[], line_widgets: &[], no_wrap_ranges: &[],
            span_styles: &[], element_features: &[], mono_tab_columns: crate::DEFAULT_MONO_TAB_COLUMNS,
            line_height_mode: crate::LineHeightMode::Relative, text_indent: 0.0,
            hanging_indent: crate::HangingIndent::None, line_layouts: &[], style, shape_key: None,
            wrap_anywhere: false, pretty: false, total_fit: false, redacted: false, masked_display: false,
            by_line: false, by_paragraph: false, dir, language: None,
        };
        let layout = ts.layout_for_spec(&input, scale, Some(180.0), Alignment::Start);
        let ranges = [
            (0usize, 5usize),
            (6, img1 as usize + 4),
            (img1 as usize, img2 as usize + 4),
            (img2 as usize, bidi_src.len()),
        ];
        let b_decos: Vec<_> = ranges.iter().map(|&(a, b)| TextDecoration::underline(a..b).dashed().color(RED)).collect();
        let mut got = Vec::new();
        ts.styled_decorations(&layout, &spans, &b_decos, Color::WHITE, scale, origin, &mut got);
        let mut exp = Vec::new();
        for d in &b_decos {
            ts.styled_decorations(&layout, &spans, std::slice::from_ref(d), Color::WHITE, scale, origin, &mut exp);
        }
        assert_eq!(painted_bits(&got), painted_bits(&exp), "bidi+image styled parity failed for {dir:?}");

        let strike_ranges: Vec<_> = ranges.iter().map(|&(a, b)| (a as u32, b as u32, Some(BLUE))).collect();
        let (mut got_s, mut exp_s) = (Vec::new(), Vec::new());
        ts.strike_decorations(&layout, &spans, &strike_ranges, Color::WHITE, scale, origin, &mut got_s);
        for r in &strike_ranges {
            ts.strike_decorations(&layout, &spans, std::slice::from_ref(r), Color::WHITE, scale, origin, &mut exp_s);
        }
        assert_eq!(painted_bits(&got_s), painted_bits(&exp_s), "bidi+image strike parity failed for {dir:?}");
    }

    // 3. Multi-paragraph TextFlow::Paragraphs (mixed LTR + RTL): 0-ULP highlight parity.
    let para_src = "first paragraph alpha beta\n\nمرحبا بالعالم second\nthird paragraph gamma";
    let laid = ts.layout_text(
        &TextInput {
            content: para_src, spans: &[], blocks: &[], code_block: crate::CodeBlockLayout::DEFAULT,
            pills: &[], span_boxes: &[], inline_boxes: &[], line_widgets: &[], no_wrap_ranges: &[],
            span_styles: &[], element_features: &[], mono_tab_columns: crate::DEFAULT_MONO_TAB_COLUMNS,
            line_height_mode: crate::LineHeightMode::Relative, text_indent: 0.0,
            hanging_indent: crate::HangingIndent::None, line_layouts: &[], style, shape_key: None,
            wrap_anywhere: false, pretty: false, total_fit: false, redacted: false, masked_display: false,
            by_line: false, by_paragraph: true, dir: TextDir::Fixed(Flow::Ltr), language: None,
        },
        true, scale, None, Alignment::Start, None,
    );
    let hl_ranges = [
        TextHighlight::new(0..15, RED).pad(2.0).vpad(1.0).radius(3.0),
        TextHighlight::new(10..para_src.len(), BLUE).pad(2.0).vpad(1.0).radius(3.0),
        TextHighlight::new(28..para_src.len() - 5, GREEN).pad(1.0).vpad(1.0).radius(2.0),
    ];
    let (mut got_p, mut exp_p) = (Vec::new(), Vec::new());
    ts.highlight_decorations_flow(laid.view(), &hl_ranges, para_src.len(), scale, origin, f32::NEG_INFINITY..f32::INFINITY, &mut got_p);
    for h in &hl_ranges {
        ts.highlight_decorations_flow(laid.view(), std::slice::from_ref(h), para_src.len(), scale, origin, f32::NEG_INFINITY..f32::INFINITY, &mut exp_p);
    }
    assert_eq!(painted_bits(&got_p), painted_bits(&exp_p), "Paragraphs cached highlights must be 0-ULP bit-exact");
}

#[test]
fn patterned_decorations_are_scale_invariant_across_fractional_dpi_scales() {
    let mut ts = TextSystem::default();
    let scales = [1.0_f32, 1.1, 1.25, 1.333, 1.5, 1.75, 2.0];
    let src = "scale invariant styled decorations";
    let origin = [4.0_f32, 8.0];

    for font_size in [14.0_f32, 20.0] {
        let style = TextStyle::new(font_size, 400.0).lh((font_size * 1.5).round());

        let emit_one = |ts: &mut TextSystem, scale: f32, deco: TextDecoration| -> Vec<PaintedDeco> {
            let layout = ts.layout_rich(src, &[], style, scale, None);
            let mut out = Vec::new();
            ts.styled_decorations(&layout, &[], &[deco], Color::WHITE, scale, origin, &mut out);
            out
        };

        for deco_style in [DecorationStyle::Dotted, DecorationStyle::Dashed, DecorationStyle::Wavy] {
            let base = emit_one(&mut ts, scales[0], TextDecoration::underline(0..src.len()).style(deco_style).color(RED));
            assert_eq!(base.len(), 1);
            let base_pat = base[0].pattern.expect("patterned style must emit DecoPattern");
            let base_period_pt = base_pat.period / scales[0];
            let base_aux_pt = base_pat.aux / scales[0];
            let base_phase_pt = base_pat.phase / scales[0];
            let base_thick_pt = base_pat.thickness / scales[0];

            for &scale in &scales {
                let got = emit_one(&mut ts, scale, TextDecoration::underline(0..src.len()).style(deco_style).color(RED));
                assert_eq!(got.len(), 1);
                let pat = got[0].pattern.expect("patterned style must emit DecoPattern");

                assert!(
                    (pat.period / scale - base_period_pt).abs() < 1e-4,
                    "{deco_style:?}@{font_size}pt scale={scale}: period_pt={} != base={base_period_pt}",
                    pat.period / scale
                );
                assert!(
                    (pat.aux / scale - base_aux_pt).abs() < 1e-4,
                    "{deco_style:?}@{font_size}pt scale={scale}: aux_pt={} != base={base_aux_pt}",
                    pat.aux / scale
                );

                match deco_style {
                    DecorationStyle::Dotted => {
                        assert!(
                            (pat.phase / scale - base_phase_pt).abs() < 1e-4,
                            "Dotted@{font_size}pt scale={scale}: phase_pt={} != base={base_phase_pt}",
                            pat.phase / scale
                        );
                        assert!(
                            (pat.thickness / scale - base_thick_pt).abs() < 1e-4,
                            "Dotted@{font_size}pt scale={scale}: thickness_pt={} != base={base_thick_pt}",
                            pat.thickness / scale
                        );
                        assert!((got[0].rect[3] - pat.thickness).abs() < 1e-5);
                    }
                    DecorationStyle::Dashed => {
                        assert_eq!(got[0].rect[3], got[0].rect[3].round(), "Dashed@{font_size}pt scale={scale} vertical bar must be integer px");
                        assert_eq!(pat.thickness, got[0].rect[3]);
                        assert!(pat.thickness >= 1.0);
                    }
                    DecorationStyle::Wavy => {
                        assert!(
                            (pat.thickness / scale - base_thick_pt).abs() < 1e-4,
                            "Wavy@{font_size}pt scale={scale}: thickness_pt={} != base={base_thick_pt}",
                            pat.thickness / scale
                        );
                        assert!((got[0].rect[3] - (2.0 * pat.aux + pat.thickness)).abs() < 1e-5);
                    }
                    _ => unreachable!(),
                }
            }
        }

        // Solid and Double retain crisp integer device-pixel heights across all scales.
        for &scale in &scales {
            let solid = emit_one(&mut ts, scale, TextDecoration::underline(0..src.len()).solid().color(BLUE));
            assert_eq!(solid.len(), 1);
            assert!(solid[0].pattern.is_none());
            assert_eq!(solid[0].rect[3], solid[0].rect[3].round(), "Solid@{font_size}pt scale={scale} must be integer px");
            assert!(solid[0].rect[3] >= 1.0);

            let dbl = emit_one(&mut ts, scale, TextDecoration::underline(0..src.len()).double().color(GREEN));
            assert_eq!(dbl.len(), 2);
            assert!(dbl[0].pattern.is_none() && dbl[1].pattern.is_none());
            assert_eq!(dbl[0].rect[3], dbl[0].rect[3].round(), "Double[0]@{font_size}pt scale={scale} must be integer px");
            assert_eq!(dbl[1].rect[3], dbl[1].rect[3].round(), "Double[1]@{font_size}pt scale={scale} must be integer px");
            assert!(dbl[0].rect[3] >= 1.0 && dbl[1].rect[3] == dbl[0].rect[3]);
        }
    }
}

#[test]
fn overline_lift_has_zero_rounding_drift_across_styles_and_fractional_scales() {
    let mut ts = TextSystem::default();
    let scales = [1.0_f32, 1.1, 1.25, 1.333, 1.5, 1.75, 2.0];
    let src = "overline alignment check";
    let origin = [4.0_f32, 8.0];

    for font_size in [14.0_f32, 20.0] {
        let style = TextStyle::new(font_size, 400.0).lh((font_size * 1.5).round());
        for &scale in &scales {
            let layout = ts.layout_rich(src, &[], style, scale, None);
            let emit = |st: DecorationStyle| -> Vec<PaintedDeco> {
                let mut out = Vec::new();
                ts.styled_decorations(&layout, &[], &[TextDecoration::overline(0..src.len()).style(st).color(RED)], Color::WHITE, scale, origin, &mut out);
                out
            };

            let solid = emit(DecorationStyle::Solid);
            let dotted = emit(DecorationStyle::Dotted);
            let dashed = emit(DecorationStyle::Dashed);
            let dbl = emit(DecorationStyle::Double);
            let wavy = emit(DecorationStyle::Wavy);

            assert_eq!(solid.len(), 1);
            assert_eq!(dotted.len(), 1);
            assert_eq!(dashed.len(), 1);
            assert_eq!(dbl.len(), 2);
            assert_eq!(wavy.len(), 1);

            // Solid, Dotted, and Dashed all have lift == 0.0 with zero rounding drift.
            assert_eq!(dotted[0].rect[1], solid[0].rect[1], "Dotted@{font_size}pt scale={scale} overline y drifted");
            assert_eq!(dashed[0].rect[1], solid[0].rect[1], "Dashed@{font_size}pt scale={scale} overline y drifted");
            // Double lifts by h + gap so its lower bar lands on the em-box top matching Solid.
            assert_eq!(dbl[1].rect[1], solid[0].rect[1], "Double@{font_size}pt scale={scale} lower bar must match Solid");
            // Wavy lifts above Solid by 2 * amp.
            assert!(wavy[0].rect[1] < solid[0].rect[1], "Wavy@{font_size}pt scale={scale} overline must lift above Solid");
        }
    }

    // Direct RunMetrics checks where geom_h != h in both directions (geom_h > h and geom_h < h):
    // verifies lift = (quad_h - stroke_h).max(0.0) has zero geom_h-vs-h rounding drift.
    let emit_box = |st: DecorationStyle, rm: RunMetrics, scale: f32| -> Vec<PaintedDeco> {
        let mut out = Vec::new();
        emit_styled_box(&TextDecoration::overline(0..4).style(st).color(RED), rm, 0.0, 40.0, RED, scale, 0.0, 3, (0, 4), 0, &mut out);
        out
    };

    // geom_h = 1.45 > h = 1.0 at scale = 1.333:
    let rm_hi_dot = RunMetrics { baseline: 20.6, ascent: 10.0, underline_offset: -2.0, underline_size: 1.45, strike_offset: 5.0, strike_size: 1.45 };
    assert_eq!(emit_box(DecorationStyle::Solid, rm_hi_dot, 1.333)[0].rect[1], 11.0);
    assert_eq!(emit_box(DecorationStyle::Dotted, rm_hi_dot, 1.333)[0].rect[1], 11.0);
    assert_eq!(emit_box(DecorationStyle::Dashed, rm_hi_dot, 1.333)[0].rect[1], 11.0);
    let dbl_hi = emit_box(DecorationStyle::Double, rm_hi_dot, 1.333);
    assert_eq!(dbl_hi[0].rect[1], 9.0);
    assert_eq!(dbl_hi[1].rect[1], 11.0);

    // Wavy with geom_h = 1.45 > h = 1.0: lift = 2 * 1.45 = 2.90 -> (10.5 - 2.90).round() == 8.0
    // (a buggy quad_h - h = 3.35 lift would drift to 7.0).
    let rm_hi_wavy = RunMetrics { baseline: 20.5, ..rm_hi_dot };
    assert_eq!(emit_box(DecorationStyle::Wavy, rm_hi_wavy, 1.333)[0].rect[1], 8.0);

    // Wavy with geom_h = 1.55 < h = 2.0 at scale = 1.5: lift = 2 * 1.55 = 3.10 -> (10.5 - 3.10).round() == 7.0
    // (a buggy quad_h - h = 2.65 lift would drift to 8.0).
    let rm_lo_wavy = RunMetrics { baseline: 20.5, ascent: 10.0, underline_offset: -2.0, underline_size: 1.55, strike_offset: 5.0, strike_size: 1.55 };
    assert_eq!(emit_box(DecorationStyle::Wavy, rm_lo_wavy, 1.5)[0].rect[1], 7.0);
}
