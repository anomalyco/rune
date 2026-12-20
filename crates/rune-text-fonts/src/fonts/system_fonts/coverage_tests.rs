use rune_core::tok::{Family, TextStyle};
use rune_text_types::span::map::SpanMap;

use crate::fonts::FontState;
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FontCollection;
use crate::fonts::fallback;
use super::script_tags;

#[test]
fn script_tags_deduplicates_major_scripts_without_property_names_short() {
    let chars: Vec<char> = "A B ش अ 漢 あ ア 한 ก က ក ກ Я Ω א 123 !".chars().collect();
    assert_eq!(
        script_tags(&chars),
        vec![
            *b"Latn", *b"Arab", *b"Deva", *b"Hani", *b"Hira", *b"Kana", *b"Hang", *b"Thai",
            *b"Mymr", *b"Khmr", *b"Laoo", *b"Cyrl", *b"Grek", *b"Hebr",
        ],
    );
    assert!(script_tags(&[' ', '1', '!', '\u{0301}']).is_empty());
}

#[test]
fn active_covers_nnbsp_cached_hits_and_invalidates_on_collection_change() {
    const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
    let mut state = FontState::empty();

    assert!(!state.active_covers_nnbsp_cached(("Inter", "Inter"), Family::Sans, 400.0, false, false));
    assert_eq!(state.active_ids.nnbsp_cov_misses(), 1);
    assert_eq!(state.active_ids.nnbsp_cov_hits(), 0);

    assert!(!state.active_covers_nnbsp_cached(("Inter", "Inter"), Family::Sans, 400.0, false, false));
    assert_eq!(state.active_ids.nnbsp_cov_misses(), 1);
    assert_eq!(state.active_ids.nnbsp_cov_hits(), 1);

    // Mutating the collection in place must invalidate the cached negative result.
    state.fonts.register_fonts(FontBlob::from_static(INTER), None);
    assert!(state.active_covers_nnbsp_cached(("Inter", "Inter"), Family::Sans, 400.0, false, false));
    assert_eq!(state.active_ids.nnbsp_cov_misses(), 2);
    assert!(state.active_covers_nnbsp_cached(("Inter", "Inter"), Family::Sans, 400.0, false, false));
    assert_eq!(state.active_ids.nnbsp_cov_hits(), 2);
    let heap_after_inter = state.active_ids.heap_bytes();

    // `-0.0` and `0.0` share one cache slot with zero extra heap; `Family::Named` skips cache.
    let neg_zero = state.active_covers_nnbsp_cached(("Inter", "Inter"), Family::Sans, -0.0, false, false);
    assert_eq!(state.active_covers_nnbsp_cached(("Inter", "Inter"), Family::Sans, 0.0, false, false), neg_zero);
    assert_eq!(state.active_ids.nnbsp_cov_misses(), 3);
    assert_eq!(state.active_ids.nnbsp_cov_hits(), 3);
    assert_eq!(state.active_ids.heap_bytes(), heap_after_inter);
    assert!(!state.active_covers_nnbsp_cached(("Inter", "Inter"), Family::Named("Inter"), 400.0, false, false));
    assert_eq!(state.active_ids.nnbsp_cov_misses(), 3);

    // Slot change and distinct `FontCollection` swap both invalidate via sync / cache_identity.
    assert!(!state.active_covers_nnbsp_cached(("Missing", "Missing"), Family::Sans, 400.0, false, false));
    assert_eq!(state.active_ids.nnbsp_cov_misses(), 4);
    assert!(state.active_covers_nnbsp_cached(("Inter", "Inter"), Family::Sans, 400.0, false, false));
    assert_eq!(state.active_ids.nnbsp_cov_misses(), 5);

    state.fonts = FontCollection::new();
    assert!(!state.active_covers_nnbsp_cached(("Inter", "Inter"), Family::Sans, 400.0, false, false));
    assert_eq!(state.active_ids.nnbsp_cov_misses(), 6);

    // Eviction stays bounded when more than 16 `(stack, weight, italic)` keys are queried.
    state.fonts.register_fonts(FontBlob::from_static(INTER), None);
    let misses0 = state.active_ids.nnbsp_cov_misses();
    for step in 0..20 {
        let w = 100.0 + (step as f32) * 25.0;
        assert!(state.active_covers_nnbsp_cached(("Inter", "Inter"), Family::Sans, w, false, false));
    }
    assert_eq!(state.active_ids.nnbsp_cov_misses(), misses0 + 20);
}

#[test]
fn load_fallbacks_early_needs_no_font_keeps_fe0f_and_math_routes() {
    if !super::super::system_fonts_enabled() {
        return;
    }
    let style = TextStyle::new(14.0, 400.0);
    let empty_mono = SpanMap::empty();

    let mut clean = FontState::empty();
    clean.load_fallbacks(
        ("Inter", "Inter"),
        "a\u{200B}\u{2066}\u{2069}\u{FE0E}\u{E000}\u{FEFF}b",
        style,
        &[],
        &empty_mono,
        &[],
        &[],
        None,
    );
    assert!(clean.emoji.is_none());
    assert!(clean.math.is_none());
    assert!(clean.fallbacks.asked.is_empty());
    assert_eq!(clean.scripts, 0);

    let mut math_state = FontState::empty();
    math_state.load_fallbacks(
        ("Inter", "Inter"),
        "\u{200B}",
        style,
        &[],
        &empty_mono,
        &[],
        &[(0..'\u{200B}'.len_utf8(), fallback::Route::Math)],
        None,
    );
    assert!(math_state.math.is_some());

    let mut fe0f_state = FontState::empty();
    fe0f_state.load_fallbacks(("Inter", "Inter"), "\u{FE0F}", style, &[], &empty_mono, &[], &[], None);
    assert!(fe0f_state.fallbacks.asked.contains(&'\u{FE0F}'));

    let mut tag_state = FontState::empty();
    tag_state.load_fallbacks(("Inter", "Inter"), "\u{E0067}", style, &[], &empty_mono, &[], &[], None);
    assert!(tag_state.fallbacks.asked.contains(&'\u{FE0F}'));
}
