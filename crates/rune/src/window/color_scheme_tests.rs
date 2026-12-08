use super::*;
use winit::window::Theme;

#[test]
fn default_is_system_and_maps_to_none() {
    assert_eq!(ColorScheme::default(), ColorScheme::System);
    assert_eq!(ColorScheme::System.winit_theme(), None);
    assert_eq!(ColorScheme::Light.winit_theme(), Some(Theme::Light));
    assert_eq!(ColorScheme::Dark.winit_theme(), Some(Theme::Dark));
}

#[test]
fn macos_appearance_names_match_appkit_constants() {
    assert_eq!(ColorScheme::System.macos_appearance_name(), None);
    assert_eq!(ColorScheme::Light.macos_appearance_name(), Some("NSAppearanceNameAqua"));
    assert_eq!(ColorScheme::Dark.macos_appearance_name(), Some("NSAppearanceNameDarkAqua"));
}

#[test]
fn u8_encoding_round_trips_and_clamps_unknown_values_to_system() {
    for scheme in [ColorScheme::System, ColorScheme::Light, ColorScheme::Dark] {
        assert_eq!(ColorScheme::from_u8(scheme.to_u8()), scheme);
    }
    assert_eq!(ColorScheme::from_u8(3), ColorScheme::System);
    assert_eq!(ColorScheme::from_u8(u8::MAX), ColorScheme::System);
}

#[test]
fn per_window_override_takes_precedence_over_app_scheme_while_system_inherits() {
    let cases = [
        (ColorScheme::System, ColorScheme::System, ColorScheme::System),
        (ColorScheme::System, ColorScheme::Light, ColorScheme::Light),
        (ColorScheme::System, ColorScheme::Dark, ColorScheme::Dark),
        (ColorScheme::Light, ColorScheme::System, ColorScheme::Light),
        (ColorScheme::Light, ColorScheme::Light, ColorScheme::Light),
        (ColorScheme::Light, ColorScheme::Dark, ColorScheme::Light),
        (ColorScheme::Dark, ColorScheme::System, ColorScheme::Dark),
        (ColorScheme::Dark, ColorScheme::Light, ColorScheme::Dark),
        (ColorScheme::Dark, ColorScheme::Dark, ColorScheme::Dark),
    ];
    for (window, app, expected) in cases {
        assert_eq!(window.effective_for_window(app), expected, "window={window:?} app={app:?}");
    }
}

#[test]
fn platform_resolution_lets_macos_inherit_nsapp_and_resolves_linux_explicitly() {
    for app in [ColorScheme::System, ColorScheme::Light, ColorScheme::Dark] {
        // On macOS, a System window keeps NSWindow.appearance == nil so it inherits NSApp.appearance.
        assert_eq!(window_theme_for_platform(ColorScheme::System, app, ThemePlatform::MacOs), None);
        assert_eq!(window_theme_for_platform(ColorScheme::Light, app, ThemePlatform::MacOs), Some(Theme::Light));
        assert_eq!(window_theme_for_platform(ColorScheme::Dark, app, ThemePlatform::MacOs), Some(Theme::Dark));

        // On Windows, a System window inherits the app-wide scheme and passes None for System.
        assert_eq!(window_theme_for_platform(ColorScheme::System, app, ThemePlatform::Windows), app.winit_theme());
        assert_eq!(window_theme_for_platform(ColorScheme::Light, app, ThemePlatform::Windows), Some(Theme::Light));
        assert_eq!(window_theme_for_platform(ColorScheme::Dark, app, ThemePlatform::Windows), Some(Theme::Dark));

        // On Linux, every window resolves to an explicit Some(Theme::Dark | Light) so winit never
        // passes None to sctk-adwaita's dbus-send fallback (or X11's hardcoded dark None).
        for system_dark in [true, false] {
            let linux = ThemePlatform::Linux { system_dark };
            let expected_system = match app {
                ColorScheme::Dark => Some(Theme::Dark),
                ColorScheme::Light => Some(Theme::Light),
                ColorScheme::System => Some(if system_dark { Theme::Dark } else { Theme::Light }),
            };
            assert_eq!(window_theme_for_platform(ColorScheme::System, app, linux), expected_system);
            assert_eq!(window_theme_for_platform(ColorScheme::Light, app, linux), Some(Theme::Light));
            assert_eq!(window_theme_for_platform(ColorScheme::Dark, app, linux), Some(Theme::Dark));
        }
    }
}

