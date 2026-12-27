//! Integration tests for internationalized domain names (IDNA / UTS #46) in `rune-url`.

use core::net::{Ipv4Addr, Ipv6Addr};
use core::str::FromStr;

use rune_url::{Host, ParseError, Url};

#[cfg(feature = "idna")]
#[test]
fn issue_9774_urls_match_ascii_host_and_origin() {
    let cases = [
        ("https://bücher.example/x", "https://xn--bcher-kva.example/x", "xn--bcher-kva.example"),
        ("https://%C3%A9.example/a", "https://xn--9ca.example/a", "xn--9ca.example"),
        ("https://ｘ.com/a/status/1", "https://x.com/a/status/1", "x.com"),
        ("http://faß.de/", "http://xn--fa-hia.de/", "xn--fa-hia.de"),
        ("https://FAẞ.DE/", "https://xn--fa-hia.de/", "xn--fa-hia.de"),
        ("https://βόλος.com/", "https://xn--nxasmm1c.com/", "xn--nxasmm1c.com"),
        ("https://example。com/", "https://example.com/", "example.com"),
        ("https://example．com/", "https://example.com/", "example.com"),
        ("https://example｡com/", "https://example.com/", "example.com"),
        ("https://a\u{00AD}b.example/", "https://ab.example/", "ab.example"),
        ("https://XN--BCHER-KVA.example/", "https://xn--bcher-kva.example/", "xn--bcher-kva.example"),
        ("https://%78n--bcher-kva.example/", "https://xn--bcher-kva.example/", "xn--bcher-kva.example"),
        ("https://مثال.إختبار/", "https://xn--mgbh0fb.xn--kgbechtv/", "xn--mgbh0fb.xn--kgbechtv"),
        ("https://пример.рф/", "https://xn--e1afmkfd.xn--p1ai/", "xn--e1afmkfd.xn--p1ai"),
        // NFC composition turns `<` + U+0338 into `≮` (U+226E) before forbidden-byte filtering.
        ("https://a<\u{0338}b.com/", "https://xn--ab-tjv.com/", "xn--ab-tjv.com"),
        ("https://a=\u{0338}b.com/", "https://xn--ab-miv.com/", "xn--ab-miv.com"),
        ("https://a>\u{0338}b.com/", "https://xn--ab-wjv.com/", "xn--ab-wjv.com"),
    ];
    for (unicode_url, ascii_url, expected_host) in cases {
        let u = Url::parse(unicode_url).unwrap_or_else(|e| panic!("{unicode_url}: {e}"));
        let a = Url::parse(ascii_url).unwrap_or_else(|e| panic!("{ascii_url}: {e}"));
        let f = Url::from_str(unicode_url).unwrap();
        assert_eq!(u.host_str(), Some(expected_host), "{unicode_url}");
        assert_eq!(u.as_str(), a.as_str(), "{unicode_url}");
        assert_eq!(u.origin(), a.origin(), "{unicode_url}");
        assert_eq!(u, f);
    }
}

#[cfg(feature = "idna")]
#[test]
fn join_set_host_and_credentials_keep_idna_confined_to_host() {
    let base = Url::parse("https://example.com/root?k=1").unwrap();
    let joined = base.join("//bücher.example/bücher?q=ｘ#é").unwrap();
    assert_eq!(joined.host_str(), Some("xn--bcher-kva.example"));
    assert_eq!(joined.path(), "/b%C3%BCcher");
    assert_eq!(joined.query(), Some("q=%EF%BD%98"));
    assert_eq!(joined.fragment(), Some("%C3%A9"));

    let mut mutated = Url::parse("https://example.com/bücher?q=ｘ").unwrap();
    mutated.set_host(Some("bücher.example")).unwrap();
    assert_eq!(mutated.host_str(), Some("xn--bcher-kva.example"));
    assert_eq!(mutated.path(), "/b%C3%BCcher");
    assert_eq!(mutated.query(), Some("q=%EF%BD%98"));

    mutated.set_host(Some("%C3%A9.example")).unwrap();
    assert_eq!(mutated.host_str(), Some("xn--9ca.example"));
    mutated.set_host(Some("ｘ.com")).unwrap();
    assert_eq!(mutated.host_str(), Some("x.com"));

    // Credentials + non-ASCII host + explicit port exercise the non-fast-forward authority path.
    let cred = Url::parse("https://user:pass@bücher.example:8443/x").unwrap();
    assert_eq!(cred.username(), "user");
    assert_eq!(cred.password(), Some("pass"));
    assert_eq!(cred.host_str(), Some("xn--bcher-kva.example"));
    assert_eq!(cred.port(), Some(8443));

    assert_eq!(Host::parse("bücher.example"), Ok(Host::Domain("xn--bcher-kva.example".into())));
    assert_eq!(Host::parse("%C3%A9.example"), Ok(Host::Domain("xn--9ca.example".into())));
    assert_eq!(Host::parse("ｘ.com"), Ok(Host::Domain("x.com".into())));
}

