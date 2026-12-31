use crate::fonts::FontState;
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::FontInfoOverride;
use crate::fonts::fallback;

use super::super::async_load::{AsyncFallbacks, FallbackSlot, PendingJobKey, SlotLoadState};
#[cfg(not(windows))]
use super::super::SYMBOL_FAMILIES;
use super::super::{FontSource, SYSTEM_MONO_FAMILIES, system_fonts_enabled};

const INTER_REGULAR: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");

fn assert_send_sync<T: Send + Sync>() {}

fn register_named(state: &mut FontState, family: &str) {
    let added = state.fonts.register_fonts(
        FontBlob::from_static(INTER_REGULAR),
        Some(FontInfoOverride {
            family_name: Some(family.to_owned()),
            ..Default::default()
        }),
    );
    assert!(!added.is_empty(), "expected in-memory face for `{family}` to register");
}

fn arab_script_index() -> usize {
    fallback::SCRIPT_FONTS
        .iter()
        .position(|entry| entry.script == b"Arab")
        .expect("Arab script fallback entry")
}

#[test]
fn slot_load_state_transitions_and_empty_follow_async_fallbacks() {
    assert_send_sync::<AsyncFallbacks>();

    let mut async_fb = AsyncFallbacks::default();
    assert_eq!(async_fb.slots(), &[SlotLoadState::Idle; FallbackSlot::COUNT]);
    assert!(!async_fb.is_enabled());
    assert!(!async_fb.is_ready());
    assert!(!async_fb.has_unresolved_pending());
    assert_eq!(async_fb.pending_jobs(), 0usize);
    assert_eq!(async_fb.unresolved_jobs(), 0usize);
    assert!(!async_fb.has_unpromoted(PendingJobKey::Script(0)));
    assert!(!async_fb.promote_unresolved(PendingJobKey::Script(0)));
    assert!(!async_fb.is_script_pending(0));
    async_fb.clear_script_pending(0);
    assert!(async_fb.drain_ready().is_empty());

    assert!(!async_fb.is_pending(FallbackSlot::Math));
    assert!(async_fb.mark_pending(FallbackSlot::Math));
    assert!(async_fb.is_pending(FallbackSlot::Math));
    assert!(!async_fb.mark_pending(FallbackSlot::Math));
    async_fb.clear_pending(FallbackSlot::Math);
    assert!(!async_fb.is_pending(FallbackSlot::Math));
    assert_eq!(async_fb.slots()[FallbackSlot::Math.index_for_test()], SlotLoadState::Idle);

    assert!(async_fb.mark_pending(FallbackSlot::Math));
    assert!(async_fb.mark_loaded(FallbackSlot::Math));
    assert!(!async_fb.is_pending(FallbackSlot::Math));
    assert_eq!(async_fb.slots()[FallbackSlot::Math.index_for_test()], SlotLoadState::Loaded);
    assert!(!async_fb.mark_pending(FallbackSlot::Math));

    let mut state = FontState::empty();
    assert!(!state.async_fallbacks_enabled());
    assert!(!state.async_fallbacks_ready());
    assert!(!state.async_fallbacks_unresolved());
    assert!(!state.follow_async_fallbacks(("Inter", "IBM Plex Mono")));
    assert!(!state.record_system_cjk_ids(Vec::new()));
    assert!(state.fallbacks.system_cjk.is_empty());
    assert!(state.fallbacks.cjk_families.is_empty());
}

