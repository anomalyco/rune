use std::sync::OnceLock;

use parley::PositionedLayoutItem;
use rune_core::tok::{Family, TextStyle};

use super::{
    LazyPuaEffect, LazyPuaEvent, LazyPuaState, contains_pua, is_pua, pua_ranges, step,
};
use crate::fonts::system_fonts::tests::make_test_font;
use crate::{FontConfig, TextSystem};

const INTER_REGULAR: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX_MONO: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn static_pua_font() -> &'static [u8] {
    static BYTES: OnceLock<&'static [u8]> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let font = make_test_font(
            "Lazy PUA Test Icons",
            &['\u{E0A0}', '\u{F120}', '\u{F0001}'],
            false,
        );
        Box::leak(font.into_boxed_slice())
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
            if let PositionedLayoutItem::GlyphRun(gr) = item {
                let ids: Vec<u32> = gr.glyphs().map(|g| g.id).collect();
                let ptr = gr.run().font().data.as_ref().as_ptr();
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
        LazyPuaEffect::PendingChanged(true),
    );
    assert!(state.is_pending());
    assert_eq!(state.pending_len(), 1);

    // Observing PUA transitions Pending -> Materialized and emits the pending slice list once.
    assert_eq!(
        step(&mut state, LazyPuaEvent::PuaObserved),
        LazyPuaEffect::Materialize(vec![PLEX_MONO]),
    );
    assert!(!state.is_pending());
    assert_eq!(step(&mut state, LazyPuaEvent::PuaObserved), LazyPuaEffect::None);

    // Completing materialization records deduplicated family names.
    assert_eq!(
        step(
            &mut state,
            LazyPuaEvent::Materialized(vec!["IBM Plex Mono".to_owned(), "IBM Plex Mono".to_owned()]),
        ),
        LazyPuaEffect::FamiliesUpdated { has_families: true },
    );
    assert_eq!(state.families(), &["IBM Plex Mono".to_owned()]);

    // Re-registering an already-seen slice stays Materialized.
    assert_eq!(step(&mut state, LazyPuaEvent::Register(&[PLEX_MONO])), LazyPuaEffect::None);
    assert!(!state.is_pending());

    // Registering a brand-new slice transitions back to Pending while keeping existing families.
    assert_eq!(
        step(&mut state, LazyPuaEvent::Register(&[INTER_REGULAR])),
        LazyPuaEffect::PendingChanged(true),
    );
    assert!(state.is_pending());
    assert_eq!(state.pending_len(), 1);
    assert_eq!(state.families(), &["IBM Plex Mono".to_owned()]);
}

#[test]
fn pua_detection_skips_non_pua_and_coalesces_bmp_and_supplementary_ranges() {
    assert!(!contains_pua(""));
    assert!(!contains_pua("fn main() { println!(\"hello\"); }"));
    assert!(!contains_pua("日本語 中文 한국어"));
    assert!(!contains_pua("🚀 ❤️ ⌘ ⇧ ⏎ αβγ مرحبا"));
    assert!(!is_pua('\u{D7FF}'));
    assert!(!is_pua('\u{F900}'));
    assert!(!is_pua('\u{EFFFF}'));

    assert!(is_pua('\u{E000}'));
    assert!(is_pua('\u{E0A0}'));
    assert!(is_pua('\u{F120}'));
    assert!(is_pua('\u{F8FF}'));
    assert!(is_pua('\u{F0000}'));
    assert!(is_pua('\u{10FFFF}'));

    let text = "ab\u{E0A0}\u{F120}cd\u{F0001}e";
    assert!(contains_pua(text));
    let ranges = pua_ranges(text);
    assert_eq!(ranges.len(), 2);
    assert_eq!(&text[ranges[0].clone()], "\u{E0A0}\u{F120}");
    assert_eq!(&text[ranges[1].clone()], "\u{F0001}");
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
    assert!(ts.font_cx.collection.family_id("Lazy PUA Test Icons").is_none());

    // Shaping ASCII, CJK, and emoji text must NOT materialize the lazy PUA font.
    for sample in [
        "fn main() { let x = 42; }",
        "日本語テキスト 中文测试 한국어",
        "status 🚀 ❤️ ⌘⇧",
    ] {
        let _ = ts.layout_rich(sample, &[], style, 1.0, None);
        assert!(
            ts.font_cx.collection.family_id("Lazy PUA Test Icons").is_none(),
            "lazy PUA font must remain unloaded after shaping non-PUA text {sample:?}",
        );
    }

    // Frame 1 containing PUA glyphs materializes synchronously BEFORE shaping: zero `.notdef`!
    let runs = layout_glyph_runs(&mut ts, "git \u{F120} \u{E0A0} \u{F0001}", style);
    let pua_id = ts
        .font_cx
        .collection
        .family_id("Lazy PUA Test Icons")
        .expect("lazy PUA font must materialize on first PUA glyph");
    assert!(
        ts.fallbacks.own_families.contains(&pua_id),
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
    assert!(ts.font_cx.collection.family_id("Lazy PUA Test Icons").is_none());

    let runs = layout_glyph_runs(&mut ts, "term \u{F120}", mono);
    assert!(ts.font_cx.collection.family_id("Lazy PUA Test Icons").is_some());
    assert!(
        runs.iter().all(|(ids, _)| ids.iter().all(|&gid| gid != 0)),
        "mono stack naming the lazy PUA family must render frame 1 without .notdef: {runs:?}",
    );
    assert!(
        runs.iter().any(|(_, ptr)| std::ptr::eq(*ptr, pua_bytes.as_ptr())),
        "mono stack PUA run must use the static zero-copy font bytes directly",
    );
}
