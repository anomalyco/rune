use super::*;
use crate::{Cx, Env, Runtime, Tx, el::{El, el}};

#[test]
fn allows_web_and_mail_links_only() {
    assert_eq!(check("  https://example.com/a?b=1#c ").as_deref(), Ok("https://example.com/a?b=1#c"));
    assert_eq!(check("HTTP://example.com").as_deref(), Ok("http://example.com"));
    assert_eq!(check("https://[::1]:8080/path").as_deref(), Ok("https://[::1]:8080/path"));
    assert_eq!(check("mailto:someone@example.com?subject=Hi").as_deref(), Ok("mailto:someone@example.com?subject=Hi"));
    assert_eq!(check("file:///etc/passwd"), Err(OpenUrlError::UnsupportedScheme("file".into())));
    assert_eq!(check("JavaScript:alert(1)"), Err(OpenUrlError::UnsupportedScheme("javascript".into())));
    assert_eq!(check("myapp://do/thing"), Err(OpenUrlError::UnsupportedScheme("myapp".into())));
    assert_eq!(check(""), Err(OpenUrlError::Empty));
    assert_eq!(check("  "), Err(OpenUrlError::Empty));
    for bad in [
        "example.com", "https:", "https://", "https:///x", "https://a b", "https://a\n.com",
        "mailto:", "mailto://example.com", "1http://x", "://x",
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
    use objc2::rc::autoreleasepool;
    use objc2_foundation::{NSString, NSURLComponents};
    autoreleasepool(|_| {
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
            let got = built.absoluteString().expect("absoluteString").to_string();
            assert_eq!(got, want, "{input:?}");
        }
        assert!(build_macos_url("https://-münchen.de/").is_none(), "invalid IDNA host must be rejected");
        // The macOS 13 fallback path (NSURLComponents) must also IDNA-encode the host without
        // double-encoding existing %XX escapes in the path, query, or fragment.
        let prepared = encode_outside_host("https://münchen.de/a%20b/straße?q=café%20latte#ü%20x");
        let fallback = NSURLComponents::componentsWithString(&NSString::from_str(&prepared))
            .and_then(|c| c.URL())
            .expect("NSURLComponents fallback");
        assert_eq!(
            fallback.absoluteString().expect("absoluteString").to_string(),
            "https://xn--mnchen-3ya.de/a%20b/stra%C3%9Fe?q=caf%C3%A9%20latte#%C3%BC%20x",
        );
    });
}
