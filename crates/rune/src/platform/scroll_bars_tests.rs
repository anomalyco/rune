use std::cell::Cell;
use std::rc::Rc;

use super::*;
use crate::{Cx, El, Env, Runtime, el, memo, text};

#[test]
fn defaults_and_resolution_match_system_modes() {
    assert_eq!(ScrollBars::default(), ScrollBars::WhenScrolling);
    assert!(SystemScrollBars::DEFAULT.is_overlay());
    assert!(ScrollBars::WhenScrolling.is_overlay(false));
    assert!(ScrollBars::WhenScrolling.is_overlay(true));
    #[cfg(not(target_os = "ios"))]
    {
        assert!(!ScrollBars::Always.is_overlay(true));
        assert!(!ScrollBars::Always.is_overlay(false));
        assert!(ScrollBars::Automatic.is_overlay(true));
        assert!(!ScrollBars::Automatic.is_overlay(false));
    }
}

#[test]
fn parses_macos_show_scroll_bars_values() {
    assert_eq!(parse_show_scroll_bars(None), ScrollBars::Automatic);
    assert_eq!(parse_show_scroll_bars(Some("Automatic")), ScrollBars::Automatic);
    assert_eq!(parse_show_scroll_bars(Some("WhenScrolling")), ScrollBars::WhenScrolling);
    assert_eq!(parse_show_scroll_bars(Some("Always")), ScrollBars::Always);
    assert_eq!(parse_show_scroll_bars(Some("Unexpected")), ScrollBars::Automatic);
}

#[test]
fn maps_windows_auto_hide_and_dynamic_scrollbars_with_winrt_precedence() {
    assert_eq!(from_windows_auto_hide(false), ScrollBars::Always);
    assert_eq!(from_windows_auto_hide(true), ScrollBars::WhenScrolling);

    assert_eq!(from_windows_dynamic_scrollbars(Some(0)), ScrollBars::Always);
    assert_eq!(from_windows_dynamic_scrollbars(Some(1)), ScrollBars::WhenScrolling);
    assert_eq!(from_windows_dynamic_scrollbars(Some(2)), ScrollBars::WhenScrolling);
    assert_eq!(from_windows_dynamic_scrollbars(Some(u32::MAX)), ScrollBars::WhenScrolling);
    assert_eq!(from_windows_dynamic_scrollbars(None), ScrollBars::WhenScrolling);

    // WinRT AutoHideScrollBars takes precedence over registry DynamicScrollbars.
    let winrt_always = resolve_windows_scroll_bars(Some(false), Some(1));
    assert_eq!(winrt_always.bars, ScrollBars::Always);
    assert!(!winrt_always.jump_to_click);
    #[cfg(not(target_os = "ios"))]
    assert!(!winrt_always.is_overlay());

    assert_eq!(resolve_windows_scroll_bars(Some(false), None).bars, ScrollBars::Always);

    let winrt_auto_hide = resolve_windows_scroll_bars(Some(true), Some(0));
    assert_eq!(winrt_auto_hide.bars, ScrollBars::WhenScrolling);
    assert!(winrt_auto_hide.is_overlay());

    // When WinRT is unavailable (pre-1809 or before background init), fall back to registry.
    assert_eq!(resolve_windows_scroll_bars(None, Some(0)).bars, ScrollBars::Always);
    assert_eq!(resolve_windows_scroll_bars(None, Some(1)).bars, ScrollBars::WhenScrolling);
    assert_eq!(resolve_windows_scroll_bars(None, None), SystemScrollBars::DEFAULT);
}

#[test]
fn maps_linux_overlay_scrolling_values() {
    assert_eq!(from_linux_overlay_scrolling(Some(false)), ScrollBars::Always);
    assert_eq!(from_linux_overlay_scrolling(Some(true)), ScrollBars::WhenScrolling);
    assert_eq!(from_linux_overlay_scrolling(None), SystemScrollBars::DEFAULT.bars);

    let always = SystemScrollBars {
        bars: from_linux_overlay_scrolling(Some(false)),
        ..SystemScrollBars::DEFAULT
    };
    assert!(!always.jump_to_click);
    #[cfg(not(target_os = "ios"))]
    assert!(!always.is_overlay());

    let overlay = SystemScrollBars {
        bars: from_linux_overlay_scrolling(Some(true)),
        ..SystemScrollBars::DEFAULT
    };
    assert_eq!(overlay, SystemScrollBars::DEFAULT);
    assert!(overlay.is_overlay());
}

