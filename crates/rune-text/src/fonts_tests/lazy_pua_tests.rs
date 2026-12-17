use std::sync::OnceLock;

use crate::fonts::css::FontFamilyName;
use crate::PositionedItem;
use rune_core::tok::{Family, TextStyle};

use crate::fonts::lazy_pua::{
    LazyPuaEffect, LazyPuaEvent, LazyPuaState, append_pua, build_pua_stacks, contains_pua, is_pua,
    pua_ranges, step,
};
use crate::fonts_tests::system_fonts::tests::make_test_font;
use crate::fonts::web_fallback::PLATFORM_FAMILY_NAME;
use crate::layout::span_map::SpanMap;
use crate::{FontConfig, TextSystem};

const INTER_REGULAR: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX_MONO: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn static_pua_font() -> &'static [u8] {
    static BYTES: OnceLock<&'static [u8]> = OnceLock::new();
    BYTES.get_or_init(|| {
        let font = make_test_font(
            "Lazy PUA Test Icons",
            &['\u{E0A0}', '\u{F120}', '\u{F0001}'],
            false,
        );
        Box::leak(font.into_boxed_slice())
    })
}

fn static_pua_subsets() -> (&'static [u8], &'static [u8]) {
    static PAIR: OnceLock<(&'static [u8], &'static [u8])> = OnceLock::new();
    *PAIR.get_or_init(|| {
        let a = make_test_font("Lazy Multi Subset Icons", &['\u{E700}'], false);
        let b = make_test_font("Lazy Multi Subset Icons", &['\u{F120}'], false);
        (Box::leak(a.into_boxed_slice()), Box::leak(b.into_boxed_slice()))
    })
}

fn layout_glyph_runs(
    ts: &mut TextSystem,
    text: &str,
    style: TextStyle,
) -> Vec<(Vec<u32>, *const u8)> {
    let layout = ts.layout_rich(text, &[], style, 1.0, None);
    let mut runs = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            if let PositionedItem::GlyphRun(gr) = item {
                let ids: Vec<u32> = gr.glyphs().map(|g| g.id).collect();
                let ptr = gr.run().font().blob.as_ref().as_ptr();
                runs.push((ids, ptr));
            }
        }
    }
    runs
}

#[test]
fn lazy_pua_state_machine_transitions_and_deduplication() {
    let mut state = LazyPuaState::default();
    assert!(!state.is_pending());
    assert!(!state.has_families());
    assert_eq!(state.pending_len(), 0);

    // Empty slices leave the machine Idle.
    assert_eq!(step(&mut state, LazyPuaEvent::Register(&[&[]])), LazyPuaEffect::None);
    assert!(!state.is_pending());

    // Duplicate static slices deduplicate by (ptr, len).
    assert_eq!(
        step(&mut state, LazyPuaEvent::Register(&[PLEX_MONO, PLEX_MONO])),
        LazyPuaEffect::UpdateMirrors {
            pending: true,
            has_families: false,
            bump_reg_epoch: true,
        },
    );
    assert!(state.is_pending());
    assert_eq!(state.pending_len(), 1);

    // Observing PUA transitions Pending -> Materializing and emits the pending slice list once.
    assert_eq!(
        step(&mut state, LazyPuaEvent::PuaObserved),
        LazyPuaEffect::Materialize(vec![PLEX_MONO]),
    );
    assert!(!state.is_pending());
    assert_eq!(step(&mut state, LazyPuaEvent::PuaObserved), LazyPuaEffect::None);

    // Completing materialization transitions Materializing -> Materialized and publishes mirrors.
    assert_eq!(
        step(
            &mut state,
            LazyPuaEvent::Materialized(vec!["IBM Plex Mono".to_owned(), "IBM Plex Mono".to_owned()]),
        ),
        LazyPuaEffect::UpdateMirrors {
            pending: false,
            has_families: true,
            bump_reg_epoch: false,
        },
    );
    assert_eq!(state.families(), &["IBM Plex Mono".to_owned()]);

    // Re-registering an already-seen slice stays Materialized.
    assert_eq!(step(&mut state, LazyPuaEvent::Register(&[PLEX_MONO])), LazyPuaEffect::None);
    assert!(!state.is_pending());

    // Registering a brand-new slice transitions back to Pending while keeping existing families.
    assert_eq!(
        step(&mut state, LazyPuaEvent::Register(&[INTER_REGULAR])),
        LazyPuaEffect::UpdateMirrors {
            pending: true,
            has_families: true,
            bump_reg_epoch: true,
        },
    );
    assert!(state.is_pending());
    assert_eq!(state.pending_len(), 1);
    assert_eq!(state.families(), &["IBM Plex Mono".to_owned()]);
}

