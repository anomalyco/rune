use super::*;

#[test]
fn unanswered_portal_stays_none() {
    let slot = AtomicU8::new(UNKNOWN);
    assert_eq!(stored_dark(slot.load(Ordering::Relaxed)), None);
}

#[test]
fn portal_color_scheme_resolves_only_dark_as_dark() {
    assert_eq!(stored_dark(encode_scheme(1)), Some(true));
    assert_eq!(stored_dark(encode_scheme(2)), Some(false));
    assert_eq!(stored_dark(encode_scheme(0)), Some(false));
    assert_eq!(stored_dark(encode_scheme(7)), Some(false));
}

#[test]
fn switching_between_dark_and_no_preference_requests_redraw() {
    let slot = AtomicU8::new(UNKNOWN);
    // First answer arriving as 0 (no preference / GNOME Default) transitions out of UNKNOWN.
    assert!(record_scheme(&slot, 0));
    assert_eq!(stored_dark(slot.load(Ordering::Relaxed)), Some(false));
    // Explicit light keeps the same resolved appearance and triggers no redundant redraw.
    assert!(!record_scheme(&slot, 2));
    assert_eq!(stored_dark(slot.load(Ordering::Relaxed)), Some(false));
    // Switching to dark updates and requests a redraw.
    assert!(record_scheme(&slot, 1));
    assert_eq!(stored_dark(slot.load(Ordering::Relaxed)), Some(true));
    // Switching back from dark to 0 (no preference) leaves dark mode and requests a redraw.
    assert!(record_scheme(&slot, 0));
    assert_eq!(stored_dark(slot.load(Ordering::Relaxed)), Some(false));
    assert!(!record_scheme(&slot, 0));
}

#[test]
fn portal_reduced_motion_follows_spec_and_tracks_live_changes() {
    let slot = AtomicU8::new(0);
    assert!(!has_portal_motion(slot.load(Ordering::Relaxed)));
    assert!(!resolved_reduced_motion(slot.load(Ordering::Relaxed)));

    // 0 (no preference) marks the portal as authoritative without enabling reduced motion.
    assert!(!record_reduced_motion(&slot, 0));
    assert!(has_portal_motion(slot.load(Ordering::Relaxed)));
    assert!(!resolved_reduced_motion(slot.load(Ordering::Relaxed)));

    // 1 enables reduced motion and requests a redraw; repeating 1 requests none.
    assert!(record_reduced_motion(&slot, 1));
    assert!(resolved_reduced_motion(slot.load(Ordering::Relaxed)));
    assert!(!record_reduced_motion(&slot, 1));

    // Unknown values are treated as 0 (no preference) per org.freedesktop.portal.Settings.
    assert!(record_reduced_motion(&slot, 7));
    assert!(!resolved_reduced_motion(slot.load(Ordering::Relaxed)));
    assert!(!record_reduced_motion(&slot, 0));
}

#[test]
fn gnome_portal_enable_animations_drives_reduced_motion_and_combines_with_appearance_key() {
    let slot = AtomicU8::new(0);

    // Desktops with xdg-desktop-portal-gtk or older GNOME expose enable-animations only.
    assert!(record_enable_animations(&slot, false));
    assert!(has_portal_motion(slot.load(Ordering::Relaxed)));
    assert!(resolved_reduced_motion(slot.load(Ordering::Relaxed)));
    assert!(!record_enable_animations(&slot, false));

    // On GNOME 49+, reduced-motion=0 (no preference) does not override enable-animations=false.
    assert!(!record_reduced_motion(&slot, 0));
    assert!(resolved_reduced_motion(slot.load(Ordering::Relaxed)));

    // Re-enabling animations clears reduced motion when reduced-motion is 0.
    assert!(record_enable_animations(&slot, true));
    assert!(!resolved_reduced_motion(slot.load(Ordering::Relaxed)));

    // Turning reduced-motion on overrides enable-animations=true.
    assert!(record_reduced_motion(&slot, 1));
    assert!(resolved_reduced_motion(slot.load(Ordering::Relaxed)));
}

