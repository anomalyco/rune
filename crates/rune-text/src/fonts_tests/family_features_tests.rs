//! Unit tests for per-font-family default OpenType features (`TextSystem::set_family_features`,
//! `FontConfig::family_features`, `set_family_features`, and `mix_family_features`).

use std::hash::{Hash, Hasher};
use std::ops::Range;

use crate::{Alignment, PositionedItem};
use rune_core::tok::TextStyle;
use rune_font::{FontRef, name_id};

use crate::fonts_tests::system_fonts::tests::{make_test_font, register_test_font};
use crate::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn font_name_of(font: &crate::engine::ShapedFace) -> String {
    FontRef::from_index(font.blob.as_ref(), font.index)
        .ok()
        .and_then(|f| f.name().ok())
        .and_then(|names| {
            names
                .localized_strings(name_id::TYPO_FAMILY)
                .english_or_first()
                .or_else(|| names.localized_strings(name_id::FAMILY).english_or_first())
                .map(|v| v.to_string())
        })
        .unwrap_or_default()
}

fn glyph_ids_in(layout: &crate::BrokenParagraph, range: Range<usize>) -> Vec<u32> {
    let mut ids = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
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

fn families_covering(layout: &crate::BrokenParagraph, range: Range<usize>) -> Vec<String> {
    let mut out = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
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

    // Lazy ASCII cache key skips hashing `family_features_hash` when empty (`0`), so an empty
    // family-feature map uses the exact unmixed key and non-empty defaults differentiate it.
    let mut ascii_ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER])
            .families("Inter", "Inter")
            .system_fonts(false),
    );
    let no_elem_feats: &[([u8; 4], u16)] = &[];
    let expected_empty_key = {
        let mut h = crate::layout::hash::KeyHasher::default();
        (crate::layout::hash::text_hash("", &[], base, 1.0, None), false, no_elem_feats).hash(&mut h);
        h.finish()
    };
    assert!(ascii_ts.ascii_line(base, 1.0, false).is_some());
    assert!(
        ascii_ts.ascii.contains_key(&expected_empty_key),
        "empty family features must use exact unmixed ASCII cache key",
    );
    assert!(ascii_ts.set_family_features("Inter", "'ss01' 1"));
    assert!(ascii_ts.ascii_line(base, 1.0, false).is_some());
    assert!(
        !ascii_ts.ascii.contains_key(&expected_empty_key),
        "non-empty family features must mix family_features_hash into ASCII cache key",
    );
}

fn minimal_stat_table() -> Vec<u8> {
    let mut t = Vec::with_capacity(20);
    t.extend_from_slice(&1u16.to_be_bytes()); // majorVersion
    t.extend_from_slice(&1u16.to_be_bytes()); // minorVersion
    t.extend_from_slice(&8u16.to_be_bytes()); // designAxisSize
    t.extend_from_slice(&0u16.to_be_bytes()); // designAxisCount
    t.extend_from_slice(&0u32.to_be_bytes()); // designAxesOffset
    t.extend_from_slice(&0u16.to_be_bytes()); // axisValueCount
    t.extend_from_slice(&0u32.to_be_bytes()); // offsetToAxisValueOffsets
    t.extend_from_slice(&2u16.to_be_bytes()); // elidedFallbackNameID
    t
}

fn system_like_trak_table() -> Vec<u8> {
    let sizes: [f32; 5] = [12.0, 13.0, 14.0, 24.0, 28.0];
    let vals: [i16; 5] = [0, -12, -22, 6, 28];
    let fixed = |v: f32| ((v * 65536.0) as i32).to_be_bytes();
    let size_table = 12 + 8 + 8;
    let values = size_table + sizes.len() * 4;
    let mut t = vec![0, 1, 0, 0, 0, 0, 0, 12, 0, 0, 0, 0];
    t.extend_from_slice(&1u16.to_be_bytes());
    t.extend_from_slice(&(sizes.len() as u16).to_be_bytes());
    t.extend_from_slice(&(size_table as u32).to_be_bytes());
    t.extend_from_slice(&fixed(0.0));
    t.extend_from_slice(&0u16.to_be_bytes());
    t.extend_from_slice(&(values as u16).to_be_bytes());
    for s in sizes {
        t.extend_from_slice(&fixed(s));
    }
    for v in vals {
        t.extend_from_slice(&v.to_be_bytes());
    }
    t
}