#[test]
fn pua_detection_skips_non_pua_and_noncharacters_and_coalesces_ranges() {
    assert!(!contains_pua(""));
    assert!(!contains_pua("fn main() { println!(\"hello\"); }"));
    assert!(!contains_pua("日本語 中文 한국어"));
    assert!(!contains_pua("🚀 ❤️ ⌘ ⇧ ⏎ αβγ مرحبا"));
    assert!(!is_pua('\u{D7FF}'));
    assert!(!is_pua('\u{F900}'));
    assert!(!is_pua('\u{EFFFF}'));
    // Four plane-end Unicode noncharacters must NOT trigger PUA materialization.
    assert!(!is_pua('\u{FFFFE}'));
    assert!(!is_pua('\u{FFFFF}'));
    assert!(!is_pua('\u{10FFFE}'));
    assert!(!is_pua('\u{10FFFF}'));

    assert!(is_pua('\u{E000}'));
    assert!(is_pua('\u{E0A0}'));
    assert!(is_pua('\u{F120}'));
    assert!(is_pua('\u{F8FF}'));
    assert!(is_pua('\u{F0000}'));
    assert!(is_pua('\u{FFFFD}'));
    assert!(is_pua('\u{100000}'));
    assert!(is_pua('\u{10FFFD}'));

    let text = "ab\u{E0A0}\u{F120}cd\u{F0001}e";
    assert!(contains_pua(text));
    let ranges = pua_ranges(text);
    assert_eq!(ranges.len(), 2);
    assert_eq!(&text[ranges[0].clone()], "\u{E0A0}\u{F120}");
    assert_eq!(&text[ranges[1].clone()], "\u{F0001}");
}

#[test]
fn append_pua_inserts_before_rune_platform_and_skips_case_insensitive_duplicates() {
    let pua = vec!["OpenMono Icons".to_owned(), "Extra Icons".to_owned()];
    let web_base = [
        FontFamilyName::named("Inter"),
        FontFamilyName::named("openmono icons"),
        FontFamilyName::named(PLATFORM_FAMILY_NAME),
    ];
    let combined = append_pua(&web_base, &pua);
    let names: Vec<&str> = combined
        .iter()
        .filter_map(|f| match f {
            FontFamilyName::Named(n) => Some(n.as_ref()),
            FontFamilyName::Generic(_) => None,
        })
        .collect();
    assert_eq!(
        names,
        vec!["Inter", "openmono icons", "Extra Icons", PLATFORM_FAMILY_NAME],
        "PUA families must insert before trailing Rune Platform without duplicating existing entries",
    );

    let only_platform = [FontFamilyName::named(PLATFORM_FAMILY_NAME)];
    let single = ["OpenMono Icons".to_owned()];
    let combined_only = append_pua(&only_platform, &single);
    assert_eq!(
        combined_only,
        vec![
            FontFamilyName::named("OpenMono Icons"),
            FontFamilyName::named(PLATFORM_FAMILY_NAME),
        ],
    );
}

#[test]
fn build_pua_stacks_splits_coalesced_ranges_across_mono_and_overlapping_span_families() {
    let text = "\u{E0A0}\u{F120}\u{E0B0}";
    let b1 = '\u{E0A0}'.len_utf8();
    let b2 = b1 + '\u{F120}'.len_utf8();
    let b3 = text.len();
    let ranges = pua_ranges(text);
    assert_eq!(ranges, vec![0..b3]);

    let pua = vec!["OpenMono Icons".to_owned()];
    let sans = [FontFamilyName::named("Inter")];
    let mono = [FontFamilyName::named("CommitMono")];
    let mono_spans = SpanMap::new([(0..b1, ())]);
    let span_families = vec![
        (b1..b3, vec![FontFamilyName::named("SpanFirst")]),
        (b2..b3, vec![FontFamilyName::named("SpanWinner")]),
    ];

    let (stacks, routed) = build_pua_stacks(
        &ranges,
        &pua,
        &sans,
        &mono,
        true,
        &mono_spans,
        &span_families,
    );
    assert_eq!(routed.len(), 3);
    assert_eq!(routed[0].0, 0..b1);
    assert_eq!(routed[1].0, b1..b2);
    assert_eq!(routed[2].0, b2..b3);
    assert_eq!(stacks[routed[0].1][0], FontFamilyName::named("CommitMono"));
    assert_eq!(stacks[routed[1].1][0], FontFamilyName::named("SpanFirst"));
    assert_eq!(stacks[routed[2].1][0], FontFamilyName::named("SpanWinner"));
    for &(_, idx) in &routed {
        assert_eq!(stacks[idx].last(), Some(&FontFamilyName::named("OpenMono Icons")));
    }
}