#[test]
fn portal_overlay_scrolling_tracks_live_updates_and_portal_precedence() {
    let slot = PortalOverlayScrolling::new();
    assert!(!slot.has_portal());
    assert_eq!(slot.bars(), ScrollBars::WhenScrolling);

    // Fallback `true` matches default: no redraw, portal remains unanswered.
    assert!(!slot.record_fallback(true));
    assert!(!slot.has_portal());
    assert_eq!(slot.bars(), ScrollBars::WhenScrolling);

    // Fallback `false` switches to Always and deduplicates repeats.
    assert!(slot.record_fallback(false));
    assert!(!slot.has_portal());
    assert_eq!(slot.bars(), ScrollBars::Always);
    assert!(!slot.record_fallback(false));

    // Portal confirming `false` marks itself authoritative without a redundant redraw.
    assert!(!slot.record_portal(false));
    assert!(slot.has_portal());
    assert_eq!(slot.bars(), ScrollBars::Always);

    // Live SettingChanged toggling to `true` switches back to WhenScrolling and requests redraw.
    assert!(slot.record_portal(true));
    assert_eq!(slot.bars(), ScrollBars::WhenScrolling);
    assert!(!slot.record_portal(true));

    // A late fallback `false` cannot overwrite an authoritative portal answer.
    assert!(!slot.record_fallback(false));
    assert_eq!(slot.bars(), ScrollBars::WhenScrolling);

    // Portal answering `true` first stays silent, blocks fallback, then flips live to `false`.
    let portal_first = PortalOverlayScrolling::new();
    assert!(!portal_first.record_portal(true));
    assert!(portal_first.has_portal());
    assert!(!portal_first.record_fallback(false));
    assert_eq!(portal_first.bars(), ScrollBars::WhenScrolling);
    assert!(portal_first.record_portal(false));
    assert_eq!(portal_first.bars(), ScrollBars::Always);

    // Portal answering `true` overrides an earlier fallback `false` and requests redraw.
    let override_fb = PortalOverlayScrolling::new();
    assert!(override_fb.record_fallback(false));
    assert_eq!(override_fb.bars(), ScrollBars::Always);
    assert!(override_fb.record_portal(true));
    assert!(override_fb.has_portal());
    assert_eq!(override_fb.bars(), ScrollBars::WhenScrolling);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn linux_no_dbus_cached_pref_caches_fallback_and_respects_left_to_app() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use crate::platform::preferences::CachedPref;

    static SKIP_CACHE: CachedPref<ScrollBars> = CachedPref::new(SystemScrollBars::DEFAULT.bars);
    static SKIP_CALLS: AtomicUsize = AtomicUsize::new(0);
    {
        let _leave = crate::platform::preferences::test_overrides::set_left_to_app(true);
        let bars = SKIP_CACHE.get_or_init_with(
            "rune-scroll-bars-test-skip",
            Duration::from_millis(50),
            || {
                SKIP_CALLS.fetch_add(1, Ordering::SeqCst);
                from_linux_overlay_scrolling(Some(false))
            },
            || {},
        );
        assert_eq!(bars, ScrollBars::WhenScrolling);
        assert_eq!(SKIP_CALLS.load(Ordering::SeqCst), 0);
    }

    static VALUE_CACHE: CachedPref<ScrollBars> = CachedPref::new(SystemScrollBars::DEFAULT.bars);
    static VALUE_CALLS: AtomicUsize = AtomicUsize::new(0);
    let _leave = crate::platform::preferences::test_overrides::set_left_to_app(false);
    let first = VALUE_CACHE.get_or_init_with(
        "rune-scroll-bars-test-val",
        Duration::from_secs(2),
        || {
            VALUE_CALLS.fetch_add(1, Ordering::SeqCst);
            from_linux_overlay_scrolling(Some(false))
        },
        || {},
    );
    assert_eq!(first, ScrollBars::Always);
    assert_eq!(VALUE_CALLS.load(Ordering::SeqCst), 1);

    // Subsequent reads return the cached value without invoking the reader again.
    let second = VALUE_CACHE.get_or_init_with(
        "rune-scroll-bars-test-val",
        Duration::from_secs(2),
        || {
            VALUE_CALLS.fetch_add(1, Ordering::SeqCst);
            from_linux_overlay_scrolling(Some(true))
        },
        || {},
    );
    assert_eq!(second, ScrollBars::Always);
    assert_eq!(VALUE_CALLS.load(Ordering::SeqCst), 1);
}

