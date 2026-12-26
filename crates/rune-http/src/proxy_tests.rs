//! Unit tests for `ProxyConfig::FromEnv` precedence and `http://` / `https://` proxy parsing.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::time::Duration;

use crate::error::Error;
use crate::proxy::{
    ProxyConfig, establish_connect_tunnel, matches_no_proxy, parse_proxy_url, resolve_proxy_with,
};
use crate::stream::IoStream;
use crate::url::{Scheme, Url};

fn lookup_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    move |key: &str| map.get(key).cloned()
}

#[test]
fn env_precedence_matches_ureq_3_6_for_https() {
    let target = Url::parse("https://updates.example/manifest.json").expect("url");

    // ALL_PROXY > all_proxy > HTTPS_PROXY > https_proxy > HTTP_PROXY > http_proxy.
    let ep = resolve_proxy_with(
        &ProxyConfig::FromEnv,
        &target,
        lookup_from(&[
            ("ALL_PROXY", "http://all-upper.example:1080"),
            ("all_proxy", "http://all-lower.example:1080"),
            ("HTTPS_PROXY", "http://https-upper.example:8443"),
            ("https_proxy", "http://https-lower.example:8443"),
            ("HTTP_PROXY", "http://http-upper.example:8080"),
            ("http_proxy", "http://http-lower.example:8080"),
        ]),
    )
    .expect("resolve")
    .expect("endpoint");
    assert_eq!(ep.host, "all-upper.example");
    assert_eq!(ep.port, 1080);

    let ep = resolve_proxy_with(
        &ProxyConfig::FromEnv,
        &target,
        lookup_from(&[
            ("ALL_PROXY", "   "),
            ("all_proxy", "https://all-lower.example"),
            ("HTTPS_PROXY", "http://https-upper.example:8443"),
        ]),
    )
    .expect("resolve")
    .expect("endpoint");
    assert_eq!(ep.scheme, Scheme::Https);
    assert_eq!(ep.host, "all-lower.example");
    assert_eq!(ep.port, 443);

    let ep = resolve_proxy_with(
        &ProxyConfig::FromEnv,
        &target,
        lookup_from(&[
            ("HTTPS_PROXY", "http://https-upper.example:8443"),
            ("https_proxy", "http://https-lower.example:8443"),
            ("HTTP_PROXY", "http://http-upper.example:8080"),
        ]),
    )
    .expect("resolve")
    .expect("endpoint");
    assert_eq!(ep.host, "https-upper.example");

    let ep = resolve_proxy_with(
        &ProxyConfig::FromEnv,
        &target,
        lookup_from(&[
            ("https_proxy", "http://https-lower.example:8443"),
            ("HTTP_PROXY", "http://http-upper.example:8080"),
        ]),
    )
    .expect("resolve")
    .expect("endpoint");
    assert_eq!(ep.host, "https-lower.example");

    // HTTPS falls back to HTTP_PROXY / http_proxy when ALL_PROXY and HTTPS_PROXY are absent.
    let ep = resolve_proxy_with(
        &ProxyConfig::FromEnv,
        &target,
        lookup_from(&[
            ("HTTPS_PROXY", ""),
            ("HTTP_PROXY", "http://http-upper.example:8080"),
            ("http_proxy", "http://http-lower.example:8080"),
        ]),
    )
    .expect("resolve")
    .expect("endpoint");
    assert_eq!(ep.host, "http-upper.example");

    let ep = resolve_proxy_with(
        &ProxyConfig::FromEnv,
        &target,
        lookup_from(&[("http_proxy", "http://http-lower.example:8080")]),
    )
    .expect("resolve")
    .expect("endpoint");
    assert_eq!(ep.host, "http-lower.example");
}

