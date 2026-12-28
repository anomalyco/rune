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
fn script_tags_maps_standalone_cjk_common_chars_to_hani() {
    for ch in ['（', '）', '＞', '＾', '＿', '｡', '･', '﹏', '︙', '⿰', '﹐'] {
        assert!(super::super::is_cjk(ch), "{ch:?} must be treated as CJK for fallback loading");
        assert_eq!(script_tags(&[ch]), vec![*b"Hani"], "{ch:?} alone must request Hani");
    }
    assert_eq!(script_tags(&['a', '（', 'b']), vec![*b"Latn", *b"Hani"]);
    assert_eq!(script_tags(&['中', '（']), vec![*b"Hani"]);
    assert_eq!(script_tags(&['あ', '（']), vec![*b"Hira"]);
    assert_eq!(script_tags(&['한', '（']), vec![*b"Hang"]);
    assert!(script_tags(&['⌘', '♪', '\u{3099}', '\u{302A}']).is_empty());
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
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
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

fn font_with_single_char_cmap(base: &[u8], ch: char) -> Vec<u8> {
    let num = u16::from_be_bytes([base[4], base[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num);
    for rec in base[12..12 + num * 16].chunks_exact(16) {
        let tag = [rec[0], rec[1], rec[2], rec[3]];
        if tag == *b"cmap" {
            continue;
        }
        let off = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) as usize;
        let len = u32::from_be_bytes([rec[12], rec[13], rec[14], rec[15]]) as usize;
        tables.push((tag, base[off..off + len].to_vec()));
    }
    let cp = ch as u32;
    let mut cmap = Vec::with_capacity(40);
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&3u16.to_be_bytes());
    cmap.extend_from_slice(&10u16.to_be_bytes());
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&12u16.to_be_bytes());
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&28u32.to_be_bytes());
    cmap.extend_from_slice(&0u32.to_be_bytes());
    cmap.extend_from_slice(&1u32.to_be_bytes());
    cmap.extend_from_slice(&cp.to_be_bytes());
    cmap.extend_from_slice(&cp.to_be_bytes());
    cmap.extend_from_slice(&1u32.to_be_bytes());
    tables.push((*b"cmap", cmap));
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

