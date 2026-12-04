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
mod macos_tests {
    use super::super::macos::build_options_dictionary;
    use super::*;
    use objc2_app_kit::NSImage;
    use objc2_foundation::{NSAttributedString, NSString, ns_string};

    fn sample_png() -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(16, 16, image::Rgba([40, 120, 220, 255]))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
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

        let str_for = |key: &NSString| {
            dict.objectForKey(key)
                .unwrap_or_else(|| panic!("missing key {key}"))
                .downcast::<NSString>()
                .unwrap()
                .to_string()
        };
        assert_eq!(str_for(ns_string!("ApplicationName")), "Demo");
        assert_eq!(str_for(ns_string!("ApplicationVersion")), "Sürüm 2.1");
        assert_eq!(str_for(ns_string!("Version")), "");
        assert_eq!(str_for(ns_string!("Copyright")), "© 2026 Demo");

        let credits = dict
            .objectForKey(ns_string!("Credits"))
            .unwrap()
            .downcast::<NSAttributedString>()
            .unwrap();
        assert_eq!(credits.string().to_string(), "Built with Rune.");

        let icon = dict
            .objectForKey(ns_string!("ApplicationIcon"))
            .unwrap()
            .downcast::<NSImage>()
            .unwrap();
        let size = icon.size();
        assert_eq!((size.width, size.height), (16.0, 16.0));
    }
}