fn inject_sfnt_tables(base: &[u8], extra: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let num = u16::from_be_bytes([base[4], base[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num + extra.len());
    for rec in base[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        if !extra.iter().any(|(t, _)| *t == tag) {
            tables.push((tag, base[off..off + len].to_vec()));
        }
    }
    for (tag, data) in extra {
        tables.push((*tag, data.clone()));
    }
    tables.sort_by_key(|(tag, _)| *tag);

    let count = tables.len() as u16;
    let mut entry_sel = 0u16;
    while (1u16 << (entry_sel + 1)) <= count {
        entry_sel += 1;
    }
    let search_range = (1u16 << entry_sel) * 16;
    let range_shift = count * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&base[0..4]);
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_sel.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

fn make_trak_test_font(family: &str, codepoints: &[char]) -> Vec<u8> {
    let base = make_test_font(family, codepoints, false);
    let bytes = inject_sfnt_tables(
        &base,
        &[(*b"STAT", minimal_stat_table()), (*b"trak", system_like_trak_table())],
    );
    let face = FontRef::from_index(&bytes, 0).expect("valid synthetic trak font");
    assert!(crate::fonts::trak::Trak::of(&face).is_some(), "synthetic font must expose STAT + trak");
    bytes
}

fn advance_in(layout: &crate::BrokenParagraph, range: Range<usize>) -> f32 {
    let mut adv = 0.0f32;
    for line in layout.lines() {
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            for cluster in gr.run().visual_clusters() {
                let cr = cluster.text_range();
                if cr.start >= range.start && cr.end <= range.end {
                    adv += cluster.advance();
                }
            }
        }
    }
    adv
}

/// Family-level `'trak' 0` is preserved through feature merging and disables AAT/OpenType tracking
/// consistently with style-level `TextStyle::features("'trak' 0")`, while explicit style `'trak' 1`
/// overrides it and fallback runs in other tracked families do not inherit it.
#[test]
fn family_default_trak_zero_disables_tracking_consistently_with_style() {
    let trak_tag = *b"trak";
    let ss01_tag = *b"ss01";
    let merged = crate::fonts::family_features::merge_family_features(&[(*b"trak", 0), (*b"ss01", 1)], &[], None, None, &[]);
    assert_eq!(
        merged,
        vec![crate::engine::Feature::new(trak_tag, 0), crate::engine::Feature::new(ss01_tag, 1)],
        "'trak' must be preserved in merged family defaults",
    );
    let style_override = crate::fonts::family_features::merge_family_features(&[(*b"trak", 0)], &[], Some(true), None, &[]);
    assert_eq!(style_override, vec![crate::engine::Feature::new(trak_tag, 1)]);
    let span_override =
        crate::fonts::family_features::merge_family_features(&[(*b"trak", 0)], &[], Some(true), None, &[(*b"trak", 0)]);
    assert_eq!(span_override, vec![crate::engine::Feature::new(trak_tag, 0)]);
    assert!(!crate::fonts::family_features::resolve_tracked(Some(&[(*b"trak", 0)]), None));
    assert!(crate::fonts::family_features::resolve_tracked(Some(&[(*b"trak", 0)]), Some(true)));
    assert!(!crate::fonts::family_features::resolve_tracked(None, Some(false)));

    let ascii: Vec<char> = (' '..='~').collect();
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER, PLEX])
            .families("TrakPrimary, TrakFallback", "IBM Plex Mono")
            .system_fonts(false),
    );
    register_test_font(&mut ts, make_trak_test_font("TrakPrimary", &ascii));
    register_test_font(&mut ts, make_trak_test_font("TrakFallback", &['\u{2605}']));

    let style = TextStyle::new(14.0, 400.0);
    let sample = "Hello World";
    let tracked_1x = ts.layout_rich(sample, &[], style, 1.0, None).full_width();
    let style_untracked_1x = ts.layout_rich(sample, &[], style.features("'trak' 0"), 1.0, None).full_width();
    let style_untracked_2x =
        ts.layout_rich(sample, &[], style.features("'trak' 0"), 2.0, None).full_width() / 2.0;
    assert!(
        (style_untracked_1x - tracked_1x).abs() > 1.0,
        "synthetic trak font must differ with 'trak' 0 ({tracked_1x:.3} vs {style_untracked_1x:.3})",
    );

    let mixed = "Hi \u{2605}\u{2605}\u{2605}\u{2605}\u{2605}";
    let star_start = "Hi ".len();
    let mixed_tracked = ts.layout_rich(mixed, &[], style, 1.0, None);
    let mixed_style_untracked = ts.layout_rich(mixed, &[], style.features("'trak' 0"), 1.0, None);
    let star_tracked_adv = advance_in(&mixed_tracked, star_start..mixed.len());
    let star_untracked_adv = advance_in(&mixed_style_untracked, star_start..mixed.len());
    let hi_untracked_adv = advance_in(&mixed_style_untracked, 0..star_start);
    assert!(
        (star_untracked_adv - star_tracked_adv).abs() > 0.5,
        "fallback trak font must differ with 'trak' 0 ({star_tracked_adv:.3} vs {star_untracked_adv:.3})",
    );

    assert!(ts.set_family_features("TrakPrimary", "'trak' 0"));
    let fam_untracked_1x = ts.layout_rich(sample, &[], style, 1.0, None).full_width();
    let fam_untracked_2x = ts.layout_rich(sample, &[], style, 2.0, None).full_width() / 2.0;
    assert!(
        (fam_untracked_1x - style_untracked_1x).abs() < 0.05,
        "family 'trak' 0 must match style 'trak' 0 at 1x ({fam_untracked_1x:.3} vs {style_untracked_1x:.3})",
    );
    assert!(
        (fam_untracked_2x - style_untracked_2x).abs() < 0.05,
        "family 'trak' 0 must match style 'trak' 0 at 2x ({fam_untracked_2x:.3} vs {style_untracked_2x:.3})",
    );

    let style_reenabled = ts.layout_rich(sample, &[], style.features("'trak' 1"), 1.0, None).full_width();
    assert!(
        (style_reenabled - tracked_1x).abs() < 0.05,
        "style 'trak' 1 must override family 'trak' 0 ({style_reenabled:.3} vs {tracked_1x:.3})",
    );

    let mixed_fam = ts.layout_rich(mixed, &[], style, 1.0, None);
    assert_eq!(families_covering(&mixed_fam, 0..star_start), vec!["TrakPrimary"]);
    assert_eq!(families_covering(&mixed_fam, star_start..mixed.len()), vec!["TrakFallback"]);
    let hi_fam_adv = advance_in(&mixed_fam, 0..star_start);
    let star_fam_adv = advance_in(&mixed_fam, star_start..mixed.len());
    assert!(
        (hi_fam_adv - hi_untracked_adv).abs() < 0.05,
        "TrakPrimary run must honor its own 'trak' 0 ({hi_fam_adv:.3} vs {hi_untracked_adv:.3})",
    );
    assert!(
        (star_fam_adv - star_tracked_adv).abs() < 0.05,
        "TrakFallback run must not inherit TrakPrimary's 'trak' 0 ({star_fam_adv:.3} vs {star_tracked_adv:.3})",
    );
}