#[test]
fn active_covers_nnbsp_cached_invalidates_ids_on_equal_family_count_swap() {
    use crate::fonts::collection::FontInfoOverride;

    const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
    let no_nnbsp = FontBlob::from_vec(font_with_single_char_cmap(INTER, 'A'));
    let has_nnbsp = FontBlob::from_static(INTER);
    let named = |s: &str| Some(FontInfoOverride { family_name: Some(s.into()), ..Default::default() });
    let make_col = |a_first: bool| {
        let mut col = FontCollection::new();
        let (a_id, b_id) = if a_first {
            (
                col.register_fonts(no_nnbsp.clone(), named("A"))[0].0,
                col.register_fonts(has_nnbsp.clone(), named("B"))[0].0,
            )
        } else {
            let b = col.register_fonts(has_nnbsp.clone(), named("B"))[0].0;
            let a = col.register_fonts(no_nnbsp.clone(), named("A"))[0].0;
            (a, b)
        };
        (col, a_id, b_id)
    };

    // 1. Pre-populate `sans_ids` before the first NNBSP lookup, then swap to equal-count `[B, A]`.
    let (col_ab, a_ab, b_ab) = make_col(true);
    let (col_ba, a_ba, b_ba) = make_col(false);
    assert_eq!(a_ab, b_ba);
    assert_eq!(b_ab, a_ba);
    assert_eq!(col_ab.family_count(), col_ba.family_count());

    let mut state = FontState::empty();
    state.fonts = col_ab;
    assert_eq!(&*state.active_family_ids(("A", "A"), Family::Sans, false), &[a_ab][..]);
    state.fonts = col_ba;
    assert!(!state.active_covers_nnbsp_cached(("A", "A"), Family::Sans, 400.0, false, false));
    assert_eq!(&*state.active_family_ids(("A", "A"), Family::Sans, false), &[a_ba][..]);

    // 2. Also swap after both `sans_ids` and `nnbsp_cov` are populated for `"B"`.
    let (col_ab2, _, b_ab2) = make_col(true);
    let (col_ba2, _, b_ba2) = make_col(false);
    let mut state2 = FontState::empty();
    state2.fonts = col_ab2;
    assert!(state2.active_covers_nnbsp_cached(("B", "B"), Family::Sans, 400.0, false, false));
    assert_eq!(&*state2.active_family_ids(("B", "B"), Family::Sans, false), &[b_ab2][..]);
    state2.fonts = col_ba2;
    assert!(state2.active_covers_nnbsp_cached(("B", "B"), Family::Sans, 400.0, false, false));
    assert_eq!(&*state2.active_family_ids(("B", "B"), Family::Sans, false), &[b_ba2][..]);
}
#[test]
fn primary_extents_cache_hits_invalidates_and_guards_toctou() {
    use crate::fonts::collection::FontInfoOverride;

    const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");
    let inter = FontBlob::from_static(INTER);
    let plex = FontBlob::from_static(PLEX);
    let named = |s: &str| Some(FontInfoOverride { family_name: Some(s.into()), ..Default::default() });

    let mut state = FontState::empty();
    state.system_fonts = Some(false);
    state.isolated = true;
    state.fonts.register_fonts(inter.clone(), None);
    state.fonts.register_fonts(plex.clone(), None);

    let inter_ext = state.primary_extents(("Inter", "IBM Plex Mono"), Family::Sans, 400.0, false);
    let plex_ext = state.primary_extents(("Inter", "IBM Plex Mono"), Family::Mono, 400.0, false);
    assert!(inter_ext.is_some() && plex_ext.is_some());
    assert_ne!(inter_ext, plex_ext);
    assert_eq!((state.primary_extents_hits, state.primary_extents_misses), (0, 2));

    // Repeated query hits cache.
    assert_eq!(state.primary_extents(("Inter", "IBM Plex Mono"), Family::Sans, 400.0, false), inter_ext);
    assert_eq!((state.primary_extents_hits, state.primary_extents_misses), (1, 2));

    // `-0.0` and `0.0` normalize to the same cache key; italic is distinct.
    let neg_zero = state.primary_extents(("Inter", "IBM Plex Mono"), Family::Sans, -0.0, false);
    let misses_before = state.primary_extents_misses;
    assert_eq!(state.primary_extents(("Inter", "IBM Plex Mono"), Family::Sans, 0.0, false), neg_zero);
    assert_eq!(state.primary_extents_misses, misses_before);
    let _ = state.primary_extents(("Inter", "IBM Plex Mono"), Family::Sans, 0.0, true);
    assert_eq!(state.primary_extents_misses, misses_before + 1);

    // Slot (`ui_font` / `code_font`) change invalidates without `drop_shaped()`.
    let misses_before = state.primary_extents_misses;
    assert_eq!(state.primary_extents(("IBM Plex Mono", "Inter"), Family::Sans, 400.0, false), plex_ext);
    assert_eq!(state.primary_extents_misses, misses_before + 1);
    assert_eq!(state.primary_extents.len(), 1);

    // `system_mono` updates (both epoch-bumped like sync-primary fallback and direct writes) invalidate.
    assert_eq!(state.primary_extents(("Inter", "Inter"), Family::SystemMono, 400.0, false), inter_ext);
    let misses_before = state.primary_extents_misses;
    assert_eq!(state.primary_extents(("Inter", "Inter"), Family::SystemMono, 400.0, false), inter_ext);
    assert_eq!(state.primary_extents_misses, misses_before);
    state.system_mono = Some(vec!["IBM Plex Mono".to_owned()]);
    state.system_mono_epoch = state.system_mono_epoch.wrapping_add(1);
    assert_eq!(state.primary_extents(("Inter", "Inter"), Family::SystemMono, 400.0, false), plex_ext);
    assert_eq!(state.primary_extents_misses, misses_before + 1);
    state.system_mono = Some(vec!["Inter".to_owned()]);
    assert_eq!(state.primary_extents(("Inter", "Inter"), Family::SystemMono, 400.0, false), inter_ext);
    assert_eq!(state.primary_extents_misses, misses_before + 2);

    // Equal-`family_count` `FontCollection` swap with reversed family IDs invalidates.
    let mut col_ab = FontCollection::new();
    let a_ab = col_ab.register_fonts(inter.clone(), named("A"))[0].0;
    let b_ab = col_ab.register_fonts(plex.clone(), named("B"))[0].0;
    let mut col_ba = FontCollection::new();
    let b_ba = col_ba.register_fonts(inter.clone(), named("B"))[0].0;
    let a_ba = col_ba.register_fonts(plex.clone(), named("A"))[0].0;
    assert_eq!((a_ab, b_ab, col_ab.family_count()), (b_ba, a_ba, col_ba.family_count()));
    state.fonts = col_ab;
    assert_eq!(state.primary_extents(("A", "B"), Family::Sans, 400.0, false), inter_ext);
    state.fonts = col_ba;
    let misses_before = state.primary_extents_misses;
    assert_eq!(state.primary_extents(("A", "B"), Family::Sans, 400.0, false), plex_ext);
    assert_eq!(state.primary_extents_misses, misses_before + 1);
    state.invalidation_epoch = state.invalidation_epoch.wrapping_add(1);
    assert_eq!(state.primary_extents(("A", "B"), Family::Sans, 400.0, false), plex_ext);
    assert_eq!(state.primary_extents_misses, misses_before + 2);

    // In-flight `pending_installed` prevents caching `Family::Named`.
    state.pending_installed.insert("missing".to_owned());
    let _ = state.primary_extents(("A", "B"), Family::Named("Missing"), 400.0, false);
    assert!(!state.primary_extents.contains_key(&(Family::Named("Missing"), 400.0_f32.to_bits(), false)));
    state.pending_installed.clear();

    // `drop_shaped()` / `clear_primary_caches()` / `release_primary_caches()` clear cached entries.
    assert!(!state.primary_extents.is_empty());
    state.drop_shaped();
    assert!(state.primary_extents.is_empty());
    let _ = state.primary_extents(("A", "B"), Family::Sans, 400.0, false);
    state.clear_primary_caches();
    assert!(state.primary_extents.is_empty());
    let _ = state.primary_extents(("A", "B"), Family::Sans, 400.0, false);
    state.release_primary_caches();
    assert_eq!(state.primary_extents.capacity(), 0);

    // Shared-`FontCollection` TOCTOU: concurrent mutation during probe prevents caching stale result.
    let mut shared = FontCollection::new();
    shared.make_shared();
    let mut peer = shared.clone();
    state.fonts = shared;
    let stale = state.primary_extents_with_probe_hook(("Inter", "Inter"), Family::Sans, 400.0, false, || {
        peer.register_fonts(inter.clone(), None);
    });
    assert_eq!(stale, None);
    assert!(state.primary_extents.is_empty(), "TOCTOU mutation must suppress stale insert");
    assert_eq!(state.primary_extents(("Inter", "Inter"), Family::Sans, 400.0, false), inter_ext);
    assert_eq!(state.primary_extents.len(), 1);
}
