use super::*;

#[test]
fn macos_conversion_classification() {
    assert_eq!(
        classify_macos_conversion(false, Some(true)),
        InputConversionMode::Alphanumeric
    );
    assert_eq!(
        classify_macos_conversion(true, Some(true)),
        InputConversionMode::Alphanumeric
    );
    assert_eq!(
        classify_macos_conversion(true, Some(false)),
        InputConversionMode::Native
    );
    assert_eq!(
        classify_macos_conversion(false, Some(false)),
        InputConversionMode::Unknown
    );
    assert_eq!(
        classify_macos_conversion(true, None),
        InputConversionMode::Unknown
    );
}

#[test]
fn windows_imm_conversion_and_hkl_formatting() {
    assert_eq!(
        decode_imm_conversion(false, true, WINDOWS_IME_CMODE_NATIVE),
        InputConversionMode::Alphanumeric
    );
    assert_eq!(
        decode_imm_conversion(true, false, WINDOWS_IME_CMODE_NATIVE),
        InputConversionMode::Unknown
    );
    assert_eq!(
        decode_imm_conversion(true, true, 0),
        InputConversionMode::Alphanumeric
    );
    assert_eq!(
        decode_imm_conversion(true, true, WINDOWS_IME_CMODE_NATIVE | 0x0400),
        InputConversionMode::Native
    );
    assert_eq!(format_windows_hkl(0x0409_0409), "0x04090409");
    #[cfg(target_pointer_width = "64")]
    assert_eq!(format_windows_hkl(0xffff_ffff_e001_0804), "0xe0010804");
}

#[test]
fn fcitx5_and_ibus_classification() {
    assert_eq!(classify_fcitx5("", Some(2)), None);
    let us = classify_fcitx5("keyboard-us", Some(1)).expect("keyboard-us");
    assert_eq!(us.source_id.as_deref(), Some("keyboard-us"));
    assert!(!us.uses_ime);
    assert_eq!(us.ascii_capable, Some(true));
    assert_eq!(us.conversion_mode, InputConversionMode::Alphanumeric);

    let pinyin = classify_fcitx5("pinyin", Some(2)).expect("pinyin");
    assert!(pinyin.uses_ime);
    assert_eq!(pinyin.conversion_mode, InputConversionMode::Native);

    let pinyin_en = classify_fcitx5("pinyin", Some(1)).expect("pinyin inactive");
    assert!(pinyin_en.uses_ime);
    assert_eq!(pinyin_en.conversion_mode, InputConversionMode::Alphanumeric);

    let rime_unknown = classify_fcitx5("rime", Some(0)).expect("rime closed");
    assert!(rime_unknown.uses_ime);
    assert_eq!(rime_unknown.conversion_mode, InputConversionMode::Unknown);

    assert_eq!(classify_ibus("  ", Some("en")), None);
    let ibus_us = classify_ibus("xkb:us::eng", Some("en_US")).expect("ibus us");
    assert!(!ibus_us.uses_ime);
    assert_eq!(ibus_us.language.as_deref(), Some("en-US"));
    assert_eq!(ibus_us.ascii_capable, Some(true));
    assert_eq!(ibus_us.conversion_mode, InputConversionMode::Alphanumeric);

    let ibus_py = classify_ibus("libpinyin", Some("zh_CN")).expect("ibus libpinyin");
    assert!(ibus_py.uses_ime);
    assert_eq!(ibus_py.language.as_deref(), Some("zh-CN"));
    assert_eq!(ibus_py.conversion_mode, InputConversionMode::Unknown);

    assert_eq!(from_xkb_layout_name(None), InputSource::UNKNOWN);
    assert_eq!(from_xkb_layout_name(Some(String::new())), InputSource::UNKNOWN);
    assert_eq!(
        from_xkb_layout_name(Some("English (US)".into())).source_id.as_deref(),
        Some("English (US)")
    );
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn watch_deduplicates_and_keeps_generation_monotonic_across_shutdown() {
    let mut watch = InputSourceWatch::default();
    assert!(watch.latest_snapshot().is_none());

    let us = InputSource::new().with_source_id("us");
    watch.record(us.clone());
    assert_eq!(watch.latest_snapshot(), Some((&us, 1)));
    watch.record(us.clone());
    assert_eq!(watch.latest_snapshot(), Some((&us, 1)));

    watch.shutdown();
    assert!(watch.latest_snapshot().is_none());
    watch.shutdown();

    watch.record(us.clone());
    assert_eq!(watch.latest_snapshot(), Some((&us, 2)));
}
