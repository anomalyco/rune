//! Unit tests for isolating inline monospace spans from prose OpenType font features while
//! preserving features on whole-element monospace styles and explicit `SpanStyle` overrides.

use std::ops::Range;

use parley::{Alignment, PositionedLayoutItem};
use rune_core::tok::TextStyle;

use crate::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn glyph_ids_in(layout: &parley::Layout<Ink>, range: Range<usize>) -> Vec<u32> {
    let mut ids = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let r = run.text_range();
            if r.start < range.end && range.start < r.end {
                for cluster in run.visual_clusters() {
                    let cr = cluster.text_range();
                    if cr.start >= range.start && cr.end <= range.end {
                        ids.extend(cluster.glyphs().map(|g| g.id));
                    }
                }
            }
        }
    }
    ids
}

#[test]
fn prose_opentype_features_do_not_leak_into_inline_mono_spans() {
    // 1. Exact `'cv05' 1` on Inter (where `cv05` substitutes lowercase `l`): prose `l` takes
    //    `cv05=1`, while an inline `Span::mono` run inside the same paragraph keeps default `l`.
    let mut ts_inter = TextSystem::new_local(&[INTER], ("Inter", "Inter"));
    let base = TextStyle::new(16.0, 400.0);
    let plain_l = glyph_ids_in(&ts_inter.layout_rich("l", &[], base, 1.0, None), 0..1);
    let cv05_l = glyph_ids_in(&ts_inter.layout_rich("l", &[], base.features("'cv05' 1"), 1.0, None), 0..1);
    assert_ne!(plain_l, cv05_l, "Inter 'cv05' 1 must change lowercase 'l' glyph ID");

    let text = "plain l code l tail l";
    let code_s = text.find("code l").unwrap();
    let code_e = code_s + "code l".len();
    let layout = ts_inter.layout_rich(
        text,
        &[Span::new(code_s, code_e).mono()],
        base.features("'cv05' 1"),
        1.0,
        None,
    );
    assert_eq!(glyph_ids_in(&layout, 6..7), cv05_l, "leading prose 'l' must keep cv05=1");
    assert_eq!(glyph_ids_in(&layout, code_e - 1..code_e), plain_l, "inline mono 'l' must not inherit prose cv05=1");
    assert_eq!(glyph_ids_in(&layout, text.len() - 1..text.len()), cv05_l, "trailing prose 'l' must keep cv05=1");

    // 2. Cross-font collision on Inter + IBM Plex Mono: `'ss04' 1` alters `l` in Inter and `0` in
    //    IBM Plex Mono. Prose `l` must get Inter's `ss04=1` while inline mono `0` keeps IBM Plex
    //    Mono's default `0`.
    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let inter_plain_l = glyph_ids_in(&ts.layout_rich("l", &[], base, 1.0, None), 0..1);
    let inter_ss04_l = glyph_ids_in(&ts.layout_rich("l", &[], base.features("'ss04' 1"), 1.0, None), 0..1);
    let plex_plain_0 = glyph_ids_in(&ts.layout_rich("0", &[], base.mono(), 1.0, None), 0..1);
    let plex_ss04_0 = glyph_ids_in(&ts.layout_rich("0", &[], base.mono().features("'ss04' 1"), 1.0, None), 0..1);
    assert_ne!(inter_plain_l, inter_ss04_l, "Inter 'ss04' 1 must change 'l'");
    assert_ne!(plex_plain_0, plex_ss04_0, "IBM Plex Mono 'ss04' 1 must change '0'");

    let mixed = "l code0 l";
    let m_start = mixed.find("code0").unwrap();
    let m_end = m_start + "code0".len();
    let mixed_l = ts.layout_rich(
        mixed,
        &[Span::new(m_start, m_end).mono()],
        base.features("'ss04' 1"),
        1.0,
        None,
    );
    assert_eq!(glyph_ids_in(&mixed_l, 0..1), inter_ss04_l);
    assert_eq!(glyph_ids_in(&mixed_l, m_end - 1..m_end), plex_plain_0);
    assert_eq!(glyph_ids_in(&mixed_l, mixed.len() - 1..mixed.len()), inter_ss04_l);

    // 3. Dynamic `TextInput::element_features` on prose must also stay isolated from `Span::mono`.
    let inter_zero = glyph_ids_in(&ts.layout_rich("0", &[], base.features("'zero' 1"), 1.0, None), 0..1);
    let plex_zero = glyph_ids_in(&ts.layout_rich("0", &[], base.mono().features("'zero' 1"), 1.0, None), 0..1);
    assert_ne!(plex_plain_0, plex_zero, "IBM Plex Mono 'zero' 1 must change '0'");

    let elem_feat = [(*b"zero", 1u16)];
    let spans = [Span::new(2, 3).mono()];
    let input = TextInput { element_features: &elem_feat, ..TextInput::plain("0 0", &spans, base) };
    let dyn_l = ts.layout_for_spec(&input, 1.0, None, Alignment::Start);
    assert_eq!(glyph_ids_in(&dyn_l, 0..1), inter_zero, "prose digit must apply element_features");
    assert_eq!(glyph_ids_in(&dyn_l, 2..3), plex_plain_0, "mono span must not inherit prose element_features");

    // 4. `SpanStyle::family(SpanFamily::Mono)` in prose must likewise isolate from prose features.
    let fam_l = ts.layout_rich_styled(
        "0 0",
        &[],
        &[SpanStyle::new(2, 3).family(SpanFamily::Mono)],
        base.features("'zero' 1"),
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(glyph_ids_in(&fam_l, 0..1), inter_zero);
    assert_eq!(glyph_ids_in(&fam_l, 2..3), plex_plain_0);
}

#[test]
fn whole_mono_style_and_explicit_span_features_still_apply() {
    let base = TextStyle::new(16.0, 400.0);

    // 1. A pure-mono text element (`style.mono()`) still applies its own `style.features`, both
    //    with and without an explicit `Span::mono` subrange.
    let mut ts_inter = TextSystem::new_local(&[INTER], ("Inter", "Inter"));
    let plain_l = glyph_ids_in(&ts_inter.layout_rich("l", &[], base.mono(), 1.0, None), 0..1);
    let mono_cv05_l = glyph_ids_in(&ts_inter.layout_rich("l", &[], base.mono().features("'cv05' 1"), 1.0, None), 0..1);
    assert_ne!(plain_l, mono_cv05_l, "pure-mono style must apply its own 'cv05' 1");
    let mono_nested = ts_inter.layout_rich(
        "l l",
        &[Span::new(2, 3).mono()],
        base.mono().features("'cv05' 1"),
        1.0,
        None,
    );
    assert_eq!(glyph_ids_in(&mono_nested, 0..1), mono_cv05_l);
    assert_eq!(glyph_ids_in(&mono_nested, 2..3), mono_cv05_l);

    // 2. An explicit per-span `SpanStyle` feature on a `Span::mono` inside a prose paragraph
    //    applies cleanly without inheriting the prose font's features.
    let mut ts = TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let inter_ss01_3 = glyph_ids_in(&ts.layout_rich("3", &[], base.features("'ss01' 1"), 1.0, None), 0..1);
    let inter_plain_3 = glyph_ids_in(&ts.layout_rich("3", &[], base, 1.0, None), 0..1);
    let inter_zero_0 = glyph_ids_in(&ts.layout_rich("0", &[], base.features("'zero' 1"), 1.0, None), 0..1);
    let plex_plain_a = glyph_ids_in(&ts.layout_rich("a", &[], base.mono(), 1.0, None), 0..1);
    let plex_ss01_a = glyph_ids_in(&ts.layout_rich("a", &[], base.mono().features("'ss01' 1"), 1.0, None), 0..1);
    let plex_plain_0 = glyph_ids_in(&ts.layout_rich("0", &[], base.mono(), 1.0, None), 0..1);
    let plex_zero_0 = glyph_ids_in(&ts.layout_rich("0", &[], base.mono().features("'zero' 1"), 1.0, None), 0..1);
    assert_ne!(inter_plain_3, inter_ss01_3);
    assert_ne!(plex_plain_a, plex_ss01_a);
    assert_ne!(plex_plain_0, plex_zero_0);

    let text = "3 a0 3";
    let exact_span = ts.layout_rich_styled(
        text,
        &[Span::new(2, 4).mono()],
        &[SpanStyle::new(2, 4).feature(*b"zero", 1)],
        base.features("'ss01' 1"),
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(glyph_ids_in(&exact_span, 0..1), inter_ss01_3, "prose keeps ss01=1");
    assert_eq!(glyph_ids_in(&exact_span, 2..3), plex_plain_a, "mono 'a' must not inherit prose ss01=1");
    assert_eq!(glyph_ids_in(&exact_span, 3..4), plex_zero_0, "mono '0' must apply explicit span zero=1");
    assert_eq!(glyph_ids_in(&exact_span, 5..6), inter_ss01_3, "trailing prose keeps ss01=1");

    // 3. A `SpanStyle` feature spanning both prose and an inline `Span::mono` layers onto prose
    //    features outside the mono span while isolating the mono subrange from prose features.
    let wide_text = "30 a0 30";
    let wide = ts.layout_rich_styled(
        wide_text,
        &[Span::new(3, 5).mono()],
        &[SpanStyle::new(0, wide_text.len()).feature(*b"zero", 1)],
        base.features("'ss01' 1"),
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(glyph_ids_in(&wide, 0..1), inter_ss01_3, "leading prose '3' keeps ss01=1");
    assert_eq!(glyph_ids_in(&wide, 1..2), inter_zero_0, "leading prose '0' applies span zero=1");
    assert_eq!(glyph_ids_in(&wide, 3..4), plex_plain_a, "mono 'a' must stay isolated from prose ss01=1");
    assert_eq!(glyph_ids_in(&wide, 4..5), plex_zero_0, "mono '0' applies span zero=1");
    assert_eq!(glyph_ids_in(&wide, 6..7), inter_ss01_3, "trailing prose '3' keeps ss01=1");
    assert_eq!(glyph_ids_in(&wide, 7..8), inter_zero_0, "trailing prose '0' applies span zero=1");
}
