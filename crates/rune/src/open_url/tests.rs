use super::*;
use crate::{Cx, Env, Runtime, Tx, el::{El, el}};

#[test]
fn allows_web_and_mail_links_only() {
    assert_eq!(check("  https://example.com/a?b=1#c ").as_deref(), Ok("https://example.com/a?b=1#c"));
    assert_eq!(check("HTTP://example.com").as_deref(), Ok("http://example.com"));
    assert_eq!(check("https://[::1]:8080/path").as_deref(), Ok("https://[::1]:8080/path"));
    assert_eq!(check("mailto:someone@example.com?subject=Hi").as_deref(), Ok("mailto:someone@example.com?subject=Hi"));
    assert_eq!(check("TEL:+1-415-555-0101").as_deref(), Ok("tel:+1-415-555-0101"));
    assert_eq!(check("sms:+14155550101?body=Join%20me").as_deref(), Ok("sms:+14155550101?body=Join%20me"));
    assert_eq!(check("SMS:+14155550101?body=Code%20%231%20*ok*").as_deref(), Ok("sms:+14155550101?body=Code%20%231%20*ok*"));
    assert_eq!(check("sms:?body=Join%20me").as_deref(), Ok("sms:?body=Join%20me"));
    assert_eq!(check_image_url("sms:+14155550101"), Err(OpenUrlError::UnsupportedScheme("sms".into())));
    assert_eq!(check_image_url("tel:+14155550101"), Err(OpenUrlError::UnsupportedScheme("tel".into())));
    assert_eq!(check("file:///etc/passwd"), Err(OpenUrlError::UnsupportedScheme("file".into())));
    assert_eq!(check("JavaScript:alert(1)"), Err(OpenUrlError::UnsupportedScheme("javascript".into())));
    assert_eq!(check("myapp://do/thing"), Err(OpenUrlError::UnsupportedScheme("myapp".into())));
    assert_eq!(check(""), Err(OpenUrlError::Empty));
    assert_eq!(check("  "), Err(OpenUrlError::Empty));
    for bad in [
        "example.com", "https:", "https://", "https:///x", "https://a b", "https://a\n.com",
        "mailto:", "mailto://example.com", "1http://x", "://x",
        "tel:", "tel://123", "tel:[1]", "tel:*#06#", "tel:*100", "tel:123#",
        "tel:%2A%2306%23", "tel:%2a100", "tel:123%23",
        "sms:", "sms://x", "sms:[1]", "sms:*100#?body=hi", "sms:%2A100?body=hi",
        "sms:%2a100", "sms:123%23", "sms:+14155550101#frag",
        "https://\\evil.com", "https://example.com/\"--flag", "https://example.com/a\\b",
        "https://example.com/%ZZ", "https://example.com/%00", "https://example.com/%2",
        "https://@/", "https://user@/", "https://:80/", "https://example.com:abc/",
        "https://evil%2f.com/", "https://.example.com", "https://a..b.com",
        "https://example.com/a[0]", "https://[not-ipv6]/", "https://[::1]abc/",
    ] {
        assert_eq!(check(bad), Err(OpenUrlError::Invalid), "{bad:?}");
    }
}

#[test]
fn same_tab_links_may_be_relative_only_on_web() {
    for relative in ["/", "/notes/42", "/notes//42", "notes/42?x=1", "?q=a", "?//x", "#top", "#//x", "./a", "../c", "a/b:c"] {
        assert_eq!(check_link(relative, true).as_deref(), Ok(relative), "{relative:?}");
        assert_eq!(check_link(relative, false), Err(OpenUrlError::Invalid), "{relative:?}");
    }
    assert_eq!(check_link("  /notes/42 ", true).as_deref(), Ok("/notes/42"));
    assert_eq!(check_link("  /notes/42 ", false), Err(OpenUrlError::Invalid));
    assert_eq!(check_link("javascript:alert(1)", true), Err(OpenUrlError::UnsupportedScheme("javascript".into())));
    assert_eq!(check_link("/a b", true), Err(OpenUrlError::Invalid));
    assert_eq!(check_link("HTTPS://example.com/x", true).as_deref(), Ok("https://example.com/x"));
    assert_eq!(check_same_tab("/notes/42"), Err(OpenUrlError::Invalid), "native has no page to resolve against");
}

