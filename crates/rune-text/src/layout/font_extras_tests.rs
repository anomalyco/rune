//! Layout tests for per-span font variations, element/span word spacing, font width (`FontWidth`),
//! and `FontSynthesis` controls.

use std::ops::Range;

use rune_core::tok::{Family, TextStyle};

use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FontInfoOverride;
use crate::layout::span::flatten_span_styles;
use crate::{
    FontSynthesis, FontWidth, PositionedItem, RichLayoutOptions, Span, SpanStyle, TextSystem,
    mix_font_extras,
};

const INTER: &[u8] = include_bytes!("../../../rune/assets/web/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

/// Copies an SFNT font and injects/replaces an OpenType `fvar` table with `axes`
/// (`(tag, min, default, max)`), preserving all other tables in sorted tag order.
fn with_fvar(base: &[u8], axes: &[([u8; 4], f32, f32, f32)]) -> Vec<u8> {
    let num_tables = u16::from_be_bytes([base[4], base[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num_tables + 1);
    for i in 0..num_tables {
        let rec = &base[12 + i * 16..12 + (i + 1) * 16];
        let tag = [rec[0], rec[1], rec[2], rec[3]];
        if tag == *b"fvar" {
            continue;
        }
        let off = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) as usize;
        let len = u32::from_be_bytes([rec[12], rec[13], rec[14], rec[15]]) as usize;
        tables.push((tag, base[off..off + len].to_vec()));
    }

    let mut fvar = Vec::with_capacity(16 + axes.len() * 20);
    let instance_size = (4 + axes.len() * 4) as u16;
    for v in [1u16, 0, 16, 2, axes.len() as u16, 20, 0, instance_size] {
        fvar.extend_from_slice(&v.to_be_bytes());
    }
    for (i, &(tag, min, def, max)) in axes.iter().enumerate() {
        fvar.extend_from_slice(&tag);
        for val in [min, def, max] {
            fvar.extend_from_slice(&((val * 65536.0).round() as i32).to_be_bytes());
        }
        for v in [0u16, (256 + i) as u16] {
            fvar.extend_from_slice(&v.to_be_bytes());
        }
    }
    tables.push((*b"fvar", fvar));
    tables.sort_by_key(|(tag, _)| *tag);

    let mut sfnt = Vec::new();
    sfnt.extend_from_slice(&base[0..4]);
    for v in [tables.len() as u16, 0, 0, 0] {
        sfnt.extend_from_slice(&v.to_be_bytes());
    }
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        sfnt.extend_from_slice(tag);
        for v in [0u32, offset as u32, data.len() as u32] {
            sfnt.extend_from_slice(&v.to_be_bytes());
        }
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        sfnt.extend_from_slice(&data);
        while sfnt.len() % 4 != 0 {
            sfnt.push(0);
        }
    }
    sfnt
}

fn coords_at(layout: &crate::BrokenParagraph, byte: usize) -> Vec<i16> {
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let r = gr.run().text_range();
            if r.contains(&byte) {
                return gr.run().normalized_coords().to_vec();
            }
        }
    }
    panic!("no glyph run covering byte {byte}");
}

fn blob_id_at(layout: &crate::BrokenParagraph, byte: usize) -> u64 {
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            if gr.run().text_range().contains(&byte) {
                return gr.run().font().blob.id();
            }
        }
    }
    panic!("no glyph run covering byte {byte}");
}

fn synth_in(layout: &crate::BrokenParagraph, range: Range<usize>) -> (bool, Option<f32>, bool) {
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let r = gr.run().text_range();
            if r.start < range.end && range.start < r.end {
                let s = gr.run().synthesis();
                return (s.embolden(), s.skew(), gr.synth_bold());
            }
        }
    }
    panic!("no glyph run overlapping {range:?}");
}

