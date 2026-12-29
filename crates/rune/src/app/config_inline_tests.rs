use crate::{App, AppSpec, Cx, Env, FontSmoothing, Ime, Key, KeyEvent, Mods, PhysicalInput, el};

#[derive(Default)]
struct Seen {
    focus: Vec<bool>,
    mods: Vec<Mods>,
    visibility: Vec<bool>,
    ime: usize,
}

fn stats() -> String { "ok".into() }

fn configured_app() -> App<Seen> {
    let spec = AppSpec::new("config", (200.0, 120.0), Seen::default, |_: &Seen, _: &mut Cx<Seen>| {
        el().key("btn").size(40.0, 20.0).focusable(true)
    });
    App::new(spec)
        .map_pointer(|_, pt| Some(pt))
        .on_focus(|s, f, _| s.focus.push(f))
        .on_focus_exit(|_, _, _| {})
        .on_modifiers(|s, m, _| s.mods.push(m))
        .on_visibility(|s, v, _| s.visibility.push(v))
        .on_network_change(|_, _, _| {})
        .on_clock_change(|_, _, _| {})
        .on_file_drag(|_, _, _| {})
        .on_frame_landed(|_, _, _| {})
        .on_ime(|s, _: &Ime, _| { s.ime += 1; true })
        .on_magic_tap(|_, _| true)
        .on_back_gesture(|_, _, _| true)
        .on_shake(|_, _| {})
        .on_screenshot(|_, _| {})
        .on_field_menu(|_, _, _| {})
        .on_popup_menu(|_, _, _| {})
        .in_window_popup_menus(true)
        .modifier_keys()
        .media_keys()
        .tab_visits_controls(true)
        .srgb_blend(false)
        .font_smoothing(FontSmoothing::Off)
        .emoji_family("Twemoji")
        .max_native_materials(6)
        .virtual_row_cold_budget(128 << 10, 128)
        .reveal_fps(30.0)
        .wheel_glide(false)
        .wheel_curve(crate::WheelCurve::FastStart)
        .wheel_line(60.0)
        .trackpad_momentum(true)
        .test_id_attribute("data-qa")
        .dev_stats(stats)
        .strict_keys(true)
}

#[test]
fn headless_runtime_applies_every_runtime_config_field() {
    let _guard = crate::text::with_families("Inter", "ui-monospace");
    let mut rt = configured_app().headless_runtime((200.0, 120.0), Env::default());
    assert!(rt.has_pointer_map());
    assert!(rt.hooks.on_focus.is_some());
    assert!(rt.hooks.on_focus_exit.is_some());
    assert!(rt.hooks.on_mods.is_some());
    assert!(rt.hooks.on_visibility.is_some());
    assert!(rt.hooks.on_network_change.is_some());
    assert!(rt.core().host.has_on_network_change);
    assert!(rt.hooks.on_clock_change.is_some());
    assert!(rt.core().host.has_on_clock_change);
    assert!(rt.hooks.on_file_drag.is_some());
    assert!(rt.hooks.on_frame_landed.is_some());
    assert!(rt.core().host.has_on_frame_landed);
    assert!(rt.hooks.on_ime.is_some());
    assert!(rt.hooks.on_magic_tap.is_some());
    assert!(rt.hooks.on_back_gesture.is_some());
    assert!(rt.hooks.on_shake.is_some());
    assert!(rt.hooks.on_screenshot.is_some());
    assert!(rt.hooks.on_field_menu.is_some());
    assert!(rt.hooks.on_popup_menu.is_some());
    assert!(rt.in_window_popup_menus());
    assert!(rt.modifier_keys());
    assert!(rt.media_keys());
    assert!(!rt.srgb_blend());
    assert_eq!(rt.font_smoothing(), FontSmoothing::Off);
    assert_eq!(rt.emoji_family(), Some("Twemoji"));
    assert_eq!(rt.max_native_materials(), 6);
    assert_eq!(rt.virtual_row_cold_budget(), (128 << 10, 128));
    assert_eq!(rt.reveal_fps(), 30.0);
    assert!(!rt.wheel_glide());
    assert_eq!(rt.wheel_curve(), crate::WheelCurve::FastStart);
    assert_eq!(rt.wheel_line(), Some(60.0));
    assert!(rt.trackpad_momentum());
    assert_eq!(rt.core().test_id_attribute(), "data-qa");
    assert_eq!(rt.host.app_stats.map(|f| f()).as_deref(), Some("ok"));
    assert!(rt.is_strict_keys());

    // tab_visits_controls overrides full_keyboard_access(false) so Tab reaches a focusable control.
    rt.set_full_keyboard_access(false);
    rt.frame(0.0);
    rt.window_focus(true);
    let alt = Mods { alt: true, ..Mods::default() };
    rt.physical_observation(PhysicalInput::Modifiers(alt));
    rt.set_live_visible(false);
    rt.ime(Ime::Commit("x".into()));
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);

    assert_eq!(rt.state.focus, [true]);
    assert_eq!(rt.state.mods, [alt]);
    assert_eq!(rt.state.visibility, [false]);
    assert_eq!(rt.state.ime, 1);
    assert!(rt.has_focus(), "tab_visits_controls lets Tab focus a control with full keyboard access off");
    rt.set_emoji_family(None);
    assert_eq!(rt.emoji_family(), None);
    for invalid in [0.0, -10.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        rt.set_wheel_line(Some(invalid));
        assert_eq!(rt.wheel_line(), None, "invalid wheel_line {invalid} normalizes to None");
    }
    rt.set_wheel_line(Some(45.0));
    assert_eq!(rt.wheel_line(), Some(45.0));
    rt.set_wheel_line(None);
    assert_eq!(rt.wheel_line(), None);
}

