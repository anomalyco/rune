use std::sync::Arc;

use crate::PositionedItem;
use crate::fonts::blob::FontBlob as Blob;
use rune_core::tok::Family;

use crate::fonts::full_faces::{MAX_FONT_BYTES, Registry};
use crate::*;

static PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");
const GEIST: &[u8] = include_bytes!("../../../../www/public/fonts/geist.ttf");
const GEIST_WOFF2: &[u8] = include_bytes!("../../../../site/public/fonts/geist.woff2");
const FULL: [&[u8]; 3] = [
    include_bytes!("../../../rune/assets/web/Inter-Regular.ttf"),
    include_bytes!("../../../rune/assets/web/Inter-Medium.ttf"),
    include_bytes!("../../../rune/assets/web/Inter-SemiBold.ttf"),
];
const FIRST: [&[u8]; 3] = [
    include_bytes!("../../../rune/assets/web/first/Inter-Regular.ttf"),
    include_bytes!("../../../rune/assets/web/first/Inter-Medium.ttf"),
    include_bytes!("../../../rune/assets/web/first/Inter-SemiBold.ttf"),
];

/// Each glyph's pen position and advance, and whether it's the missing-glyph box.
fn shaped(ts: &mut TextSystem, texts: &[&str]) -> Vec<(u32, u32, bool)> {
    let mut out = Vec::new();
    for text in texts {
        for style in [TextStyle::new(13.0, 400.0), TextStyle::new(15.0, 500.0), TextStyle::new(24.0, 600.0)] {
            let layout = ts.layout_rich(text, &[], style, 2.0, None);
            for line in layout.lines() {
                for item in line.items() {
                    if let PositionedItem::GlyphRun(run) = item {
                        out.extend(run.glyphs().map(|g| (g.x.to_bits(), g.advance.to_bits(), g.id == 0)));
                    }
                }
            }
        }
    }
    out
}

const FIRST_TEXTS: [&str; 5] = [
    "Rune → office “quotes” fi ffl AVAWAY 1/2 ½ €100 ™ — …",
    "Ýüñçø Łódź Čeština Ştefan Øresund Œuvre ß",
    "⌘⇧⌥⌃ ⌫ ⎋ ↩ ⏎ «guillemets» ‹›",
    "Ωμέγα Ελληνικά ΐΰ ϊϋ ς; Άλφα",
    "Привет, мир! Ґанок ЇЄІ Ђорђе Љубљана ЎЏ",
];

/// The cut faces set Latin, Greek and Cyrillic text exactly as the full ones do: same glyphs,
/// kerning and ligatures, at the same positions, none of them missing.
#[test]
fn the_first_cut_sets_latin_greek_and_cyrillic_like_the_full_faces() {
    let mut cut = TextSystem::new(&[FIRST[0], FIRST[1], FIRST[2], PLEX], ("Inter", "IBM Plex Mono"));
    let mut full = TextSystem::new(&[FULL[0], FULL[1], FULL[2], PLEX], ("Inter", "IBM Plex Mono"));
    let (a, b) = (shaped(&mut cut, &FIRST_TEXTS), shaped(&mut full, &FIRST_TEXTS));
    assert!(a.len() > 400);
    assert!(a.iter().all(|g| !g.2), "a glyph is missing from the cut");
    assert_eq!(a, b);
}

/// Swapping the full faces in sets text the cut lacked as the full faces do, and leaves the
/// text the cut had where it was.
#[test]
fn swapping_in_the_full_faces_sets_what_the_cut_lacked() {
    let texts = ["Tiếng Việt ἀρχή Әліппе"];
    let mut full = TextSystem::new(&[FULL[0], FULL[1], FULL[2], PLEX], ("Inter", "IBM Plex Mono"));
    let want = shaped(&mut full, &texts);
    let mut ts = TextSystem::new(&[FIRST[0], FIRST[1], FIRST[2], PLEX], ("Inter", "IBM Plex Mono"));
    assert_ne!(shaped(&mut ts, &texts), want, "the cut has Vietnamese, polytonic Greek or Kazakh");
    let first = shaped(&mut ts, &FIRST_TEXTS);
    ts.swap_faces(&FULL.map(Blob::from_static));
    ts.drop_shaped();
    assert_eq!(shaped(&mut ts, &texts), want);
    assert_eq!(shaped(&mut ts, &FIRST_TEXTS), first);
}

