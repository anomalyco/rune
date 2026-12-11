use super::*;
use super::super::ClipboardOffer;

#[test]
fn plain_text_aliases_are_one_set() {
    for alias in TEXT_ALIASES {
        assert!(is_plain_text(alias), "{alias}");
        assert!(is_plain_text(&alias.to_ascii_lowercase()), "{alias} lowercased");
    }
    assert!(is_plain_text("text/plain; format=flowed"), "parameters without a charset stay text");
    assert!(!is_plain_text("text/plain; charset=iso-8859-1"));
    assert!(!is_plain_text("text/plain;charset=utf-16"));
    assert!(!is_plain_text("text/html"));
    assert!(!is_plain_text("image/png"));
    assert!(!is_plain_text("text/plainx"));
}

#[test]
fn charsets_follow_rfc_2045_spacing_and_quotes() {
    assert_eq!(charset("text/plain;charset=utf-8"), Some("utf-8"));
    assert_eq!(charset("text/plain; charset = \"UTF-8\""), Some("UTF-8"));
    assert_eq!(charset("text/plain;format=flowed; charset=utf-8"), Some("utf-8"));
    assert_eq!(charset("text/plain;charset=latin1"), Some("latin1"));
    assert_eq!(charset("text/plain"), None);

    assert_eq!(charset(r#"text/plain; note="a; charset=iso-8859-1; b""#), None);
    assert_eq!(
        charset(r#"text/plain; note="a; charset=utf-8; b"; charset=iso-8859-1"#),
        Some("iso-8859-1"),
    );
    assert_eq!(
        charset(r#"text/plain; note="a\"; charset=utf-8"; charset=iso-8859-1"#),
        Some("iso-8859-1"),
    );
    assert_eq!(
        charset(r#"text/plain; note="a\\"; charset=iso-8859-1"#),
        Some("iso-8859-1"),
    );
    assert_eq!(charset(r#"text/plain; note="a;b"; charset="utf-8""#), Some("utf-8"));
    assert_eq!(charset(r#"text/plain; charset="utf-8;extra""#), Some("utf-8;extra"));

    assert!(is_plain_text(r#"text/plain; note="a; charset=iso-8859-1""#));
    assert!(!is_plain_text(r#"text/plain; note="a; charset=utf-8"; charset=iso-8859-1"#));
    assert!(is_utf8_text_alias(MIME_TEXT_UTF8));
    assert!(is_utf8_text_alias("text/plain; charset=\"utf-8\""));
    assert!(!is_utf8_text_alias("text/plain;charset=utf-16"));
    assert!(!is_utf8_text_alias("UTF8_STRING"));
}

#[test]
fn matching_prefers_exact_then_utf8_then_alias_order() {
    let offered = ["STRING", "UTF8_STRING", MIME_TEXT_UTF8];
    assert_eq!(match_offered(offered, "STRING"), Some("STRING"));
    assert_eq!(match_offered(offered, MIME_TEXT_PLAIN), Some(MIME_TEXT_UTF8));
    assert_eq!(match_offered(["STRING", "UTF8_STRING"], "TEXT"), Some("UTF8_STRING"));
    assert_eq!(match_offered(["text/plain"], MIME_TEXT_UTF8), Some("text/plain"));
    assert_eq!(match_offered(["image/png"], MIME_TEXT_UTF8), None);
    assert_eq!(match_offered(["x/app"], "x/app"), Some("x/app"));
    assert_eq!(match_offered(["x/app"], "y/app"), None);
    // A charset-less parameterized `text/plain` is plain text for both entry points.
    assert_eq!(
        match_offered(["text/plain; format=flowed"], MIME_TEXT_UTF8),
        Some("text/plain; format=flowed"),
    );
    assert_eq!(match_offered(["text/plain;charset=utf-16"], MIME_TEXT_UTF8), None);
    for mime in ["UTF8_STRING", "STRING", "TEXT", MIME_TEXT_PLAIN, "text/plain; format=flowed"] {
        assert!(is_plain_text(mime), "{mime}");
        assert_eq!(match_offered([mime], MIME_TEXT_UTF8), Some(mime), "{mime}");
    }
}

/// An offer resolves every plain-text spelling this module accepts, so a copy holding
/// `UTF8_STRING`, `STRING`, `TEXT` or a quoted UTF-8 charset still pastes as text instead of
/// vanishing into `custom_types`.
#[test]
fn offers_resolve_the_plain_text_spellings_this_module_accepts() {
    // `ClipboardOffer::mime` rejects whitespace, so a parameterized offer is quote-only.
    for mime in ["UTF8_STRING", "STRING", "TEXT", MIME_TEXT_PLAIN, "text/plain;charset=\"utf-8\""] {
        let offer = ClipboardOffer::new().mime(mime, b"hello".to_vec());
        assert_eq!(offer.resolve(MIME_TEXT_UTF8).as_deref(), Some(&b"hello"[..]), "{mime}");
        let content = offer.to_content();
        assert_eq!(content.text(), "hello", "{mime}");
        assert_eq!(content.custom_type(mime), None, "{mime} is a standard form, not custom");
    }
    // A non-UTF-8 charset is neither plain text nor resolvable as it.
    let offer = ClipboardOffer::new().mime("text/plain;charset=iso-8859-1", b"caf\xe9".to_vec());
    assert_eq!(offer.resolve(MIME_TEXT_UTF8), None);
    assert!(offer.to_content().custom_type("text/plain;charset=iso-8859-1").is_some());
}

#[test]
fn apple_uti_to_mime_maps_urls_files_and_standard_types() {
    use super::{
        MIME_HTML, MIME_PNG, MIME_RTF, MIME_TEXT_UTF8, MIME_URI_LIST, UTI_URL, UTI_URL_NAME,
        apple_uti_to_mime,
    };
    assert_eq!(apple_uti_to_mime(UTI_URL), MIME_URI_LIST);
    assert_eq!(apple_uti_to_mime("public.file-url"), MIME_URI_LIST);
    assert_eq!(apple_uti_to_mime("public.utf8-plain-text"), MIME_TEXT_UTF8);
    assert_eq!(apple_uti_to_mime("public.plain-text"), MIME_TEXT_UTF8);
    assert_eq!(apple_uti_to_mime("public.html"), MIME_HTML);
    assert_eq!(apple_uti_to_mime("public.rtf"), MIME_RTF);
    assert_eq!(apple_uti_to_mime("public.png"), MIME_PNG);
    assert_eq!(apple_uti_to_mime("public.tiff"), MIME_PNG);
    assert_eq!(apple_uti_to_mime(UTI_URL_NAME), UTI_URL_NAME);
    assert_eq!(apple_uti_to_mime("com.example.custom"), "com.example.custom");
}