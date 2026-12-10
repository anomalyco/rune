use super::*;
use std::cell::Cell;
use std::rc::Rc;
use winit::window::Theme;

#[test]
fn macos_auto_stale_apple_interface_style_yields_to_live_effective_appearance() {
    let cache = MacSystemDarkCache::new();

    // macOS Appearance -> Auto: defaults holds stale "Dark", live NSApp.effectiveAppearance is Light.
    let initial = resolve_macos_system_dark(Some(false), Some("Dark"), true, cache.get());
    assert!(!initial, "live Light effectiveAppearance must override stale AppleInterfaceStyle=Dark");
    assert_eq!(cache.refresh(initial), (false, false));
    assert_eq!(cache.get(), Some(false));

    // OS switches Light -> Dark under Auto while AppleInterfaceStyle stays stale (absent/Light).
    let flipped_dark = resolve_macos_system_dark(Some(true), None, true, cache.get());
    assert!(flipped_dark, "live Dark effectiveAppearance must override stale absent defaults");
    assert_eq!(cache.refresh(flipped_dark), (true, true));
    assert_eq!(cache.get(), Some(true));

    // Duplicate sample with no real OS flip reports changed=false (no spurious redraw).
    let repeated_dark = resolve_macos_system_dark(Some(true), Some("Light"), true, cache.get());
    assert_eq!(cache.refresh(repeated_dark), (true, false));

    // OS switches Dark -> Light under Auto while AppleInterfaceStyle remains stale "Dark".
    let flipped_light = resolve_macos_system_dark(Some(false), Some("Dark"), true, cache.get());
    assert!(!flipped_light);
    assert_eq!(cache.refresh(flipped_light), (false, true));
    assert_eq!(cache.get(), Some(false));
}

#[test]
fn macos_auto_per_window_override_preserves_cx_system_dark_across_os_flips() {
    // Start in macOS Appearance -> Auto: live OS is Light, stale AppleInterfaceStyle is "Dark",
    // and the window forces ColorScheme::Dark (NSWindow.appearance = DarkAqua, NSApp.appearance = nil).
    let cache = MacSystemDarkCache::new();
    let os_dark = resolve_macos_system_dark(Some(false), Some("Dark"), true, cache.get());
    assert_eq!(cache.refresh(os_dark), (false, false));

    // Per-window Dark sets NSWindow.appearance=DarkAqua, so winit's Window::theme() echoes Dark.
    let winit_reported =
        window_theme_for_platform(ColorScheme::Dark, ColorScheme::System, ThemePlatform::MacOs);
    assert_eq!(winit_reported, Some(Theme::Dark));
    let init_dark = resolve_window_dark(None, cache.get(), winit_reported);
    assert!(!init_dark, "Cx::system_dark() must start Light despite per-window Dark and stale Dark defaults");

    let seen_dark = Rc::new(Cell::new(init_dark));
    let mut rt = crate::Runtime::new(
        seen_dark.clone(),
        |seen: &Rc<Cell<bool>>, cx| {
            seen.set(cx.system_dark());
            crate::el().size(120.0, 40.0)
        },
        (160.0, 80.0),
        crate::Env::new(init_dark, 1.0),
    );
    rt.core_mut().host.set_color_scheme(ColorScheme::Dark);
    rt.frame(0.0);
    assert!(!seen_dark.get());
    assert!(rt.surface_dark(), "per-window ColorScheme::Dark must stay dark while OS is Light");

    // OS flips Light -> Dark under Auto with stale absent defaults; NSApp.effectiveAppearance flips Dark.
    let flipped_dark = resolve_macos_system_dark(Some(true), None, true, cache.get());
    let (cached, changed) = cache.refresh(flipped_dark);
    assert!(changed);
    assert!(cached);
    rt.set_system_dark(cached);
    rt.frame(0.016);
    assert!(seen_dark.get(), "Cx::system_dark() must follow live Auto flip to Dark");
    assert!(rt.surface_dark());

    // OS flips Dark -> Light under Auto while AppleInterfaceStyle stays stale "Dark".
    let flipped_light = resolve_macos_system_dark(Some(false), Some("Dark"), true, cache.get());
    let (cached, changed) = cache.refresh(flipped_light);
    assert!(changed);
    assert!(!cached);
    rt.set_system_dark(cached);
    rt.frame(0.032);
    assert!(!seen_dark.get(), "Cx::system_dark() must follow live Auto flip back to Light");
    assert!(rt.surface_dark(), "per-window ColorScheme::Dark must remain pinned to Dark");

    // Clearing the per-window override to System immediately adopts the live Light OS appearance.
    rt.update(|_, tx| tx.set_color_scheme(ColorScheme::System));
    rt.frame(0.048);
    assert!(!seen_dark.get());
    assert!(!rt.surface_dark());
}