#[test]
fn registry_rejects_empty_oversized_and_invalid_bytes() {
    assert_eq!(MAX_FONT_BYTES, 64 * 1024 * 1024);
    let mut reg = Registry::default();

    assert_eq!(reg.add_with_limit(Arc::from(&[][..]), MAX_FONT_BYTES), (Vec::new(), false));
    assert_eq!(reg.add_with_limit(Arc::from(&b"not a valid font file"[..]), MAX_FONT_BYTES), (Vec::new(), false));
    // Rejects a valid font that exceeds the byte limit by 1 byte, and accepts at the exact limit.
    assert_eq!(reg.add_with_limit(Arc::from(PLEX), PLEX.len() - 1), (Vec::new(), false));
    assert_eq!(reg.faces.len(), 0);

    let (families, added) = reg.add_with_limit(Arc::from(PLEX), PLEX.len());
    assert_eq!(families, vec!["IBM Plex Mono"]);
    assert!(added);
    assert_eq!(reg.faces.len(), 1);
}

#[test]
fn registry_registers_static_and_variable_fonts_and_deduplicates_by_content() {
    let mut reg = Registry::default();
    let (first, added_first) = reg.add_with_limit(Arc::from(PLEX.to_vec()), MAX_FONT_BYTES);
    assert_eq!(first, vec!["IBM Plex Mono"]);
    assert!(added_first);

    // Identical bytes in a distinct allocation return the same family names without duplicating.
    let (dup, added_dup) = reg.add_with_limit(Arc::from(PLEX.to_vec()), MAX_FONT_BYTES);
    assert_eq!(dup, first);
    assert!(!added_dup);
    assert_eq!(reg.faces.len(), 1);

    // Variable font registers cleanly alongside static faces.
    let (var_families, added_var) = reg.add_with_limit(Arc::from(GEIST), MAX_FONT_BYTES);
    assert_eq!(var_families, vec!["Geist"]);
    assert!(added_var);
    assert_eq!(reg.faces.len(), 2);
}

#[test]
fn registry_batch_deduplicates_and_skips_invalid_faces() {
    let mut reg = Registry::default();
    let (names, added) = reg.add_batch_with_limit(
        vec![Vec::new(), b"bad".to_vec(), PLEX.to_vec(), PLEX.to_vec(), GEIST.to_vec()],
        MAX_FONT_BYTES,
    );
    assert_eq!(names, vec!["IBM Plex Mono", "Geist"]);
    assert_eq!(added, 2);
    assert_eq!(reg.faces.len(), 2);

    let (again, added_again) = reg.add_batch_with_limit(vec![PLEX.to_vec(), GEIST.to_vec()], MAX_FONT_BYTES);
    assert_eq!(again, vec!["IBM Plex Mono", "Geist"]);
    assert_eq!(added_again, 0);
    assert_eq!(reg.faces.len(), 2);
}

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn registry_decodes_woff2_deduplicates_and_rejects_oversized_or_corrupt_woff2() {
    let mut reg = Registry::default();
    // Corrupt and oversized WOFF2 inputs are rejected cleanly.
    assert_eq!(reg.add_with_limit(Arc::from(&b"wOF2bad"[..]), MAX_FONT_BYTES), (Vec::new(), false));
    assert_eq!(reg.add_with_limit(Arc::from(GEIST_WOFF2), 1024), (Vec::new(), false));
    assert_eq!(reg.faces.len(), 0);

    // Valid WOFF2 decodes to SFNT and registers its family name.
    let (families, added) = reg.add_with_limit(Arc::from(GEIST_WOFF2), MAX_FONT_BYTES);
    assert_eq!(families, vec!["Geist"]);
    assert!(added);
    assert_eq!(reg.faces.len(), 1);

    // Re-registering the same WOFF2 deduplicates cleanly.
    let (dup, added_dup) = reg.add_with_limit(Arc::from(GEIST_WOFF2), MAX_FONT_BYTES);
    assert_eq!(dup, vec!["Geist"]);
    assert!(!added_dup);
    assert_eq!(reg.faces.len(), 1);
}

#[cfg(not(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn registry_skips_woff2_when_native_woff2_feature_is_disabled() {
    let mut reg = Registry::default();
    assert_eq!(reg.add_with_limit(Arc::from(GEIST_WOFF2), MAX_FONT_BYTES), (Vec::new(), false));
    assert_eq!(reg.faces.len(), 0);
}

