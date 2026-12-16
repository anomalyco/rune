//! Unit tests for `ProxyConfig::FromEnv` precedence and `http://` / `https://` proxy parsing.

use std::collections::HashMap;

use crate::error::Error;
use crate::proxy::{ProxyConfig, parse_proxy_url, resolve_proxy_with};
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
