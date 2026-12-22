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
        #[cfg(all(unix, not(target_vendor = "apple")))]
        assert!(!state.finish_symbol_families(FontSource::Preloaded(Vec::new()), Some(None)));
        #[cfg(not(all(unix, not(target_vendor = "apple"))))]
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

#[cfg(target_arch = "wasm32")]
#[test]
fn wasm32_cached_probes_return_some_empty() {
    assert!(super::try_cached_family_entries(&["Inter"]).is_some_and(|entries| entries.is_empty()));
    assert!(super::try_cached_fallback_entries(&['a'], None, 4).is_some_and(|entries| entries.is_empty()));
    assert!(super::try_cached_system_mono().is_some_and(|(pref, entries)| pref.is_none() && entries.is_empty()));
}