#[test]
fn lazy_pua_font_stays_unloaded_for_non_pua_and_materializes_on_first_pua_with_zero_notdef() {
    let pua_bytes = static_pua_font();
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER_REGULAR])
            .families("Inter", "Inter")
            .lazy_pua_fonts(&[pua_bytes])
            .system_fonts(false),
    );
    let style = TextStyle::new(14.0, 400.0);

    // Before any PUA glyph is shaped, the deferred PUA font must remain completely unloaded.
    assert!(ts.font_state.fonts.family_id("Lazy PUA Test Icons").is_none());

    // Shaping ASCII, CJK, and emoji text must NOT materialize the lazy PUA font.
    for sample in [
        "fn main() { let x = 42; }",
        "日本語テキスト 中文测试 한국어",
        "status 🚀 ❤️ ⌘⇧",
    ] {
        let _ = ts.layout_rich(sample, &[], style, 1.0, None);
        assert!(
            ts.font_state.fonts.family_id("Lazy PUA Test Icons").is_none(),
            "lazy PUA font must remain unloaded after shaping non-PUA text {sample:?}",
        );
    }

    // Frame 1 containing PUA glyphs materializes synchronously BEFORE shaping: zero `.notdef`!
    let runs = layout_glyph_runs(&mut ts, "git \u{F120} \u{E0A0} \u{F0001}", style);
    let pua_id = ts
        .font_state.fonts
        .family_id("Lazy PUA Test Icons")
        .expect("lazy PUA font must materialize on first PUA glyph");
    assert!(
        ts.font_state.fallbacks.own_families.contains(&pua_id),
        "materialized lazy PUA font must populate fallbacks.own_families",
    );
    assert!(!runs.is_empty());
    assert!(
        runs.iter().all(|(ids, _)| ids.iter().all(|&gid| gid != 0)),
        "frame 1 with PUA glyphs must render with zero .notdef flash: {runs:?}",
    );
    assert!(
        runs.iter().any(|(_, ptr)| std::ptr::eq(*ptr, pua_bytes.as_ptr())),
        "materialized lazy PUA font must render zero-copy from static bytes",
    );
}

#[test]
fn lazy_pua_multi_subset_faces_register_additively_without_erasing_earlier_subsets() {
    let (subset_a, subset_b) = static_pua_subsets();
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER_REGULAR])
            .families("Inter", "Inter")
            .lazy_pua_fonts(&[subset_a, subset_b])
            .system_fonts(false),
    );
    let style = TextStyle::new(14.0, 400.0);

    let runs = layout_glyph_runs(&mut ts, "\u{E700}\u{F120}", style);
    let fam_id = ts
        .font_state.fonts
        .family_id("Lazy Multi Subset Icons")
        .expect("subset family registered");
    assert_eq!(
        ts.font_state.fonts.family(fam_id).unwrap().fonts().len(),
        2,
        "both deferred subsets sharing family/weight/style must remain registered additively",
    );
    assert!(
        runs.iter().all(|(ids, _)| ids.iter().all(|&gid| gid != 0)),
        "both subset glyphs must resolve with zero .notdef: {runs:?}",
    );
    assert!(runs.iter().any(|(_, ptr)| std::ptr::eq(*ptr, subset_a.as_ptr())));
    assert!(runs.iter().any(|(_, ptr)| std::ptr::eq(*ptr, subset_b.as_ptr())));
}

#[test]
fn lazy_pua_font_resolves_when_named_in_mono_stack_and_zero_copy_preserves_static_ptr() {
    let pua_bytes = static_pua_font();
    let mut ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER_REGULAR, PLEX_MONO])
            .families("Inter", "IBM Plex Mono, Lazy PUA Test Icons")
            .lazy_pua_fonts(&[pua_bytes])
            .system_fonts(false),
    );
    let mono = TextStyle::new(13.0, 400.0).family(Family::Mono);

    let _ = ts.layout_rich("let code = 123;", &[], mono, 1.0, None);
    assert!(ts.font_state.fonts.family_id("Lazy PUA Test Icons").is_none());

    let runs = layout_glyph_runs(&mut ts, "term \u{F120}", mono);
    assert!(ts.font_state.fonts.family_id("Lazy PUA Test Icons").is_some());
    assert!(
        runs.iter().all(|(ids, _)| ids.iter().all(|&gid| gid != 0)),
        "mono stack naming the lazy PUA family must render frame 1 without .notdef: {runs:?}",
    );
    assert!(
        runs.iter().any(|(_, ptr)| std::ptr::eq(*ptr, pua_bytes.as_ptr())),
        "mono stack PUA run must use the static zero-copy font bytes directly",
    );
}