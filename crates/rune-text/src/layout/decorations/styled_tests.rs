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
    let base_y = origin[1] + layout.get(0).unwrap().metrics().baseline;
    assert!((shifted[0].rect[3] - 6.0).abs() < 1e-3, "3pt at 2x = 6px, got {}", shifted[0].rect[3]);
    assert_eq!(shifted[0].rect[1], (base_y + 8.0).round(), "4pt below baseline at 2x = +8px");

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
    assert!(out.len() >= 3, "expected overline, strike, and >=1 underline segment, got {}", out.len());
    assert!(out[0].rect[1] < out[1].rect[1], "overline above strike");
    assert!(out[2..].iter().all(|d| d.color == BLUE && out[1].rect[1] < d.rect[1]), "strike above underline");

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
            wrap_anywhere: false, pretty: false, total_fit: false, redacted: false, masked_display: false, word_break: crate::WordBreak::Normal, wrap_trailing_spaces: false, text_box_trim: crate::TextBoxTrim::None, text_box_edge: crate::TextBoxEdge::TEXT, balance: false, word_spacing: 0.0, font_width: crate::FontWidth::NORMAL, font_synthesis: crate::FontSynthesis::ALL,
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
            wrap_anywhere: false, pretty: false, total_fit: false, redacted: false, masked_display: false, word_break: crate::WordBreak::Normal, wrap_trailing_spaces: false, text_box_trim: crate::TextBoxTrim::None, text_box_edge: crate::TextBoxEdge::TEXT, balance: false, word_spacing: 0.0, font_width: crate::FontWidth::NORMAL, font_synthesis: crate::FontSynthesis::ALL,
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
            let base = emit_one(&mut ts, scales[0], TextDecoration::underline(0..src.len()).style(deco_style).skip_ink(false).color(RED));
            assert_eq!(base.len(), 1);
            let base_pat = base[0].pattern.expect("patterned style must emit DecoPattern");
            let base_period_pt = base_pat.period / scales[0];
            let base_aux_pt = base_pat.aux / scales[0];
            let base_phase_pt = base_pat.phase / scales[0];
            let base_thick_pt = base_pat.thickness / scales[0];

            for &scale in &scales {
                let got = emit_one(&mut ts, scale, TextDecoration::underline(0..src.len()).style(deco_style).skip_ink(false).color(RED));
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
            let solid = emit_one(&mut ts, scale, TextDecoration::underline(0..src.len()).solid().skip_ink(false).color(BLUE));
            assert_eq!(solid.len(), 1);
            assert!(solid[0].pattern.is_none());
            assert_eq!(solid[0].rect[3], solid[0].rect[3].round(), "Solid@{font_size}pt scale={scale} must be integer px");
            assert!(solid[0].rect[3] >= 1.0);

            let dbl = emit_one(&mut ts, scale, TextDecoration::underline(0..src.len()).double().skip_ink(false).color(GREEN));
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
        emit_styled_box(&TextDecoration::overline(0..4).style(st).color(RED), rm, None, 0.0, 40.0, RED, scale, [0.0, 0.0], 3, (0, 4), 0, &mut out);
        out
    };

    // geom_h = 1.45 > h = 1.0 at scale = 1.333:
    let rm_hi_dot = RunMetrics { baseline: 20.6, font_size: 14.0, ascent: 10.0, underline_size: 1.45, strike_offset: 5.0, strike_size: 1.45 };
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
    let rm_lo_wavy = RunMetrics { baseline: 20.5, font_size: 14.0, ascent: 10.0, underline_size: 1.55, strike_offset: 5.0, strike_size: 1.55 };
    assert_eq!(emit_box(DecorationStyle::Wavy, rm_lo_wavy, 1.5)[0].rect[1], 7.0);
}