#[test]
fn swap_faces_resolves_named_family_and_keeps_rtl_text_shaping() {
    let mut ts = TextSystem::new(&[FULL[0]], ("Inter", "Inter"));
    let style = TextStyle::new(14.0, 400.0).family(Family::Named("IBM Plex Mono"));
    assert_eq!(ts.resolved_family(Family::Named("IBM Plex Mono")).as_deref(), Some("Inter"));
    let before_w = ts.layout_rich("iiiiiiiiii", &[], style, 1.0, None).full_width();

    ts.swap_faces(&[Blob::from_static(PLEX)]);
    ts.drop_shaped();
    assert_eq!(ts.resolved_family(Family::Named("IBM Plex Mono")).as_deref(), Some("IBM Plex Mono"));
    let after_w = ts.layout_rich("iiiiiiiiii", &[], style, 1.0, None).full_width();
    assert!((after_w - before_w).abs() > 10.0, "expected IBM Plex Mono width change: {before_w} -> {after_w}");

    let rtl_layout = ts.layout_rich_with(
        "مرحبا hello 123",
        &[],
        style,
        1.0,
        Some(180.0),
        RichLayoutOptions::new().direction(Direction::Rtl),
    );
    assert!(rtl_layout.width() > 0.0);
}

#[test]
fn registry_add_static_is_zero_copy_and_deduplicates() {
    let mut reg = Registry::default();

    // Rejects empty, corrupt, and oversized static slices.
    assert_eq!(reg.add_static_with_limit(&[], MAX_FONT_BYTES), (Vec::new(), false));
    assert_eq!(reg.add_static_with_limit(b"not a valid font", MAX_FONT_BYTES), (Vec::new(), false));
    assert_eq!(reg.add_static_with_limit(PLEX, PLEX.len() - 1), (Vec::new(), false));
    assert_eq!(reg.faces.len(), 0);

    // Registers raw SFNT `&'static [u8]` directly with zero heap copy.
    let (families, added) = reg.add_static_with_limit(PLEX, MAX_FONT_BYTES);
    assert_eq!(families, vec!["IBM Plex Mono"]);
    assert!(added);
    assert_eq!(reg.faces.len(), 1);
    assert!(
        std::ptr::eq(reg.faces[0].blob.data().as_ptr(), PLEX.as_ptr()),
        "add_static must wrap &'static [u8] directly without copying onto the heap",
    );
    assert_eq!(reg.faces[0].blob.data().len(), PLEX.len());

    // Repeat static call deduplicates in O(1) without adding a second entry.
    let (dup_static, added_dup_static) = reg.add_static_with_limit(PLEX, MAX_FONT_BYTES);
    assert_eq!(dup_static, vec!["IBM Plex Mono"]);
    assert!(!added_dup_static);
    assert_eq!(reg.faces.len(), 1);

    // Owned heap copy of identical bytes deduplicates against the zero-copy static entry.
    let (dup_owned, added_dup_owned) = reg.add_with_limit(Arc::from(PLEX.to_vec()), MAX_FONT_BYTES);
    assert_eq!(dup_owned, vec!["IBM Plex Mono"]);
    assert!(!added_dup_owned);
    assert_eq!(reg.faces.len(), 1);
    assert!(std::ptr::eq(reg.faces[0].blob.data().as_ptr(), PLEX.as_ptr()));

    // Reverse cross-dedup: owned `add_font` first, then `add_static_font` with identical bytes.
    let mut rev = Registry::default();
    let (owned_first, added_owned) = rev.add_with_limit(Arc::from(PLEX.to_vec()), MAX_FONT_BYTES);
    assert_eq!(owned_first, vec!["IBM Plex Mono"]);
    assert!(added_owned);
    let (static_dup, added_static_dup) = rev.add_static_with_limit(PLEX, MAX_FONT_BYTES);
    assert_eq!(static_dup, vec!["IBM Plex Mono"]);
    assert!(!added_static_dup);
    assert_eq!(rev.faces.len(), 1);
}

