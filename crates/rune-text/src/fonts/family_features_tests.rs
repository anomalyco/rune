//! Unit tests for per-font-family default OpenType features (`TextSystem::set_family_features`,
//! `FontConfig::family_features`, `set_family_features`, and `mix_family_features`).

use std::ops::Range;

use parley::{Alignment, PositionedLayoutItem};
use rune_core::tok::TextStyle;
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider};

use crate::fonts::system_fonts::tests::{make_test_font, register_test_font};
use crate::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn font_name_of(font: &parley::FontData) -> String {
    FontRef::from_index(font.data.as_ref(), font.index)
        .ok()
        .and_then(|f| {
            f.localized_strings(StringId::TYPOGRAPHIC_FAMILY_NAME)
                .english_or_first()
                .or_else(|| f.localized_strings(StringId::FAMILY_NAME).english_or_first())
                .map(|v| v.to_string())
        })
        .unwrap_or_default()
}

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

fn families_covering(layout: &parley::Layout<Ink>, range: Range<usize>) -> Vec<String> {
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let r = run.text_range();
            if r.start < range.end && range.start < r.end {
                let fam = font_name_of(run.font());
                if !out.contains(&fam) {
                    out.push(fam);
                }
            }
        }
    }
    out
}

/// Family A defaults (`ss01=1`, `zero=1`) apply to runs resolved to Family A (`Inter`), while
/// fallback runs resolved to Family B (`IBM Plex Mono`) in the same mixed-script/fallback
/// paragraph never inherit Family A's defaults.
#[test]
fn family_defaults_apply_only_to_resolved_family_and_never_leak_to_fallbacks() {
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER, PLEX])
            .families("Inter", "IBM Plex Mono")
            .system_fonts(false),
    );
    let base = TextStyle::new(16.0, 400.0);

    // Baseline reference glyph IDs for both fonts.
    let inter_plain_3 = glyph_ids_in(&ts.layout_rich("3", &[], base, 1.0, None), 0..1);
    let inter_ss01_3 =
        glyph_ids_in(&ts.layout_rich("3", &[], base.features("'ss01' 1"), 1.0, None), 0..1);
    let inter_plain_0 = glyph_ids_in(&ts.layout_rich("0", &[], base, 1.0, None), 0..1);
    let inter_zero_0 =
        glyph_ids_in(&ts.layout_rich("0", &[], base.features("'zero' 1"), 1.0, None), 0..1);
    let plex_plain_a = glyph_ids_in(&ts.layout_rich("a", &[], base.mono(), 1.0, None), 0..1);
    let plex_ss01_a =
        glyph_ids_in(&ts.layout_rich("a", &[], base.mono().features("'ss01' 1"), 1.0, None), 0..1);
    let plex_plain_0 = glyph_ids_in(&ts.layout_rich("0", &[], base.mono(), 1.0, None), 0..1);
    let plex_zero_0 =
        glyph_ids_in(&ts.layout_rich("0", &[], base.mono().features("'zero' 1"), 1.0, None), 0..1);
    assert_ne!(inter_plain_3, inter_ss01_3, "Inter ss01=1 must alter '3'");
    assert_ne!(inter_plain_0, inter_zero_0, "Inter zero=1 must alter '0'");
    assert_ne!(plex_plain_a, plex_ss01_a, "IBM Plex Mono ss01=1 must alter 'a'");
    assert_ne!(plex_plain_0, plex_zero_0, "IBM Plex Mono zero=1 must alter '0'");

    // 1. Register `ss01=1, zero=1` on Inter only.
    assert!(ts.set_family_features("Inter", "'ss01' 1, 'zero' 1"));
    assert!(!ts.set_family_features("  inter  ", "'ss01' 1, 'zero' 1"), "duplicate set is a no-op");
    assert_eq!(ts.family_features("INTER"), &[(*b"ss01", 1), (*b"zero", 1)]);

    let inter_only = ts.layout_rich("30", &[], base, 1.0, None);
    assert_eq!(families_covering(&inter_only, 0..2), vec!["Inter"]);
    assert_eq!(glyph_ids_in(&inter_only, 0..1), inter_ss01_3, "Inter '3' gets ss01=1");
    assert_eq!(glyph_ids_in(&inter_only, 1..2), inter_zero_0, "Inter '0' gets zero=1");

    // 2. Mixed paragraph with Inter + IBM Plex Mono (inline mono and SpanFamily::Named):
    //    Inter runs get `ss01=1, zero=1`; IBM Plex Mono runs keep plain `'a'` and `'0'`.
    let mixed_span = ts.layout_rich_styled(
        "30 a0 30",
        &[],
        &[SpanStyle::new(3, 5).family("IBM Plex Mono")],
        base,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(families_covering(&mixed_span, 0..3), vec!["Inter"]);
    assert_eq!(families_covering(&mixed_span, 3..5), vec!["IBM Plex Mono"]);
    assert_eq!(families_covering(&mixed_span, 5..8), vec!["Inter"]);
    assert_eq!(glyph_ids_in(&mixed_span, 0..1), inter_ss01_3);
    assert_eq!(glyph_ids_in(&mixed_span, 1..2), inter_zero_0);
    assert_eq!(glyph_ids_in(&mixed_span, 3..4), plex_plain_a, "IBM Plex Mono 'a' must not inherit Inter ss01=1");
    assert_eq!(glyph_ids_in(&mixed_span, 4..5), plex_plain_0, "IBM Plex Mono '0' must not inherit Inter zero=1");
    assert_eq!(glyph_ids_in(&mixed_span, 6..7), inter_ss01_3);
    assert_eq!(glyph_ids_in(&mixed_span, 7..8), inter_zero_0);

    // 3. True automatic cmap fallback (no spans!) in a single mixed-script paragraph:
    //    Primary font `LatinOnly` covers only `'H'`, `'i'`, `' '` and has default `ss01=1, zero=1`.
    //    `IBM Plex Mono` is the fallback font in the same stack and has NO defaults.
    //    Even though Pass 1 predicts `LatinOnly`'s defaults for the whole paragraph, the fallback
    //    run `"a0"` resolved to `IBM Plex Mono` must NOT inherit `ss01=1` or `zero=1`.
    let mut fallback_ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[PLEX])
            .families("LatinOnly, IBM Plex Mono", "IBM Plex Mono")
            .family_features("LatinOnly", "'ss01' 1, 'zero' 1")
            .system_fonts(false),
    );
    let latin_only = make_test_font("LatinOnly", &['H', 'i', ' '], false);
    register_test_font(&mut fallback_ts, latin_only);

    let fallback_layout = fallback_ts.layout_rich("Hi a0", &[], base, 1.0, None);
    assert_eq!(families_covering(&fallback_layout, 0..3), vec!["LatinOnly"]);
    assert_eq!(families_covering(&fallback_layout, 3..5), vec!["IBM Plex Mono"]);
    assert_eq!(
        glyph_ids_in(&fallback_layout, 3..4),
        plex_plain_a,
        "fallback run in Family B must not inherit Family A's ss01=1",
    );
    assert_eq!(
        glyph_ids_in(&fallback_layout, 4..5),
        plex_plain_0,
        "fallback run in Family B must not inherit Family A's zero=1",
    );

    // 4. Conversely, registering a default on fallback Family B (`IBM Plex Mono`) applies ONLY
    //    to the fallback run resolved to Family B!
    assert!(fallback_ts.set_family_features("IBM Plex Mono", "'ss01' 1"));
    let fallback_own = fallback_ts.layout_rich("Hi a0", &[], base, 1.0, None);
    assert_eq!(glyph_ids_in(&fallback_own, 3..4), plex_ss01_a, "fallback run gets its own family default ss01=1");
    assert_eq!(glyph_ids_in(&fallback_own, 4..5), plex_plain_0, "fallback run still does not inherit Family A's zero=1");

    // 5. Switching sans family via `set_families` away from Inter prevents Inter's defaults from
    //    reaching the newly selected family.
    assert!(ts.set_families("IBM Plex Mono", "IBM Plex Mono"));
    let switched = ts.layout_rich("a0", &[], base, 1.0, None);
    assert_eq!(families_covering(&switched, 0..2), vec!["IBM Plex Mono"]);
    assert_eq!(glyph_ids_in(&switched, 0..1), plex_plain_a);
    assert_eq!(glyph_ids_in(&switched, 1..2), plex_plain_0);
}