#[cfg(feature = "idna")]
#[test]
fn invalid_idna_hosts_fail_consistently_across_entry_points() {
    let cases = [
        // Invalid A-labels and Punycode errors.
        ("xn--", ParseError::IdnaError),
        ("xn---", ParseError::IdnaError),
        ("xn--abc-", ParseError::IdnaError),
        ("xn---9ca.com", ParseError::IdnaError),
        ("xn--a", ParseError::IdnaError),
        ("xn--bücher.example", ParseError::IdnaError),
        ("xn--e-efa.com", ParseError::IdnaError), // NFD `e\u{0301}`
        ("xn--xn---1", ParseError::IdnaError),
        ("xn--xn---epa", ParseError::IdnaError), // decodes to "xn--é" (nested ACE prefix)
        ("xn--ib9b", ParseError::IdnaError),     // surrogate U+D800
        ("xn--en32g", ParseError::IdnaError),    // U+110000 (> char::MAX)
        ("xn--99999999999999999999.com", ParseError::IdnaError),
        ("xn--ab-j1t.com", ParseError::IdnaError), // invalid ZWNJ
        ("xn--1-0mc.1a", ParseError::IdnaError),   // Bidi violation on sibling label
        // Disallowed scalars and leading combining mark.
        ("\u{0080}.example", ParseError::IdnaError),
        ("\u{FFFD}.example", ParseError::IdnaError),
        ("\u{0301}a.example", ParseError::IdnaError),
        ("a\u{2024}b.example", ParseError::IdnaError),
        // Ignored-only host becomes empty.
        ("\u{00AD}", ParseError::EmptyHost),
        ("\u{FEFF}", ParseError::EmptyHost),
        // Invalid percent-encoded UTF-8.
        ("%FF.example", ParseError::InvalidDomainCharacter),
        ("%C3%28.example", ParseError::InvalidDomainCharacter),
        // Forbidden domain code points produced by percent-decoding or UTS #46 mapping.
        ("a%2Fb.com", ParseError::InvalidDomainCharacter),
        ("a%00b.com", ParseError::InvalidDomainCharacter),
        ("a\u{FF0F}b.com", ParseError::InvalidDomainCharacter), // ／ -> /
        ("a\u{FF1A}b.com", ParseError::InvalidDomainCharacter), // ： -> :
        ("a\u{FF20}b.com", ParseError::InvalidDomainCharacter), // ＠ -> @
        ("a\u{FF3C}b.com", ParseError::InvalidDomainCharacter), // ＼ -> \
        ("a\u{FF03}b.com", ParseError::InvalidDomainCharacter), // ＃ -> #
        ("a\u{FF05}b.com", ParseError::InvalidDomainCharacter), // ％ -> %
        ("a\u{FF1F}b.com", ParseError::InvalidDomainCharacter), // ？ -> ?
        ("a\u{FF1C}b.com", ParseError::InvalidDomainCharacter), // ＜ -> <
        ("a\u{FF1E}b.com", ParseError::InvalidDomainCharacter), // ＞ -> >
        ("a\u{FF3B}b.com", ParseError::InvalidDomainCharacter), // ［ -> [
        ("a\u{FF3D}b.com", ParseError::InvalidDomainCharacter), // ］ -> ]
        ("a\u{FF3E}b.com", ParseError::InvalidDomainCharacter), // ＾ -> ^
        ("a\u{FF5C}b.com", ParseError::InvalidDomainCharacter), // ｜ -> |
        ("a\u{00A0}b.com", ParseError::InvalidDomainCharacter), // NBSP -> ' '
        ("a\u{3000}b.com", ParseError::InvalidDomainCharacter), // ideographic space -> ' '
        ("xn-- -", ParseError::InvalidDomainCharacter),
    ];
    let base = Url::parse("https://example.com/").unwrap();
    for (host, expected) in cases {
        let full = format!("https://{host}/");
        assert_eq!(Url::parse(&full), Err(expected), "Url::parse({full:?})");
        assert_eq!(Url::from_str(&full), Err(expected), "FromStr({full:?})");
        assert_eq!(base.join(&format!("//{host}/")), Err(expected), "join({host:?})");
        assert_eq!(Host::parse(host), Err(expected), "Host::parse({host:?})");
        let mut u = base.clone();
        assert_eq!(u.set_host(Some(host)), Err(expected), "set_host({host:?})");
        assert_eq!(u.host_str(), Some("example.com"), "set_host must leave URL intact on error");
    }
}

