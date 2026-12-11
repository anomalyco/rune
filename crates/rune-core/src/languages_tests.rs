use super::*;

#[test]
fn normalize_keeps_the_os_order_and_one_copy_of_each_tag() {
    assert_eq!(
        normalize(["ja-JP", "  en-US  ", "", "ja-JP", "\t", "de-DE"]),
        vec!["ja-JP", "en-US", "de-DE"],
    );
    assert!(normalize(std::iter::empty::<&str>()).is_empty());
}

#[test]
fn push_tag_skips_blanks_and_repeats_without_disturbing_order() {
    let mut out = vec!["zh-Hans-CN".to_owned()];
    push_tag(&mut out, " en-GB ");
    push_tag(&mut out, "zh-Hans-CN");
    push_tag(&mut out, "   ");
    assert_eq!(out, vec!["zh-Hans-CN", "en-GB"]);
}

#[test]
fn parse_wide_multi_sz_reads_a_multi_sz_buffer() {
    let mut buf: Vec<u16> = Vec::new();
    for entry in ["zh-Hans-CN", "  en-US ", "zh-Hans-CN"] {
        buf.extend(entry.encode_utf16());
        buf.push(0);
    }
    buf.push(0);
    // Units past the double-NUL sentinel are not languages and must not be read.
    buf.extend("fr-FR".encode_utf16());
    assert_eq!(parse_wide_multi_sz(&buf), vec!["zh-Hans-CN", "en-US"]);
}

#[test]
fn parse_wide_multi_sz_takes_an_unterminated_single_entry() {
    let units: Vec<u16> = "de-DE".encode_utf16().collect();
    assert_eq!(parse_wide_multi_sz(&units), vec!["de-DE"]);
    assert!(parse_wide_multi_sz(&[]).is_empty());
    assert!(parse_wide_multi_sz(&[0, 0]).is_empty());
}

#[test]
fn posix_languages_prefers_language_then_single_locale_variables() {
    let vars = |name: &str| match name {
        "LANGUAGE" => Some("sr_RS:hu_HU.UTF-8".to_owned()),
        "LC_ALL" => Some("POSIX".to_owned()),
        "LC_MESSAGES" => Some("en_GB.UTF-8".to_owned()),
        "LANG" => Some("sr_RS.UTF-8@latin".to_owned()),
        _ => None,
    };
    assert_eq!(posix_languages(vars), vec!["sr-RS", "hu-HU", "en-GB"]);
}

#[test]
fn posix_languages_is_empty_without_a_locale() {
    assert!(posix_languages(|_| None).is_empty());
    assert!(posix_languages(|name| (name == "LANG").then(|| "C.UTF-8".to_owned())).is_empty());
}

#[test]
fn bcp47_tag_list_parsing_and_per_app_merging_deduplicate_in_order() {
    assert_eq!(
        parse_bcp47_tag_list(" de-DE , , en-US , de-DE , fr "),
        vec!["de-DE", "en-US", "fr"],
    );
    assert!(parse_bcp47_tag_list(" ,  , ").is_empty());

    // Per-app locales always win ahead of system locales, deduplicated in preference order.
    assert_eq!(
        merge_bcp47_tag_lists("fr, en-US", "de-DE, en-US, fr, ja-JP"),
        vec!["fr", "en-US", "de-DE", "ja-JP"],
    );
    // Empty per-app list falls back cleanly to system locales.
    assert_eq!(
        merge_bcp47_tag_lists("", "de-DE,en-US"),
        vec!["de-DE", "en-US"],
    );
    // Empty system list keeps per-app locales.
    assert_eq!(
        merge_bcp47_tag_lists("fr-CA, fr", ""),
        vec!["fr-CA", "fr"],
    );
}

#[test]
fn bcp47_deduplication_is_ascii_case_insensitive_and_preserves_first_spelling() {
    assert_eq!(
        normalize(["en-US", "en-us", "DE-de", "de-DE", "zh-Hans-CN", "zh-hans-cn"]),
        vec!["en-US", "DE-de", "zh-Hans-CN"],
    );

    let mut out = vec!["en-US".to_owned()];
    push_tag(&mut out, "en-us");
    push_tag(&mut out, "EN-US");
    push_tag(&mut out, "fr-CA");
    push_tag(&mut out, "FR-ca");
    assert_eq!(out, vec!["en-US", "fr-CA"]);

    assert_eq!(
        parse_bcp47_tag_list("en-US, en-us, de-DE, DE-de"),
        vec!["en-US", "de-DE"],
    );
    assert_eq!(
        merge_bcp47_tag_lists("en-US, fr-CA", "en-us, de-DE, FR-ca"),
        vec!["en-US", "fr-CA", "de-DE"],
    );
    assert_eq!(
        merge_bcp47_tag_lists("en-us", "en-US, ja-JP"),
        vec!["en-us", "ja-JP"],
    );

    let vars = |name: &str| match name {
        "LANGUAGE" => Some("en_US:en_us:de-DE".to_owned()),
        "LANG" => Some("DE_de.UTF-8".to_owned()),
        _ => None,
    };
    assert_eq!(posix_languages(vars), vec!["en-US", "de-DE"]);
}

#[test]
fn android_language_store_tracks_initial_merged_and_live_updates() {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_android_languages();
    assert_eq!(android_languages(), None);

    let initial = set_android_languages_merged("", "de-DE, en-US");
    assert_eq!(initial, vec!["de-DE", "en-US"]);
    assert_eq!(android_languages(), Some(vec!["de-DE".into(), "en-US".into()]));

    let per_app = set_android_languages_merged("fr, de-DE", "de-DE, en-US");
    assert_eq!(per_app, vec!["fr", "de-DE", "en-US"]);
    assert_eq!(
        android_languages(),
        Some(vec!["fr".into(), "de-DE".into(), "en-US".into()]),
    );

    let live = set_android_languages_from_tags("ja-JP, en-US, ja-JP");
    assert_eq!(live, vec!["ja-JP", "en-US"]);
    assert_eq!(android_languages(), Some(vec!["ja-JP".into(), "en-US".into()]));

    clear_android_languages();
    assert_eq!(android_languages(), None);
}