#[test]
fn runtime_config_defaults_match_app_and_overlay() {
    let cfg = super::RuntimeConfig::<()>::default();
    assert!(cfg.srgb_blend);
    assert!(!cfg.in_window_popup_menus && !cfg.modifier_keys && !cfg.media_keys && !cfg.tab_visits_controls);
    assert_eq!(cfg.font_smoothing, FontSmoothing::default());
    assert!(cfg.respect_user_font_smoothing);
    assert_eq!(cfg.emoji_family, None);
    assert_eq!(cfg.max_native_materials, rune_el::system_material::MAX_NATIVE_MATERIALS);
    assert_eq!(
        cfg.virtual_row_cold_budget,
        (rune_el::memo::VIRTUAL_ROW_COLD_MAX_BYTES, rune_el::memo::VIRTUAL_ROW_COLD_MAX_ENTRIES),
    );
    assert_eq!(cfg.reveal_fps, 0.0);
    assert!(cfg.wheel_glide);
    assert_eq!(cfg.wheel_curve, crate::WheelCurve::Chromium);
    assert_eq!(cfg.wheel_line, None);
    assert_eq!(cfg.trackpad_momentum, None);
    assert_eq!(cfg.test_id_attribute, None);
    assert!(cfg.map_pointer.is_none());
    assert!(!cfg.recover_panics && !cfg.capture_panic_location && cfg.strict_keys.is_none() && cfg.panic_fallback.is_none() && cfg.on_panic.is_none());
    assert!(cfg.on_focus.is_none() && cfg.on_focus_exit.is_none() && cfg.on_mods.is_none() && cfg.on_visibility.is_none() && cfg.on_url_change.is_none() && cfg.on_service_worker_update.is_none() && cfg.on_network_change.is_none() && cfg.on_clock_change.is_none() && cfg.on_file_drag.is_none() && cfg.on_frame_landed.is_none() && cfg.on_ime.is_none() && cfg.on_magic_tap.is_none() && cfg.on_back_gesture.is_none() && cfg.on_shake.is_none() && cfg.on_screenshot.is_none() && cfg.on_field_menu.is_none() && cfg.on_popup_menu.is_none() && cfg.dev_stats.is_none());
}