#[test]
fn span_style_builders_normalize_and_flatten() {
    let s = SpanStyle::new(0, 6)
        .variation(*b"GRAD", -0.0)
        .variation(*b"GRAD", f32::NAN)
        .variations([(*b"slnt", -5.0), (*b"GRAD", 25.0)])
        .variations_css("'GRAD' 50, 'wdth' 75")
        .word_spacing(-0.0)
        .word_spacing(f32::INFINITY)
        .font_width(FontWidth::from_ratio(0.0))
        .font_width(FontWidth::from_percentage(75.0));
    assert_eq!(s.span_variations(), &[(*b"GRAD", 50.0), (*b"slnt", -5.0), (*b"wdth", 75.0)]);
    assert_eq!(s.span_word_spacing().map(f32::to_bits), Some(0.0_f32.to_bits()));
    assert_eq!(s.span_font_width(), Some(FontWidth::CONDENSED));
    assert!(s.has_effect());
    assert_eq!(s.with_range(1, 3).span_variations(), s.span_variations());
    let ti = s.for_text_input().expect("preserved for text_input");
    assert_eq!(ti.span_variations(), s.span_variations());
    assert_eq!(ti.span_word_spacing(), Some(0.0));
    assert_eq!(ti.span_font_width(), Some(FontWidth::CONDENSED));

    // Overlapping SpanStyles layer variations with later tags winning.
    let flat = flatten_span_styles(&[
        SpanStyle::new(0, 6).variations_css("'GRAD' 10, 'slnt' -4").word_spacing(3.0),
        SpanStyle::new(2, 4).variation(*b"GRAD", 80.0).word_spacing(0.0),
    ]);
    assert_eq!(flat.len(), 3);
    assert_eq!(flat[0].span_variations(), &[(*b"GRAD", 10.0), (*b"slnt", -4.0)]);
    assert_eq!(flat[1].span_variations(), &[(*b"GRAD", 80.0), (*b"slnt", -4.0)]);
    assert_eq!(flat[1].span_word_spacing(), Some(0.0));
    assert_eq!(flat[2].span_word_spacing(), Some(3.0));

    // Default font extras keep shape keys bit-identical.
    let seed = 0x1234_5678_9abc_def0u64;
    assert_eq!(mix_font_extras(seed, 0.0, FontWidth::NORMAL, FontSynthesis::ALL), seed);
    assert_eq!(mix_font_extras(seed, -0.0, FontWidth::NORMAL, FontSynthesis::ALL), seed);
    assert_ne!(mix_font_extras(seed, 2.0, FontWidth::NORMAL, FontSynthesis::ALL), seed);
    assert_ne!(mix_font_extras(seed, 0.0, FontWidth::CONDENSED, FontSynthesis::ALL), seed);
    assert_ne!(mix_font_extras(seed, 0.0, FontWidth::NORMAL, FontSynthesis::NONE), seed);
}

#[test]
fn span_variations_layer_over_element_and_resized_span_opsz() {
    let var_bytes = with_fvar(
        INTER,
        &[
            (*b"GRAD", -200.0, 0.0, 150.0),
            (*b"slnt", -10.0, 0.0, 0.0),
            (*b"opsz", 8.0, 14.0, 32.0),
        ],
    );
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    ts.font_state.fonts.register_fonts(
        FontBlob::from_vec(var_bytes),
        Some(FontInfoOverride { family_name: Some("VarGrad".into()), ..Default::default() }),
    );

    let style = TextStyle::new(14.0, 400.0)
        .family(Family::Named("VarGrad"))
        .variations("'GRAD' 15, 'slnt' -5");
    let text = "aaa bbb ccc";
    let layout = ts.layout_rich_styled(
        text,
        &[Span { size: Some(23.0), ..Span::new(4, 7) }],
        &[
            SpanStyle::new(4, 7).variation(*b"GRAD", 75.0),
            SpanStyle::new(8, 11).variations_css("'GRAD' 150, 'slnt' -10"),
        ],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );

    let c_base = coords_at(&layout, 0);
    let c_mid = coords_at(&layout, 4);
    let c_end = coords_at(&layout, 8);
    assert_eq!(c_base.len(), 3);
    // Base: GRAD=15/150 (0.1), slnt=-5/10 (-0.5 = -8192), opsz=14 (default 0).
    assert!(c_base[0] > 0 && c_base[0] < c_mid[0], "base={c_base:?} mid={c_mid:?}");
    assert_eq!(c_base[1], -8192);
    assert_eq!(c_base[2], 0);
    // Mid: GRAD=75/150 (0.5 = 8192), inherits slnt=-5 (-8192), keeps resized opsz=23 (0.5 = 8192).
    assert_eq!(c_mid[0], 8192);
    assert_eq!(c_mid[1], -8192);
    assert_eq!(c_mid[2], 8192);
    // End: GRAD=150 (1.0 = 16384), slnt=-10 (-1.0 = -16384), opsz=14 (0).
    assert_eq!(c_end, vec![16384, -16384, 0]);
}