#[test]
fn swap_faces_preserves_face_weights_ranges_and_populates_own_families() {
    const INTER_REG: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
    const INTER_SEMI: &[u8] = include_bytes!("../../../rune/assets/Inter-SemiBold.ttf");
    const WEIGHTS: [FaceWeights; 2] = [
        FaceWeights { family: "Inter", weight: 400.0, range: (100.0, 599.0) },
        FaceWeights { family: "Inter", weight: 600.0, range: (600.0, 900.0) },
    ];

    let first_run_ptr = |ts: &mut TextSystem, weight: f32| -> *const u8 {
        let style = TextStyle::new(14.0, weight).family(Family::Sans);
        let layout = ts.layout_rich("Hello", &[], style, 1.0, None);
        for line in layout.lines() {
            for item in line.items() {
                if let PositionedItem::GlyphRun(gr) = item {
                    return gr.run().font().blob.as_ref().as_ptr();
                }
            }
        }
        panic!("expected a shaped glyph run");
    };

    // Baseline without FaceWeights overrides: weight 530 snaps up to SemiBold (600).
    let mut plain = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[PLEX])
            .families("Inter", "IBM Plex Mono")
            .system_fonts(false),
    );
    plain.swap_faces_with(
        &[Blob::from_static(INTER_REG), Blob::from_static(INTER_SEMI)],
        &[],
    );
    plain.drop_shaped();
    assert!(
        std::ptr::eq(first_run_ptr(&mut plain, 530.0), INTER_SEMI.as_ptr()),
        "without FaceWeights overrides, weight 530 must select SemiBold (600)",
    );

    // With FaceWeights overrides: runtime swap_faces maps 100..=599 to Regular and 600..=900 to
    // SemiBold, records Inter in fallbacks.own_families, and replaces cleanly without duplicates.
    let mut overridden = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[PLEX])
            .families("Inter", "IBM Plex Mono")
            .system_fonts(false),
    );
    let swapped = overridden.swap_faces_with(
        &[Blob::from_static(INTER_REG), Blob::from_static(INTER_SEMI)],
        &WEIGHTS,
    );
    overridden.drop_shaped();
    let inter_id = overridden.font_state.fonts.family_id("Inter").expect("Inter registered");
    assert_eq!(swapped, vec![inter_id]);
    assert!(
        overridden.font_state.fallbacks.own_families.contains(&inter_id),
        "swap_faces must populate fallbacks.own_families",
    );
    assert!(
        std::ptr::eq(first_run_ptr(&mut overridden, 530.0), INTER_REG.as_ptr()),
        "weight 530 must select Regular (100..=599), not SemiBold (600)",
    );
    assert!(
        std::ptr::eq(first_run_ptr(&mut overridden, 650.0), INTER_SEMI.as_ptr()),
        "weight 650 must select SemiBold (600..=900)",
    );

    // Re-swapping the overridden Regular face replaces it in place with zero duplicate faces.
    overridden.swap_faces_with(&[Blob::from_static(INTER_REG)], &WEIGHTS);
    assert_eq!(
        overridden.font_state.fonts.family(inter_id).unwrap().fonts().len(),
        2,
        "re-swapping an overridden face must replace only its effective weight",
    );

    // Probing in a temporary collection ensures swapping an overridden face (400 -> 599) does NOT
    // remove an unrelated face already living at the native weight (400), and invalid blobs are
    // ignored cleanly.
    let mut collision = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER_REG])
            .families("Inter", "Inter")
            .system_fonts(false),
    );
    let cid = collision.font_state.fonts.family_id("Inter").expect("Inter at native 400");
    assert_eq!(collision.font_state.fonts.family(cid).unwrap().fonts().len(), 1);
    assert!(collision.swap_faces_with(&[Blob::from_static(&b"invalid"[..])], &WEIGHTS).is_empty());
    collision.swap_faces_with(&[Blob::from_static(INTER_REG)], &WEIGHTS);
    assert_eq!(
        collision.font_state.fonts.family(cid).unwrap().fonts().len(),
        2,
        "overridden effective weight (599) must not unregister an existing face at native weight (400)",
    );
}

/// Builds an isolated native `TextSystem` wired like a web build with `embedded-sans` (and
/// optionally `embedded-mono`): app `fonts` registered first, bundled cut-Inter blobs registered
/// via `embedded_inter_blob` whenever the app did not supply `"Inter"`, web slot fallback suffixes
/// (`web_slot_families`), OS system fonts disabled for determinism, and a per-test
/// `EmbeddedInterDemand` latch.
fn web_like_text_system_with(
    fonts: &[&'static [u8]],
    families: (&str, &str),
    embed_mono: bool,
) -> (TextSystem, Arc<crate::fonts::full_faces::EmbeddedInterDemand>) {
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(fonts)
            .bundled_fonts(false)
            .families(families.0, families.1)
            .system_fonts(false),
    );
    let app_supplied_inter = ts
        .font_state.family_aliases
        .resolve_id(&ts.font_state.fonts, "Inter")
        .is_some();
    if !app_supplied_inter {
        for i in 0..crate::fonts::default_fonts::EMBEDDED_INTER_COUNT {
            crate::fonts::face_weights::register_blob_normalized(
                &mut ts.font_state.fonts,
                &mut ts.font_state.family_aliases,
                crate::fonts::default_fonts::embedded_inter_blob(i).clone(),
            );
        }
        ts.font_state.has_embedded_inter = true;
    }
    let (sans, mono) =
        crate::fonts::web_fallback::web_slot_families(families.0, families.1, true, embed_mono);
    ts.sans = sans;
    ts.mono = mono;
    ts.drop_shaped();
    let demand = Arc::new(crate::fonts::full_faces::EmbeddedInterDemand::new());
    ts.font_state.local_embedded_inter = Some(Arc::clone(&demand));
    (ts, demand)
}