#[test]
fn fake_window_sink_applies_only_on_change_and_retains_across_recreation() {
    struct FakeHost {
        window_scheme: ColorScheme,
        applied: Option<Theme>,
        applied_log: Vec<Option<Theme>>,
        live: bool,
    }
    impl FakeHost {
        fn create(&mut self, app_scheme: ColorScheme, platform: ThemePlatform) -> Option<Theme> {
            let theme = window_theme_for_platform(self.window_scheme, app_scheme, platform);
            self.applied = theme;
            self.live = true;
            theme
        }
        fn destroy(&mut self) {
            self.live = false;
        }
        fn sync(&mut self, app_scheme: ColorScheme, platform: ThemePlatform) {
            if !self.live { return; }
            let target = window_theme_for_platform(self.window_scheme, app_scheme, platform);
            let log = &mut self.applied_log;
            sync_window_theme(&mut self.applied, target, |t| log.push(t));
        }
    }

    // Windows: two windows, one inheriting (System) and one pinned (Light).
    let mut main = FakeHost { window_scheme: ColorScheme::System, applied: None, applied_log: Vec::new(), live: false };
    let mut pinned = FakeHost { window_scheme: ColorScheme::Light, applied: None, applied_log: Vec::new(), live: false };
    let mut app_scheme = ColorScheme::System;

    assert_eq!(main.create(app_scheme, ThemePlatform::Windows), None);
    assert_eq!(pinned.create(app_scheme, ThemePlatform::Windows), Some(Theme::Light));

    // App-wide Dark affects main (System), leaves pinned (Light) untouched.
    app_scheme = ColorScheme::Dark;
    main.sync(app_scheme, ThemePlatform::Windows);
    pinned.sync(app_scheme, ThemePlatform::Windows);
    // Repeated sync with same app_scheme is a no-op (no duplicate set_theme calls).
    main.sync(app_scheme, ThemePlatform::Windows);
    assert_eq!(main.applied_log, vec![Some(Theme::Dark)]);
    assert!(pinned.applied_log.is_empty());

    // Recreate both windows: main inherits app-wide Dark, pinned retains Light.
    main.destroy();
    pinned.destroy();
    assert_eq!(main.create(app_scheme, ThemePlatform::Windows), Some(Theme::Dark));
    assert_eq!(pinned.create(app_scheme, ThemePlatform::Windows), Some(Theme::Light));

    // Switching app-wide back to System returns main to None (OS theme); pinned stays Light.
    app_scheme = ColorScheme::System;
    main.sync(app_scheme, ThemePlatform::Windows);
    pinned.sync(app_scheme, ThemePlatform::Windows);
    assert_eq!(main.applied_log, vec![Some(Theme::Dark), None]);
    assert!(pinned.applied_log.is_empty());

    // Per-window override on main while hidden is retained when recreated.
    main.destroy();
    main.window_scheme = ColorScheme::Dark;
    main.sync(app_scheme, ThemePlatform::Windows);
    assert_eq!(main.applied_log.len(), 2);
    assert_eq!(main.create(app_scheme, ThemePlatform::Windows), Some(Theme::Dark));
}

#[test]
fn linux_system_window_tracks_desktop_scheme_live_without_falling_back_to_none() {
    struct FakeLinuxHost {
        window_scheme: ColorScheme,
        applied: Option<Theme>,
        applied_log: Vec<Option<Theme>>,
    }
    impl FakeLinuxHost {
        fn create(window_scheme: ColorScheme, app_scheme: ColorScheme, system_dark: bool) -> Self {
            let applied = window_theme_for_platform(
                window_scheme,
                app_scheme,
                ThemePlatform::Linux { system_dark },
            );
            Self { window_scheme, applied, applied_log: Vec::new() }
        }
        fn sync(&mut self, app_scheme: ColorScheme, system_dark: bool) {
            let target = window_theme_for_platform(
                self.window_scheme,
                app_scheme,
                ThemePlatform::Linux { system_dark },
            );
            let log = &mut self.applied_log;
            sync_window_theme(&mut self.applied, target, |t| log.push(t));
        }
    }

    // Dark GNOME/Wayland desktop (e.g. Fedora Silverblue without dbus-send): ColorScheme::System
    // starts explicitly Dark, never None.
    let mut main = FakeLinuxHost::create(ColorScheme::System, ColorScheme::System, true);
    let mut pinned = FakeLinuxHost::create(ColorScheme::Light, ColorScheme::System, true);
    assert_eq!(main.applied, Some(Theme::Dark));
    assert_eq!(pinned.applied, Some(Theme::Light));

    // Repeated paint with unchanged desktop theme issues zero set_theme calls.
    main.sync(ColorScheme::System, true);
    assert!(main.applied_log.is_empty());

    // Live desktop switch to light updates System window's CSD theme; pinned window stays Light.
    main.sync(ColorScheme::System, false);
    pinned.sync(ColorScheme::System, false);
    main.sync(ColorScheme::System, false);
    assert_eq!(main.applied_log, vec![Some(Theme::Light)]);
    assert!(pinned.applied_log.is_empty());

    // App-wide Dark override pins System window to Dark even while desktop is light.
    main.sync(ColorScheme::Dark, false);
    assert_eq!(main.applied_log, vec![Some(Theme::Light), Some(Theme::Dark)]);

    // Returning app-wide scheme to System immediately follows the current light desktop.
    main.sync(ColorScheme::System, false);
    assert_eq!(main.applied_log, vec![Some(Theme::Light), Some(Theme::Dark), Some(Theme::Light)]);

    // Desktop switching back to dark updates the System window to Dark again.
    main.sync(ColorScheme::System, true);
    assert_eq!(
        main.applied_log,
        vec![Some(Theme::Light), Some(Theme::Dark), Some(Theme::Light), Some(Theme::Dark)],
    );
}