#[test]
fn scheme_relative_and_authority_like_links_are_refused() {
    for bad in [
        "//evil.example/x", "//evil.example", "//evil.example:8080/x",
        "//user@evil.example/x", "//evil.example?q=1#top", "//https://evil.example/x",
        "//", "///evil.example/x", "////evil.example/x",
        "  //evil.example/x  ", "\t//evil.example/x", "\n//evil.example/x",
        "\r//evil.example/x", "\u{00a0}//evil.example/x",
        "\x00//evil.example/x", "\x01//evil.example/x", "\x1f//evil.example/x",
        "\x7f//evil.example/x", " \x01//evil.example/x",
        "/\t/evil.example/x", "/\n/evil.example/x", "/\r/evil.example/x",
        "/ /evil.example/x", "/\x00/evil.example/x",
        "\\\\evil.example/x", "/\\evil.example/x", "\\/evil.example/x",
        "\\evil.example/x", "  /\\evil.example/x", "  \\\\evil.example/x",
        "///\\evil.example/x",
    ] {
        assert_eq!(check_link(bad, true), Err(OpenUrlError::Invalid), "web: {bad:?}");
        assert_eq!(check_link(bad, false), Err(OpenUrlError::Invalid), "native: {bad:?}");
    }
}

#[test]
fn check_href_blocks_unsafe_schemes_and_allows_web_and_relative_links() {
    for (raw, want) in [
        ("http://example.com/a?b=1#c", "http://example.com/a?b=1#c"),
        ("HTTP://example.com/a", "http://example.com/a"),
        ("https://example.com/docs?a=1&b=2", "https://example.com/docs?a=1&b=2"),
        ("  HTTPS://example.com/docs  ", "https://example.com/docs"),
        ("mailto:someone@example.com?subject=Hi", "mailto:someone@example.com?subject=Hi"),
        ("MAILTO:someone@example.com", "mailto:someone@example.com"),
        ("/", "/"),
        ("/docs", "/docs"),
        ("  /notes/42 ", "/notes/42"),
        ("notes/42?x=1", "notes/42?x=1"),
        ("?q=a", "?q=a"),
        ("#install", "#install"),
        ("./a", "./a"),
        ("../c", "../c"),
        ("a/b:c", "a/b:c"),
    ] {
        assert_eq!(check_href(raw).as_deref(), Ok(want), "{raw:?}");
    }
    for bad in [
        "", "   ",
        "javascript:alert(1)", "JAVASCRIPT:alert(1)", "JaVaScRiPt:void(0)",
        "javascript://%0aalert(1)",
        "  javascript:alert(1)  ", "\tjavascript:alert(1)", "\njavascript:alert(1)",
        "\rjavascript:alert(1)", "\x0cjavascript:alert(1)", "\u{00a0}javascript:alert(1)",
        "\x00javascript:alert(1)", "\x01javascript:alert(1)", "\x1fjavascript:alert(1)",
        "\x7fjavascript:alert(1)", " \x01javascript:alert(1)",
        "java\tscript:alert(1)", "java\nscript:alert(1)", "java\rscript:alert(1)",
        "java\x00script:alert(1)",
        "data:text/html,<script>alert(1)</script>", "data:text/html;base64,PHNjcmlwdD4=",
        "DATA:text/plain,hi", "  DaTa:text/plain,hi",
        "vbscript:msgbox(1)", "VbScript:msgbox(1)", " \tVBSCRIPT:msgbox(1)",
        "file:///etc/passwd", "blob:https://example.com/1",
        "//evil.example/x", "///evil.example/x", "  //evil.example/x",
        "/\\evil.example/x", "\\\\evil.example/x",
        "\x00https://example.com", "\x01/docs", "/docs\x00",
    ] {
        assert!(check_href(bad).is_err(), "must refuse {bad:?}");
    }
}