/// Explicit span (`SpanStyle::feature`), element (`element_features`), and style
/// (`TextStyle::features`) tags override the resolved family's default for the same 4-byte tag
/// while preserving other default tags on that family.
#[test]
fn explicit_span_and_element_features_override_family_defaults() {
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER, PLEX])
            .families("Inter", "IBM Plex Mono")
            .family_features("Inter", "'ss01' 1, 'zero' 1")
            .system_fonts(false),
    );
    let base = TextStyle::new(16.0, 400.0);

    let plain_3 = glyph_ids_in(&ts.layout_rich("3", &[], base.features("'ss01' 0"), 1.0, None), 0..1);
    let ss01_3 = glyph_ids_in(&ts.layout_rich("3", &[], base, 1.0, None), 0..1);
    let zero_0 = glyph_ids_in(&ts.layout_rich("0", &[], base, 1.0, None), 0..1);
    assert_ne!(plain_3, ss01_3);

    // 1. Span overrides `ss01=0` on `"30"` (`0..2`), leaving trailing `"30"` (`3..5`) at Inter's
    //    default `ss01=1, zero=1`, and keeping `zero=1` active inside the overridden span!
    let span_layout = ts.layout_rich_styled(
        "30 30",
        &[],
        &[SpanStyle::new(0, 2).feature(*b"ss01", 0)],
        base,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    assert_eq!(glyph_ids_in(&span_layout, 0..1), plain_3, "explicit span ss01=0 overrides family default ss01=1");
    assert_eq!(glyph_ids_in(&span_layout, 1..2), zero_0, "family default zero=1 remains active inside span");
    assert_eq!(glyph_ids_in(&span_layout, 3..4), ss01_3, "unspanned '3' keeps family default ss01=1");
    assert_eq!(glyph_ids_in(&span_layout, 4..5), zero_0, "unspanned '0' keeps family default zero=1");

    // 2. Dynamic element features (`element_features`) override `ss01=0` while preserving `zero=1`.
    let elem_feats = [(*b"ss01", 0u16)];
    let input = TextInput { element_features: &elem_feats, ..TextInput::plain("30", &[], base) };
    let elem_layout = ts.layout_for_spec(&input, 1.0, None, Alignment::Start);
    assert_eq!(glyph_ids_in(&elem_layout, 0..1), plain_3, "element ss01=0 overrides family default");
    assert_eq!(glyph_ids_in(&elem_layout, 1..2), zero_0, "family default zero=1 remains active");
}