fn web_like_text_system(
    fonts: &[&'static [u8]],
    families: (&str, &str),
) -> (TextSystem, Arc<crate::fonts::full_faces::EmbeddedInterDemand>) {
    web_like_text_system_with(fonts, families, true)
}

#[test]
fn embedded_inter_demand_stays_idle_for_custom_primary_with_ascii_and_uncovered_cjk() {
    let (mut ts, demand) = web_like_text_system(&[GEIST, PLEX], ("Geist", "IBM Plex Mono"));
    assert!(ts.font_state.has_embedded_inter);
    assert!(!demand.is_requested());

    let sans = TextStyle::new(14.0, 400.0).family(Family::Sans);
    let mono = TextStyle::new(13.0, 400.0).family(Family::Mono);
    let _ = ts.layout_rich("Hello, Geist! 0123456789", &[], sans, 2.0, None);
    let _ = ts.layout_rich("fn main() { let x = 42; }", &[], mono, 2.0, None);
    assert!(!demand.is_requested(), "ASCII covered by Geist/IBM Plex Mono must not demand Inter");

    // Uncovered CJK falls through to `.notdef` (or `platform_face` on web); the synthetic `", Inter"`
    // tail added by `web_slot_families` must NOT be mistaken for an explicit Inter request.
    let cjk = ts.layout_rich("你好世界", &[], sans, 2.0, None);
    let has_notdef = cjk.lines().any(|line| {
        line.items().any(|item| match item {
            PositionedItem::GlyphRun(gr) => gr.glyphs().any(|g| g.id == 0),
            _ => false,
        })
    });
    assert!(has_notdef, "CJK sample must exercise the uncovered fallback branch");
    assert!(
        !demand.is_requested(),
        "uncovered CJK under custom primary Geist must not latch Inter demand",
    );

    let span_styles = [SpanStyle::new(0, "你好".len()).family("Geist")];
    let _ = ts.layout_rich_styled(
        "你好",
        &[],
        &span_styles,
        sans,
        2.0,
        None,
        RichLayoutOptions::default(),
    );
    assert!(!demand.is_requested());
}

#[test]
fn embedded_inter_demand_latches_when_missing_primary_falls_back_to_cut_inter() {
    // Covered ASCII/Latin/Greek/Cyrillic/punctuation text stays on cut-Inter without fetching.
    let (mut ts, demand) = web_like_text_system_with(&[], ("MissingSans", "MissingMono"), false);
    assert!(ts.font_state.has_embedded_inter);
    assert!(!demand.is_requested());

    let covered = "Hello\n\tcafé Ω Привет € → ⌘";
    let layout = ts.layout_rich(covered, &[], TextStyle::new(14.0, 400.0), 2.0, None);
    let used_cut_inter = layout.lines().any(|line| {
        line.items().any(|item| match item {
            PositionedItem::GlyphRun(gr) => {
                crate::fonts::default_fonts::is_embedded_inter_blob_id(gr.run().font().blob.id())
            }
            _ => false,
        })
    });
    assert!(used_cut_inter, "missing primary sans must resolve to a cached cut-Inter blob");
    assert!(!demand.is_requested(), "text inside web/first subset must not latch full-Inter demand");

    // Polytonic Greek (`U+1F00`) outside `web/first` latches full-Inter demand on the cut-Inter run.
    let _ = ts.layout_rich("Hello \u{1F00}", &[], TextStyle::new(14.0, 400.0), 2.0, None);
    assert!(demand.is_requested(), "uncovered U+1F00 on cut-Inter fallback must latch full-Inter demand");

    // Decomposed combining mark (`U+0301`) is outside `web/first` and must also latch.
    let (mut ts_comb, demand_comb) = web_like_text_system(&[PLEX], ("Inter", "IBM Plex Mono"));
    let _ = ts_comb.layout_rich("Hello\n\tcafé Ω Привет € → ⌘", &[], TextStyle::new(14.0, 400.0), 2.0, None);
    assert!(!demand_comb.is_requested(), "precomposed covered text under Inter must stay idle");
    let _ = ts_comb.layout_rich("e\u{0301}", &[], TextStyle::new(14.0, 400.0), 2.0, None);
    assert!(demand_comb.is_requested(), "combining acute U+0301 outside web/first must latch");
}

#[test]
fn embedded_inter_demand_latches_for_explicit_inter_on_uncovered_vietnamese() {
    // `U+1EBF` (`ế`) is absent from both Geist and cut-Inter (present in full Inter).
    // Case 1: explicit `Family::Named("Geist, Inter")` produces an uncovered `.notdef` run whose
    // font is Geist (NOT cut-Inter), proving the explicit-family fallback check triggers demand.
    let (mut ts, demand) = web_like_text_system(&[GEIST], ("Geist", "Geist"));
    let layout = ts.layout_rich(
        "\u{1EBF}",
        &[],
        TextStyle::new(14.0, 400.0).family(Family::Named("Geist, Inter")),
        2.0,
        None,
    );
    let saw_uncovered_non_inter = layout.lines().any(|line| {
        line.items().any(|item| match item {
            PositionedItem::GlyphRun(gr) => {
                !crate::fonts::default_fonts::is_embedded_inter_blob_id(gr.run().font().blob.id())
                    && gr.glyphs().any(|g| g.id == 0)
            }
            _ => false,
        })
    });
    assert!(saw_uncovered_non_inter, "expected uncovered .notdef run with non-Inter font");
    assert!(
        demand.is_requested(),
        "explicit `Geist, Inter` on uncovered U+1EBF must latch full-Inter demand",
    );

    // Case 2: explicit `Family::Named("Inter")` on uncovered `U+1EBF`.
    let (mut ts2, demand2) = web_like_text_system(&[GEIST], ("Geist", "Geist"));
    let _ = ts2.layout_rich(
        "\u{1EBF}",
        &[],
        TextStyle::new(14.0, 400.0).family(Family::Named("Inter")),
        2.0,
        None,
    );
    assert!(demand2.is_requested(), "explicit `Family::Named(\"Inter\")` on U+1EBF must latch");

    // Case 3: lowercase `SpanFamily::Named("inter")` on uncovered `U+1EBF` inside a Geist run.
    let (mut ts3, demand3) = web_like_text_system(&[GEIST], ("Geist", "Geist"));
    let text = "Hi \u{1EBF}";
    let span_styles = [SpanStyle::new(3, text.len()).family("inter")];
    let _ = ts3.layout_rich_styled(
        text,
        &[],
        &span_styles,
        TextStyle::new(14.0, 400.0),
        2.0,
        None,
        RichLayoutOptions::default(),
    );
    assert!(
        demand3.is_requested(),
        "ASCII case-insensitive `SpanFamily::Named(\"inter\")` on U+1EBF must latch",
    );
}

#[test]
fn embedded_inter_demand_invokes_fetcher_hook_once_for_late_frame2_or_frame1_demand() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Late Frame 2 demand: hook installed after Frame 1 does not fire until Frame 2 uses Inter,
    // and subsequent Inter runs never re-fire the hook.
    let (mut ts, demand) = web_like_text_system(&[GEIST, PLEX], ("Geist", "IBM Plex Mono"));
    let _ = ts.layout_rich("Frame 1 in Geist", &[], TextStyle::new(14.0, 400.0), 2.0, None);
    assert!(!demand.is_requested());

    let calls = Arc::new(AtomicUsize::new(0));
    let hook_calls = Arc::clone(&calls);
    demand.set_fetcher(Arc::new(move || {
        hook_calls.fetch_add(1, Ordering::AcqRel);
    }));
    assert_eq!(calls.load(Ordering::Acquire), 0, "hook must stay idle when Frame 1 never used Inter");

    let inter_style = TextStyle::new(14.0, 400.0).family(Family::Named("Inter"));
    let _ = ts.layout_rich("Frame 2 uses Inter café", &[], inter_style, 2.0, None);
    assert!(!demand.is_requested(), "covered Inter text must not latch full-Inter demand");
    assert_eq!(calls.load(Ordering::Acquire), 0);

    let _ = ts.layout_rich("Frame 2 \u{1EBF} Inter", &[], inter_style, 2.0, None);
    assert!(demand.is_requested());
    assert_eq!(calls.load(Ordering::Acquire), 1, "late Frame 2 uncovered Inter run must invoke hook once");

    let _ = ts.layout_rich("Frame 3 \u{1EBF} Inter again", &[], inter_style, 2.0, None);
    assert_eq!(calls.load(Ordering::Acquire), 1, "subsequent Inter runs must not re-invoke hook");

    // Frame 1 demand before hook installation: installing the post-Frame-1 hook fires it at once.
    let (mut ts2, demand2) = web_like_text_system(&[PLEX], ("Inter", "IBM Plex Mono"));
    let _ = ts2.layout_rich("Frame 1 uses Inter", &[], TextStyle::new(14.0, 400.0), 2.0, None);
    assert!(!demand2.is_requested(), "covered Frame 1 Inter text must not latch");
    let _ = ts2.layout_rich("Frame 1 \u{1EBF} Inter", &[], TextStyle::new(14.0, 400.0), 2.0, None);
    assert!(demand2.is_requested());

    let immediate_calls = Arc::new(AtomicUsize::new(0));
    let immediate_hook = Arc::clone(&immediate_calls);
    demand2.set_fetcher(Arc::new(move || {
        immediate_hook.fetch_add(1, Ordering::AcqRel);
    }));
    assert_eq!(
        immediate_calls.load(Ordering::Acquire),
        1,
        "installing hook after Frame 1 demand latched must fire immediately",
    );
}