#[test]
fn windows_cache_refreshes_and_bumps_generation_only_on_change() {
    let cache = WindowsCache::new();
    assert_eq!(cache.generation(), 0);

    // Cold-start population does not bump generation.
    let calls = Cell::new(0usize);
    let initial = cache.get_or_init(|| {
        calls.set(calls.get() + 1);
        ScrollBars::WhenScrolling
    });
    assert_eq!(initial, SystemScrollBars::DEFAULT);
    assert_eq!(calls.get(), 1);
    assert_eq!(cache.generation(), 0);

    // Subsequent cached reads do not invoke the reader again.
    let again = cache.get_or_init(|| {
        calls.set(calls.get() + 1);
        ScrollBars::Always
    });
    assert_eq!(again.bars, ScrollBars::WhenScrolling);
    assert_eq!(calls.get(), 1);

    // Unchanged refresh is a no-op (no duplicate redraw).
    let (same, changed) = cache.refresh(ScrollBars::WhenScrolling);
    assert_eq!(same.bars, ScrollBars::WhenScrolling);
    assert!(!changed);
    assert_eq!(cache.generation(), 0);

    // Turning "Always show scrollbars" on updates state and bumps generation.
    let (always, changed) = cache.refresh(ScrollBars::Always);
    assert_eq!(always.bars, ScrollBars::Always);
    assert!(changed);
    assert_eq!(cache.generation(), 1);
    assert_eq!(cache.get_or_init(|| ScrollBars::WhenScrolling).bars, ScrollBars::Always);

    // Back-to-back WM_SETTINGCHANGE after AutoHideScrollBarsChanged deduplicates.
    let (_, changed) = cache.refresh(ScrollBars::Always);
    assert!(!changed);
    assert_eq!(cache.generation(), 1);

    // Turning "Always show scrollbars" back off returns to WhenScrolling and bumps again.
    let (off, changed) = cache.refresh(ScrollBars::WhenScrolling);
    assert_eq!(off.bars, ScrollBars::WhenScrolling);
    assert!(changed);
    assert_eq!(cache.generation(), 2);

    // Background worker publishing before the first `current()` does not spuriously bump.
    let early = WindowsCache::new();
    let (seeded, changed) = early.refresh(ScrollBars::Always);
    assert_eq!(seeded.bars, ScrollBars::Always);
    assert!(!changed);
    assert_eq!(early.generation(), 0);
    assert_eq!(early.get_or_init(|| ScrollBars::WhenScrolling).bars, ScrollBars::Always);
}

#[test]
fn headless_runtime_stays_default_even_when_host_prefers_always_and_rebuilds_on_change() {
    let always = SystemScrollBars { bars: ScrollBars::Always, ..SystemScrollBars::DEFAULT };
    let _host = test_overrides::set(always);
    // Outside a view, system_scroll_bars() reflects the host setting.
    assert_eq!(system_scroll_bars(), ScrollBars::Always);

    struct State {
        views: Rc<Cell<usize>>,
        memos: Rc<Cell<usize>>,
        seen_cx: Rc<Cell<ScrollBars>>,
        seen_fn: Rc<Cell<ScrollBars>>,
    }

    let views = Rc::new(Cell::new(0usize));
    let memos = Rc::new(Cell::new(0usize));
    let seen_cx = Rc::new(Cell::new(ScrollBars::Automatic));
    let seen_fn = Rc::new(Cell::new(ScrollBars::Automatic));

    let state = State {
        views: views.clone(),
        memos: memos.clone(),
        seen_cx: seen_cx.clone(),
        seen_fn: seen_fn.clone(),
    };
    let mut rt = Runtime::new(
        state,
        |s: &State, cx: &mut Cx<State>| -> El {
            s.views.set(s.views.get() + 1);
            let bars = cx.scroll_bars();
            s.seen_cx.set(bars);
            s.seen_fn.set(system_scroll_bars());
            let mc = s.memos.clone();
            el().size(160.0, 40.0).child(memo("sb-label", 0u8, move || {
                mc.set(mc.get() + 1);
                text(format!("{bars:?}"))
            }))
        },
        (160.0, 40.0),
        Env::new(true, 1.0),
    );

    // Headless runtime remains deterministically at SystemScrollBars::DEFAULT.
    assert_eq!(rt.system_scroll_bars(), ScrollBars::WhenScrolling);
    rt.frame(0.0);
    assert_eq!(seen_cx.get(), ScrollBars::WhenScrolling);
    assert_eq!(seen_fn.get(), ScrollBars::WhenScrolling);
    assert_eq!(views.get(), 1);
    assert_eq!(memos.get(), 1);

    // Focus refresh pulls reread() from the host (Always) and rebuilds view + memos.
    crate::input::host_events::refresh_focus_preferences(rt.core_mut(), None);
    assert_eq!(rt.system_scroll_bars(), ScrollBars::Always);
    rt.frame(0.0);
    assert_eq!(seen_cx.get(), ScrollBars::Always);
    assert_eq!(seen_fn.get(), ScrollBars::Always);
    assert_eq!(views.get(), 2);
    assert_eq!(memos.get(), 2);

    // Explicit CLI/window override wins over host preference.
    crate::input::host_events::refresh_focus_preferences(
        rt.core_mut(),
        Some(ScrollBars::WhenScrolling),
    );
    assert_eq!(rt.system_scroll_bars(), ScrollBars::WhenScrolling);
    rt.frame(0.0);
    assert_eq!(views.get(), 3);
    assert_eq!(memos.get(), 3);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_ui_settings_reads_auto_hide_on_calling_and_worker_thread() {
    let direct = win::read_ui_settings();
    let worker = std::thread::spawn(win::read_ui_settings)
        .join()
        .expect("worker thread panicked");
    assert_eq!(direct, worker);
}