#[test]
fn fallback_reduced_motion_applies_only_until_a_portal_key_answers() {
    let slot = AtomicU8::new(0);

    // Before any portal key answers, the one-shot off-thread fallback sets the state.
    assert!(record_fallback_reduced_motion(&slot, true));
    assert!(!has_portal_motion(slot.load(Ordering::Relaxed)));
    assert!(resolved_reduced_motion(slot.load(Ordering::Relaxed)));
    assert!(!record_fallback_reduced_motion(&slot, true));

    // A later portal SettingChanged supersedes the fallback and triggers a redraw if changed.
    assert!(record_reduced_motion(&slot, 0));
    assert!(has_portal_motion(slot.load(Ordering::Relaxed)));
    assert!(!resolved_reduced_motion(slot.load(Ordering::Relaxed)));

    // Subsequent fallback writes do not override the portal.
    assert!(!record_fallback_reduced_motion(&slot, true));
    assert!(!resolved_reduced_motion(slot.load(Ordering::Relaxed)));
}

#[test]
fn portal_contrast_follows_spec_and_tracks_live_changes() {
    let slot = AtomicU8::new(0);
    assert!(!has_portal_contrast(slot.load(Ordering::Relaxed)));
    assert!(!resolved_contrast(slot.load(Ordering::Relaxed)));

    // 0 (no preference) marks the portal as authoritative without enabling increased contrast.
    assert!(!record_contrast(&slot, 0));
    assert!(has_portal_contrast(slot.load(Ordering::Relaxed)));
    assert!(!resolved_contrast(slot.load(Ordering::Relaxed)));

    // 1 enables increased contrast and requests a redraw; repeating 1 requests none.
    assert!(record_contrast(&slot, 1));
    assert!(resolved_contrast(slot.load(Ordering::Relaxed)));
    assert!(!record_contrast(&slot, 1));

    // Unknown values are treated as 0 (no preference) per org.freedesktop.portal.Settings.
    assert!(record_contrast(&slot, 7));
    assert!(!resolved_contrast(slot.load(Ordering::Relaxed)));
    assert!(!record_contrast(&slot, 0));
}