#[test]
fn styled_scratch_reuses_capacity_and_matches_cold_parity() {
    use crate::{
        BoundingBox, CaretSide, CaretStop, LineEnd, MeasuredLine, MeasuredText, PaintedDecoKind,
        VisualCluster,
    };
    use rune_core::rest_hooks::run_thread_rest_hooks;

    #[derive(Debug, PartialEq, Eq)]
    struct FullSnap {
        rect: [u32; 4],
        color: [u32; 4],
        radius: u32,
        ring: Option<([u32; 4], u32)>,
        ring_sides: Option<[u32; 4]>,
        corners: Option<[u32; 4]>,
        pattern: Option<[u32; 5]>,
        byte: u32,
        start_byte: u32,
        end_byte: u32,
        line_index: u32,
        kind: PaintedDecoKind,
    }
    let snap = |list: &[PaintedDeco]| -> Vec<FullSnap> {
        list.iter()
            .map(|d| {
                let PaintedDeco {
                    deco,
                    ring,
                    ring_sides,
                    corners,
                    pattern,
                    byte,
                    start_byte,
                    end_byte,
                    line_index,
                    kind,
                } = d;
                let Deco { rect, color, radius } = *deco;
                FullSnap {
                    rect: rect.map(f32::to_bits),
                    color: [color.r, color.g, color.b, color.a].map(f32::to_bits),
                    radius: radius.to_bits(),
                    ring: ring.map(|(c, w)| ([c.r, c.g, c.b, c.a].map(f32::to_bits), w.to_bits())),
                    ring_sides: ring_sides.map(|s| s.map(f32::to_bits)),
                    corners: corners.map(|c| c.map(f32::to_bits)),
                    pattern: pattern.map(|p| {
                        [p.mode, p.thickness, p.period, p.aux, p.phase].map(f32::to_bits)
                    }),
                    byte: *byte,
                    start_byte: *start_byte,
                    end_byte: *end_byte,
                    line_index: *line_index,
                    kind: *kind,
                }
            })
            .collect()
    };
    let make_custom = |line_count: usize, cols: usize, gap_col: Option<usize>, scale: f32| {
        let mut lines = Vec::with_capacity(line_count);
        for i in 0..line_count {
            let start = i * (cols + 1);
            let end = start + cols;
            let mut clusters = Vec::with_capacity(cols);
            let mut x = 0.0_f32;
            for c in 0..cols {
                if gap_col == Some(c) {
                    x += 14.0;
                }
                clusters.push(VisualCluster { bytes: (start + c)..(start + c + 1), x: x..(x + 8.0) });
                x += 8.0;
            }
            lines.push(MeasuredLine {
                bytes: start..end,
                end: if i + 1 < line_count { LineEnd::HardBreak } else { LineEnd::EndOfText },
                top: i as f32 * 20.0,
                height: 20.0,
                baseline: i as f32 * 20.0 + 15.0,
                advance: x,
                full_advance: x,
                clusters,
                carets: vec![
                    CaretStop { byte: start, side: CaretSide::Downstream, x: 0.0 },
                    CaretStop { byte: end, side: CaretSide::Upstream, x },
                ],
            });
        }
        (line_count * (cols + 1), CustomTextLayout::new(MeasuredText { lines }, scale))
    };

    scratch::with_styled_scratch(|_| {});
    run_thread_rest_hooks();
    assert!(scratch::pooled_stats().is_none());

    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0).lh(20.0);

    let mut big_src = String::new();
    let mut big_decos = Vec::with_capacity(21);
    for i in 0..20 {
        if i > 0 {
            big_src.push('\n');
        }
        let s = big_src.len();
        big_src.push_str(&format!("line {i:02} alpha beta gamma"));
        big_decos.push(TextDecoration::underline((s + 5)..(s + 14)).wavy().color(RED));
    }
    big_decos.push(TextDecoration::strikethrough(0..big_src.len()).dashed().color(BLUE));
    let big_layout = ts.layout_rich(&big_src, &[], style, 1.5, None);

    let small_src = "one two three\nfour five six\nseven eight nine";
    let small_spans = [Span::new(0, 13).color(BLUE), Span::new(14, 27).color(GREEN)];
    let small_layout = ts.layout_rich(small_src, &small_spans, style, 1.0, None);
    let (rev_a, rev_b) = (6, 2);
    let small_decos = [
        TextDecoration::underline(0..3),
        TextDecoration::underline(14..18).double(),
        TextDecoration::overline(28..33).dotted().color(RED),
        TextDecoration::underline(0..small_src.len()).wavy().color(GREEN),
        TextDecoration::underline(3..3).color(RED),
        TextDecoration::underline(rev_a..rev_b).color(RED),
        TextDecoration::underline(0..3).color(Color::TRANSPARENT),
    ];
    let small_single = [TextDecoration::underline(0..3).color(RED)];

    let (big_c_len, big_custom) = make_custom(20, 12, None, 1.5);
    let big_c_decos = [
        TextDecoration::underline(0..big_c_len).wavy().color(RED),
        TextDecoration::overline(2..10).dotted().color(BLUE),
    ];
    let (small_c_len, small_custom) = make_custom(3, 8, Some(3), 2.0);
    let small_c_decos = [
        TextDecoration::underline(1..6).dashed().color(RED),
        TextDecoration::strikethrough(9..20).double().color(BLUE),
        TextDecoration::underline(0..small_c_len).color(GREEN),
        TextDecoration::underline(2..2).color(RED),
        TextDecoration::underline(rev_a..rev_b).color(RED),
        TextDecoration::underline(0..4).color(Color::TRANSPARENT),
    ];

    // Direct `range_boxes_with_lines_into` parity, dirty-buffer clearing, and capacity reuse.
    let box_bits = |list: &[(BoundingBox, f32, usize)]| {
        list.iter()
            .map(|&(bb, base, li)| {
                ([bb.x0, bb.y0, bb.x1, bb.y1].map(f32::to_bits), base.to_bits(), li)
            })
            .collect::<Vec<_>>()
    };
    let mut c_out = vec![(BoundingBox::new(9.0, 9.0, 10.0, 10.0), 1.0_f32, 99usize)];
    let mut c_iv = vec![(1.0_f64, 2.0_f64)];
    small_custom.range_boxes_with_lines_into(1, 6, &mut c_out, &mut c_iv);
    assert_eq!(box_bits(&c_out), box_bits(&small_custom.range_boxes_with_lines(1, 6)));
    assert_eq!(c_out.len(), 2);
    c_out.reserve(32);
    c_iv.reserve(32);
    let (out_cap, iv_cap) = (c_out.capacity(), c_iv.capacity());
    small_custom.range_boxes_with_lines_into(rev_a, rev_b, &mut c_out, &mut c_iv);
    assert!(c_out.is_empty() && c_iv.is_empty());
    assert_eq!(c_out.capacity(), out_cap);
    assert_eq!(c_iv.capacity(), iv_cap);

    // Cold baselines.
    let mut out = Vec::new();
    run_thread_rest_hooks();
    ts.styled_decorations(&small_layout, &small_spans, &small_decos, Color::WHITE, 1.0, [2.0, 3.0], &mut out);
    let base_small = snap(&out);
    assert!(!base_small.is_empty());

    out.clear();
    run_thread_rest_hooks();
    ts.styled_decorations_in_lines(&small_layout, 1..3, &small_spans, &small_decos, Color::WHITE, 1.0, [2.0, 3.0], &mut out);
    let base_slice = snap(&out);
    assert!(!base_slice.is_empty());

    out.clear();
    run_thread_rest_hooks();
    ts.styled_decorations(&small_layout, &small_spans, &small_single, Color::WHITE, 1.0, [2.0, 3.0], &mut out);
    let base_single = snap(&out);
    assert_eq!(base_single.len(), 1);

    out.clear();
    run_thread_rest_hooks();
    ts.styled_decorations_custom(&small_custom, 0, &small_c_decos, Color::WHITE, 2.0, [4.0, 6.0], f32::NEG_INFINITY..f32::INFINITY, &mut out);
    let base_custom = snap(&out);
    assert!(!base_custom.is_empty());

    out.clear();
    run_thread_rest_hooks();
    ts.styled_decorations_custom(&small_custom, 2, &small_c_decos, Color::WHITE, 2.0, [4.0, 6.0], 20.0..90.0, &mut out);
    let base_custom_clip = snap(&out);
    assert!(!base_custom_clip.is_empty());

    // Warm pooled line/box/rect buffers via a 20-line paragraph.
    out.clear();
    run_thread_rest_hooks();
    ts.styled_decorations(&big_layout, &[], &big_decos, Color::WHITE, 1.5, [10.0, 20.0], &mut out);
    let after_big = scratch::pooled_stats().expect("pool retained after multi-decoration call");
    assert_eq!(after_big.lines_len, 0);
    assert!(after_big.lines_cap >= 20);
    assert_eq!(after_big.free_runs_len, 20);
    assert!(after_big.free_runs_cap <= scratch::MAX_FREE_RUN_VECS);
    assert!(after_big.free_runs_max_vec_cap > 0);
    assert!(after_big.free_runs_max_vec_cap <= scratch::MAX_VEC_CAP);
    assert_eq!(after_big.free_runs_total_len, 0);
    assert_eq!(after_big.boxes_lens, [0, 0, 0]);
    assert!(after_big.boxes_caps[0] >= 20);
    assert!(after_big.boxes_caps[1] >= 1);
    assert!(!after_big.boxes_spilled);
    assert_eq!(after_big.rects_len, 0);
    assert!(after_big.rects_cap >= 20);
    assert_eq!(after_big.intervals_len, 0);
    assert_eq!(after_big.custom_boxes_len, 0);
    assert_eq!(after_big.custom_intervals_len, 0);

    // Warm single-decoration `intervals` and custom buffers on top.
    out.clear();
    ts.styled_decorations(&small_layout, &small_spans, &small_single, Color::WHITE, 1.0, [2.0, 3.0], &mut out);
    assert_eq!(snap(&out), base_single);
    let after_single = scratch::pooled_stats().expect("pool retained after single decoration");
    assert!(after_single.intervals_cap > 0);
    assert_eq!(after_single.intervals_len, 0);

    out.clear();
    ts.styled_decorations_custom(&big_custom, 0, &big_c_decos, Color::WHITE, 1.5, [0.0, 0.0], f32::NEG_INFINITY..f32::INFINITY, &mut out);
    let after_big_custom = scratch::pooled_stats().expect("pool retained after custom call");
    assert_eq!(after_big_custom.custom_boxes_len, 0);
    assert!(after_big_custom.custom_boxes_cap >= 20);
    assert_eq!(after_big_custom.custom_intervals_len, 0);
    assert!(after_big_custom.custom_intervals_cap > 0);

    // Repeated interleaved smaller calls reuse steady capacities with 0-ULP parity.
    for _ in 0..3 {
        out.clear();
        ts.styled_decorations(&small_layout, &small_spans, &small_decos, Color::WHITE, 1.0, [2.0, 3.0], &mut out);
        assert_eq!(snap(&out), base_small);
        out.clear();
        ts.styled_decorations_in_lines(&small_layout, 1..3, &small_spans, &small_decos, Color::WHITE, 1.0, [2.0, 3.0], &mut out);
        assert_eq!(snap(&out), base_slice);
        out.clear();
        ts.styled_decorations_custom(&small_custom, 0, &small_c_decos, Color::WHITE, 2.0, [4.0, 6.0], f32::NEG_INFINITY..f32::INFINITY, &mut out);
        assert_eq!(snap(&out), base_custom);
        out.clear();
        ts.styled_decorations_custom(&small_custom, 2, &small_c_decos, Color::WHITE, 2.0, [4.0, 6.0], 20.0..90.0, &mut out);
        assert_eq!(snap(&out), base_custom_clip);

        let st = scratch::pooled_stats().expect("pool retained across steady interleaved calls");
        assert_eq!(st.lines_cap, after_big.lines_cap);
        assert_eq!(st.free_runs_len, after_big.free_runs_len);
        assert_eq!(st.boxes_caps[0], after_big.boxes_caps[0]);
        assert_eq!(st.rects_cap, after_big.rects_cap);
        assert_eq!(st.intervals_cap, after_single.intervals_cap);
        assert_eq!(st.custom_boxes_cap, after_big_custom.custom_boxes_cap);
        assert_eq!(st.custom_intervals_cap, after_big_custom.custom_intervals_cap);
    }

    run_thread_rest_hooks();
}