#[test]
fn embedded_inter_demand_never_latches_for_app_supplied_inter_or_after_runtime_replacement() {
    // App supplied its own Inter faces at boot: cut-Inter is never registered and demand stays idle.
    let (mut own, own_demand) =
        web_like_text_system(&[FULL[0], FULL[1], FULL[2], PLEX], ("Inter", "IBM Plex Mono"));
    assert!(!own.font_state.has_embedded_inter);
    let _ = own.layout_rich("Hello \u{1EBF} 你好", &[], TextStyle::new(14.0, 400.0), 2.0, None);
    assert!(!own_demand.is_requested(), "app-supplied Inter must never latch embedded-Inter demand");

    // App replaces Inter at runtime before cut-Inter is ever demanded: `has_embedded_inter` clears.
    let (mut replaced, replaced_demand) =
        web_like_text_system(&[GEIST, PLEX], ("Geist", "IBM Plex Mono"));
    assert!(replaced.font_state.has_embedded_inter);
    replaced.swap_faces(&FULL.map(Blob::from_static));
    assert!(
        !replaced.font_state.has_embedded_inter,
        "replacing Inter via runtime faces must clear has_embedded_inter",
    );
    replaced.drop_shaped();
    let _ = replaced.layout_rich(
        "Hello \u{1EBF} 你好",
        &[],
        TextStyle::new(14.0, 400.0).family(Family::Named("Inter")),
        2.0,
        None,
    );
    assert!(
        !replaced_demand.is_requested(),
        "replaced Inter faces must never latch embedded-Inter demand",
    );
}