#[test]
fn env_precedence_for_http_and_no_proxy_bypass() {
    let target = Url::parse("http://updates.example/file").expect("url");

    // Plain HTTP ignores HTTPS_PROXY and checks ALL_PROXY / all_proxy / HTTP_PROXY / http_proxy.
    let ep = resolve_proxy_with(
        &ProxyConfig::FromEnv,
        &target,
        lookup_from(&[
            ("HTTPS_PROXY", "https://https-only.example:8443"),
            ("HTTP_PROXY", "http://http-upper.example:8080"),
        ]),
    )
    .expect("resolve")
    .expect("endpoint");
    assert_eq!(ep.host, "http-upper.example");

    let ep = resolve_proxy_with(
        &ProxyConfig::FromEnv,
        &target,
        lookup_from(&[
            ("ALL_PROXY", "http://all.example:3128"),
            ("HTTP_PROXY", "http://http-upper.example:8080"),
        ]),
    )
    .expect("resolve")
    .expect("endpoint");
    assert_eq!(ep.host, "all.example");

    let none = resolve_proxy_with(
        &ProxyConfig::FromEnv,
        &target,
        lookup_from(&[("HTTPS_PROXY", "https://https-only.example:8443")]),
    )
    .expect("resolve");
    assert!(none.is_none());

    // NO_PROXY takes precedence over no_proxy and bypasses matched hosts.
    let bypassed = resolve_proxy_with(
        &ProxyConfig::FromEnv,
        &target,
        lookup_from(&[
            ("ALL_PROXY", "http://all.example:3128"),
            ("NO_PROXY", "updates.example"),
            ("no_proxy", "other.example"),
        ]),
    )
    .expect("resolve");
    assert!(bypassed.is_none());

    let not_bypassed = resolve_proxy_with(
        &ProxyConfig::FromEnv,
        &target,
        lookup_from(&[
            ("ALL_PROXY", "http://all.example:3128"),
            ("NO_PROXY", "other.example"),
            ("no_proxy", "updates.example"),
        ]),
    )
    .expect("resolve");
    assert!(not_bypassed.is_some());

    let lower_bypass = resolve_proxy_with(
        &ProxyConfig::FromEnv,
        &target,
        lookup_from(&[
            ("ALL_PROXY", "http://all.example:3128"),
            ("NO_PROXY", "  "),
            ("no_proxy", ".example"),
        ]),
    )
    .expect("resolve");
    assert!(lower_bypass.is_none());
}

#[test]
fn parse_http_and_https_proxy_urls() {
    let https_default = parse_proxy_url("HTTPS://proxy.example/").expect("https default");
    assert_eq!(https_default.scheme, Scheme::Https);
    assert_eq!(https_default.host, "proxy.example");
    assert_eq!(https_default.port, 443);
    assert_eq!(https_default.auth_header, None);

    let https_auth = parse_proxy_url("https://user:pass@[::1]:8443").expect("https v6 auth");
    assert_eq!(https_auth.scheme, Scheme::Https);
    assert_eq!(https_auth.host, "::1");
    assert_eq!(https_auth.port, 8443);
    assert_eq!(
        https_auth.auth_header.as_deref(),
        Some("Basic dXNlcjpwYXNz")
    );

    let http_default = parse_proxy_url("http://proxy.example").expect("http default");
    assert_eq!(http_default.scheme, Scheme::Http);
    assert_eq!(http_default.port, 80);

    for bad in [
        "",
        "   ",
        "proxy.example:8080",
        "socks5://127.0.0.1:1080",
        "ftp://proxy.example:21",
        "https://@proxy.example:443",
        "https://proxy.example:443/path",
        "https://proxy.example:0",
    ] {
        let err = parse_proxy_url(bad).expect_err(bad);
        assert!(matches!(err, Error::ProxyFailed(_)), "{bad}: {err:?}");
    }
}