#[test]
fn styled_scratch_caps_line_cache_and_buffers_and_isolates_reentrancy() {
    use crate::{BoundingBox, hash_usable_cap};
    use rune_core::rest_hooks::run_thread_rest_hooks;

    let sample_run = || StyledRun {
        order: 0,
        start: 0,
        end: 1,
        x0: 0.0,
        x1: 1.0,
        metrics: RunMetrics {
            baseline: 12.0,
            ascent: 10.0,
            font_size: 14.0,
            underline_size: 1.0,
            strike_offset: 4.0,
            strike_size: 1.0,
        },
    };
    let usable64 = hash_usable_cap(scratch::MAX_MAP_ENTRIES);

    let mut ts = TextSystem::default();
    let long_src = "a b c d e f g h ".repeat(10);
    let long_layout = ts.layout_rich(&long_src, &[], TextStyle::new(14.0, 400.0).lh(20.0), 1.0, None);

    scratch::with_styled_scratch(|_| {});
    run_thread_rest_hooks();

    scratch::with_styled_scratch(|s| {
        s.lines.free_runs.push(Vec::new());
        s.lines.free_runs.push(Vec::with_capacity(scratch::MAX_VEC_CAP + 32));
        s.lines.free_runs.reserve(64);
        s.lines.lines.insert(0, StyledLine { index: IntervalIndex { entries: Vec::new(), cursor: 0 } });
        for i in 1..=5 {
            let mut runs = Vec::with_capacity(scratch::MAX_VEC_CAP + 64);
            runs.push((sample_run(), 1.0));
            s.lines.lines.insert(i, StyledLine { index: IntervalIndex { entries: runs, cursor: 0 } });
        }
        for i in 6..160 {
            let mut runs = Vec::with_capacity(8);
            runs.push((sample_run(), 1.0));
            s.lines.lines.insert(i, StyledLine { index: IntervalIndex { entries: runs, cursor: 0 } });
        }
        assert!(s.lines.lines.capacity() > usable64);
        for pi in 0..150 {
            s.boxes.range_boxes_into(&long_layout, pi, 0, 1, &mut s.rects);
        }
        s.boxes.range_boxes_into(&long_layout, 0, 0, 120, &mut s.rects);
        s.rects.reserve(scratch::MAX_VEC_CAP + 128);
        s.rects.push((BoundingBox::new(0.0, 0.0, 1.0, 1.0), 0));
        s.intervals.reserve(scratch::MAX_VEC_CAP + 128);
        s.intervals.push((0.0, 1.0, 0.0, 1.0));
        s.custom_boxes.reserve(scratch::MAX_VEC_CAP + 128);
        s.custom_boxes.push((BoundingBox::new(0.0, 0.0, 1.0, 1.0), 0.5, 0));
        s.custom_intervals.reserve(scratch::MAX_VEC_CAP + 128);
        s.custom_intervals.push((0.0, 1.0));
    });

    let st = scratch::pooled_stats().expect("pool retained after cap check");
    assert_eq!(st.lines_len, 0);
    assert!(st.lines_cap <= usable64);
    assert_eq!(st.free_runs_len, scratch::MAX_FREE_RUN_VECS);
    assert!(st.free_runs_cap <= scratch::MAX_FREE_RUN_VECS);
    assert!(st.free_runs_max_vec_cap > 0);
    assert!(st.free_runs_max_vec_cap <= scratch::MAX_VEC_CAP);
    assert_eq!(st.free_runs_total_len, 0);
    assert_eq!(st.boxes_lens, [0, 0, 0]);
    assert!(st.boxes_caps[0] <= usable64);
    assert!(st.boxes_caps[1] <= usable64);
    assert!(!st.boxes_spilled);
    assert!(st.boxes_caps[2] <= scratch::MAX_MAP_ENTRIES);
    assert_eq!(st.rects_len, 0);
    assert!(st.rects_cap <= scratch::MAX_VEC_CAP);
    assert_eq!(st.intervals_len, 0);
    assert!(st.intervals_cap <= scratch::MAX_VEC_CAP);
    assert_eq!(st.custom_boxes_len, 0);
    assert!(st.custom_boxes_cap <= scratch::MAX_VEC_CAP);
    assert_eq!(st.custom_intervals_len, 0);
    assert!(st.custom_intervals_cap <= scratch::MAX_VEC_CAP);

    // Zero-capacity run vectors are not parked in the free-list.
    run_thread_rest_hooks();
    scratch::with_styled_scratch(|s| {
        for i in 0..8 {
            s.lines.lines.insert(i, StyledLine { index: IntervalIndex { entries: Vec::new(), cursor: 0 } });
        }
    });
    assert_eq!(scratch::pooled_stats().expect("pool present").free_runs_len, 0);

    // Re-entrant entry uses a fresh fallback without clobbering the checked-out outer buffers.
    run_thread_rest_hooks();
    scratch::with_styled_scratch(|s| {
        s.rects.reserve(32);
        s.custom_boxes.reserve(32);
    });
    scratch::with_styled_scratch(|outer| {
        assert!(scratch::pooled_stats().is_none());
        outer.rects.push((BoundingBox::new(0.0, 0.0, 2.0, 2.0), 0));
        outer.custom_boxes.push((BoundingBox::new(0.0, 0.0, 2.0, 2.0), 1.0, 0));
        let outer_ptr = outer.rects.as_ptr();
        let outer_cap = outer.rects.capacity();
        scratch::with_styled_scratch(|inner| {
            assert!(inner.rects.is_empty());
            assert!(inner.custom_boxes.is_empty());
            assert!(inner.lines.lines.is_empty());
            inner.rects.push((BoundingBox::new(1.0, 1.0, 3.0, 3.0), 1));
        });
        assert_eq!(outer.rects.len(), 1);
        assert_eq!(outer.custom_boxes.len(), 1);
        assert_eq!(outer.rects.as_ptr(), outer_ptr);
        assert_eq!(outer.rects.capacity(), outer_cap);
    });
    let restored = scratch::pooled_stats().expect("outer scratch restored");
    assert_eq!(restored.rects_len, 0);
    assert!(restored.rects_cap >= 32);
    assert_eq!(restored.custom_boxes_len, 0);
    assert!(restored.custom_boxes_cap >= 32);

    run_thread_rest_hooks();
}