#[test]
fn embedded_inter_demand_latches_for_explicit_inter_when_plex_covers_vietnamese() {
    // Bundled `IBM Plex Mono` covers `U+1EBF` (`ế`) while cut-Inter does not. Explicit Inter
    // requests must still promote to full Inter even when fallback resolves to `IBM Plex Mono`
    // with `gid != 0` instead of `.notdef` or `platform_face`.
    let (mut ts, demand) = web_like_text_system(&[GEIST, PLEX], ("Geist", "IBM Plex Mono"));
    let layout = ts.layout_rich(
        "\u{1EBF}",
        &[],
        TextStyle::new(14.0, 400.0).family(Family::Named("Inter, IBM Plex Mono")),
        2.0,
        None,
    );
    let resolved_to_plex = layout.lines().any(|line| {
        line.items().any(|item| match item {
            PositionedItem::GlyphRun(gr) => {
                let font = gr.run().font();
                !crate::fonts::default_fonts::is_embedded_inter_blob_id(font.blob.id())
                    && std::ptr::eq(font.blob.as_ref().as_ptr(), PLEX.as_ptr())
                    && gr.glyphs().all(|g| g.id != 0)
            }
            _ => false,
        })
    });
    assert!(
        resolved_to_plex,
        "expected U+1EBF to resolve from bundled IBM Plex Mono (gid != 0) when cut-Inter lacks it",
    );
    assert!(
        demand.is_requested(),
        "explicit Inter falling back to bundled IBM Plex Mono on U+1EBF must latch full-Inter demand",
    );

    // Same regression with default web-like `("Inter", "IBM Plex Mono")` slot and `IBM Plex Mono`
    // registered alongside cut-Inter.
    let (mut default_ts, default_demand) =
        web_like_text_system(&[PLEX], ("Inter", "IBM Plex Mono"));
    let _ = default_ts.layout_rich("\u{1EBF}", &[], TextStyle::new(14.0, 400.0), 2.0, None);
    assert!(
        default_demand.is_requested(),
        "explicit Inter sans slot with IBM Plex Mono present must latch on U+1EBF",
    );

    // Explicit `Family::Named("Geist")` covered by Geist must NOT spuriously latch Inter even when
    // the default sans slot is `"Inter"`.
    let (mut named_geist, named_demand) =
        web_like_text_system(&[GEIST, PLEX], ("Inter", "IBM Plex Mono"));
    let _ = named_geist.layout_rich(
        "Hello Geist",
        &[],
        TextStyle::new(14.0, 400.0).family(Family::Named("Geist")),
        2.0,
        None,
    );
    assert!(
        !named_demand.is_requested(),
        "explicit Family::Named(\"Geist\") covered by Geist must not demand Inter",
    );
}