/// Family A defaults (`Inter` -> `ss01=1, zero=1`) never attach to routed emoji or fallback
/// system/script runs in the same paragraph: `face_family_features` returns `None` for those faces
/// and `family_feature_overrides` strips Family A's predicted defaults off their ranges while
/// preserving explicit style features.
#[test]
fn family_defaults_do_not_attach_to_emoji_or_system_fallback_runs() {
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER, PLEX])
            .families("Inter", "IBM Plex Mono")
            .family_features("Inter", "'ss01' 1, 'zero' 1")
            .system_fonts(false),
    );
    register_test_font(&mut ts, make_test_font("TestEmoji", &['\u{1F680}'], true));
    register_test_font(&mut ts, make_test_font("SystemFallback", &['\u{6F22}'], false));
    ts.apply_emoji_family(Some("TestEmoji"));
    assert!(ts.set_script_fallback(*b"Hani", "SystemFallback"));

    let base = TextStyle::new(16.0, 400.0);
    let inter_plain_3 = glyph_ids_in(&ts.layout_rich("3", &[], base.features("'ss01' 0"), 1.0, None), 0..1);
    let inter_ss01_3 = glyph_ids_in(&ts.layout_rich("3", &[], base.features("'ss01' 1"), 1.0, None), 0..1);
    let inter_zero_0 = glyph_ids_in(&ts.layout_rich("0", &[], base.features("'zero' 1"), 1.0, None), 0..1);
    assert_ne!(inter_plain_3, inter_ss01_3);

    let text = "30 \u{1F680} \u{6F22} 30";
    let emoji_start = "30 ".len();
    let emoji_end = emoji_start + "\u{1F680}".len();
    let cjk_start = emoji_end + " ".len();
    let cjk_end = cjk_start + "\u{6F22}".len();
    let tail_start = cjk_end + " ".len();

    let layout = ts.layout_rich(text, &[], base, 1.0, None);
    assert_eq!(families_covering(&layout, 0..3), vec!["Inter"]);
    assert_eq!(families_covering(&layout, emoji_start..emoji_end), vec!["TestEmoji"]);
    assert_eq!(families_covering(&layout, cjk_start..cjk_end), vec!["SystemFallback"]);
    assert_eq!(families_covering(&layout, tail_start..text.len()), vec!["Inter"]);
    assert_eq!(glyph_ids_in(&layout, 0..1), inter_ss01_3);
    assert_eq!(glyph_ids_in(&layout, 1..2), inter_zero_0);
    assert_eq!(glyph_ids_in(&layout, tail_start..tail_start + 1), inter_ss01_3);
    assert_eq!(glyph_ids_in(&layout, tail_start + 1..tail_start + 2), inter_zero_0);

    let mut saw_emoji = false;
    let mut saw_fallback = false;
    for line in layout.lines() {
        for run in line.runs() {
            let r = run.text_range();
            if r.start < emoji_end && emoji_start < r.end {
                saw_emoji = true;
                assert!(
                    ts.face_family_features(&run.font().blob, run.font().index).is_none(),
                    "emoji fallback face must not match Inter defaults",
                );
            }
            if r.start < cjk_end && cjk_start < r.end {
                saw_fallback = true;
                assert!(
                    ts.face_family_features(&run.font().blob, run.font().index).is_none(),
                    "system fallback face must not match Inter defaults",
                );
            }
        }
    }
    assert!(saw_emoji && saw_fallback);

    let predicted = ts.primary_family_features(base.family, base.weight, base.italic);
    assert_eq!(predicted.as_deref(), Some(&[(*b"ss01", 1), (*b"zero", 1)][..]));

    let overrides = ts.family_feature_overrides(
        &layout,
        text,
        false,
        &crate::layout::span_map::SpanMap::empty(),
        &[],
        &[],
        None,
        &[],
        predicted.as_deref(),
    );
    let emoji_ov = overrides
        .iter()
        .find(|ov| ov.range.start <= emoji_start && emoji_end <= ov.range.end)
        .expect("emoji fallback run must receive an override stripping Inter defaults");
    assert!(
        emoji_ov.features.is_empty(),
        "emoji fallback run must not inherit Inter defaults: {:?}",
        emoji_ov.features,
    );
    let fallback_ov = overrides
        .iter()
        .find(|ov| ov.range.start <= cjk_start && cjk_end <= ov.range.end)
        .expect("system fallback run must receive an override stripping Inter defaults");
    assert!(
        fallback_ov.features.is_empty(),
        "system fallback run must not inherit Inter defaults: {:?}",
        fallback_ov.features,
    );
    assert!(
        !overrides.iter().any(|ov| ov.range.start < 2 && 0 < ov.range.end),
        "leading Inter run must not be overridden",
    );
    assert!(
        !overrides.iter().any(|ov| ov.range.start < text.len() && tail_start < ov.range.end),
        "trailing Inter run must not be overridden",
    );

    let tnum = [crate::engine::Feature::new(*b"tnum", 1)];
    let styled_overrides = ts.family_feature_overrides(
        &layout,
        text,
        false,
        &crate::layout::span_map::SpanMap::empty(),
        &[],
        &tnum,
        None,
        &[],
        predicted.as_deref(),
    );
    for (label, start, end) in [("emoji", emoji_start, emoji_end), ("system fallback", cjk_start, cjk_end)] {
        let ov = styled_overrides
            .iter()
            .find(|ov| ov.range.start <= start && end <= ov.range.end)
            .unwrap_or_else(|| panic!("{label} run must receive styled override"));
        assert_eq!(
            ov.features, tnum,
            "{label} run must preserve explicit style features without inheriting Inter defaults",
        );
    }
}