#[test]
fn proxy_auth_percent_decoding_and_no_proxy_edge_cases() {
    // Split on the first raw ':' before decoding and encode as RFC 7617 `user-id ":" password`.
    let encoded = parse_proxy_url("http://corp%5Calice:p%40ss%3A1%232%20!@proxy.example:8080")
        .expect("percent-encoded credentials");
    assert_eq!(
        encoded.auth_header.as_deref(),
        Some("Basic Y29ycFxhbGljZTpwQHNzOjEjMiAh")
    );

    let raw_pass_colon = parse_proxy_url("http://corp%5calice:p%40ss:1%232%20!@proxy.example:8080")
        .expect("raw colon in password");
    assert_eq!(
        raw_pass_colon.auth_header.as_deref(),
        Some("Basic Y29ycFxhbGljZTpwQHNzOjEjMiAh")
    );

    let simple_encoded = parse_proxy_url("http://corp%5Calice:p%40ss@proxy.example:8080")
        .expect("encoded backslash and at-sign");
    assert_eq!(
        simple_encoded.auth_header.as_deref(),
        Some("Basic Y29ycFxhbGljZTpwQHNz")
    );

    // Username without ':' still emits the RFC 7617 trailing ':'.
    let user_only = parse_proxy_url("http://tok_123@proxy.example:8080").expect("user only");
    assert_eq!(
        user_only.auth_header.as_deref(),
        Some("Basic dG9rXzEyMzo=")
    );

    // Empty username with password preserves the leading ':'.
    let pass_only = parse_proxy_url("http://:s3cr3t@proxy.example:8080").expect("pass only");
    assert_eq!(
        pass_only.auth_header.as_deref(),
        Some("Basic OnMzY3IzdA==")
    );

    // Reject percent-encoded ':' in username, malformed '%' escapes, and control bytes.
    for bad in [
        "http://a%3Ab:pass@proxy.example:8080",
        "http://a%3ab:pass@proxy.example:8080",
        "http://a%3Ab@proxy.example:8080",
        "http://user%:pass@proxy.example:8080",
        "http://user%2:pass@proxy.example:8080",
        "http://user%ZZ:pass@proxy.example:8080",
        "http://user:pass%@proxy.example:8080",
        "http://user:pass%2@proxy.example:8080",
        "http://user:pass%2G@proxy.example:8080",
        "http://user%00:pass@proxy.example:8080",
        "http://user%0A:pass@proxy.example:8080",
        "http://user:pass%0D@proxy.example:8080",
        "http://user:pass%09@proxy.example:8080",
        "http://user:pass%1F@proxy.example:8080",
        "http://user:pass%7F@proxy.example:8080",
    ] {
        let err = parse_proxy_url(bad).expect_err(bad);
        assert!(matches!(err, Error::ProxyFailed(_)), "{bad}: {err:?}");
    }

    // Trailing FQDN dots match; empty and dot-only rules or hosts never match.
    assert!(matches_no_proxy("example.com.", "example.com", 443));
    assert!(matches_no_proxy("example.com", "example.com.", 443));
    assert!(matches_no_proxy(".example.com.", "SUB.EXAMPLE.COM.", 443));
    assert!(matches_no_proxy("example.com.:8080", "sub.example.com.", 8080));
    assert!(!matches_no_proxy("example.com.:8080", "sub.example.com.", 443));
    assert!(!matches_no_proxy(".", "example.com", 443));
    assert!(!matches_no_proxy("..", "example.com", 443));
    assert!(!matches_no_proxy("..", ".", 443));
    assert!(!matches_no_proxy("example.com", ".", 443));
    assert!(!matches_no_proxy("example.com", "", 443));

    // Leading-dot rules must not match IP literals.
    assert!(!matches_no_proxy(".127.0.0.1", "127.0.0.1", 80));
    assert!(!matches_no_proxy(".::1", "::1", 443));
    assert!(matches_no_proxy("127.0.0.1", "127.0.0.1", 80));

    // Bracketed IPv6 CIDRs.
    assert!(matches_no_proxy("[fc00::]/7", "fd12:3456::1", 443));
    assert!(matches_no_proxy("[fc00::]/7", "[fd12:3456::1]", 443));
    assert!(!matches_no_proxy("[fc00::]/7", "fe00::1", 443));
    assert!(!matches_no_proxy("[fc00::]/129", "fd12::1", 443));
    assert!(!matches_no_proxy("[10.0.0.0]/8", "10.0.0.1", 80));
    assert!(!matches_no_proxy("[fc00::]/7", "example.com", 443));
}

struct RecordingStream {
    written: Vec<u8>,
}