#[test]
fn decode_owned_face_to_blob_handles_sfnt_limits_and_corrupt_woff2() {
    let (sfnt_hash, sfnt_blob) =
        crate::fonts::full_faces::decode_owned_face_to_blob(GEIST.to_vec(), MAX_FONT_BYTES)
            .expect("valid SFNT wraps directly");
    assert_eq!(sfnt_blob.data(), GEIST);
    assert_ne!(sfnt_hash, 0);
    assert!(crate::fonts::full_faces::decode_owned_face_to_blob(Vec::new(), MAX_FONT_BYTES).is_none());
    assert!(crate::fonts::full_faces::decode_owned_face_to_blob(GEIST.to_vec(), GEIST.len() - 1).is_none());
    assert!(crate::fonts::full_faces::decode_owned_face_to_blob(b"wOF2corrupt".to_vec(), MAX_FONT_BYTES).is_none());
}

#[cfg(any(feature = "woff2", all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn decode_owned_face_to_blob_matches_decoded_woff2_fixture() {
    let expected = crate::decode_woff2(GEIST_WOFF2).expect("GEIST_WOFF2 decodes cleanly");
    let (woff2_hash, woff2_blob) =
        crate::fonts::full_faces::decode_owned_face_to_blob(GEIST_WOFF2.to_vec(), MAX_FONT_BYTES)
            .expect("valid WOFF2 decodes to SFNT blob");
    let (sfnt_hash, sfnt_blob) =
        crate::fonts::full_faces::decode_owned_face_to_blob(expected.clone(), MAX_FONT_BYTES)
            .expect("decoded SFNT wraps directly");
    assert_eq!(woff2_hash, sfnt_hash);
    assert_eq!(woff2_blob.data(), expected.as_slice());
    assert_eq!(woff2_blob.data(), sfnt_blob.data());
}

#[test]
fn embedded_sans_only_with_custom_mono_omits_plex_and_latches_inter_demand() {
    let (mut ts, demand) = web_like_text_system_with(&[GEIST], ("Inter", "Geist"), false);
    assert!(ts.font_state.has_embedded_inter);
    assert!(!demand.is_requested());
    assert!(
        ts.font_state.family_aliases
            .resolve_id(&ts.font_state.fonts, "IBM Plex Mono")
            .is_none(),
        "embedded-sans-only build must not register bundled IBM Plex Mono",
    );
    assert_eq!(ts.sans, "Inter, Inter");
    assert_eq!(ts.mono, "Geist", "embedded-sans-only mono slot must omit IBM Plex Mono fallback");

    // Shaping mono text covered by the custom mono family must not latch Inter demand.
    let mono = TextStyle::new(13.0, 400.0).family(Family::Mono);
    let _ = ts.layout_rich("fn main() { let x = 42; }", &[], mono, 2.0, None);
    assert!(
        !demand.is_requested(),
        "custom mono run must not spuriously demand full Inter",
    );

    // Shaping covered sans text hits bundled cut-Inter without latching full-Inter demand.
    let sans = TextStyle::new(14.0, 400.0).family(Family::Sans);
    let layout = ts.layout_rich("Hello Inter\n\tcafé Ω Привет € → ⌘", &[], sans, 2.0, None);
    let used_cut_inter = layout.lines().any(|line| {
        line.items().any(|item| match item {
            PositionedItem::GlyphRun(gr) => {
                crate::fonts::default_fonts::is_embedded_inter_blob_id(gr.run().font().blob.id())
            }
            _ => false,
        })
    });
    assert!(used_cut_inter, "sans text must shape with bundled cut-Inter");
    assert!(!demand.is_requested(), "covered cut-Inter usage must not latch full-Inter demand");

    let _ = ts.layout_rich("Hello \u{1EBF}", &[], sans, 2.0, None);
    assert!(demand.is_requested(), "uncovered U+1EBF under Inter must latch full-Inter demand");
}