#[test]
fn styled_scratch_trim_and_rest_hooks_release_and_fence_checked_out_guard() {
    use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

    scratch::with_styled_scratch(|s| {
        s.rects.reserve(64);
        s.custom_boxes.reserve(64);
    });
    assert!(scratch::pooled_stats().is_some());

    // Trim hook drops parked slot and bumps epoch once.
    let e0 = scratch::rest_epoch();
    run_thread_trim_hooks();
    assert!(scratch::pooled_stats().is_none());
    assert_eq!(scratch::rest_epoch(), e0.wrapping_add(1));

    // Hook registration survives reset and is not duplicated by repeated calls.
    for _ in 0..8 {
        scratch::with_styled_scratch(|s| s.rects.reserve(64));
    }
    assert!(scratch::pooled_stats().is_some());
    let e1 = scratch::rest_epoch();
    run_thread_rest_hooks();
    assert!(scratch::pooled_stats().is_none());
    assert_eq!(scratch::rest_epoch(), e1.wrapping_add(1));

    // Mid-scope trim or rest hook rejects return into `STYLED_SCRATCH`.
    scratch::with_styled_scratch(|s| {
        s.rects.reserve(64);
        run_thread_trim_hooks();
    });
    assert!(scratch::pooled_stats().is_none());

    scratch::with_styled_scratch(|s| {
        s.rects.reserve(64);
        run_thread_rest_hooks();
    });
    assert!(scratch::pooled_stats().is_none());

    // A stale outer guard cannot overwrite a newer inner scratch created after the hook fired.
    scratch::with_styled_scratch(|outer| {
        outer.rects.reserve(128);
        run_thread_rest_hooks();
        scratch::with_styled_scratch(|inner| {
            inner.rects.reserve(32);
        });
    });
    let st = scratch::pooled_stats().expect("post-hook inner scratch retained");
    assert!(st.rects_cap >= 32 && st.rects_cap < 128);

    run_thread_rest_hooks();
    assert!(scratch::pooled_stats().is_none());
}