#[test]
fn word_spacing_applies_to_element_and_span_and_resets() {
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let style = TextStyle::new(14.0, 400.0);
    let text = "one two three";

    let base = ts.layout_rich_styled(text, &[], &[], style, 1.0, None, RichLayoutOptions::default());
    let elem = ts.layout_rich_styled(
        text,
        &[],
        &[],
        style,
        1.0,
        None,
        RichLayoutOptions::new().word_spacing(6.0),
    );
    assert!((elem.width() - base.width() - 12.0).abs() < 0.05, "base={} elem={}", base.width(), elem.width());

    // Scale 2.0 doubles device-pixel word spacing.
    let base2 = ts.layout_rich_styled(text, &[], &[], style, 2.0, None, RichLayoutOptions::default());
    let elem2 = ts.layout_rich_styled(
        text,
        &[],
        &[],
        style,
        2.0,
        None,
        RichLayoutOptions::new().word_spacing(6.0),
    );
    assert!((elem2.width() - base2.width() - 24.0).abs() < 0.1, "base2={} elem2={}", base2.width(), elem2.width());

    // Span covering only the first space (byte 3), not the second (byte 7).
    let span_only = ts.layout_rich_styled(
        text,
        &[],
        &[SpanStyle::new(0, 7).word_spacing(8.0)],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert!((span_only.width() - base.width() - 8.0).abs() < 0.05);

    // Explicit 0.0 on a span resets element word spacing on that range only.
    let reset = ts.layout_rich_styled(
        text,
        &[],
        &[SpanStyle::new(0, 7).word_spacing(0.0)],
        style,
        1.0,
        None,
        RichLayoutOptions::new().word_spacing(6.0),
    );
    assert!((reset.width() - base.width() - 6.0).abs() < 0.05);
}

#[test]
fn font_width_selects_condensed_face_and_drives_wdth_axis() {
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let normal_blob = FontBlob::from_static(INTER);
    let cond_blob = FontBlob::from_static(PLEX);
    let normal_id = normal_blob.id();
    let cond_id = cond_blob.id();
    ts.font_state.fonts.register_fonts(
        normal_blob,
        Some(FontInfoOverride {
            family_name: Some("WidthFam".into()),
            width: Some(FontWidth::NORMAL),
            ..Default::default()
        }),
    );
    ts.font_state.fonts.register_fonts(
        cond_blob,
        Some(FontInfoOverride {
            family_name: Some("WidthFam".into()),
            width: Some(FontWidth::CONDENSED),
            ..Default::default()
        }),
    );

    let style = TextStyle::new(14.0, 400.0).family(Family::Named("WidthFam"));
    let mixed = ts.layout_rich_styled(
        "aaa bbb",
        &[],
        &[SpanStyle::new(4, 7).font_width(FontWidth::CONDENSED)],
        style,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(blob_id_at(&mixed, 0), normal_id);
    assert_eq!(blob_id_at(&mixed, 4), cond_id);

    let elem_cond = ts.layout_rich_styled(
        "aaa bbb",
        &[],
        &[SpanStyle::new(4, 7).font_width(FontWidth::NORMAL)],
        style,
        1.0,
        None,
        RichLayoutOptions::new().font_width(FontWidth::from_percentage(75.0)),
    );
    assert_eq!(blob_id_at(&elem_cond, 0), cond_id);
    assert_eq!(blob_id_at(&elem_cond, 4), normal_id);

    // Variable `wdth` + `GRAD` + `word_spacing` combined in one text element.
    let var_bytes = with_fvar(
        INTER,
        &[(*b"wdth", 50.0, 100.0, 200.0), (*b"GRAD", -200.0, 0.0, 100.0)],
    );
    ts.font_state.fonts.register_fonts(
        FontBlob::from_vec(var_bytes),
        Some(FontInfoOverride { family_name: Some("VarWidth".into()), ..Default::default() }),
    );
    let vstyle = TextStyle::new(14.0, 400.0).family(Family::Named("VarWidth"));
    let plain = ts.layout_rich_styled("one two three", &[], &[], vstyle, 1.0, None, RichLayoutOptions::default());
    let combo = ts.layout_rich_styled(
        "one two three",
        &[],
        &[SpanStyle::new(4, 13)
            .font_width(FontWidth::from_percentage(75.0))
            .variation(*b"GRAD", 50.0)
            .word_spacing(10.0)],
        vstyle,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert!(coords_at(&combo, 0).is_empty());
    assert_eq!(coords_at(&combo, 4), vec![-8192, 8192]);
    assert!((combo.width() - plain.width() - 10.0).abs() < 0.05);
}

#[test]
fn font_synthesis_disables_faux_bold_and_oblique_but_keeps_real_axes() {
    let mut ts = TextSystem::new(&[INTER], ("Inter", "Inter"));
    let style = TextStyle::new(14.0, 400.0);
    let spans = [
        Span { italic: true, ..Span::new(0, 3) },
        Span { weight: Some(900.0), ..Span::new(4, 7) },
    ];

    let all = ts.layout_rich_styled("aaa bbb", &spans, &[], style, 1.0, None, RichLayoutOptions::default());
    assert!(synth_in(&all, 0..3).1.is_some());
    assert!(synth_in(&all, 4..7).0);

    let no_style = ts.layout_rich_styled(
        "aaa bbb",
        &spans,
        &[],
        style,
        1.0,
        None,
        RichLayoutOptions::new().font_synthesis(true, false),
    );
    assert_eq!(synth_in(&no_style, 0..3).1, None);
    assert!(synth_in(&no_style, 4..7).0);

    let no_weight = ts.layout_rich_styled(
        "aaa bbb",
        &spans,
        &[],
        style,
        1.0,
        None,
        RichLayoutOptions::new().font_synthesis(false, true),
    );
    assert!(synth_in(&no_weight, 0..3).1.is_some());
    let (emb, _, sb) = synth_in(&no_weight, 4..7);
    assert!(!emb && !sb);

    // Real variable `slnt` axis remains active when faux oblique synthesis is disabled.
    let slnt_bytes = with_fvar(INTER, &[(*b"slnt", -14.0, 0.0, 0.0)]);
    ts.font_state.fonts.register_fonts(
        FontBlob::from_vec(slnt_bytes),
        Some(FontInfoOverride { family_name: Some("VarSlnt".into()), ..Default::default() }),
    );
    let slnt_layout = ts.layout_rich_styled(
        "aaa",
        &[Span { italic: true, ..Span::new(0, 3) }],
        &[],
        TextStyle::new(14.0, 400.0).family(Family::Named("VarSlnt")),
        1.0,
        None,
        RichLayoutOptions::new().font_synthesis(false, false),
    );
    assert_eq!(synth_in(&slnt_layout, 0..3).1, None);
    assert_eq!(coords_at(&slnt_layout, 0), vec![-16384]);
}
