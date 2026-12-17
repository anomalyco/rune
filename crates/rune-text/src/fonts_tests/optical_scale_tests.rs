
use crate::PositionedItem;
use crate::fonts::blob::FontBlob as Blob;
use rune_core::tok::TextStyle;

use crate::fonts::optical_scale::*;
use crate::TextSystem;
use crate::fonts::system_fonts::register_blob;
use crate::fonts_tests::system_fonts::tests::make_test_font;

#[test]
fn sanitize_scale_filters_unity_invalid_and_clamps_extremes() {
    assert_eq!(sanitize_scale(1.0), None);
    assert_eq!(sanitize_scale(1.0005), None);
    assert_eq!(sanitize_scale(0.0), None);
    assert_eq!(sanitize_scale(-1.5), None);
    assert_eq!(sanitize_scale(f32::NAN), None);
    assert_eq!(sanitize_scale(f32::INFINITY), None);
    assert_eq!(sanitize_scale(1.5), Some(1.5));
    assert_eq!(sanitize_scale(1.25), Some(1.25));
    assert_eq!(sanitize_scale(0.2), Some(MIN_SCALE));
    assert_eq!(sanitize_scale(4.0), Some(MAX_SCALE));
}

#[test]
fn recorded_map_characters_scale_resizes_fallback_runs_only() {
    use rune_core::tok::Family;

    use crate::{RichLayoutOptions, SpanFamily, SpanStyle};

    let family = "TestHimalayaOpticalScale";
    let bytes = make_test_font(family, &['\u{0F40}', '\u{0F56}', '\u{0F7C}', '\u{0F51}'], false);
    let blob = Blob::from_vec(bytes);
    record_family_scale(family, 1.5);
    assert_eq!(scale_for_family(family), Some(1.5));
    assert_eq!(scale_for_font(&blob, 0), Some(1.5));

    let mut ts = TextSystem::new_local(&[], ("Inter", "Inter"));
    let ids = register_blob(&mut ts.font_state.fonts, &mut ts.font_state.family_aliases, blob);
    ts.register_symbol_family_ids(ids);

    let text = "Latin \u{0F40}\u{0F56}\u{0F7C}\u{0F51} end";
    let scale = 2.0;
    let base_pt = 12.0;
    let layout = ts.layout_rich(text, &[], TextStyle::new(base_pt, 400.0), scale, None);

    let mut saw_latin = false;
    let mut saw_tibetan = false;
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let slice = &text[run.text_range()];
            if slice.contains("Latin") {
                saw_latin = true;
                assert!(
                    (run.font_size() - base_pt * scale).abs() < 0.05,
                    "Latin run should stay unscaled: got {}",
                    run.font_size()
                );
            } else if slice.contains('\u{0F40}') {
                saw_tibetan = true;
                assert!(
                    (run.font_size() - base_pt * scale * 1.5).abs() < 0.05,
                    "Tibetan fallback run should apply recorded 1.5x MapCharacters scale: got {}",
                    run.font_size()
                );
            }
        }
    }
    assert!(saw_latin && saw_tibetan, "expected both Latin and Tibetan runs");

    // Explicitly choosing the family via `Family::Named` must never apply the fallback scale.
    let tibetan = "\u{0F40}\u{0F56}\u{0F7C}\u{0F51}";
    let explicit_layout = ts.layout_rich(
        tibetan,
        &[],
        TextStyle::new(base_pt, 400.0).family(Family::Named(family)),
        scale,
        None,
    );
    let mut saw_explicit = false;
    for line in explicit_layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            if tibetan[run.text_range()].contains('\u{0F40}') {
                saw_explicit = true;
                assert!(
                    (run.font_size() - base_pt * scale).abs() < 0.05,
                    "explicit Family::Named run must stay unscaled: got {}",
                    run.font_size()
                );
            }
        }
    }
    assert!(saw_explicit, "expected explicit Tibetan run");

    // Mixed fallback + explicit `SpanFamily::Named`: only the fallback word scales.
    let mixed = "\u{0F40}\u{0F56} \u{0F7C}\u{0F51}";
    let second_start = mixed.find('\u{0F7C}').unwrap();
    let span_styles = [SpanStyle::new(second_start, mixed.len()).family(SpanFamily::named(family))];
    let mixed_layout = ts.layout_rich_styled(
        mixed,
        &[],
        &span_styles,
        TextStyle::new(base_pt, 400.0),
        scale,
        None,
        RichLayoutOptions::new(),
    );
    let (mut saw_fb, mut saw_span) = (false, false);
    for line in mixed_layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let slice = &mixed[run.text_range()];
            if slice.contains('\u{0F40}') {
                saw_fb = true;
                assert!(
                    (run.font_size() - base_pt * scale * 1.5).abs() < 0.05,
                    "fallback Tibetan span should scale: got {}",
                    run.font_size()
                );
            } else if slice.contains('\u{0F7C}') {
                saw_span = true;
                assert!(
                    (run.font_size() - base_pt * scale).abs() < 0.05,
                    "explicit SpanFamily::Named run must stay unscaled: got {}",
                    run.font_size()
                );
            }
        }
    }
    assert!(saw_fb && saw_span, "expected both fallback and explicit span runs");

    // Explicitly placing the family in the app's sans slot must also keep it unscaled.
    ts.apply_families(&format!("Inter, {family}"), "Inter");
    let slot_layout = ts.layout_rich(tibetan, &[], TextStyle::new(base_pt, 400.0), scale, None);
    let mut saw_slot = false;
    for line in slot_layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            if tibetan[run.text_range()].contains('\u{0F40}') {
                saw_slot = true;
                assert!(
                    (run.font_size() - base_pt * scale).abs() < 0.05,
                    "app-slot family must stay unscaled: got {}",
                    run.font_size()
                );
            }
        }
    }
    assert!(saw_slot, "expected app-slot Tibetan run");
}

