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