#[test]
fn cached_three_tier_hit_preserves_present_font_families_and_invalidation() {
    let mut state = FontState::empty();
    let math_family = fallback::MATH_FAMILIES[0];
    let mono_script_family = fallback::MONO_SCRIPT_FAMILIES[0];
    let sys_mono_family = SYSTEM_MONO_FAMILIES[0];
    register_named(&mut state, math_family);
    register_named(&mut state, mono_script_family);
    register_named(&mut state, sys_mono_family);
    register_named(&mut state, "RuneDispatchCachedCustom");
    #[cfg(not(windows))]
    register_named(&mut state, SYMBOL_FAMILIES[0]);

    state.has_unresolved_fallback = true;
    let epoch_before = state.invalidation_epoch;
    let math_resolved = state.resolve_three_tier(
        Some(FallbackSlot::Math),
        (),
        Some(FontSource::Preloaded(Vec::new())),
        #[cfg(not(target_arch = "wasm32"))]
        |_, ()| unreachable!("cached hit must not enqueue a worker job"),
        |()| unreachable!("cached hit must not invoke sync_load"),
        FontState::finish_math_families,
    );
    assert!(math_resolved);
    assert!(!state.has_unresolved_fallback);
    assert_eq!(state.invalidation_epoch, epoch_before + 1);
    assert!(state.math.as_deref().is_some_and(|list| list.contains(&math_family)));
    assert_eq!(state.fallbacks.async_load.slots()[FallbackSlot::Math.index_for_test()], SlotLoadState::Loaded);

    let arab_idx = arab_script_index();
    assert!(state.resolve_three_tier(
        None,
        (),
        Some((FontSource::Preloaded(Vec::new()), Some(FontSource::Preloaded(Vec::new())))),
        #[cfg(not(target_arch = "wasm32"))]
        |_, ()| unreachable!("cached script hit must not enqueue"),
        |()| unreachable!("cached script hit must not invoke sync_load"),
        |ts, (src, mono)| ts.finish_script(arab_idx, src, mono),
    ));
    assert!(state.mono_scripts.as_deref().is_some_and(|list| list.contains(&mono_script_family)));
    assert_eq!(state.fallbacks.async_load.slots()[FallbackSlot::MonoScripts.index_for_test()], SlotLoadState::Loaded);

    assert!(state.finish_system_mono_preloaded(None, Vec::new()));
    assert!(state.system_mono.as_deref().is_some_and(|list| list.iter().any(|n| n.as_str() == sys_mono_family)));
    assert_eq!(state.fallbacks.async_load.slots()[FallbackSlot::SystemMono.index_for_test()], SlotLoadState::Loaded);

    #[cfg(not(windows))]
    {
        assert!(!state.finish_symbol_families(FontSource::Preloaded(Vec::new())));
        assert!(state.fallbacks.symbols);
        assert!(state.symbol_families.contains(&SYMBOL_FAMILIES[0]));
        assert_eq!(state.fallbacks.async_load.slots()[FallbackSlot::Symbols.index_for_test()], SlotLoadState::Loaded);
    }

    assert_eq!(state.finish_installed_family("RuneDispatchCachedCustom", FontSource::Preloaded(Vec::new())), (false, false));
    assert!(state.family_aliases.resolve_id(&state.fonts, "RuneDispatchCachedCustom").is_some());
    assert!(state.font_files.is_empty());
}