impl Read for RecordingStream {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
}

impl Write for RecordingStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl IoStream for RecordingStream {
    fn set_read_timeout(&mut self, _timeout: Option<Duration>) -> io::Result<()> {
        Ok(())
    }

    fn set_write_timeout(&mut self, _timeout: Option<Duration>) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn empty_port_normalizes_to_scheme_default() {
    let http = Url::parse("http://example.com:/path?q=1").expect("http empty port");
    assert_eq!(http.host(), "example.com");
    assert_eq!(http.port(), 80);
    assert_eq!(http.host_header(), "example.com");
    assert_eq!(http.absolute_form(), "http://example.com/path?q=1");

    let http_bare = Url::parse("http://example.com:").expect("http bare empty port");
    assert_eq!(http_bare.port(), 80);
    assert_eq!(http_bare.path_and_query(), "/");

    let https = Url::parse("https://example.com:/").expect("https empty port");
    assert_eq!(https.port(), 443);
    assert_eq!(https.host_header(), "example.com");

    let v6_http = Url::parse("http://[::1]:/v6").expect("ipv6 http empty port");
    assert_eq!(v6_http.host(), "::1");
    assert_eq!(v6_http.port(), 80);
    assert!(v6_http.is_ipv6());
    assert_eq!(v6_http.host_header(), "[::1]");

    let v6_https = Url::parse("https://[::1]:").expect("ipv6 https empty port");
    assert_eq!(v6_https.port(), 443);

    assert_eq!(parse_proxy_url("http://proxy.example:").expect("proxy http").port, 80);
    assert_eq!(parse_proxy_url("https://proxy.example:").expect("proxy https").port, 443);
    assert_eq!(parse_proxy_url("http://[::1]:").expect("proxy v6").port, 80);

    for bad in [
        "http://:/",
        "https://:/",
        "http://::/",
        "http://example.com::/",
        "http://[::1]::/",
        "http://[]:/",
        "http://example.com:0/",
        "http://example.com:+80/",
    ] {
        let err = Url::parse(bad).expect_err(bad);
        assert!(matches!(err, Error::InvalidUrl(_)), "{bad}: {err:?}");
    }
    for bad in ["http://:", "http://::"] {
        let err = parse_proxy_url(bad).expect_err(bad);
        assert!(matches!(err, Error::ProxyFailed(_)), "{bad}: {err:?}");
    }
}

#[test]
fn no_proxy_rejects_malformed_and_non_ipv6_brackets() {
    for (rule, host, port) in [
        ("example.com", "[example.com]", 443),
        ("*", "[example.com]", 443),
        ("127.0.0.1", "[127.0.0.1]", 80),
        ("*", "[127.0.0.1]", 80),
        ("::1", "[::1", 443),
        ("::1", "::1]", 443),
        ("*", "[[::1]]", 443),
        ("*", "example].com", 443),
        ("*", "example[.com", 443),
        ("*", "[]", 443),
        ("[example.com]", "example.com", 443),
        ("[example.com]:8080", "example.com", 8080),
        ("[127.0.0.1]", "127.0.0.1", 80),
        ("[127.0.0.1]:8080", "127.0.0.1", 8080),
        ("[not-an-ip]", "not-an-ip", 443),
        ("[::1", "::1", 443),
        ("[[::1]]", "::1", 443),
        ("[]", "", 443),
    ] {
        assert!(
            !matches_no_proxy(rule, host, port),
            "expected no match for rule={rule:?} host={host:?} port={port}"
        );
    }

    assert!(matches_no_proxy("[::1]", "[::1]", 443));
    assert!(matches_no_proxy("[::1]", "::1", 443));
    assert!(matches_no_proxy("[::1]:8443", "[::1]", 8443));
    assert!(matches_no_proxy("::1", "[0:0:0:0:0:0:0:1]", 443));
    assert!(matches_no_proxy("*", "[::1]", 443));
    assert!(matches_no_proxy("[bad.example], example.com", "example.com", 443));
}

#[test]
fn no_proxy_canonicalizes_ipv4_mapped_ipv6_exact_and_cidr_rules() {
    // Exact IPv4 rules match IPv4-mapped IPv6 hosts in dotted, hex, expanded, and bracketed forms.
    assert!(matches_no_proxy("127.0.0.1", "::ffff:127.0.0.1", 80));
    assert!(matches_no_proxy("127.0.0.1", "[::ffff:127.0.0.1]", 80));
    assert!(matches_no_proxy("127.0.0.1", "::FFFF:7f00:1", 80));
    assert!(matches_no_proxy("127.0.0.1", "0:0:0:0:0:ffff:127.0.0.1", 80));
    assert!(matches_no_proxy("127.0.0.1:8080", "::ffff:127.0.0.1", 8080));
    assert!(!matches_no_proxy("127.0.0.1:8080", "::ffff:127.0.0.1", 80));
    assert!(!matches_no_proxy("127.0.0.1", "::ffff:127.0.0.2", 80));

    // Exact IPv4-mapped IPv6 rules match IPv4 and IPv4-mapped IPv6 hosts.
    assert!(matches_no_proxy("::ffff:127.0.0.1", "127.0.0.1", 80));
    assert!(matches_no_proxy("[::ffff:127.0.0.1]", "127.0.0.1", 80));
    assert!(matches_no_proxy("[::ffff:127.0.0.1]:8080", "127.0.0.1", 8080));
    assert!(!matches_no_proxy("[::ffff:127.0.0.1]:8080", "127.0.0.1", 80));
    assert!(matches_no_proxy("::ffff:7f00:1", "127.0.0.1", 80));
    assert!(matches_no_proxy("::ffff:127.0.0.1", "::ffff:7f00:1", 80));

    // IPv4 CIDR rules match IPv4-mapped IPv6 hosts.
    assert!(matches_no_proxy("10.0.0.0/8", "::ffff:10.0.0.1", 443));
    assert!(matches_no_proxy("10.0.0.0/8", "[::ffff:10.25.3.4]", 443));
    assert!(!matches_no_proxy("10.0.0.0/8", "::ffff:11.0.0.1", 443));
    assert!(matches_no_proxy("0.0.0.0/0", "::ffff:203.0.113.5", 443));
    assert!(!matches_no_proxy("10.0.0.0/33", "::ffff:10.0.0.1", 443));

    // IPv4-mapped IPv6 CIDR rules (`::ffff:0:0/96`+) match IPv4 and IPv4-mapped IPv6 hosts.
    assert!(matches_no_proxy("::ffff:10.0.0.0/104", "10.0.0.1", 443));
    assert!(matches_no_proxy("[::ffff:10.0.0.0]/104", "10.25.3.4", 443));
    assert!(!matches_no_proxy("::ffff:10.0.0.0/104", "11.0.0.1", 443));
    assert!(matches_no_proxy("::ffff:0:0/96", "203.0.113.5", 443));
    assert!(matches_no_proxy("::ffff:10.0.0.1/128", "10.0.0.1", 443));
    assert!(!matches_no_proxy("::ffff:10.0.0.1/128", "10.0.0.2", 443));
    assert!(!matches_no_proxy("::ffff:10.0.0.0/129", "10.0.0.1", 443));
    assert!(matches_no_proxy("::ffff:10.0.0.0/104", "::ffff:10.0.0.1", 443));
    assert!(!matches_no_proxy("::ffff:0:0/96", "::1", 443));

    // IPv6 CIDRs shorter than /96 covering `::ffff:0:0/96` keep matching IPv4-mapped hosts
    // (preserving existing `dev` behaviour) and match IPv4 hosts via IPv4-mapped IPv6 comparison
    // (matching Chromium's `net::IPAddressMatchesPrefix`).
    assert!(matches_no_proxy("::/0", "::ffff:10.0.0.1", 443));
    assert!(matches_no_proxy("::ffff:0:0/80", "::ffff:10.0.0.1", 443));
    assert!(matches_no_proxy("::/64", "::ffff:10.0.0.1", 443));
    assert!(matches_no_proxy("::ffff:10.0.0.0/95", "::ffff:10.0.0.1", 443));
    assert!(matches_no_proxy("::/0", "10.0.0.1", 443));
    assert!(matches_no_proxy("::ffff:0:0/80", "10.0.0.1", 443));
    assert!(matches_no_proxy("::ffff:10.0.0.0/95", "10.0.0.1", 443));

    // Non-mapped IPv6 addresses and non-covering IPv6 CIDRs remain distinct from IPv4.
    assert!(!matches_no_proxy("127.0.0.1", "::1", 80));
    assert!(!matches_no_proxy("127.0.0.1", "::127.0.0.1", 80));
    assert!(!matches_no_proxy("10.0.0.0/8", "::10.0.0.1", 443));
    assert!(!matches_no_proxy("0.0.0.0/0", "::1", 443));
    assert!(!matches_no_proxy("fc00::/7", "10.0.0.1", 443));
    assert!(!matches_no_proxy("fc00::/7", "::ffff:10.0.0.1", 443));
    assert!(!matches_no_proxy("::10.0.0.0/104", "10.0.0.1", 443));
    assert!(!matches_no_proxy(".::ffff:127.0.0.1", "127.0.0.1", 80));
    assert!(!matches_no_proxy("127.0.0.1", "[127.0.0.1]", 80));

    // `resolve_proxy_with` bypasses the proxy for URLs with IPv4-mapped IPv6 literals.
    let env = lookup_from(&[
        ("HTTP_PROXY", "http://proxy.example:8080"),
        ("HTTPS_PROXY", "http://proxy.example:8080"),
        ("NO_PROXY", "127.0.0.1,10.0.0.0/8"),
    ]);
    let loopback_mapped = Url::parse("http://[::ffff:127.0.0.1]/health").expect("url");
    assert!(resolve_proxy_with(&ProxyConfig::FromEnv, &loopback_mapped, &env).expect("resolve").is_none());
    let cidr_mapped = Url::parse("https://[::ffff:10.0.0.1]/api").expect("url");
    assert!(resolve_proxy_with(&ProxyConfig::FromEnv, &cidr_mapped, &env).expect("resolve").is_none());
    let outside_mapped = Url::parse("https://[::ffff:198.51.100.1]/api").expect("url");
    assert!(resolve_proxy_with(&ProxyConfig::FromEnv, &outside_mapped, &env).expect("resolve").is_some());

    let mapped_env = lookup_from(&[
        ("HTTPS_PROXY", "http://proxy.example:8080"),
        ("NO_PROXY", "::ffff:10.0.0.0/104"),
    ]);
    let ipv4_target = Url::parse("https://10.0.0.1/api").expect("url");
    assert!(resolve_proxy_with(&ProxyConfig::FromEnv, &ipv4_target, &mapped_env).expect("resolve").is_none());
}

#[test]
fn connect_tunnel_enforces_header_count_and_size_limits() {
    let target = Url::parse("https://target.example:443/").expect("url");

    let mut stream = RecordingStream { written: Vec::new() };
    let err = establish_connect_tunnel(&mut stream, &target, None, 1024, 0)
        .expect_err("Host header must exceed max_headers=0");
    assert!(
        matches!(err, Error::TooManyHeaders { count: 1, max: 0 }),
        "got: {err:?}"
    );
    assert!(stream.written.is_empty());

    let err = establish_connect_tunnel(&mut stream, &target, Some("Basic dXNlcjpwYXNz"), 1024, 1)
        .expect_err("Host + Proxy-Authorization must exceed max_headers=1");
    assert!(
        matches!(err, Error::TooManyHeaders { count: 2, max: 1 }),
        "got: {err:?}"
    );
    assert!(stream.written.is_empty());

    let err = establish_connect_tunnel(&mut stream, &target, Some("Basic dXNlcjpwYXNz"), 16, 8)
        .expect_err("oversized CONNECT head must fail");
    assert!(
        matches!(err, Error::HeaderTooLarge { size, max: 16 } if size > 16),
        "got: {err:?}"
    );
    assert!(stream.written.is_empty());
}