#[test]
fn headless_runs_record_the_request_and_open_nothing() {
    fn view(seen: &Vec<&'static str>, _: &mut Cx<Vec<&'static str>>) -> El {
        let _ = seen;
        el().key("btn").size(10.0, 10.0).on_press(|seen: &mut Vec<&'static str>, tx: &mut Tx| {
            seen.push("handler");
            tx.open_url("https://example.com/clicked").unwrap();
        })
    }
    let mut rt = Runtime::new(Vec::new(), view, (50.0, 50.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut results = Vec::new();
    rt.update(|_, tx| {
        results.push(tx.open_url("https://example.com/docs"));
        results.push(tx.open_url("file:///etc/hosts"));
        results.push(tx.open_url("mailto:a@example.com"));
        results.push(tx.open_url_same_tab("https://example.com/here"));
    });
    rt.pointer_down(5.0, 5.0);
    rt.pointer_up(5.0, 5.0);
    rt.frame(0.0);
    assert_eq!(results, [Ok(()), Err(OpenUrlError::UnsupportedScheme("file".into())), Ok(()), Ok(())]);
    assert_eq!(rt.take_url_requests(), [
        "https://example.com/docs",
        "mailto:a@example.com",
        "https://example.com/here",
        "https://example.com/clicked",
    ]);
    assert!(rt.take_url_requests().is_empty());
}

#[test]
fn open_url_then_hands_the_app_each_open_result_on_a_later_frame() {
    type Seen = Vec<(&'static str, Result<(), OpenUrlError>)>;
    let mut rt = Runtime::new(Seen::new(), |_, _| el().size(10.0, 10.0), (50.0, 50.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut refused = None;
    rt.update(|_, tx| {
        tx.open_url_then("https://example.com/docs", |seen: &mut Seen, result, _| seen.push(("docs", result))).unwrap();
        refused = Some(tx.open_url_then("file:///etc/hosts", |seen: &mut Seen, result, _| seen.push(("file", result))));
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(refused, Some(Err(OpenUrlError::UnsupportedScheme("file".into()))));
    assert_eq!(rt.state, [("docs", Ok(()))], "a recorded link counts as taken; a refused one never calls back");
    assert_eq!(rt.take_url_requests(), ["https://example.com/docs"]);

    rt.state.clear();
    let link = |url: &str, name: &'static str| Link {
        url: url.into(),
        same_tab: false,
        in_app: false,
        redact_logs: false,
        opened: Some(opened(move |seen: &mut Seen, result, _| seen.push((name, result)))),
    };
    let links = vec![link("https://example.com/a", "a"), Link { opened: None, ..link("https://example.com/b", "b") }, link("https://example.com/c", "c")];
    rt.core_mut().open_urls_with(links, |_, link| {
        if link.url.ends_with("/a") { Ok(()) } else { Err(OpenUrlError::Failed("blocked".into())) }
    });
    assert!(!rt.core().rests(), "a queued result asks for a frame");
    assert!(rt.keys_queued(), "a hidden window, say behind the browser, steps a frame to deliver it");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state, [("a", Ok(())), ("c", Err(OpenUrlError::Failed("blocked".into())))]);
    assert!(rt.take_url_requests().is_empty(), "the seam's opener stands in for the host");
}

#[test]
fn redact_url_for_log_strips_credentials_paths_queries_fragments_and_mailto() {
    for (raw, want) in [
        ("https://example.com", "https://example.com"),
        ("https://example.com/", "https://example.com/"),
        ("https://example.com:8443", "https://example.com:8443"),
        ("https://[::1]:8080/", "https://[::1]:8080/"),
        (
            "https://auth.example.com/oauth/authorize?client_id=abc&state=secret_state&code_challenge=pkce_secret#frag_secret",
            "https://auth.example.com/<redacted>",
        ),
        (
            "https://auth.example.com/magic/one-time-secret-token",
            "https://auth.example.com/<redacted>",
        ),
        (
            "https://auth.example.com?token=secret_query",
            "https://auth.example.com/<redacted>",
        ),
        (
            "https://auth.example.com/?token=secret_query",
            "https://auth.example.com/<redacted>",
        ),
        (
            "https://auth.example.com#access_token=secret_frag",
            "https://auth.example.com/<redacted>",
        ),
        (
            "https://user:supersecret@auth.example.com",
            "https://auth.example.com/<redacted>",
        ),
        (
            "https://user:supersecret@auth.example.com:8443/login?state=s#f",
            "https://auth.example.com:8443/<redacted>",
        ),
        (
            "https://[::1]:8080/oauth/start?state=secret_v6",
            "https://[::1]:8080/<redacted>",
        ),
        (
            "HTTP://Example.COM/reset/secret_reset?code=123",
            "http://Example.COM/<redacted>",
        ),
        (
            "http://münchen.de/straße?token=secret_idn",
            "http://münchen.de/<redacted>",
        ),
        ("mailto:alice@example.com?subject=Login&body=secret_code", "mailto:<redacted>"),
        ("mailto:alice@example.com", "mailto:<redacted>"),
        ("tel:+1-415-555-0101", "tel:<redacted>"),
        ("sms:+14155550101?body=secret_code", "sms:<redacted>"),
        ("/oauth/callback?code=secret_rel#frag", "<redacted>"),
        ("?token=secret_rel", "<redacted>"),
        ("#access_token=secret_rel", "<redacted>"),
        ("a/b:c?secret=1", "<redacted>"),
        ("", "<redacted>"),
        ("   ", "<redacted>"),
        ("https://", "<redacted>"),
        ("https://user:supersecret@", "<redacted>"),
        ("https://bad\nhost.example/secret", "<redacted>"),
    ] {
        let got = redact_url_for_log(raw);
        assert_eq!(got, want, "{raw:?}");
        for forbidden in [
            "secret",
            "pkce",
            "one-time",
            "alice@example.com",
            "code_challenge",
            "access_token",
            "user:",
        ] {
            assert!(!got.contains(forbidden), "redacted log {got:?} leaked {forbidden:?} from {raw:?}");
        }
    }
}

#[test]
fn format_failure_log_redacts_by_default_and_omits_url_when_redacted() {
    let url = "https://tenant-secret.auth.example.com:8443/oauth/authorize?state=s3cr3t&code_challenge=pkce#tok";
    let err = OpenUrlError::Failed("no app opened it".into());

    let default_line = format_failure_log(url, false, &err);
    assert_eq!(
        default_line,
        "rune: open_url(https://tenant-secret.auth.example.com:8443/<redacted>): couldn't open the link: no app opened it",
    );
    assert!(!default_line.contains("s3cr3t"));
    assert!(!default_line.contains("pkce"));
    assert!(!default_line.contains("oauth"));
    assert!(!default_line.contains("tok"));

    let omitted_line = format_failure_log(url, true, &err);
    assert_eq!(
        omitted_line,
        "rune: open_url(<redacted>): couldn't open the link: no app opened it",
    );
    assert!(!omitted_line.contains("https"));
    assert!(!omitted_line.contains("tenant-secret"));
    assert!(!omitted_line.contains("auth.example.com"));
    assert!(!omitted_line.contains("8443"));
    assert!(!omitted_line.contains("s3cr3t"));

    // OpenUrlError itself must never embed the URL.
    let err_display = err.to_string();
    assert!(!err_display.contains("example.com"));
    assert!(!err_display.contains("s3cr3t"));
}

#[test]
fn link_debug_redacts_url_when_redact_logs_is_set() {
    let url = "https://tenant.example.com/magic?token=topsecret";
    let plain = Link {
        url: url.into(),
        same_tab: false,
        in_app: false,
        redact_logs: false,
        opened: None,
    };
    let redacted = Link {
        url: url.into(),
        same_tab: false,
        in_app: false,
        redact_logs: true,
        opened: None,
    };

    let plain_dbg = format!("{plain:?}");
    assert!(plain_dbg.contains(url), "{plain_dbg}");

    let redacted_dbg = format!("{redacted:?}");
    assert!(redacted_dbg.contains("<redacted>"), "{redacted_dbg}");
    assert!(!redacted_dbg.contains("tenant.example.com"), "{redacted_dbg}");
    assert!(!redacted_dbg.contains("topsecret"), "{redacted_dbg}");
}

#[test]
fn open_url_redacted_variants_validate_record_headless_and_mark_links() {
    type Seen = Vec<(&'static str, Result<(), OpenUrlError>)>;
    let mut rt = Runtime::new(Seen::new(), |_, _| el().size(10.0, 10.0), (50.0, 50.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let oauth = "https://auth.example.com/authorize?state=s3cr3t&code_challenge=pkce";
    let magic = "https://auth.example.com/magic/one-time-token";
    let same = "https://auth.example.com/session?token=same1";
    let same_cb = "https://auth.example.com/session?token=same2";

    let mut refused = Vec::new();
    rt.update(|_, tx| {
        tx.open_url_redacted(oauth).unwrap();
        tx.open_url_redacted_then(magic, |seen: &mut Seen, result, _| seen.push(("magic", result))).unwrap();
        tx.open_url_same_tab_redacted(same).unwrap();
        tx.open_url_same_tab_redacted_then(same_cb, |seen: &mut Seen, result, _| seen.push(("same_cb", result))).unwrap();
        refused.push(tx.open_url_redacted("file:///etc/passwd"));
        refused.push(tx.open_url_redacted_then("javascript:alert(1)", |seen: &mut Seen, result, _| seen.push(("js", result))));
        refused.push(tx.open_url_same_tab_redacted(""));
        refused.push(tx.open_url_same_tab_redacted_then("file:///etc/hosts", |seen: &mut Seen, result, _| seen.push(("same_file", result))));
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(refused, [
        Err(OpenUrlError::UnsupportedScheme("file".into())),
        Err(OpenUrlError::UnsupportedScheme("javascript".into())),
        Err(OpenUrlError::Empty),
        Err(OpenUrlError::UnsupportedScheme("file".into())),
    ]);
    assert_eq!(rt.state, [("magic", Ok(())), ("same_cb", Ok(()))]);
    assert_eq!(rt.take_url_requests(), [oauth, magic, same, same_cb]);

    // Verify the Link flags produced by every Tx::open_url* method before dispatch.
    let mut tx = Tx::at(0.0);
    tx.open_url("https://example.com/plain").unwrap();
    tx.open_url_then("https://example.com/plain_cb", |_: &mut Seen, _, _| {}).unwrap();
    tx.open_url_same_tab("https://example.com/same").unwrap();
    tx.open_url_same_tab_then("https://example.com/same_cb", |_: &mut Seen, _, _| {}).unwrap();
    tx.open_url_redacted(oauth).unwrap();
    tx.open_url_redacted_then(magic, |_: &mut Seen, _, _| {}).unwrap();
    tx.open_url_same_tab_redacted(same).unwrap();
    tx.open_url_same_tab_redacted_then(same_cb, |_: &mut Seen, _, _| {}).unwrap();

    let queued = tx.take_cold(|cold| &mut cold.open_urls);
    let summary: Vec<(&str, bool, bool, bool)> = queued
        .iter()
        .map(|l| (l.url.as_str(), l.same_tab, l.redact_logs, l.opened.is_some()))
        .collect();
    assert_eq!(summary, [
        ("https://example.com/plain", false, false, false),
        ("https://example.com/plain_cb", false, false, true),
        ("https://example.com/same", true, false, false),
        ("https://example.com/same_cb", true, false, true),
        (oauth, false, true, false),
        (magic, false, true, true),
        (same, true, true, false),
        (same_cb, true, true, true),
    ]);
}

#[test]
fn open_url_then_erased_matches_generic_flags_and_delivery() {
    type Seen = Vec<(&'static str, Result<(), OpenUrlError>)>;
    struct DroppedStage;

    fn open_redacted_non_generic(tx: &mut Tx, url: &str) -> Result<(), OpenUrlError> {
        tx.open_url_redacted_then_erased(url, |mut s: crate::StateAccess<'_>, result, _| {
            assert!(s.reborrow().cast::<DroppedStage>().is_none());
            if let Some(seen) = s.cast::<Seen>() {
                seen.push(("redacted", result));
            }
        })
    }

    let mut rt = Runtime::new(Seen::new(), |_, _| el().size(10.0, 10.0), (50.0, 50.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let mut refused = Vec::new();
    rt.update(|_, tx| {
        tx.open_url_then_erased("https://example.com/plain", |s, res, _| {
            s.downcast::<Seen>().push(("plain", res));
        })
        .unwrap();
        open_redacted_non_generic(tx, "https://auth.example.com/magic?token=secret").unwrap();
        tx.open_url_same_tab_then_erased("https://example.com/same", |s, res, _| {
            s.downcast::<Seen>().push(("same", res));
        })
        .unwrap();
        tx.open_url_same_tab_redacted_then_erased(
            "https://auth.example.com/same?token=secret",
            |s, res, _| {
                s.downcast::<Seen>().push(("same_redacted", res));
            },
        )
        .unwrap();
        refused.push(tx.open_url_then_erased("file:///etc/hosts", |s, res, _| {
            s.downcast::<Seen>().push(("bad_plain", res));
        }));
        refused.push(open_redacted_non_generic(tx, "javascript:alert(1)"));
        refused.push(tx.open_url_same_tab_then_erased("", |s, res, _| {
            s.downcast::<Seen>().push(("bad_same", res));
        }));
        refused.push(tx.open_url_same_tab_redacted_then_erased("file:///etc/passwd", |s, res, _| {
            s.downcast::<Seen>().push(("bad_same_redacted", res));
        }));
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(
        refused,
        [
            Err(OpenUrlError::UnsupportedScheme("file".into())),
            Err(OpenUrlError::UnsupportedScheme("javascript".into())),
            Err(OpenUrlError::Empty),
            Err(OpenUrlError::UnsupportedScheme("file".into())),
        ]
    );
    assert_eq!(
        rt.state,
        [
            ("plain", Ok(())),
            ("redacted", Ok(())),
            ("same", Ok(())),
            ("same_redacted", Ok(())),
        ]
    );
    assert_eq!(
        rt.take_url_requests(),
        [
            "https://example.com/plain",
            "https://auth.example.com/magic?token=secret",
            "https://example.com/same",
            "https://auth.example.com/same?token=secret",
        ]
    );

    let mut tx = Tx::at(0.0);
    tx.open_url_then_erased("https://example.com/a", |s, res, _| {
        s.downcast::<Seen>().push(("a", res));
    })
    .unwrap();
    tx.open_url_redacted_then_erased("https://auth.example.com/b?t=1", |s, res, _| {
        s.downcast::<Seen>().push(("b", res));
    })
    .unwrap();
    tx.open_url_same_tab_then_erased("https://example.com/c", |_, _, _| {}).unwrap();
    tx.open_url_same_tab_redacted_then_erased("https://auth.example.com/d?t=2", |_, _, _| {})
        .unwrap();

    let queued = tx.take_cold(|cold| &mut cold.open_urls);
    let summary: Vec<(&str, bool, bool, bool)> = queued
        .iter()
        .map(|l| (l.url.as_str(), l.same_tab, l.redact_logs, l.opened.is_some()))
        .collect();
    assert_eq!(
        summary,
        [
            ("https://example.com/a", false, false, true),
            ("https://auth.example.com/b?t=1", false, true, true),
            ("https://example.com/c", true, false, true),
            ("https://auth.example.com/d?t=2", true, true, true),
        ]
    );

    rt.state.clear();
    rt.core_mut().open_urls_with(queued, |_, link| {
        if link.url.ends_with("/a") {
            Ok(())
        } else {
            Err(OpenUrlError::Failed("blocked".into()))
        }
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state,
        [("a", Ok(())), ("b", Err(OpenUrlError::Failed("blocked".into())))]
    );
}

#[test]
fn macos_url_prep_preserves_host_and_encodes_rest() {
    assert_eq!(encode_outside_host("https://münchen.de"), "https://münchen.de");
    assert_eq!(
        encode_outside_host("https://münchen.de/a%20b/straße?q=café%20latte#ü%20x"),
        "https://münchen.de/a%20b/stra%C3%9Fe?q=caf%C3%A9%20latte#%C3%BC%20x",
    );
    assert_eq!(
        encode_outside_host("https://üser%201:päss@münchen.de:8443/straße"),
        "https://%C3%BCser%201:p%C3%A4ss@münchen.de:8443/stra%C3%9Fe",
    );
    assert_eq!(
        encode_outside_host("https://[::1]:8080/straße"),
        "https://[::1]:8080/stra%C3%9Fe",
    );
    assert_eq!(
        encode_outside_host("mailto:user@münchen.de?subject=Grüß%20Gott"),
        "mailto:user@m%C3%BCnchen.de?subject=Gr%C3%BC%C3%9F%20Gott",
    );
    assert_eq!(
        encode_outside_host("https://example.com/a%20b?c=%2F"),
        "https://example.com/a%20b?c=%2F",
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_build_url_idna_encodes_host_without_double_encoding() {
    use rune_objc::foundation::NSURLComponents;
    use rune_objc::{NSString, autoreleasepool};
    autoreleasepool(|| {
        for (input, want) in [
            ("https://münchen.de", "https://xn--mnchen-3ya.de"),
            ("https://MÜNCHEN.DE/Path", "https://xn--mnchen-3ya.de/Path"),
            ("https://faß.de/", "https://xn--fa-hia.de/"),
            ("https://日本語.jp/パス", "https://xn--wgv71a119e.jp/%E3%83%91%E3%82%B9"),
            ("https://a\u{3002}b.example/", "https://a.b.example/"),
            ("https://e\u{0301}.example/", "https://xn--9ca.example/"),
            (
                "https://münchen.de/a%20b/straße?q=café%20latte#ü%20x",
                "https://xn--mnchen-3ya.de/a%20b/stra%C3%9Fe?q=caf%C3%A9%20latte#%C3%BC%20x",
            ),
            (
                "https://üser%201:päss@münchen.de:8443/a%20b/ü",
                "https://%C3%BCser%201:p%C3%A4ss@xn--mnchen-3ya.de:8443/a%20b/%C3%BC",
            ),
            ("https://example.com/café%20latte", "https://example.com/caf%C3%A9%20latte"),
            (
                "mailto:user@münchen.de?subject=Grüß%20Gott",
                "mailto:user@m%C3%BCnchen.de?subject=Gr%C3%BC%C3%9F%20Gott",
            ),
        ] {
            let built = build_macos_url(input).unwrap_or_else(|| panic!("expected NSURL for {input:?}"));
            let got = built.absolute_string().expect("absoluteString").to_string_utf8();
            assert_eq!(got, want, "{input:?}");
        }
        assert!(build_macos_url("https://-münchen.de/").is_none(), "invalid IDNA host must be rejected");
        // The macOS 13 fallback path (NSURLComponents) must also IDNA-encode the host without
        // double-encoding existing %XX escapes in the path, query, or fragment.
        let prepared = encode_outside_host("https://münchen.de/a%20b/straße?q=café%20latte#ü%20x");
        let fallback = NSURLComponents::with_string(&NSString::from_str(&prepared))
            .and_then(|c| c.url())
            .expect("NSURLComponents fallback");
        assert_eq!(
            fallback.absolute_string().expect("absoluteString").to_string_utf8(),
            "https://xn--mnchen-3ya.de/a%20b/stra%C3%9Fe?q=caf%C3%A9%20latte#%C3%BC%20x",
        );
    });
}