#[test]
fn in_memory_faces_discovered_across_maybe_async_loaders() {
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
    if !system_fonts_enabled() {
        return;
    }

    let mut disabled = FontState::empty();
    disabled.system_fonts = Some(false);
    disabled.load_installed_maybe_async(("Inter", "Inter"), "RuneDispatchDisabled", false);
    assert!(!disabled.installed_lists.contains("RuneDispatchDisabled"));
    assert!(disabled.load_system_mono_maybe_async().is_empty());

    let mut state = FontState::empty();
    let math_family = fallback::MATH_FAMILIES[0];
    let mono_script_family = fallback::MONO_SCRIPT_FAMILIES[0];
    let sys_mono_family = SYSTEM_MONO_FAMILIES[0];
    register_named(&mut state, math_family);
    register_named(&mut state, mono_script_family);
    register_named(&mut state, sys_mono_family);
    register_named(&mut state, "RuneDispatchInstalledCustom");
    #[cfg(not(windows))]
    register_named(&mut state, SYMBOL_FAMILIES[0]);

    #[cfg(not(windows))]
    {
        assert!(state.load_symbol_families_maybe_async(false));
        assert!(state.fallbacks.symbols);
        assert!(state.symbol_families.contains(&SYMBOL_FAMILIES[0]));
        assert_eq!(state.fallbacks.async_load.slots()[FallbackSlot::Symbols.index_for_test()], SlotLoadState::Loaded);
    }
    #[cfg(windows)]
    {
        assert!(state.load_emoji_maybe_async());
        assert!(state.fallbacks.asked.contains(&'\u{FE0F}'));
        assert_eq!(state.fallbacks.async_load.slots()[FallbackSlot::Emoji.index_for_test()], SlotLoadState::Loaded);
    }

    assert!(state.load_math_maybe_async());
    assert!(state.math.as_deref().is_some_and(|list| list.contains(&math_family)));
    assert_eq!(state.fallbacks.async_load.slots()[FallbackSlot::Math.index_for_test()], SlotLoadState::Loaded);

    state.load_script_fallback_maybe_async(arab_script_index(), '\u{0634}', None);
    assert!(state.mono_scripts.as_deref().is_some_and(|list| list.contains(&mono_script_family)));
    assert_eq!(state.fallbacks.async_load.slots()[FallbackSlot::MonoScripts.index_for_test()], SlotLoadState::Loaded);

    assert!(state.load_system_mono_maybe_async().iter().any(|n| n.as_str() == sys_mono_family));
    assert_eq!(state.fallbacks.async_load.slots()[FallbackSlot::SystemMono.index_for_test()], SlotLoadState::Loaded);

    state.load_installed_maybe_async(("Inter", "Inter"), "RuneDispatchInstalledCustom", false);
    assert!(state.installed_lists.contains("RuneDispatchInstalledCustom"));
    assert!(!state.installed.contains("runedispatchinstalledcustom"));
    assert!(!state.follow_async_fallbacks(("Inter", "Inter")));
}

#[test]
fn linux_symbol_families_exclude_color_emoji() {
    assert!(
        !super::super::LINUX_SYMBOL_FAMILIES.iter().any(|f| f.contains("Emoji")),
        "LINUX_SYMBOL_FAMILIES must stay monochrome so plain symbols defer emoji: {:?}",
        super::super::LINUX_SYMBOL_FAMILIES,
    );
    assert_eq!(super::super::LINUX_EMOJI_FAMILIES, &["Noto Color Emoji"]);
}

