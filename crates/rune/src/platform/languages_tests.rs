use super::*;

fn encode_multi_sz(entries: &[&str]) -> Vec<u16> {
    let mut buf = Vec::new();
    for entry in entries {
        buf.extend(entry.encode_utf16());
        buf.push(0);
    }
    buf.push(0);
    buf
}

#[test]
fn posix_languages_follows_priority_normalizes_and_deduplicates() {
    let vars = |name: &str| match name {
        "LANGUAGE" => Some("ar_EG:de_AT.UTF-8@euro:C::ar_EG".to_owned()),
        "LC_ALL" => Some("POSIX".to_owned()),
        "LC_MESSAGES" => Some("en_US.UTF-8".to_owned()),
        "LANG" => Some("de_AT.UTF-8".to_owned()),
        _ => None,
    };
    assert_eq!(posix_languages(vars), vec!["ar-EG", "de-AT", "en-US"]);
}

#[test]
fn posix_languages_returns_empty_for_c_posix_and_missing_vars() {
    assert!(posix_languages(|_| None).is_empty());
    assert!(posix_languages(|name| match name {
        "LANGUAGE" => Some("C:POSIX:".to_owned()),
        "LANG" => Some("C.UTF-8".to_owned()),
        _ => None,
    }).is_empty());
}

#[test]
fn normalize_trims_skips_empty_and_preserves_first_occurrence() {
    assert_eq!(
        normalize(["  ar-EG  ", "", "   ", "en-US", "ar-EG", "he-IL"]),
        vec!["ar-EG", "en-US", "he-IL"],
    );
    assert!(normalize(["", " \t "]).is_empty());
}

#[test]
fn parse_wide_multi_sz_reads_double_nul_buffer_and_stops_at_sentinel() {
    let mut buf = encode_multi_sz(&["zh-Hans-CN", "  en-US ", "zh-Hans-CN", "it-IT"]);
    // Trailing units past the double-NUL terminator must be ignored.
    buf.extend("fr-FR".encode_utf16());
    buf.push(0);
    buf.push(0);
    assert_eq!(parse_wide_multi_sz(&buf), vec!["zh-Hans-CN", "en-US", "it-IT"]);

    assert!(parse_wide_multi_sz(&[]).is_empty());
    assert!(parse_wide_multi_sz(&[0, 0]).is_empty());
    assert!(parse_wide_multi_sz(&[0, b'e' as u16, b'n' as u16, 0, 0]).is_empty());
}

#[test]
fn locale_setting_change_area_matches_intl_case_insensitively() {
    assert!(is_locale_setting_change_area(Some("intl")));
    assert!(is_locale_setting_change_area(Some("Intl")));
    assert!(is_locale_setting_change_area(Some("INTL")));
    assert!(!is_locale_setting_change_area(None));
    assert!(!is_locale_setting_change_area(Some("")));
    assert!(!is_locale_setting_change_area(Some("ImmersiveColorSet")));
    assert!(!is_locale_setting_change_area(Some("ConvertibleSlateMode")));
}

#[test]
fn cached_platform_languages_contains_only_non_empty_trimmed_tags() {
    let langs = cached();
    for tag in langs {
        assert!(!tag.is_empty());
        assert_eq!(tag.trim(), tag);
    }
}

#[test]
fn public_system_languages_returns_normalized_tags_without_cx_or_main_thread() {
    let langs = crate::system_languages();
    for (i, tag) in langs.iter().enumerate() {
        assert!(!tag.is_empty());
        assert_eq!(tag.trim(), tag);
        assert!(
            !langs[..i].iter().any(|prev| prev == tag),
            "duplicate language tag returned: {tag:?}"
        );
    }
    assert_eq!(langs.as_slice(), cached());
    #[cfg(not(target_arch = "wasm32"))]
    {
        let worker = std::thread::spawn(crate::system_languages).join().unwrap();
        assert_eq!(worker, langs);
    }
}