#[test]
fn adjacent_fallback_and_explicit_span_sharing_a_run_never_scales_explicit_span() {
    use crate::{RichLayoutOptions, SpanFamily, SpanStyle};

    let family = "TestHimalayaAdjacentSpanScale";
    let bytes = make_test_font(family, &['\u{0F40}', '\u{0F56}', '\u{0F51}'], false);
    let blob = Blob::from_vec(bytes);
    record_family_scale(family, 1.5);

    let mut ts = TextSystem::new_local(&[], ("Inter", "Inter"));
    let ids = register_blob(&mut ts.font_state.fonts, &mut ts.font_state.family_aliases, blob);
    ts.register_symbol_family_ids(ids);

    // Adjacent Tibetan text with no separating space: initial shaping resolves both halves
    // to `family` in one run, yet only the automatic-fallback half may scale.
    let text = "\u{0F40}\u{0F56}\u{0F51}\u{0F40}";
    let split = "\u{0F40}\u{0F56}".len();
    let scale = 2.0;
    let base_pt = 12.0;

    for (explicit_range, fallback_range) in
        [(split..text.len(), 0..split), (0..split, split..text.len())]
    {
        let span_styles = [SpanStyle::new(explicit_range.start, explicit_range.end)
            .family(SpanFamily::named(family))];
        let layout = ts.layout_rich_styled(
            text,
            &[],
            &span_styles,
            TextStyle::new(base_pt, 400.0),
            scale,
            None,
            RichLayoutOptions::new(),
        );
        let mut explicit_bytes = 0usize;
        let mut fallback_bytes = 0usize;
        for line in layout.lines() {
            for item in line.items() {
                let PositionedItem::GlyphRun(gr) = item else { continue };
                let run = gr.run();
                let r = run.text_range();
                if r.start >= explicit_range.start && r.end <= explicit_range.end {
                    explicit_bytes += r.len();
                    assert!(
                        (run.font_size() - base_pt * scale).abs() < 0.05,
                        "explicit span {explicit_range:?} must never scale: got {} for {r:?}",
                        run.font_size()
                    );
                } else if r.start >= fallback_range.start && r.end <= fallback_range.end {
                    fallback_bytes += r.len();
                    assert!(
                        (run.font_size() - base_pt * scale * 1.5).abs() < 0.05,
                        "adjacent fallback span {fallback_range:?} should scale 1.5x: got {} for {r:?}",
                        run.font_size()
                    );
                } else {
                    panic!(
                        "run {r:?} straddled explicit {explicit_range:?} / fallback {fallback_range:?} boundary"
                    );
                }
            }
        }
        assert_eq!(explicit_bytes, explicit_range.len(), "expected full explicit span coverage");
        assert_eq!(fallback_bytes, fallback_range.len(), "expected full fallback span coverage");
    }
}

#[test]
fn effective_fallback_scale_applies_himalaya_unit_sentinel_only() {
    assert_eq!(effective_fallback_scale("Microsoft Himalaya", 1.0), Some(1.5));
    assert_eq!(effective_fallback_scale("  microsoft himalaya ", 1.0), Some(1.5));
    assert_eq!(effective_fallback_scale("Microsoft Himalaya", 1.25), Some(1.25));
    assert_eq!(effective_fallback_scale("Microsoft Himalaya", 0.0), None);
    assert_eq!(effective_fallback_scale("Microsoft Himalaya", -1.0), None);
    assert_eq!(effective_fallback_scale("Microsoft Himalaya", f32::NAN), None);
    assert_eq!(effective_fallback_scale("Microsoft Himalaya", f32::INFINITY), None);
    assert_eq!(effective_fallback_scale("Arial", 1.0), None);
    assert_eq!(effective_fallback_scale("Arial", 1.3), Some(1.3));
}