#[cfg(all(not(windows), not(target_arch = "wasm32")))]
#[test]
fn symbol_and_emoji_slots_load_independently_in_either_order() {
    let sym = SYMBOL_FAMILIES[0];
    let emoji = super::super::EMOJI_FAMILIES[0];
    let finish_emoji = |state: &mut FontState| {
        #[cfg(all(unix, not(target_vendor = "apple")))]
        { state.finish_emoji_families(FontSource::Preloaded(Vec::new()), Some(None)) }
        #[cfg(not(all(unix, not(target_vendor = "apple"))))]
        { state.finish_emoji_families(FontSource::Preloaded(Vec::new())) }
    };

    // Symbols first, then emoji requested later.
    let mut sym_first = FontState::empty();
    register_named(&mut sym_first, sym);
    register_named(&mut sym_first, emoji);
    assert!(!sym_first.finish_symbol_families(FontSource::Preloaded(Vec::new())));
    assert!(sym_first.fallbacks.symbols);
    assert_eq!(sym_first.fallbacks.async_load.slots()[FallbackSlot::Symbols.index_for_test()], SlotLoadState::Loaded);
    assert_eq!(sym_first.fallbacks.async_load.slots()[FallbackSlot::Emoji.index_for_test()], SlotLoadState::Idle);
    assert_eq!(sym_first.emoji, None);
    assert!(!sym_first.fallbacks.asked.contains(&'\u{FE0F}'));
    assert_eq!(sym_first.symbol_families, vec![sym]);

    assert!(!finish_emoji(&mut sym_first));
    assert_eq!(sym_first.fallbacks.async_load.slots()[FallbackSlot::Emoji.index_for_test()], SlotLoadState::Loaded);
    assert!(sym_first.fallbacks.asked.contains(&'\u{FE0F}'));
    assert_eq!(sym_first.emoji, Some(emoji));
    assert_eq!(sym_first.symbol_families, vec![sym, emoji]);

    // Emoji first, then symbols: finishing symbols must keep emoji set and last.
    let mut emoji_first = FontState::empty();
    register_named(&mut emoji_first, sym);
    register_named(&mut emoji_first, emoji);
    assert!(!finish_emoji(&mut emoji_first));
    assert!(!emoji_first.fallbacks.symbols);
    assert_eq!(emoji_first.fallbacks.async_load.slots()[FallbackSlot::Symbols.index_for_test()], SlotLoadState::Idle);
    assert_eq!(emoji_first.emoji, Some(emoji));
    assert_eq!(emoji_first.symbol_families, vec![emoji]);

    assert!(!emoji_first.finish_symbol_families(FontSource::Preloaded(Vec::new())));
    assert!(emoji_first.fallbacks.symbols);
    assert_eq!(emoji_first.emoji, Some(emoji));
    assert_eq!(emoji_first.symbol_families, vec![sym, emoji]);

    // Aborted/empty async emoji completion settles only the emoji slot.
    let mut aborted = FontState::empty();
    assert!(aborted.fallbacks.async_load.mark_pending(FallbackSlot::Emoji));
    aborted.fallbacks.async_load.push_for_test(super::empty_fallback_result(&super::super::async_load::FallbackJob::Emoji));
    if system_fonts_enabled() {
        assert!(aborted.follow_async_fallbacks(("", "")));
        assert_eq!(aborted.fallbacks.async_load.slots()[FallbackSlot::Emoji.index_for_test()], SlotLoadState::Loaded);
        assert!(aborted.fallbacks.asked.contains(&'\u{FE0F}'));
    } else {
        assert!(!aborted.follow_async_fallbacks(("", "")));
        assert_eq!(aborted.fallbacks.async_load.slots()[FallbackSlot::Emoji.index_for_test()], SlotLoadState::Idle);
    }
    assert_eq!(aborted.fallbacks.async_load.slots()[FallbackSlot::Symbols.index_for_test()], SlotLoadState::Idle);
}

#[cfg(all(unix, not(target_vendor = "apple")))]
#[test]
fn generic_fallback_emoji_loads_only_on_emoji_slot_and_stays_last() {
    let sym = SYMBOL_FAMILIES[0];
    let mut state = FontState::empty();
    register_named(&mut state, sym);
    register_named(&mut state, "Twemoji");

    // Emoji arrives first via generic fallback (no "Emoji" in the name).
    assert!(state.fallbacks.async_load.mark_pending(FallbackSlot::Emoji));
    state.fallbacks.async_load.push_for_test(super::super::async_load::FallbackResult::Emoji {
        entries: Vec::new(),
        fallback: Some(Box::new(("Twemoji".to_owned(), Vec::new()))),
    });
    if !system_fonts_enabled() {
        return;
    }
    assert!(state.follow_async_fallbacks(("", "")));
    assert_eq!(state.emoji, Some("Twemoji"));
    assert_eq!(state.symbol_families, vec!["Twemoji"]);
    assert!(!state.fallbacks.symbols);

    // Later symbol arrival inserts monochrome families ahead of Twemoji.
    assert!(state.fallbacks.async_load.mark_pending(FallbackSlot::Symbols));
    state.fallbacks.async_load.push_for_test(super::super::async_load::FallbackResult::Symbols {
        entries: Vec::new(),
    });
    assert!(state.follow_async_fallbacks(("", "")));
    assert!(state.fallbacks.symbols);
    assert_eq!(state.emoji, Some("Twemoji"));
    assert_eq!(state.symbol_families, vec![sym, "Twemoji"]);
}