#[test]
fn macos_auto_app_override_preserves_cached_os_dark_without_stale_defaults_regression() {
    let cache = MacSystemDarkCache::new();

    // Live OS is Light under Auto while AppleInterfaceStyle is stale "Dark".
    let live_light = resolve_macos_system_dark(Some(false), Some("Dark"), true, cache.get());
    assert_eq!(cache.refresh(live_light), (false, false));

    // App sets AppHandle::set_color_scheme(ColorScheme::Dark) -> NSApp.appearance is non-nil,
    // so live_app_dark is None. Under Auto, cached OS Light must be preserved (never overwritten
    // by stale AppleInterfaceStyle="Dark" or the echoed ThemeChanged(Dark)).
    let while_overridden = resolve_macos_system_dark(None, Some("Dark"), true, cache.get());
    assert!(!while_overridden);
    assert_eq!(cache.refresh(while_overridden), (false, false));
    assert!(!resolve_theme_changed_dark(Some(while_overridden), Theme::Dark));

    // Under Manual mode (switches_automatically == false), an app-wide override still observes
    // real OS flips via AppleInterfaceStyle.
    let manual_dark = resolve_macos_system_dark(None, Some("Dark"), false, cache.get());
    assert!(manual_dark);
    assert_eq!(cache.refresh(manual_dark), (true, true));
    let manual_light = resolve_macos_system_dark(None, None, false, cache.get());
    assert!(!manual_light);
    assert_eq!(cache.refresh(manual_light), (false, true));

    // Clearing the app-wide override back to System restores live NSApp.effectiveAppearance reads.
    let after_restore = resolve_macos_system_dark(Some(true), None, true, cache.get());
    assert!(after_restore);
    assert_eq!(cache.refresh(after_restore), (true, true));
}

#[test]
fn resolve_theme_changed_dark_tracks_macos_auto_flips_and_ignores_spurious_echoes() {
    let cache = MacSystemDarkCache::new();

    // Auto mode with stale AppleInterfaceStyle="Dark": OS is Dark, then flips to Light, then Dark.
    let step1 = resolve_macos_system_dark(Some(true), Some("Dark"), true, cache.get());
    assert_eq!(cache.refresh(step1), (true, false));
    assert!(resolve_theme_changed_dark(Some(step1), Theme::Dark));

    // OS flips Dark -> Light under Auto while defaults stays "Dark"; winit sends ThemeChanged(Light).
    let step2 = resolve_macos_system_dark(Some(false), Some("Dark"), true, cache.get());
    assert_eq!(cache.refresh(step2), (false, true));
    assert!(
        !resolve_theme_changed_dark(Some(step2), Theme::Light),
        "ThemeChanged(Light) under Auto must resolve to Light even with stale defaults=Dark",
    );

    // Spurious ThemeChanged(Dark) echoed by a per-window ColorScheme::Dark override while OS is
    // still Light under Auto must NOT overwrite Cx::system_dark().
    assert!(
        !resolve_theme_changed_dark(Some(step2), Theme::Dark),
        "spurious per-window Dark echo must not corrupt live Light OS state",
    );

    // OS flips Light -> Dark under Auto while defaults stays absent; winit sends ThemeChanged(Dark).
    let step3 = resolve_macos_system_dark(Some(true), None, true, cache.get());
    assert_eq!(cache.refresh(step3), (true, true));
    assert!(resolve_theme_changed_dark(Some(step3), Theme::Dark));
}