/// Cache keys (`mix_family_features`), `text_epoch`, `font_epoch`, and cached layouts distinguish
/// changed per-family defaults while empty maps leave plain keys bit-identical.
#[test]
fn family_feature_cache_keys_and_epochs_invalidate_on_change() {
    let base = TextStyle::new(16.0, 400.0);
    let k0 = shape_key("30", &[], base, 1.0, false, &[]);
    let empty = FamilyFeatureMap::new();
    assert_eq!(mix_family_features(k0, &empty), k0, "empty family feature map keeps shape_key bit-identical");

    let map_a = build_family_feature_map([("Inter", "'ss01' 1")]);
    let map_b = build_family_feature_map([("Inter", "'ss01' 1, 'zero' 1")]);
    let map_c = build_family_feature_map([("Inter", "'ss01' 0")]);
    let ka = mix_family_features(k0, &map_a);
    let kb = mix_family_features(k0, &map_b);
    let kc = mix_family_features(k0, &map_c);
    assert_ne!(ka, k0);
    assert_ne!(ka, kb);
    assert_ne!(ka, kc);
    assert_ne!(kb, kc);

    // Mutating defaults on a TextSystem bumps `text_epoch()` and re-shapes cached text.
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER])
            .families("Inter", "Inter")
            .system_fonts(false),
    );
    let l0 = ts.layout_rich("30", &[], base, 1.0, None);
    let g0_3 = glyph_ids_in(&l0, 0..1);
    let g0_0 = glyph_ids_in(&l0, 1..2);
    let ep0 = ts.text_epoch();

    assert!(ts.set_family_features("Inter", "'ss01' 1, 'zero' 1"));
    let ep1 = ts.text_epoch();
    assert_ne!(ep0, ep1, "setting family features must advance text_epoch");

    let l1 = ts.layout_rich("30", &[], base, 1.0, None);
    assert_ne!(glyph_ids_in(&l1, 0..1), g0_3, "cached layout must re-shape with ss01=1");
    assert_ne!(glyph_ids_in(&l1, 1..2), g0_0, "cached layout must re-shape with zero=1");

    assert!(ts.clear_family_features("Inter"));
    assert_ne!(ts.text_epoch(), ep1, "clearing family features must advance text_epoch");
    let l2 = ts.layout_rich("30", &[], base, 1.0, None);
    assert_eq!(glyph_ids_in(&l2, 0..1), g0_3);
    assert_eq!(glyph_ids_in(&l2, 1..2), g0_0);

    // Thread-local `set_family_features` advances `font_epoch()` and syncs non-isolated systems.
    let _guard = with_families("Inter", "Inter");
    clear_family_features();
    let fe0 = font_epoch();
    set_family_features("Inter", "'ss01' 1");
    let fe1 = font_epoch();
    assert_ne!(fe0, fe1, "thread-local set_family_features must advance font_epoch");
    clear_family_features();
    assert_ne!(font_epoch(), fe1, "clear_family_features must advance font_epoch");
}