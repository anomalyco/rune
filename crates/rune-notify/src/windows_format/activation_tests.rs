use super::*;
use crate::protocol::{is_valid_activation_scheme, valid_activation_scheme};

#[test]
fn parse_protocol_click_rejects_mismatched_and_disallowed_schemes() {
    assert!(parse_protocol_click("https://notification/1", "opencode").is_none());
    assert!(parse_protocol_click("evil://notification/1", "opencode").is_none());
    assert!(parse_protocol_click("opencode://other/1", "opencode").is_none());
    assert!(parse_protocol_click("opencode://notification.evil/1", "opencode").is_none());
    assert!(parse_protocol_click("opencode://notification:80/1", "opencode").is_none());
    assert!(parse_protocol_click("opencode://notificati\u{00f3}n/1", "opencode").is_none());

    for blocked in [
        "about",
        "blob",
        "data",
        "file",
        "ftp",
        "http",
        "https",
        "HTTP",
        "HTTPS",
        "javascript",
        "mailto",
        "vbscript",
        "ws",
        "wss",
    ] {
        assert!(!is_valid_activation_scheme(blocked), "must block {blocked}");
        let url = format!("{blocked}://notification/1");
        assert!(
            parse_protocol_click(&url, blocked).is_none(),
            "must reject {url} even when expected"
        );
    }

    for invalid in ["", "a", "1bad", "bad_scheme", "bad scheme"] {
        assert!(
            !is_valid_activation_scheme(invalid),
            "must reject {invalid:?}"
        );
        assert!(parse_protocol_click("opencode://notification/1", invalid).is_none());
    }
}

#[test]
fn parse_protocol_click_rejects_empty_segmented_and_traversal_paths() {
    let rejected = [
        "opencode://notification",
        "opencode://notification?session=ses_1",
        "opencode://notification/",
        "opencode://notification/?session=ses_1",
        "opencode://notification/   ",
        "opencode://notification//",
        "opencode://notification//1",
        "opencode://notification/1//",
        "opencode://notification/a/b",
        "opencode://notification/a/b/",
        "opencode://notification/a/b?session=ses_1",
        "opencode://notification/a%2fb",
        "opencode://notification/a%2Fb",
        "opencode://notification/%2f",
        "opencode://notification/%2F",
        "opencode://notification/a\\b",
        "opencode://notification/\\1",
        "opencode://notification/a%5cb",
        "opencode://notification/a%5Cb",
        "opencode://notification/.",
        "opencode://notification/..",
        "opencode://notification/./",
        "opencode://notification/../",
        "opencode://notification/%2e",
        "opencode://notification/%2E",
        "opencode://notification/%2e%2e",
        "opencode://notification/%2E%2E",
        "opencode://notification/.%2e",
        "opencode://notification/%2e.",
        "opencode://notification/../secret",
        "opencode://notification/%2e%2e%2fsecret",
        "opencode://notification/%2e%2e%5csecret",
        "opencode://notification/1#frag",
        "opencode://notification/#frag",
        "opencode://notification/1%00",
    ];
    for url in rejected {
        assert!(
            parse_protocol_click(url, "opencode").is_none(),
            "must reject invalid protocol URL: {url:?}"
        );
    }
}

#[test]
fn parse_protocol_click_accepts_valid_ids_and_single_trailing_slash() {
    let cases = [
        ("opencode://notification/1", "1"),
        ("opencode://notification/1?", "1"),
        ("opencode://notification/1/", "1"),
        ("opencode://notification/run.1.2?k=v", "run.1.2"),
        ("opencode://notification/v1..v2", "v1..v2"),
        ("opencode://notification/run%201", "run 1"),
        ("opencode://notification/run%3A1", "run:1"),
    ];
    for (url, expected_id) in cases {
        let click = parse_protocol_click(url, "opencode")
            .unwrap_or_else(|| panic!("expected valid protocol URL: {url:?}"));
        assert_eq!(click.id, expected_id, "for {url:?}");
    }
}

#[test]
fn parse_activation_args_fails_closed_for_unadopted_or_invalid_protocol_urls() {
    let url = "opencode://notification/run-1?session=ses_1";
    // Cold launch before adopt/register has no trusted scheme: reject protocol URLs instead of
    // parsing arbitrary schemes or falling back to decode_args.
    assert!(parse_activation_args(url, None, Vec::new()).is_none());
    assert!(parse_activation_args("https://notification/1", None, Vec::new()).is_none());

    for bad in [
        "https://notification/1",
        "https://notification/1?rune.id=1&session=ses_1",
        "evil://notification/1?session=ses_1",
        "://notification/1",
        "opencode://notification",
        "opencode://notification/",
        "opencode://notification/a/b",
        "opencode://notification/..",
        "opencode://notification/%2e%2e",
        "opencode://notification/a%2fb",
        "opencode://notification/a\\b",
    ] {
        assert!(
            parse_activation_args(bad, Some("opencode"), vec![("input.x".into(), "1".into())])
                .is_none(),
            "must reject {bad:?} instead of mangling via decode_args"
        );
    }

    // Query-encoded values containing `://` after `=` are still decoded as normal query args.
    let q = parse_activation_args("rune.id=req-1&url=https://example.com", None, Vec::new())
        .expect("query args with URL value");
    assert_eq!(q.id, "req-1");
    assert_eq!(q.get("url"), Some("https://example.com"));
}

#[test]
fn valid_activation_scheme_rejects_disallowed_and_malformed_schemes() {
    assert_eq!(valid_activation_scheme("opencode").as_deref(), Ok("opencode"));
    assert_eq!(valid_activation_scheme("OpenCode").as_deref(), Ok("opencode"));
    assert_eq!(
        valid_activation_scheme("My-App+1.0").as_deref(),
        Ok("my-app+1.0")
    );

    for blocked in [
        "about",
        "blob",
        "data",
        "file",
        "FILE",
        "ftp",
        "http",
        "https",
        "HTTP",
        "HTTPS",
        "javascript",
        "JavaScript",
        "mailto",
        "vbscript",
        "ws",
        "wss",
    ] {
        assert!(
            valid_activation_scheme(blocked).is_err(),
            "must reject disallowed activation scheme {blocked:?}"
        );
    }

    for invalid in ["", "a", "1bad", "bad_scheme", "bad scheme", "opencode:"] {
        assert!(
            valid_activation_scheme(invalid).is_err(),
            "must reject malformed scheme {invalid:?}"
        );
    }
}