#[cfg(target_os = "windows")]
#[test]
fn windows_preferred_languages_queries_profile_and_ui_apis() {
    let ui = windows_ui_languages();
    assert!(!ui.is_empty(), "GetUserPreferredUILanguages must return at least one language on Windows");

    let profile = windows_profile_languages();
    if let Some(ref langs) = profile {
        assert!(!langs.is_empty());
        for tag in langs {
            assert!(!tag.is_empty());
            assert_eq!(tag.trim(), tag);
        }
    }
    let worker = std::thread::spawn(windows_profile_languages).join().unwrap();
    assert_eq!(worker, profile);
    let expected = profile.unwrap_or(ui);
    assert_eq!(system_languages(), expected);
    assert_eq!(cached(), expected.as_slice());
}

#[test]
fn android_per_app_and_system_locale_merging_deduplicates_preserving_order() {
    assert_eq!(
        parse_bcp47_tag_list(" de-DE , , en-US , de-DE "),
        vec!["de-DE", "en-US"],
    );
    assert_eq!(
        merge_bcp47_tag_lists("fr, en-US", "de-DE, en-US, fr, es-ES"),
        vec!["fr", "en-US", "de-DE", "es-ES"],
    );
    assert_eq!(
        merge_bcp47_tag_lists("", "de-DE, en-US"),
        vec!["de-DE", "en-US"],
    );
    assert_eq!(
        merge_bcp47_tag_lists("fr-FR", ""),
        vec!["fr-FR"],
    );
}

#[test]
fn android_platform_languages_syncs_shared_store_and_runtime_cx_locale_live() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let _guard = ANDROID_LANGUAGES_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_android_languages();

    // Before first Android host sync, platform resolution falls back to POSIX vars.
    assert_eq!(
        android_platform_languages(|| vec!["en-GB".into()]),
        vec!["en-GB"],
    );

    // Initial launch: device set to de-DE, en-US (no per-app override).
    let initial = set_android_languages_from_tags("de-DE,en-US");
    assert_eq!(initial, vec!["de-DE", "en-US"]);
    assert_eq!(
        android_platform_languages(|| vec!["fallback".into()]),
        vec!["de-DE", "en-US"],
    );
    assert_eq!(
        rune_core::languages::android_languages(),
        Some(vec!["de-DE".into(), "en-US".into()]),
    );

    #[derive(Default)]
    struct Seen {
        langs: RefCell<Vec<String>>,
        locale: RefCell<Option<String>>,
    }

    fn capture_view(s: &Rc<Seen>, cx: &mut crate::Cx<Rc<Seen>>) -> crate::El {
        *s.langs.borrow_mut() = cx.system_languages().to_vec();
        *s.locale.borrow_mut() = cx.locale().map(str::to_owned);
        crate::col().size(200.0, 80.0)
    }

    let seen = Rc::new(Seen::default());
    let mut rt = crate::Runtime::new(Rc::clone(&seen), capture_view, (200.0, 80.0), crate::Env::default());
    rt.core_mut().sync_os_languages_with(|| android_platform_languages(Vec::new));
    rt.frame(0.0);
    assert_eq!(*seen.langs.borrow(), vec!["de-DE", "en-US"]);
    assert_eq!(seen.locale.borrow().as_deref(), Some("de-DE"));

    // Live per-app language change to fr (ahead of de-DE, en-US) without restart.
    let per_app = set_android_languages_from_tags("fr,de-DE,en-US,fr");
    assert_eq!(per_app, vec!["fr", "de-DE", "en-US"]);
    assert_eq!(
        rune_core::languages::android_languages(),
        Some(vec!["fr".into(), "de-DE".into(), "en-US".into()]),
    );
    assert!(rt.core_mut().sync_os_languages_with(|| android_platform_languages(Vec::new)));
    rt.frame(1.0 / 60.0);
    assert_eq!(*seen.langs.borrow(), vec!["fr", "de-DE", "en-US"]);
    assert_eq!(seen.locale.borrow().as_deref(), Some("fr"));

    // Clearing per-app language back to system default restores de-DE first.
    let restored = set_android_languages_from_tags("de-DE,en-US");
    assert_eq!(restored, vec!["de-DE", "en-US"]);
    assert!(rt.core_mut().sync_os_languages_with(|| android_platform_languages(Vec::new)));
    rt.frame(2.0 / 60.0);
    assert_eq!(*seen.langs.borrow(), vec!["de-DE", "en-US"]);
    assert_eq!(seen.locale.borrow().as_deref(), Some("de-DE"));

    clear_android_languages();
}