#[cfg(panic = "unwind")]
#[test]
fn styled_scratch_panic_clears_caps_and_returns_slot() {
    use crate::{BoundingBox, hash_usable_cap};
    use rune_core::rest_hooks::run_thread_rest_hooks;

    scratch::with_styled_scratch(|_| {});
    run_thread_rest_hooks();
    let usable64 = hash_usable_cap(scratch::MAX_MAP_ENTRIES);

    let res = std::panic::catch_unwind(|| {
        scratch::with_styled_scratch(|s| {
            let rm = RunMetrics {
                baseline: 12.0,
                ascent: 10.0,
                font_size: 14.0,
                underline_size: 1.0,
                strike_offset: 4.0,
                strike_size: 1.0,
            };
            for i in 0..150 {
                let cap = if i < 5 { scratch::MAX_VEC_CAP + 32 } else { 8 };
                let mut runs = Vec::with_capacity(cap);
                runs.push((StyledRun { order: 0, start: 0, end: 1, x0: 0.0, x1: 1.0, metrics: rm }, 1.0));
                s.lines.lines.insert(i, StyledLine { index: IntervalIndex { entries: runs, cursor: 0 } });
            }
            s.rects.reserve(scratch::MAX_VEC_CAP + 80);
            s.rects.push((BoundingBox::new(0.0, 0.0, 1.0, 1.0), 0));
            s.intervals.reserve(scratch::MAX_VEC_CAP + 80);
            s.intervals.push((0.0, 1.0, 0.0, 1.0));
            s.custom_boxes.reserve(scratch::MAX_VEC_CAP + 80);
            s.custom_boxes.push((BoundingBox::new(0.0, 0.0, 1.0, 1.0), 0.5, 0));
            s.custom_intervals.reserve(scratch::MAX_VEC_CAP + 80);
            s.custom_intervals.push((0.0, 1.0));
            panic!("simulated styled panic");
        });
    });
    let err = res.expect_err("closure must panic");
    assert_eq!(err.downcast_ref::<&str>().copied(), Some("simulated styled panic"));

    let st = scratch::pooled_stats().expect("guard returns scratch on unwind");
    assert_eq!(st.lines_len, 0);
    assert!(st.lines_cap <= usable64);
    assert_eq!(st.free_runs_len, scratch::MAX_FREE_RUN_VECS);
    assert!(st.free_runs_cap <= scratch::MAX_FREE_RUN_VECS);
    assert!(st.free_runs_max_vec_cap <= scratch::MAX_VEC_CAP);
    assert_eq!(st.free_runs_total_len, 0);
    assert_eq!(st.rects_len, 0);
    assert!(st.rects_cap <= scratch::MAX_VEC_CAP);
    assert_eq!(st.intervals_len, 0);
    assert!(st.intervals_cap <= scratch::MAX_VEC_CAP);
    assert_eq!(st.custom_boxes_len, 0);
    assert!(st.custom_boxes_cap <= scratch::MAX_VEC_CAP);
    assert_eq!(st.custom_intervals_len, 0);
    assert!(st.custom_intervals_cap <= scratch::MAX_VEC_CAP);

    run_thread_rest_hooks();
}