#[cfg(all(not(windows), not(target_arch = "wasm32")))]
#[test]
fn plain_arrows_and_symbols_defer_emoji_until_emoji_requested() {
    let _rest_lock = crate::fonts::system_fonts::lock_rest_tests();
    if !system_fonts_enabled() {
        return;
    }
    let sym = SYMBOL_FAMILIES[0];
    let emoji = super::super::EMOJI_FAMILIES[0];
    let style = rune_core::tok::TextStyle::new(16.0, 400.0);
    let empty_mono = rune_text_types::span::map::SpanMap::empty();

    for sample in ["\u{2192}", "\u{2713}", "\u{2194}", "\u{27A1}", "\u{27A1}\u{FE0E}"] {
        let mut routes = Vec::new();
        fallback::routes_into(sample, &mut routes);
        assert!(
            !routes.iter().any(|(_, r)| *r == fallback::Route::Emoji),
            "plain text-presentation symbol {sample:?} must not route as emoji: {routes:?}",
        );
    }

    for trigger in ["\u{1F642}", "\u{27A1}\u{FE0F}"] {
        let mut state = FontState::empty();
        // Inter covers `→` (U+2192) and `✓` (U+2713), so registering it under `sym` satisfies
        // the symbol fallback without hitting per-character OS fallback.
        register_named(&mut state, sym);
        register_named(&mut state, emoji);

        for plain in ["\u{2192}", "\u{2713}"] {
            let mut routes = Vec::new();
            fallback::routes_into(plain, &mut routes);
            state.load_fallbacks(("", ""), plain, style, &[], &empty_mono, &[], &routes, None);
            assert!(state.fallbacks.symbols, "expected symbol families loaded for {plain:?}");
            assert_eq!(
                state.fallbacks.async_load.slots()[FallbackSlot::Emoji.index_for_test()],
                SlotLoadState::Idle,
                "plain symbol {plain:?} must leave the emoji slot idle",
            );
            assert_eq!(state.emoji, None, "plain symbol {plain:?} must not set emoji family");
            assert!(!state.fallbacks.asked.contains(&'\u{FE0F}'));
            assert!(!state.symbol_families.contains(&emoji));
        }

        let mut routes = Vec::new();
        fallback::routes_into(trigger, &mut routes);
        assert!(routes.iter().any(|(_, r)| *r == fallback::Route::Emoji));
        state.load_fallbacks(("", ""), trigger, style, &[], &empty_mono, &[], &routes, None);
        assert_eq!(
            state.fallbacks.async_load.slots()[FallbackSlot::Emoji.index_for_test()],
            SlotLoadState::Loaded,
            "emoji {trigger:?} after symbols must still load the emoji slot",
        );
        assert!(state.fallbacks.asked.contains(&'\u{FE0F}'));
        assert_eq!(state.emoji, Some(emoji));
        let sym_pos = state.symbol_families.iter().position(|&f| f == sym);
        let emoji_pos = state.symbol_families.iter().position(|&f| f == emoji);
        assert!(sym_pos.is_some() && emoji_pos.is_some() && sym_pos < emoji_pos);
    }
}

#[cfg(target_arch = "wasm32")]
#[test]
fn wasm32_cached_probes_return_some_empty() {
    assert!(super::try_cached_family_entries(&["Inter"]).is_some_and(|entries| entries.is_empty()));
    assert!(super::try_cached_fallback_entries(&['a'], None, 4).is_some_and(|entries| entries.is_empty()));
    assert!(super::try_cached_system_mono().is_some_and(|(pref, entries)| pref.is_none() && entries.is_empty()));
}