#[cfg(feature = "idna")]
#[test]
fn ipv4_ipv6_opaque_and_file_hosts_keep_expected_paths() {
    // Fullwidth IPv4 maps to ASCII digits and parses as IPv4.
    let v4 = Url::parse("https://１２７.０.０.１/").unwrap();
    assert_eq!(v4.host(), Some(Host::Ipv4(Ipv4Addr::new(127, 0, 0, 1))));
    assert_eq!(v4.host_str(), Some("127.0.0.1"));

    // Bracketed IPv6 stays on the IPv6 path.
    let v6 = Url::parse("https://[2001:DB8::1]/").unwrap();
    assert_eq!(v6.host(), Some(Host::Ipv6(Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 1))));
    assert_eq!(Url::parse("https://[bücher]/"), Err(ParseError::InvalidIpv6Address));

    // Non-special schemes use opaque host parsing (percent-encoded, no IDNA / Punycode).
    let opaque = Url::parse("custom://bücher.example/x").unwrap();
    assert_eq!(opaque.host_str(), Some("b%C3%BCcher.example"));
    let opaque_ace = Url::parse("custom://xn--/x").unwrap();
    assert_eq!(opaque_ace.host_str(), Some("xn--"));
    assert_eq!(Host::parse_opaque("ｘ.com"), Ok(Host::Domain("%EF%BD%98.com".into())));

    // `file://` is a special scheme: IDNA applies and mapped `localhost` normalizes to empty host.
    let file_idna = Url::parse("file://bücher.example/share/a").unwrap();
    assert_eq!(file_idna.host_str(), Some("xn--bcher-kva.example"));
    let file_local = Url::parse("file://ｌｏｃａｌｈｏｓｔ/a").unwrap();
    assert_eq!(file_local.as_str(), "file:///a");
    assert_eq!(file_local.host_str(), None);
    assert_eq!(Url::parse("file://xn--/a"), Err(ParseError::IdnaError));

    #[cfg(feature = "std")]
    {
        // Mapped dot-only UNC host (e.g. U+3002 -> `.`) is still rejected.
        assert!(Url::from_windows_file_path(r"\\。\share\a").is_err());
        assert!(Url::from_windows_file_path(r"\\ｌｏｃａｌｈｏｓｔ\share\a").is_err());
    }
}

#[cfg(not(feature = "idna"))]
#[test]
fn ascii_only_build_rejects_non_ascii_hosts() {
    assert_eq!(Url::parse("https://bücher.example/x"), Err(ParseError::IdnaError));
    assert_eq!(Url::parse("https://%C3%A9.example/a"), Err(ParseError::IdnaError));
    assert_eq!(Url::parse("https://ｘ.com/a/status/1"), Err(ParseError::IdnaError));
    assert_eq!(
        Url::parse("https://127.0.0.1/").unwrap().host(),
        Some(Host::Ipv4(Ipv4Addr::new(127, 0, 0, 1)))
    );
    assert_eq!(
        Url::from_str("https://[::1]/").unwrap().host(),
        Some(Host::Ipv6(Ipv6Addr::LOCALHOST))
    );
}