#[test]
fn fallback_contrast_applies_only_until_portal_answers() {
    let slot = AtomicU8::new(0);

    // Before the portal answers, the one-shot off-thread fallback sets the state.
    assert!(record_fallback_contrast(&slot, true));
    assert!(!has_portal_contrast(slot.load(Ordering::Relaxed)));
    assert!(resolved_contrast(slot.load(Ordering::Relaxed)));
    assert!(!record_fallback_contrast(&slot, true));

    // A later portal SettingChanged supersedes the fallback and triggers a redraw if changed.
    assert!(record_contrast(&slot, 0));
    assert!(has_portal_contrast(slot.load(Ordering::Relaxed)));
    assert!(!resolved_contrast(slot.load(Ordering::Relaxed)));

    // Subsequent fallback writes do not override the portal.
    assert!(!record_fallback_contrast(&slot, true));
    assert!(!resolved_contrast(slot.load(Ordering::Relaxed)));

    // Live SettingChanged toggling contrast on updates and requests a redraw.
    assert!(record_contrast(&slot, 1));
    assert!(resolved_contrast(slot.load(Ordering::Relaxed)));
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn reads_the_scheme_however_deeply_the_portal_wraps_it() {
    use zbus::zvariant::Value;
    assert_eq!(dbus::scheme(&Value::U32(2)), Some(2));
    assert_eq!(dbus::scheme(&Value::Value(Box::new(Value::U32(1)))), Some(1));
    assert_eq!(dbus::scheme(&Value::Value(Box::new(Value::Value(Box::new(Value::U32(2)))))), Some(2));
    assert_eq!(dbus::scheme(&Value::Str("prefer-dark".into())), None);
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn reads_enable_animations_however_deeply_the_portal_wraps_it() {
    use zbus::zvariant::Value;
    assert_eq!(dbus::bool_value(&Value::Bool(false)), Some(false));
    assert_eq!(dbus::bool_value(&Value::Value(Box::new(Value::Bool(true)))), Some(true));
    assert_eq!(dbus::bool_value(&Value::Value(Box::new(Value::Value(Box::new(Value::Bool(false)))))), Some(false));
    assert_eq!(dbus::bool_value(&Value::U32(0)), None);
}

#[test]
fn the_last_runs_scheme_stands_until_the_portal_answers_and_redraws_only_when_it_differs() {
    let slot = AtomicU8::new(UNKNOWN);
    assert!(seed_scheme(&slot, false));
    assert_eq!(stored_dark(slot.load(Ordering::Relaxed)), Some(false));
    // The portal agrees: nothing changed, no window redraws.
    assert!(!record_scheme(&slot, 2));
    // The desktop went dark while the app was closed: the answer replaces the seed, and redraws.
    let slot = AtomicU8::new(UNKNOWN);
    seed_scheme(&slot, false);
    assert!(record_scheme(&slot, 1));
    assert_eq!(stored_dark(slot.load(Ordering::Relaxed)), Some(true));
}

#[test]
fn a_portal_answer_is_never_replaced_by_the_last_runs_scheme() {
    let slot = AtomicU8::new(UNKNOWN);
    record_scheme(&slot, 1);
    assert!(!seed_scheme(&slot, false));
    assert_eq!(stored_dark(slot.load(Ordering::Relaxed)), Some(true));
}

#[test]
fn fallback_color_scheme_applies_only_until_portal_answers() {
    let slot = AtomicU8::new(UNKNOWN);
    assert!(!has_portal_scheme(slot.load(Ordering::Relaxed)));

    // Before the portal answers, the one-shot off-thread fallback sets the scheme and redraws.
    assert!(record_fallback_scheme(&slot, true));
    assert!(!has_portal_scheme(slot.load(Ordering::Relaxed)));
    assert_eq!(stored_dark(slot.load(Ordering::Relaxed)), Some(true));
    assert!(!record_fallback_scheme(&slot, true));

    // A fallback replaces a stale last-run seed when the portal did not answer.
    let seeded = AtomicU8::new(UNKNOWN);
    assert!(seed_scheme(&seeded, false));
    assert!(record_fallback_scheme(&seeded, true));
    assert_eq!(stored_dark(seeded.load(Ordering::Relaxed)), Some(true));

    // A portal answer matching the fallback marks portal authority without a redundant redraw.
    assert!(!record_scheme(&slot, 1));
    assert!(has_portal_scheme(slot.load(Ordering::Relaxed)));
    assert_eq!(stored_dark(slot.load(Ordering::Relaxed)), Some(true));

    // Once the portal has answered, subsequent fallback writes cannot overwrite it.
    assert!(!record_fallback_scheme(&slot, false));
    assert_eq!(stored_dark(slot.load(Ordering::Relaxed)), Some(true));

    // Live SettingChanged from the portal updates and still blocks fallback writes.
    assert!(record_scheme(&slot, 0));
    assert_eq!(stored_dark(slot.load(Ordering::Relaxed)), Some(false));
    assert!(!record_fallback_scheme(&slot, true));
    assert_eq!(stored_dark(slot.load(Ordering::Relaxed)), Some(false));
}

#[test]
fn the_last_runs_reduced_motion_stands_until_a_portal_key_or_the_fallback_answers() {
    let slot = AtomicU8::new(0);
    seed_reduced_motion(&slot, true);
    assert!(resolved_reduced_motion(slot.load(Ordering::Relaxed)));
    // The portal's key says motion is fine now: it decides, and the change is reported.
    assert!(record_reduced_motion(&slot, 0));
    assert!(!resolved_reduced_motion(slot.load(Ordering::Relaxed)));
    // No portal key answers: the fallback's read replaces the seed.
    let slot = AtomicU8::new(0);
    seed_reduced_motion(&slot, true);
    assert!(record_fallback_reduced_motion(&slot, false));
    assert!(!resolved_reduced_motion(slot.load(Ordering::Relaxed)));
    // A seed of "not reduced" stores nothing, and never clears what a portal key said.
    let slot = AtomicU8::new(0);
    record_enable_animations(&slot, false);
    seed_reduced_motion(&slot, false);
    seed_reduced_motion(&slot, true);
    assert!(resolved_reduced_motion(slot.load(Ordering::Relaxed)));
    assert!(record_enable_animations(&slot, true));
    assert!(!resolved_reduced_motion(slot.load(Ordering::Relaxed)));
}

#[test]
fn unanswered_double_click_stays_none() {
    let slot = AtomicU32::new(DOUBLE_CLICK_UNKNOWN);
    assert!(!has_portal_double_click(slot.load(Ordering::Relaxed)));
    assert_eq!(stored_double_click_secs(slot.load(Ordering::Relaxed)), None);
    assert_eq!(effective_double_click_ms(slot.load(Ordering::Relaxed)), 500);
}

#[test]
fn portal_double_click_clamps_and_tracks_live_changes() {
    let slot = AtomicU32::new(DOUBLE_CLICK_UNKNOWN);

    // Portal matching the 500 ms default marks portal authority without a needless redraw.
    assert!(!record_double_click(&slot, 500));
    assert!(has_portal_double_click(slot.load(Ordering::Relaxed)));
    assert_eq!(stored_double_click_secs(slot.load(Ordering::Relaxed)), Some(0.5));

    // A slower desktop setting updates and requests a redraw; repeating it requests none.
    assert!(record_double_click(&slot, 1200));
    assert_eq!(stored_double_click_secs(slot.load(Ordering::Relaxed)), Some(1.2));
    assert!(!record_double_click(&slot, 1200));

    // Values outside 50..=5000 ms are clamped to the bounds.
    assert!(record_double_click(&slot, 10));
    assert_eq!(stored_double_click_secs(slot.load(Ordering::Relaxed)), Some(0.05));
    assert!(record_double_click(&slot, 999_999));
    assert_eq!(stored_double_click_secs(slot.load(Ordering::Relaxed)), Some(5.0));

    // Zero is ignored and leaves the stored setting untouched.
    assert!(!record_double_click(&slot, 0));
    assert_eq!(stored_double_click_secs(slot.load(Ordering::Relaxed)), Some(5.0));

    // Returning to 500 ms after a different value triggers a redraw.
    assert!(record_double_click(&slot, 500));
    assert_eq!(stored_double_click_secs(slot.load(Ordering::Relaxed)), Some(0.5));
}

#[test]
fn fallback_double_click_applies_only_until_portal_answers() {
    let slot = AtomicU32::new(DOUBLE_CLICK_UNKNOWN);

    // Zero is ignored and leaves the slot unanswered.
    assert!(!record_fallback_double_click(&slot, 0));
    assert_eq!(stored_double_click_secs(slot.load(Ordering::Relaxed)), None);

    // Before the portal answers, the fallback sets the cached interval and clamps it.
    assert!(record_fallback_double_click(&slot, 400));
    assert!(!has_portal_double_click(slot.load(Ordering::Relaxed)));
    assert_eq!(stored_double_click_secs(slot.load(Ordering::Relaxed)), Some(0.4));
    assert!(!record_fallback_double_click(&slot, 400));

    // A portal answer agreeing with the fallback marks portal authority without a redraw.
    assert!(!record_double_click(&slot, 400));
    assert!(has_portal_double_click(slot.load(Ordering::Relaxed)));
    assert_eq!(stored_double_click_secs(slot.load(Ordering::Relaxed)), Some(0.4));

    // Once the portal has answered, subsequent fallback writes cannot override it.
    assert!(!record_fallback_double_click(&slot, 900));
    assert_eq!(stored_double_click_secs(slot.load(Ordering::Relaxed)), Some(0.4));

    // Live SettingChanged updates from the portal take effect and still block fallback writes.
    assert!(record_double_click(&slot, 1200));
    assert_eq!(stored_double_click_secs(slot.load(Ordering::Relaxed)), Some(1.2));
    assert!(!record_fallback_double_click(&slot, 300));
    assert_eq!(stored_double_click_secs(slot.load(Ordering::Relaxed)), Some(1.2));
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn reads_double_click_millis_however_deeply_the_portal_wraps_it() {
    use zbus::zvariant::Value;
    assert_eq!(dbus::millis_value(&Value::I32(1200)), Some(1200));
    assert_eq!(dbus::millis_value(&Value::U32(400)), Some(400));
    assert_eq!(dbus::millis_value(&Value::Value(Box::new(Value::I32(750)))), Some(750));
    assert_eq!(dbus::millis_value(&Value::Value(Box::new(Value::Value(Box::new(Value::U32(300)))))), Some(300));
    assert_eq!(dbus::millis_value(&Value::I32(0)), None);
    assert_eq!(dbus::millis_value(&Value::I32(-400)), None);
    assert_eq!(dbus::millis_value(&Value::U32(0)), None);
    assert_eq!(dbus::millis_value(&Value::Str("400".into())), None);
    assert_eq!(dbus::millis_value(&Value::Bool(true)), None);
}

#[test]
fn unanswered_text_scale_defaults_to_one() {
    let slot = AtomicU64::new(TEXT_SCALE_UNKNOWN);
    assert!(!has_portal_text_scale(slot.load(Ordering::Relaxed)));
    assert_eq!(stored_text_scale(slot.load(Ordering::Relaxed)), None);
    assert_eq!(effective_text_scale(slot.load(Ordering::Relaxed)), 1.0);
}

#[test]
fn portal_text_scale_clamps_and_tracks_live_changes() {
    let slot = AtomicU64::new(TEXT_SCALE_UNKNOWN);

    // Portal agreeing with the 1.0 default marks authority without requesting a redraw.
    assert!(!record_text_scale(&slot, 1.0));
    assert!(has_portal_text_scale(slot.load(Ordering::Relaxed)));
    assert_eq!(stored_text_scale(slot.load(Ordering::Relaxed)), Some(1.0));

    // GNOME Large Text (1.25) updates and requests a redraw; repeating it requests none.
    assert!(record_text_scale(&slot, 1.25));
    assert_eq!(effective_text_scale(slot.load(Ordering::Relaxed)), 1.25);
    assert!(!record_text_scale(&slot, 1.25));

    // Out-of-range values clamp; invalid values are ignored.
    assert!(record_text_scale(&slot, 0.05));
    assert_eq!(effective_text_scale(slot.load(Ordering::Relaxed)), 0.25);
    assert!(record_text_scale(&slot, 9.0));
    assert_eq!(effective_text_scale(slot.load(Ordering::Relaxed)), 5.0);
    assert!(!record_text_scale(&slot, 0.0));
    assert!(!record_text_scale(&slot, -1.5));
    assert!(!record_text_scale(&slot, f64::NAN));
    assert_eq!(effective_text_scale(slot.load(Ordering::Relaxed)), 5.0);
}

#[test]
fn fallback_text_scale_applies_only_until_portal_answers() {
    let slot = AtomicU64::new(TEXT_SCALE_UNKNOWN);

    assert!(!record_fallback_text_scale(&slot, 0.0));
    assert_eq!(stored_text_scale(slot.load(Ordering::Relaxed)), None);

    assert!(record_fallback_text_scale(&slot, 1.25));
    assert!(!has_portal_text_scale(slot.load(Ordering::Relaxed)));
    assert_eq!(effective_text_scale(slot.load(Ordering::Relaxed)), 1.25);
    assert!(!record_fallback_text_scale(&slot, 1.25));

    // Portal matching fallback marks authority without redundant redraw.
    assert!(!record_text_scale(&slot, 1.25));
    assert!(has_portal_text_scale(slot.load(Ordering::Relaxed)));

    // Subsequent fallback writes cannot override the portal.
    assert!(!record_fallback_text_scale(&slot, 1.75));
    assert_eq!(effective_text_scale(slot.load(Ordering::Relaxed)), 1.25);

    // Live SettingChanged updates take effect and still block fallback writes.
    assert!(record_text_scale(&slot, 1.5));
    assert_eq!(effective_text_scale(slot.load(Ordering::Relaxed)), 1.5);
    assert!(!record_fallback_text_scale(&slot, 1.0));
    assert_eq!(effective_text_scale(slot.load(Ordering::Relaxed)), 1.5);
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn reads_text_scale_however_deeply_the_portal_wraps_it() {
    use zbus::zvariant::Value;
    assert_eq!(dbus::f64_value(&Value::F64(1.25)), Some(1.25));
    assert_eq!(dbus::f64_value(&Value::Value(Box::new(Value::F64(1.5)))), Some(1.5));
    assert_eq!(dbus::f64_value(&Value::Value(Box::new(Value::Value(Box::new(Value::I32(2)))))), Some(2.0));
    assert_eq!(dbus::f64_value(&Value::Str("1.5".into())), None);
}

#[test]
fn portal_clock_format_and_fallback_precedence() {
    use crate::HourCycle;

    let slot = AtomicU8::new(CLOCK_UNKNOWN);
    assert_eq!(stored_clock_format(slot.load(Ordering::Relaxed)), None);
    assert!(!has_portal_clock_format(slot.load(Ordering::Relaxed)));

    // Off-thread fallback applies before the portal answers.
    assert!(record_fallback_clock_format(&slot, HourCycle::H12));
    assert!(!has_portal_clock_format(slot.load(Ordering::Relaxed)));
    assert_eq!(stored_clock_format(slot.load(Ordering::Relaxed)), Some(HourCycle::H12));
    assert!(!record_fallback_clock_format(&slot, HourCycle::H12));

    // Portal matching fallback marks authority without a redundant redraw.
    assert!(!record_clock_format(&slot, "12h"));
    assert!(has_portal_clock_format(slot.load(Ordering::Relaxed)));

    // Subsequent fallback writes cannot override the portal.
    assert!(!record_fallback_clock_format(&slot, HourCycle::H24));
    assert_eq!(stored_clock_format(slot.load(Ordering::Relaxed)), Some(HourCycle::H12));

    // Live SettingChanged flips to 24h and ignores invalid values.
    assert!(record_clock_format(&slot, "24h"));
    assert_eq!(stored_clock_format(slot.load(Ordering::Relaxed)), Some(HourCycle::H24));
    assert!(!record_clock_format(&slot, "24h"));
    assert!(!record_clock_format(&slot, "invalid"));
    assert_eq!(stored_clock_format(slot.load(Ordering::Relaxed)), Some(HourCycle::H24));
}

#[test]
fn portal_cursor_blink_and_fallback_precedence() {
    use crate::platform::caret_blink::{CaretBlinkTiming, PortalCaretBlink};
    let slot = PortalCaretBlink::new();

    assert_eq!(slot.resolved(), None);
    assert!(!slot.has_portal_on() && !slot.has_portal_time());

    // Fallback sets 1200 ms cycle -> 0.6 s on / 0.6 s off.
    assert!(slot.record_fallback_time(1200));
    assert_eq!(slot.resolved(), Some(Some(CaretBlinkTiming { on: 0.6, off: 0.6 })));

    // Portal disables cursor-blink -> solid (None) and blocks fallback overrides.
    assert!(slot.record_portal_on(false));
    assert!(slot.has_portal_on());
    assert_eq!(slot.resolved(), Some(None));
    assert!(!slot.record_fallback_on(true));
    assert_eq!(slot.resolved(), Some(None));

    // Portal re-enables cursor-blink and updates cycle to 1060 ms -> 0.53 s on / 0.53 s off.
    assert!(slot.record_portal_on(true));
    assert!(slot.record_portal_time(1060));
    assert!(slot.has_portal_time());
    assert_eq!(slot.resolved(), Some(Some(CaretBlinkTiming { on: 0.53, off: 0.53 })));
    assert!(!slot.record_fallback_time(800));
    assert_eq!(slot.resolved(), Some(Some(CaretBlinkTiming { on: 0.53, off: 0.53 })));
}

#[test]
fn leave_preferences_to_app_skips_portal_start_until_desktop_setting() {
    use std::sync::atomic::AtomicUsize;

    let watch = OnceLock::new();
    let starts = AtomicUsize::new(0);
    let bump = || { starts.fetch_add(1, Ordering::SeqCst); };

    {
        let _leave = crate::platform::preferences::test_overrides::set_left_to_app(true);
        // Event loop begin() and preference first_answer() must not start the portal worker.
        assert!(!start_worker_once(&watch, false, bump));
        assert!(!start_worker_once(&watch, false, bump));
        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert!(watch.get().is_none());

        // An explicit rune::desktop_setting call starts the worker lazily once.
        assert!(start_worker_once(&watch, true, bump));
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert!(watch.get().is_some());
        assert!(!start_worker_once(&watch, true, bump));
        assert_eq!(starts.load(Ordering::SeqCst), 1);
    }

    // Without leave_preferences_to_app(), normal preference startup starts the worker immediately.
    let normal_watch = OnceLock::new();
    let normal_starts = AtomicUsize::new(0);
    assert!(start_worker_once(&normal_watch, false, || { normal_starts.fetch_add(1, Ordering::SeqCst); }));
    assert_eq!(normal_starts.load(Ordering::SeqCst), 1);
}

#[test]
fn portal_rune_keys_are_disabled_when_preferences_left_to_app() {
    let keys = [
        (APPEARANCE_NAMESPACE, COLOR_SCHEME_KEY, PortalKey::ColorScheme),
        (APPEARANCE_NAMESPACE, ACCENT_COLOR_KEY, PortalKey::AccentColor),
        (APPEARANCE_NAMESPACE, CONTRAST_KEY, PortalKey::Contrast),
        (APPEARANCE_NAMESPACE, REDUCED_MOTION_KEY, PortalKey::ReducedMotion),
        (APPEARANCE_NAMESPACE, REDUCED_TRANSPARENCY_KEY, PortalKey::ReducedTransparency),
        (APPEARANCE_NAMESPACE, BUTTON_PLACEMENT_KEY, PortalKey::ButtonPlacement),
        (GNOME_INTERFACE_NAMESPACE, ENABLE_ANIMATIONS_KEY, PortalKey::EnableAnimations),
        (GNOME_INTERFACE_NAMESPACE, TEXT_SCALING_FACTOR_KEY, PortalKey::TextScalingFactor),
        (GNOME_INTERFACE_NAMESPACE, CLOCK_FORMAT_KEY, PortalKey::ClockFormat),
        (GNOME_INTERFACE_NAMESPACE, CURSOR_BLINK_KEY, PortalKey::CursorBlink),
        (GNOME_INTERFACE_NAMESPACE, CURSOR_BLINK_TIME_KEY, PortalKey::CursorBlinkTime),
        (GNOME_INTERFACE_NAMESPACE, OVERLAY_SCROLLING_KEY, PortalKey::OverlayScrolling),
        (MOUSE_NAMESPACE, DOUBLE_CLICK_KEY, PortalKey::DoubleClick),
        (WM_NAMESPACE, BUTTON_LAYOUT_KEY, PortalKey::ButtonLayout),
    ];

    for (namespace, key, expected) in keys {
        assert_eq!(rune_key(namespace, key, false), Some(expected));
        assert_eq!(rune_key(namespace, key, true), None);
    }
    assert_eq!(rune_key(GNOME_INTERFACE_NAMESPACE, "font-name", false), None);
    assert_eq!(rune_key(GNOME_INTERFACE_NAMESPACE, "font-name", true), None);
}

#[test]
fn portal_reduced_transparency_follows_spec_and_overrides_fallback() {
    let slot = AtomicU8::new(0);
    assert!(!has_portal_reduced_transparency(slot.load(Ordering::Relaxed)));
    assert!(!resolved_reduced_transparency(slot.load(Ordering::Relaxed)));

    // Fallback applies while portal has not answered.
    assert!(record_fallback_reduced_transparency(&slot, true));
    assert!(!has_portal_reduced_transparency(slot.load(Ordering::Relaxed)));
    assert!(resolved_reduced_transparency(slot.load(Ordering::Relaxed)));
    assert!(!record_fallback_reduced_transparency(&slot, true));

    // Portal 0 (no preference) overrides fallback and becomes authoritative.
    assert!(record_reduced_transparency(&slot, 0));
    assert!(has_portal_reduced_transparency(slot.load(Ordering::Relaxed)));
    assert!(!resolved_reduced_transparency(slot.load(Ordering::Relaxed)));

    // Late fallback cannot overwrite an authoritative portal answer.
    assert!(!record_fallback_reduced_transparency(&slot, true));
    assert!(!resolved_reduced_transparency(slot.load(Ordering::Relaxed)));

    // Portal 1 enables reduced transparency; repeat is a no-op; unknown disables.
    assert!(record_reduced_transparency(&slot, 1));
    assert!(resolved_reduced_transparency(slot.load(Ordering::Relaxed)));
    assert!(!record_reduced_transparency(&slot, 1));
    assert!(record_reduced_transparency(&slot, 7));
    assert!(!resolved_reduced_transparency(slot.load(Ordering::Relaxed)));
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn parse_portal_accent_unwraps_variants_and_rejects_invalid_structures() {
    use zbus::zvariant::{StructureBuilder, Value};
    use crate::platform::accent::parse_portal_accent;

    let make_rgb = |r: f64, g: f64, b: f64| -> Value<'static> {
        let s = StructureBuilder::new()
            .append_field(Value::F64(r))
            .append_field(Value::F64(g))
            .append_field(Value::F64(b))
            .build()
            .unwrap();
        Value::Structure(s)
    };

    let direct = make_rgb(0.0, 0.5, 1.0);
    let expected = parse_portal_accent(&direct).expect("valid (ddd)");
    let once = Value::Value(Box::new(direct));
    assert_eq!(parse_portal_accent(&once), Some(expected));
    let twice = Value::Value(Box::new(once));
    assert_eq!(parse_portal_accent(&twice), Some(expected));

    // Out-of-range and non-finite components rejected.
    assert_eq!(parse_portal_accent(&make_rgb(-0.1, 0.5, 0.5)), None);
    assert_eq!(parse_portal_accent(&make_rgb(0.5, 1.1, 0.5)), None);
    assert_eq!(parse_portal_accent(&make_rgb(0.5, 0.5, f64::NAN)), None);
    assert_eq!(parse_portal_accent(&make_rgb(f64::INFINITY, 0.0, 0.0)), None);
    assert_eq!(parse_portal_accent(&make_rgb(0.0, f64::NEG_INFINITY, 0.0)), None);

    // Wrong D-Bus type, arity, or element type rejected.
    assert_eq!(parse_portal_accent(&Value::U32(1)), None);
    let two = Value::Structure(
        StructureBuilder::new()
            .append_field(Value::F64(0.2))
            .append_field(Value::F64(0.4))
            .build()
            .unwrap(),
    );
    assert_eq!(parse_portal_accent(&two), None);
    let four = Value::Structure(
        StructureBuilder::new()
            .append_field(Value::F64(0.2))
            .append_field(Value::F64(0.4))
            .append_field(Value::F64(0.6))
            .append_field(Value::F64(1.0))
            .build()
            .unwrap(),
    );
    assert_eq!(parse_portal_accent(&four), None);
    let ints = Value::Structure(
        StructureBuilder::new()
            .append_field(Value::I32(0))
            .append_field(Value::I32(1))
            .append_field(Value::I32(1))
            .build()
            .unwrap(),
    );
    assert_eq!(parse_portal_accent(&ints), None);
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn portal_overlay_scrolling_unwraps_bool_variants_and_ignores_invalid_types() {
    use zbus::zvariant::Value;
    use crate::platform::scroll_bars::{PortalOverlayScrolling, ScrollBars};

    let slot = PortalOverlayScrolling::new();
    let direct_false = Value::Bool(false);
    let read_one_true = Value::Value(Box::new(Value::Bool(true)));
    let read_v1_false = Value::Value(Box::new(Value::Value(Box::new(Value::Bool(false)))));

    assert_eq!(dbus::bool_value(&direct_false).map(|v| slot.record_portal(v)), Some(true));
    assert_eq!(slot.bars(), ScrollBars::Always);

    assert_eq!(dbus::bool_value(&read_one_true).map(|v| slot.record_portal(v)), Some(true));
    assert_eq!(slot.bars(), ScrollBars::WhenScrolling);

    assert_eq!(dbus::bool_value(&read_v1_false).map(|v| slot.record_portal(v)), Some(true));
    assert_eq!(slot.bars(), ScrollBars::Always);

    assert_eq!(dbus::bool_value(&Value::U32(0)), None);
    assert_eq!(dbus::bool_value(&Value::from("false")), None);
}
