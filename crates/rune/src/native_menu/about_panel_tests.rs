use super::*;

#[test]
fn default_about_panel_leaves_every_option_unset() {
    let panel = AboutPanel::new();
    assert_eq!(panel, AboutPanel::default());
    assert!(panel.plan().is_empty());
}

#[test]
fn builder_maps_every_field_to_its_appkit_key_and_value_kind() {
    let icon = [0x89u8, b'P', b'N', b'G'];
    let panel = AboutPanel::new()
        .name("Demo")
        .version("Sürüm 2.1")
        .build("42")
        .copyright("© 2026 Demo")
        .credits("Built with Rune.")
        .icon(icon);

    let plan = panel.plan();
    assert_eq!(
        plan,
        vec![
            (AboutOptionKey::ApplicationName, OptionValue::String("Demo")),
            (AboutOptionKey::ApplicationVersion, OptionValue::String("Sürüm 2.1")),
            (AboutOptionKey::Version, OptionValue::String("42")),
            (AboutOptionKey::Copyright, OptionValue::String("© 2026 Demo")),
            (AboutOptionKey::Credits, OptionValue::AttributedString("Built with Rune.")),
            (AboutOptionKey::ApplicationIcon, OptionValue::Image(&icon)),
        ],
    );
    let key_names: Vec<&str> = plan.iter().map(|(k, _)| k.key_name()).collect();
    assert_eq!(
        key_names,
        vec![
            "ApplicationName",
            "ApplicationVersion",
            "Version",
            "Copyright",
            "Credits",
            "ApplicationIcon",
        ],
    );
}

#[test]
fn empty_build_is_passed_explicitly_and_distinct_from_unset() {
    let without_build = AboutPanel::new().version("Sürüm 2.1");
    assert_eq!(
        without_build.plan(),
        vec![(AboutOptionKey::ApplicationVersion, OptionValue::String("Sürüm 2.1"))],
    );

    let with_empty_build = AboutPanel::new().version("Sürüm 2.1").build("");
    assert_eq!(
        with_empty_build.plan(),
        vec![
            (AboutOptionKey::ApplicationVersion, OptionValue::String("Sürüm 2.1")),
            (AboutOptionKey::Version, OptionValue::String("")),
        ],
    );
    assert_ne!(without_build, with_empty_build);
}

#[test]
fn repeated_builder_calls_overwrite_previous_values_and_icon_accepts_byte_containers() {
    let from_slice = AboutPanel::new().name("First").name("Second").icon(&b"png-bytes"[..]);
    let from_array = AboutPanel::new().name("Second").icon(b"png-bytes");
    let from_vec = AboutPanel::new().name("Second").icon(b"png-bytes".to_vec());

    assert_eq!(from_slice, from_array);
    assert_eq!(from_array, from_vec);
    assert_eq!(
        from_slice.plan(),
        vec![
            (AboutOptionKey::ApplicationName, OptionValue::String("Second")),
            (AboutOptionKey::ApplicationIcon, OptionValue::Image(b"png-bytes")),
        ],
    );
}

#[cfg(not(target_os = "macos"))]
#[test]
fn show_returns_unsupported_error_off_macos() {
    let empty_err = AboutPanel::new().show().unwrap_err();
    assert!(empty_err.contains("macOS"), "unexpected error: {empty_err}");

    let populated_err = AboutPanel::new()
        .name("Demo")
        .version("2.1")
        .build("")
        .copyright("© 2026")
        .credits("Credits")
        .icon(b"not an image")
        .show()
        .unwrap_err();
    assert!(populated_err.contains("macOS"), "unexpected error: {populated_err}");
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos_tests {
    use std::ptr;

    use super::super::macos::build_options_dictionary;
    use super::*;
    use rune_objc::app_kit::NSImage;
    use rune_objc::foundation::NSAttributedString;
    use rune_objc::{AnyObject, BOOL, Class, NSString, Retained, class, from_objc_bool, msg_send};

    fn is_kind_of(obj: &AnyObject, cls: &Class) -> bool {
        // SAFETY: `obj` is a live Objective-C object and `cls` is a valid registered class.
        let ok: BOOL = unsafe { msg_send![obj, isKindOfClass: ptr::from_ref(cls)] };
        from_objc_bool(ok)
    }

    fn sample_png() -> Vec<u8> {
        crate::tooling::test_png::encode_solid_rgba(16, 16, [40, 120, 220, 255])
    }

    #[test]
    fn show_returns_error_off_the_main_thread() {
        let result = std::thread::spawn(|| AboutPanel::new().show()).join().unwrap();
        let err = result.unwrap_err();
        assert!(err.contains("main thread"), "unexpected error: {err}");
    }

    #[test]
    fn options_dictionary_is_empty_for_default_panel() {
        let dict = build_options_dictionary(&AboutPanel::new()).unwrap();
        assert_eq!(dict.count(), 0);
    }

    #[test]
    fn options_dictionary_rejects_invalid_and_empty_icon_bytes() {
        let bad = build_options_dictionary(&AboutPanel::new().icon(b"not an image")).unwrap_err();
        assert!(bad.contains("icon"), "unexpected error: {bad}");

        let empty = build_options_dictionary(&AboutPanel::new().icon(b"")).unwrap_err();
        assert!(empty.contains("icon"), "unexpected error: {empty}");
    }

    #[test]
    fn options_dictionary_populates_all_fields_and_preserves_empty_build() {
        let panel = AboutPanel::new()
            .name("Demo")
            .version("Sürüm 2.1")
            .build("")
            .copyright("© 2026 Demo")
            .credits("Built with Rune.")
            .icon(sample_png());

        let dict = build_options_dictionary(&panel).unwrap();
        assert_eq!(dict.count(), 6);

        let str_for = |key: &str| {
            let obj = dict
                .object_for_str_key(&NSString::from_str(key))
                .unwrap_or_else(|| panic!("missing key {key}"));
            assert!(is_kind_of(&obj, class!(NSString)), "expected NSString for {key}");
            // SAFETY: Verified `NSString` via `isKindOfClass:`.
            unsafe { NSString::read_ptr(obj.as_ptr().cast_const()) }
        };
        assert_eq!(str_for("ApplicationName"), "Demo");
        assert_eq!(str_for("ApplicationVersion"), "Sürüm 2.1");
        assert_eq!(str_for("Version"), "");
        assert_eq!(str_for("Copyright"), "© 2026 Demo");

        let credits_obj = dict.object_for_str_key(&NSString::from_str("Credits")).unwrap();
        assert!(is_kind_of(&credits_obj, class!(NSAttributedString)));
        // SAFETY: Verified `NSAttributedString` via `isKindOfClass:`.
        let credits: Retained<NSAttributedString> = unsafe { credits_obj.cast() };
        assert_eq!(credits.string().to_string(), "Built with Rune.");

        let icon_obj = dict.object_for_str_key(&NSString::from_str("ApplicationIcon")).unwrap();
        assert!(is_kind_of(&icon_obj, class!(NSImage)));
        // SAFETY: Verified `NSImage` via `isKindOfClass:`.
        let icon: Retained<NSImage> = unsafe { icon_obj.cast() };
        let size = icon.size();
        assert_eq!((size.width, size.height), (16.0, 16.0));
    }
}