#[test]
fn fake_macos_app_appearance_sink_maps_all_schemes_in_order() {
    struct FakeMacOsApp {
        current: Option<&'static str>,
        history: Vec<Option<&'static str>>,
    }
    impl FakeMacOsApp {
        fn set(&mut self, scheme: ColorScheme) {
            let name = scheme.macos_appearance_name();
            self.current = name;
            self.history.push(name);
        }
    }
    let mut fake = FakeMacOsApp { current: None, history: Vec::new() };

    fake.set(ColorScheme::Light);
    assert_eq!(fake.current, Some("NSAppearanceNameAqua"));
    fake.set(ColorScheme::Dark);
    assert_eq!(fake.current, Some("NSAppearanceNameDarkAqua"));
    fake.set(ColorScheme::System);
    assert_eq!(fake.current, None);
    assert_eq!(fake.history, vec![Some("NSAppearanceNameAqua"), Some("NSAppearanceNameDarkAqua"), None]);
}

#[test]
fn system_theme_change_updates_cx_system_dark_invalidates_memos_and_resolves_backdrop_dark() {
    use std::cell::Cell;
    use std::rc::Rc;

    // Effective dark follows system_dark when ColorScheme::System, and stays pinned under
    // explicit Light/Dark overrides (matching both titlebar and WindowBackdrop DWM dark sync).
    assert!(ColorScheme::System.effective_dark(ColorScheme::System, true));
    assert!(!ColorScheme::System.effective_dark(ColorScheme::System, false));
    assert!(ColorScheme::System.effective_dark(ColorScheme::Dark, false));
    assert!(!ColorScheme::System.effective_dark(ColorScheme::Light, true));
    assert!(ColorScheme::Dark.effective_dark(ColorScheme::Light, false));
    assert!(!ColorScheme::Light.effective_dark(ColorScheme::Dark, true));

    // Feeding winit's WindowEvent::ThemeChanged payload into Runtime::set_system_dark updates
    // Cx::system_dark(), marks the view dirty, and invalidates memos.
    struct State {
        seen_dark: Rc<Cell<bool>>,
        view_runs: Rc<Cell<u32>>,
        memo_runs: Rc<Cell<u32>>,
    }
    let seen_dark = Rc::new(Cell::new(true));
    let view_runs = Rc::new(Cell::new(0));
    let memo_runs = Rc::new(Cell::new(0));
    let mut rt = crate::Runtime::new(
        State {
            seen_dark: seen_dark.clone(),
            view_runs: view_runs.clone(),
            memo_runs: memo_runs.clone(),
        },
        |s: &State, cx: &mut crate::Cx<State>| {
            s.view_runs.set(s.view_runs.get() + 1);
            let dark = cx.system_dark();
            s.seen_dark.set(dark);
            let memo_runs = s.memo_runs.clone();
            crate::memo("theme-memo", 0u32, move || {
                memo_runs.set(memo_runs.get() + 1);
                crate::el().size(if dark { 80.0 } else { 40.0 }, 20.0)
            })
        },
        (160.0, 80.0),
        crate::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(seen_dark.get());
    assert_eq!((view_runs.get(), memo_runs.get()), (1, 1));

    // Simulates WindowEvent::ThemeChanged(Theme::Light) -> rt.set_system_dark(false).
    rt.set_system_dark(Theme::Light == Theme::Dark);
    rt.frame(1.0);
    assert!(!seen_dark.get(), "Cx::system_dark() must follow ThemeChanged(Light)");
    assert_eq!((view_runs.get(), memo_runs.get()), (2, 2));

    // Duplicate ThemeChanged(Light) is a no-op (zero view/memo rebuilds).
    rt.set_system_dark(Theme::Light == Theme::Dark);
    rt.frame(2.0);
    assert_eq!((view_runs.get(), memo_runs.get()), (2, 2));

    // Simulates WindowEvent::ThemeChanged(Theme::Dark) -> rt.set_system_dark(true).
    rt.set_system_dark(Theme::Dark == Theme::Dark);
    rt.frame(3.0);
    assert!(seen_dark.get(), "Cx::system_dark() must follow ThemeChanged(Dark)");
    assert_eq!((view_runs.get(), memo_runs.get()), (3, 3));
}

#[test]
fn surface_dark_honors_color_scheme_when_root_has_no_opaque_fill_and_matches_win32_menu_theme() {
    let cases = [
        // No opaque root fill (e.g. rune_kit::root or transparent/vibrancy/material window):
        // explicit Light/Dark wins over system_dark; System falls back to system_dark.
        (ColorScheme::System, None, true, true),
        (ColorScheme::System, None, false, false),
        (ColorScheme::Light, None, true, false),
        (ColorScheme::Light, None, false, false),
        (ColorScheme::Dark, None, false, true),
        (ColorScheme::Dark, None, true, true),
        // Opaque root fill present: matches the rendered root surface.
        (ColorScheme::System, Some(true), false, true),
        (ColorScheme::System, Some(false), true, false),
        (ColorScheme::Light, Some(false), true, false),
        (ColorScheme::Light, Some(true), false, true),
        (ColorScheme::Dark, Some(true), false, true),
        (ColorScheme::Dark, Some(false), true, false),
    ];
    for (scheme, backdrop_dark, system_dark, expected_dark) in cases {
        assert_eq!(
            scheme.surface_dark(backdrop_dark, system_dark),
            expected_dark,
            "scheme={scheme:?} backdrop_dark={backdrop_dark:?} system_dark={system_dark}",
        );
        #[cfg(target_os = "windows")]
        {
            use crate::platform::win32::dark_mode::{MenuTheme, menu_theme_for_window};
            let menu = menu_theme_for_window(scheme, backdrop_dark, system_dark);
            let menu_dark = match menu {
                MenuTheme::Dark => true,
                MenuTheme::Light => false,
                MenuTheme::System => system_dark,
            };
            assert_eq!(
                menu_dark, expected_dark,
                "menu_theme_for_window diverged for scheme={scheme:?} backdrop_dark={backdrop_dark:?} system_dark={system_dark}",
            );
        }
    }
}

#[test]
fn runtime_surface_dark_and_help_look_honor_color_scheme_without_opaque_root_fill() {
    use crate::{Color, HelpLook, el};

    // Unfilled root (like rune_kit::root) on a dark OS with ColorScheme::Light.
    let mut rt = crate::Runtime::new(
        (),
        |_: &(), _: &mut crate::Cx<()>| {
            el().w_full().h_full().child(el().size(40.0, 20.0).help("Copy"))
        },
        (200.0, 120.0),
        crate::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.backdrop_dark(), None);
    assert!(rt.surface_dark(), "System scheme with no root fill falls back to system_dark=true");
    assert_eq!(rt.core().help_look(), HelpLook::system(true));

    // Setting ColorScheme::Light via Tx makes menus, tooltips, and label drag previews light.
    rt.update(|_, tx| tx.set_color_scheme(ColorScheme::Light));
    assert!(!rt.surface_dark(), "ColorScheme::Light must win over system_dark=true when root has no fill");
    assert_eq!(rt.core().help_look(), HelpLook::system(false));
    assert_eq!(rt.core_mut().label_drag_preview_fill("Item"), HelpLook::system(false).fill);

    // Switching to ColorScheme::Dark on a light OS makes menus, tooltips, and drag previews dark.
    rt.set_system_dark(false);
    rt.update(|_, tx| tx.set_color_scheme(ColorScheme::Dark));
    assert!(rt.surface_dark(), "ColorScheme::Dark must win over system_dark=false when root has no fill");
    assert_eq!(rt.core().help_look(), HelpLook::system(true));
    assert_eq!(rt.core_mut().label_drag_preview_fill("Item"), HelpLook::system(true).fill);

    // Transparent window (Mica/Acrylic/vibrancy): backdrop_dark() is None even with a filled root,
    // so explicit ColorScheme still controls menus and tooltips.
    let mut transparent_rt = crate::Runtime::new(
        (),
        |_: &(), _: &mut crate::Cx<()>| {
            el().w_full().h_full().fill(Color { r: 0.05, g: 0.05, b: 0.06, a: 1.0 })
        },
        (200.0, 120.0),
        crate::Env::new(true, 1.0),
    );
    transparent_rt.core_mut().transparent = true;
    transparent_rt.frame(0.0);
    assert_eq!(transparent_rt.backdrop_dark(), None);
    transparent_rt.update(|_, tx| tx.set_color_scheme(ColorScheme::Light));
    assert!(!transparent_rt.surface_dark(), "transparent window must honor ColorScheme::Light");
    assert_eq!(transparent_rt.core().help_look(), HelpLook::system(false));

    // App-wide ColorScheme is inherited by ColorScheme::System windows and overridden per-window.
    transparent_rt.update(|_, tx| tx.set_color_scheme(ColorScheme::System));
    assert!(!transparent_rt.core().surface_dark_with_app(ColorScheme::Light));
    assert!(transparent_rt.core().surface_dark_with_app(ColorScheme::Dark));
    assert!(transparent_rt.core().surface_dark_with_app(ColorScheme::System));

    transparent_rt.update(|_, tx| tx.set_color_scheme(ColorScheme::Dark));
    assert!(transparent_rt.core().surface_dark_with_app(ColorScheme::Light));

    // CLI --theme override takes precedence over per-window and app schemes.
    transparent_rt.core_mut().host.set_theme_override(Some(ColorScheme::Light));
    assert!(!transparent_rt.core().surface_dark_with_app(ColorScheme::Dark));
}

#[test]
fn start_web_runtime_seeds_app_color_scheme_for_transparent_and_unfilled_roots() {
    let app = crate::App::new(crate::AppSpec::new("WebScheme", (200.0, 120.0), || (), |_, _| crate::el()))
        .window_options(crate::WindowOptions { transparent: true, ..crate::WindowOptions::default() })
        .color_scheme(ColorScheme::Light);
    let (mut rt, ..) = crate::platform::web_math::start_web_runtime(
        app,
        (200.0, 120.0),
        crate::Env::new(true, 1.0),
        std::sync::Arc::new(|| {}),
        std::sync::Arc::new(|| {}),
    );
    rt.frame(0.0);
    assert_eq!(rt.backdrop_dark(), None);
    assert!(!rt.surface_dark());
    assert_eq!(rt.core().help_look(), crate::HelpLook::system(false));
}

#[test]
fn parse_macos_interface_style_matches_dark_case_insensitively() {
    assert!(!parse_macos_interface_style(None));
    assert!(!parse_macos_interface_style(Some("")));
    assert!(!parse_macos_interface_style(Some("Light")));
    assert!(!parse_macos_interface_style(Some("light")));
    assert!(!parse_macos_interface_style(Some("Graphite")));
    assert!(parse_macos_interface_style(Some("Dark")));
    assert!(parse_macos_interface_style(Some("dark")));
    assert!(parse_macos_interface_style(Some("DARK")));
    assert!(parse_macos_interface_style(Some("  Dark \n")));
}

#[test]
fn mac_system_dark_cache_initializes_once_and_reports_only_real_flips() {
    use std::cell::Cell;

    let cache = MacSystemDarkCache::new();
    let reads = Cell::new(0u32);
    assert!(cache.get_or_init(|| {
        reads.set(reads.get() + 1);
        true
    }));
    assert!(cache.get_or_init(|| {
        reads.set(reads.get() + 1);
        false
    }));
    assert_eq!(reads.get(), 1);

    // Refreshing with the same value reports changed=false; flipping reports changed=true.
    assert_eq!(cache.refresh(true), (true, false));
    assert_eq!(cache.refresh(false), (false, true));
    assert_eq!(cache.refresh(false), (false, false));
    assert_eq!(cache.refresh(true), (true, true));

    // Refreshing an uninitialized cache seeds it without flagging a spurious change.
    let fresh = MacSystemDarkCache::new();
    assert_eq!(fresh.refresh(false), (false, false));
    assert!(!fresh.get_or_init(|| unreachable!()));
    assert_eq!(fresh.refresh(true), (true, true));
}

#[test]
fn resolve_window_dark_and_theme_changed_decouple_os_appearance_from_overrides() {
    for os_dark in [true, false] {
        for override_theme in [None, Some(Theme::Light), Some(Theme::Dark)] {
            // Authoritative OS reading (macOS/Linux) ignores winit's overridden window.theme().
            assert_eq!(
                resolve_window_dark(None, Some(os_dark), override_theme),
                os_dark,
                "os_dark={os_dark} override_theme={override_theme:?}",
            );
            // CLI --theme override always takes precedence.
            assert!(!resolve_window_dark(Some("light"), Some(os_dark), override_theme));
            assert!(resolve_window_dark(Some("dark"), Some(os_dark), override_theme));
        }

        // Authoritative OS reading ignores spurious ThemeChanged echoed by ColorScheme overrides.
        assert_eq!(resolve_theme_changed_dark(Some(os_dark), Theme::Light), os_dark);
        assert_eq!(resolve_theme_changed_dark(Some(os_dark), Theme::Dark), os_dark);
    }

    // Without an authoritative OS reading (Windows), falls back to window.theme() and defaults dark.
    assert!(!resolve_window_dark(None, None, Some(Theme::Light)));
    assert!(resolve_window_dark(None, None, Some(Theme::Dark)));
    assert!(resolve_window_dark(None, None, None));
    assert!(!resolve_window_dark(Some("light"), None, Some(Theme::Dark)));
    assert!(resolve_window_dark(Some("dark"), None, Some(Theme::Light)));
    assert!(!resolve_theme_changed_dark(None, Theme::Light));
    assert!(resolve_theme_changed_dark(None, Theme::Dark));
}

#[test]
fn macos_per_window_and_app_color_scheme_overrides_never_corrupt_cx_system_dark() {
    use std::cell::Cell;
    use std::rc::Rc;

    for initial_os_dark in [true, false] {
        let mut os_dark = initial_os_dark;
        let cache = MacSystemDarkCache::new();
        assert_eq!(cache.refresh(os_dark), (os_dark, false));

        // 1. Per-window Light -> Dark -> System starting with opposite explicit ColorScheme.
        let mut window_scheme = ColorScheme::Light;
        let mut app_scheme = ColorScheme::System;
        // winit's Window::theme() on macOS echoes NSWindow.appearance (Light).
        let winit_reported = window_theme_for_platform(window_scheme, app_scheme, ThemePlatform::MacOs);
        assert_eq!(winit_reported, Some(Theme::Light));
        let init_dark = resolve_window_dark(None, Some(cache.get_or_init(|| unreachable!())), winit_reported);
        assert_eq!(init_dark, initial_os_dark);

        let seen_dark = Rc::new(Cell::new(init_dark));
        let view_runs = Rc::new(Cell::new(0u32));
        let memo_runs = Rc::new(Cell::new(0u32));
        let mut rt = crate::Runtime::new(
            (window_scheme, seen_dark.clone(), view_runs.clone(), memo_runs.clone()),
            |s: &(ColorScheme, Rc<Cell<bool>>, Rc<Cell<u32>>, Rc<Cell<u32>>), cx| {
                s.2.set(s.2.get() + 1);
                let sys = cx.system_dark();
                s.1.set(sys);
                let effective = match s.0 {
                    ColorScheme::Dark => true,
                    ColorScheme::Light => false,
                    ColorScheme::System => sys,
                };
                let mr = s.3.clone();
                crate::memo("mac-theme", effective, move || {
                    mr.set(mr.get() + 1);
                    crate::el().size(if effective { 100.0 } else { 50.0 }, 24.0)
                })
            },
            (160.0, 80.0),
            crate::Env::new(init_dark, 1.0),
        );
        rt.core_mut().host.set_color_scheme(window_scheme);
        rt.frame(0.0);
        assert_eq!(seen_dark.get(), initial_os_dark);
        assert!(!rt.surface_dark(), "explicit per-window Light still styles unfilled window chrome");

        // Switch per-window Light -> Dark -> System; Cx::system_dark() tracks OS throughout.
        window_scheme = ColorScheme::Dark;
        assert_eq!(
            window_theme_for_platform(window_scheme, app_scheme, ThemePlatform::MacOs),
            Some(Theme::Dark),
        );
        rt.update(|s, tx| {
            s.0 = ColorScheme::Dark;
            tx.set_color_scheme(ColorScheme::Dark);
        });
        rt.frame(0.016);
        assert_eq!(seen_dark.get(), initial_os_dark);
        assert!(rt.surface_dark());

        window_scheme = ColorScheme::System;
        assert_eq!(
            window_theme_for_platform(window_scheme, app_scheme, ThemePlatform::MacOs),
            None,
        );
        rt.update(|s, tx| {
            s.0 = ColorScheme::System;
            tx.set_color_scheme(ColorScheme::System);
        });
        rt.frame(0.032);
        assert_eq!(seen_dark.get(), initial_os_dark, "Light -> Dark -> System must never get stuck");
        assert_eq!(rt.surface_dark(), initial_os_dark);

        // 2. App-wide Light -> System: AppKit KVO emits ThemeChanged(Light), then ThemeChanged(Dark).
        let override_scheme = if initial_os_dark { ColorScheme::Light } else { ColorScheme::Dark };
        let echoed_theme = if initial_os_dark { Theme::Light } else { Theme::Dark };
        let restored_theme = if initial_os_dark { Theme::Dark } else { Theme::Light };

        app_scheme = override_scheme;
        assert_eq!(
            window_theme_for_platform(ColorScheme::System, app_scheme, ThemePlatform::MacOs),
            None,
            "System window keeps NSWindow.appearance == nil to inherit NSApp.appearance",
        );
        rt.update(|s, _| s.0 = override_scheme);
        rt.frame(0.048);
        let builds_after_override = (view_runs.get(), memo_runs.get());

        // Simulated delayed WindowEvent::ThemeChanged triggered by NSApp.setAppearance(...).
        let resolved_after_override = resolve_theme_changed_dark(Some(os_dark), echoed_theme);
        assert_eq!(resolved_after_override, initial_os_dark);
        rt.set_system_dark(resolved_after_override);
        rt.frame(0.064);
        assert_eq!(seen_dark.get(), initial_os_dark);
        assert_eq!(
            (view_runs.get(), memo_runs.get()),
            builds_after_override,
            "spurious ThemeChanged from AppHandle::set_color_scheme must not rebuild views/memos",
        );

        // Returning app-wide scheme to System sees the true OS dark state immediately on the same frame.
        app_scheme = ColorScheme::System;
        rt.update(|s, _| s.0 = ColorScheme::System);
        rt.frame(0.080);
        assert_eq!(seen_dark.get(), initial_os_dark);
        let builds_after_system = (view_runs.get(), memo_runs.get());
        assert_eq!(builds_after_system.0, builds_after_override.0 + 1);

        // Subsequent WindowEvent::ThemeChanged when NSApp.setAppearance(nil) settles is a no-op.
        let resolved_after_restore = resolve_theme_changed_dark(Some(os_dark), restored_theme);
        rt.set_system_dark(resolved_after_restore);
        rt.frame(0.096);
        assert_eq!((view_runs.get(), memo_runs.get()), builds_after_system);

        // 3. Live OS appearance flip while an explicit per-window override is active.
        window_scheme = ColorScheme::Light;
        rt.update(|s, tx| {
            s.0 = ColorScheme::Light;
            tx.set_color_scheme(ColorScheme::Light);
        });
        rt.frame(0.112);

        os_dark = !initial_os_dark;
        let (cached_dark, changed) = cache.refresh(os_dark);
        assert!(changed);
        assert_eq!(cached_dark, !initial_os_dark);
        rt.set_system_dark(cached_dark);
        rt.frame(0.128);
        assert_eq!(
            seen_dark.get(),
            !initial_os_dark,
            "Cx::system_dark() must update live when OS flips even under ColorScheme::Light",
        );
        assert_eq!(
            window_theme_for_platform(window_scheme, app_scheme, ThemePlatform::MacOs),
            Some(Theme::Light),
            "per-window NSWindow.appearance stays pinned to Light across OS flip",
        );
        assert!(!rt.surface_dark());

        // Switching the window back to System immediately observes the flipped OS appearance.
        rt.update(|s, tx| {
            s.0 = ColorScheme::System;
            tx.set_color_scheme(ColorScheme::System);
        });
        rt.frame(0.144);
        assert_eq!(seen_dark.get(), !initial_os_dark);
        assert_eq!(rt.surface_dark(), !initial_os_dark);
    }
}

#[test]
fn windows_restart_with_explicit_color_scheme_preserves_os_system_dark_and_follows_flips() {
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::platform::preferences::{WindowsSystemDarkCache, apps_use_light_theme_is_dark};

    for (initial_dword, initial_os_dark, launch_scheme) in [
        (0u32, true, ColorScheme::Light),
        (1u32, false, ColorScheme::Dark),
    ] {
        let cache = WindowsSystemDarkCache::new();
        let sampled = apps_use_light_theme_is_dark(Some(initial_dword));
        assert_eq!(sampled, Some(initial_os_dark));
        assert_eq!(cache.refresh(sampled), (Some(initial_os_dark), false));

        // On Windows restart with an explicit ColorScheme, winit initializes Window::theme() to
        // that override; authoritative AppsUseLightTheme prevents poisoning env.system_dark.
        let winit_reported = window_theme_for_platform(
            launch_scheme,
            ColorScheme::System,
            ThemePlatform::Windows,
        );
        assert_eq!(winit_reported, launch_scheme.winit_theme());
        let init_dark = resolve_window_dark(
            None,
            cache.get_or_init(|| unreachable!()),
            winit_reported,
        );
        assert_eq!(init_dark, initial_os_dark);

        // Absent registry key falls back cleanly to Window::theme().
        assert_eq!(
            resolve_window_dark(None, apps_use_light_theme_is_dark(None), winit_reported),
            launch_scheme == ColorScheme::Dark,
        );

        let seen_dark = Rc::new(Cell::new(init_dark));
        let mut rt = crate::Runtime::new(
            (launch_scheme, seen_dark.clone()),
            |s: &(ColorScheme, Rc<Cell<bool>>), cx| {
                s.1.set(cx.system_dark());
                crate::el().size(100.0, 24.0)
            },
            (160.0, 80.0),
            crate::Env::new(init_dark, 1.0),
        );
        rt.core_mut().host.set_color_scheme(launch_scheme);
        rt.frame(0.0);
        assert_eq!(seen_dark.get(), initial_os_dark);
        assert_eq!(rt.surface_dark(), launch_scheme == ColorScheme::Dark);

        // Switching to System immediately adopts the live OS dark mode (never stuck on launch override).
        assert_eq!(
            window_theme_for_platform(ColorScheme::System, ColorScheme::System, ThemePlatform::Windows),
            None,
        );
        rt.update(|s, tx| {
            s.0 = ColorScheme::System;
            tx.set_color_scheme(ColorScheme::System);
        });
        rt.frame(0.016);
        assert_eq!(seen_dark.get(), initial_os_dark);
        assert_eq!(rt.surface_dark(), initial_os_dark);

        // Subsequent OS flip while in System updates both cache and runtime via ThemeChanged.
        let flipped_dword = if initial_dword == 0 { 1 } else { 0 };
        let flipped_os = apps_use_light_theme_is_dark(Some(flipped_dword));
        assert_eq!(cache.refresh(flipped_os), (Some(!initial_os_dark), true));
        let event_theme = if !initial_os_dark { Theme::Dark } else { Theme::Light };
        rt.set_system_dark(resolve_theme_changed_dark(flipped_os, event_theme));
        rt.frame(0.032);
        assert_eq!(seen_dark.get(), !initial_os_dark);
        assert_eq!(rt.surface_dark(), !initial_os_dark);

        // Re-applying an explicit override and flipping the OS back keeps surface_dark pinned
        // while Cx::system_dark() updates live and switching back to System restores it.
        rt.update(|s, tx| {
            s.0 = launch_scheme;
            tx.set_color_scheme(launch_scheme);
        });
        rt.frame(0.048);
        assert_eq!(rt.surface_dark(), launch_scheme == ColorScheme::Dark);

        let restored_os = apps_use_light_theme_is_dark(Some(initial_dword));
        assert_eq!(cache.refresh(restored_os), (Some(initial_os_dark), true));
        rt.set_system_dark(resolve_theme_changed_dark(restored_os, event_theme));
        rt.frame(0.064);
        assert_eq!(seen_dark.get(), initial_os_dark);
        assert_eq!(rt.surface_dark(), launch_scheme == ColorScheme::Dark);

        rt.update(|s, tx| {
            s.0 = ColorScheme::System;
            tx.set_color_scheme(ColorScheme::System);
        });
        rt.frame(0.080);
        assert_eq!(seen_dark.get(), initial_os_dark);
        assert_eq!(rt.surface_dark(), initial_os_dark);
    }
}

#[test]
fn vendored_winit_windows_set_theme_updates_preferred_and_current_theme_and_patch_matches() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let window_rs = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/windows/window.rs"),
    )
    .expect("read vendor/winit windows/window.rs");

    let start = window_rs
        .find("pub fn set_theme(&self, theme: Option<Theme>)")
        .expect("find Windows Window::set_theme");
    let body = &window_rs[start..window_rs.len().min(start + 500)];
    let try_pos = body
        .find("let current_theme = try_theme(self.window, theme);")
        .expect("set_theme must call try_theme outside window_state_lock()");
    let lock_pos = body
        .find("let mut window_state = self.window_state_lock();")
        .expect("set_theme must acquire window_state_lock() after try_theme");
    assert!(
        try_pos < lock_pos,
        "try_theme must run before acquiring window_state_lock() to avoid re-entrant deadlock",
    );
    assert!(
        body.contains("window_state.preferred_theme = theme;"),
        "set_theme must update preferred_theme so WM_SETTINGCHANGE resumes after set_theme(None)",
    );
    assert!(
        body.contains("window_state.current_theme = current_theme;"),
        "set_theme must update current_theme so Window::theme() and ThemeChanged stay accurate",
    );

    let patch = std::fs::read_to_string(manifest.join("../../vendor/winit.patch"))
        .expect("read vendor/winit.patch");
    for needle in [
        "+        let current_theme = try_theme(self.window, theme);",
        "+        let mut window_state = self.window_state_lock();",
        "+        window_state.preferred_theme = theme;",
        "+        window_state.current_theme = current_theme;",
    ] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves the fix",
        );
    }
}
