use super::fetch::{FetchMethod, FetchRequest};
use super::url::{
    MAX_REDIRECTS_CAP, RedirectGuard, UrlPolicy, UrlScheme, ValidatedUrl, validate_custom_header,
};
use super::RemoteError;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

#[test]
fn parses_valid_http_and_https_urls_and_strips_fragment() {
    let policy = UrlPolicy::strict();
    let https = ValidatedUrl::parse("HTTPS://Media.Example.COM:443/clips/a.mp4?tok=1#t=10", &policy)
        .unwrap();
    assert_eq!(https.scheme(), UrlScheme::Https);
    assert_eq!(https.host(), "media.example.com");
    assert_eq!(https.effective_port(), 443);
    assert_eq!(https.path(), "/clips/a.mp4");
    assert_eq!(https.path_and_query(), "/clips/a.mp4?tok=1");
    assert_eq!(https.as_str(), "https://media.example.com/clips/a.mp4?tok=1");

    let custom_port = ValidatedUrl::parse("http://93.184.216.34:8080/video.mp4", &policy).unwrap();
    assert_eq!(custom_port.scheme(), UrlScheme::Http);
    assert_eq!(custom_port.port(), Some(8080));
    assert_eq!(custom_port.as_str(), "http://93.184.216.34:8080/video.mp4");

    let public_v6 =
        ValidatedUrl::parse("https://[2606:2800:220:1:248:1893:25c8:1946]/clip.mp4", &policy)
            .unwrap();
    assert_eq!(public_v6.host(), "2606:2800:220:1:248:1893:25c8:1946");
}

#[test]
fn rejects_disallowed_schemes_and_malformed_urls() {
    let policy = UrlPolicy::strict();
    for bad in [
        "",
        "clip.mp4",
        "file:///etc/passwd",
        "ftp://example.com/clip.mp4",
        "javascript:alert(1)",
        "data:video/mp4;base64,AAAA",
        "gopher://example.com/1",
        "https://user:pass@example.com/clip.mp4",
        "https://example.com\\@169.254.169.254/clip.mp4",
        "https://example.com/clip.mp4\r\nX-Injected: 1",
        "https://example.com:0/clip.mp4",
        "https://example.com:99999/clip.mp4",
    ] {
        assert!(
            ValidatedUrl::parse(bad, &policy).is_err(),
            "expected URL '{bad}' to be rejected"
        );
    }

    let https_only = UrlPolicy::https_only();
    assert!(matches!(
        ValidatedUrl::parse("http://example.com/clip.mp4", &https_only),
        Err(RemoteError::InvalidUrl(_))
    ));
}

#[test]
fn blocks_ssrf_loopback_private_link_local_metadata_and_obfuscated_ips() {
    let policy = UrlPolicy::strict();
    let blocked = [
        "http://localhost/clip.mp4",
        "http://sub.localhost/clip.mp4",
        "http://localhost./clip.mp4",
        "http://printer.local/clip.mp4",
        "http://nas.home.arpa/clip.mp4",
        "http://metadata.google.internal/computeMetadata/v1/",
        "http://127.0.0.1/clip.mp4",
        "http://127.255.0.1/clip.mp4",
        "http://10.0.0.1/clip.mp4",
        "http://172.16.0.1/clip.mp4",
        "http://192.168.1.50/clip.mp4",
        "http://169.254.169.254/latest/meta-data/",
        "http://0.0.0.0/clip.mp4",
        "http://100.64.0.1/clip.mp4",
        "http://[::1]/clip.mp4",
        "http://[::]/clip.mp4",
        "http://[fe80::1]/clip.mp4",
        "http://[fc00::1]/clip.mp4",
        "http://[fd12:3456::1]/clip.mp4",
        "http://[::ffff:127.0.0.1]/clip.mp4",
        "http://[::ffff:169.254.169.254]/clip.mp4",
        "https://[::ffff:0:169.254.169.254]/clip.mp4",
        "https://[::ffff:0:127.0.0.1]/clip.mp4",
        "http://[64:ff9b::169.254.169.254]/clip.mp4",
        "https://[64:ff9b:1::127.0.0.1]/clip.mp4",
        "https://[100::1]/clip.mp4",
        "http://[2002:7f00:0001::1]/clip.mp4",
        "http://[2001::1]/clip.mp4",
        "http://[2001::4136:e378:8000:63bf:5601:5601]/clip.mp4",
        "http://[2001:0:4136:e378:8000:63bf:80ff:fffe]/clip.mp4",
        "https://[2001:2::1]/clip.mp4",
        "https://[2001:10::1]/clip.mp4",
        "https://[2001:20::1]/clip.mp4",
        "http://2130706433/clip.mp4",
        "http://0x7f000001/clip.mp4",
        "http://0177.0.0.1/clip.mp4",
    ];
    for url in blocked {
        assert!(
            matches!(ValidatedUrl::parse(url, &policy), Err(RemoteError::BlockedHost(_))),
            "expected SSRF target '{url}' to return BlockedHost"
        );
    }

    // Adjacent public IPv6 ranges outside the reserved blocks remain permitted.
    for allowed in [
        "https://[::ffff:0:93.184.216.34]/clip.mp4",
        "https://[100:0:0:1::1]/clip.mp4",
        "https://[2001:2:1::1]/clip.mp4",
        "https://[2001:30::1]/clip.mp4",
    ] {
        assert!(
            ValidatedUrl::parse(allowed, &policy).is_ok(),
            "expected public IPv6 target '{allowed}' to be allowed"
        );
    }

    assert!(policy.validate_ip(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))).is_ok());
    assert!(
        policy
            .validate_ip(IpAddr::V6(Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888)))
            .is_ok()
    );
    assert!(policy.validate_ip(IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254))).is_err());
    assert!(policy.validate_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)).is_err());
    assert!(
        policy
            .validate_ip(IpAddr::V6(Ipv6Addr::new(
                0x2001, 0x0000, 0x4136, 0xe378, 0x8000, 0x63bf, 0x5601, 0x5601,
            )))
            .is_err()
    );
    for ip in [
        Ipv6Addr::new(0, 0, 0, 0, 0xffff, 0, 0xa9fe, 0xa9fe),
        Ipv6Addr::new(0x0064, 0xff9b, 0x0001, 0, 0, 0, 0x7f00, 0x0001),
        Ipv6Addr::new(0x0100, 0, 0, 0, 0, 0, 0, 1),
        Ipv6Addr::new(0x2001, 0x0002, 0, 0, 0, 0, 0, 1),
        Ipv6Addr::new(0x2001, 0x0010, 0, 0, 0, 0, 0, 1),
        Ipv6Addr::new(0x2001, 0x0020, 0, 0, 0, 0, 0, 1),
    ] {
        assert!(
            matches!(policy.validate_ip(IpAddr::V6(ip)), Err(RemoteError::BlockedHost(_))),
            "expected IPv6 {ip} to be blocked"
        );
    }
}

#[test]
fn local_dev_policy_allows_localhost_but_still_blocks_non_http_and_userinfo() {
    let policy = UrlPolicy::allow_local_dev();
    assert!(ValidatedUrl::parse("http://127.0.0.1:3000/media/clip.mp4", &policy).is_ok());
    assert!(ValidatedUrl::parse("http://localhost:8080/media/clip.mp4", &policy).is_ok());
    assert!(ValidatedUrl::parse("file:///tmp/clip.mp4", &policy).is_err());
    assert!(ValidatedUrl::parse("http://user:pass@localhost/clip.mp4", &policy).is_err());
}

#[test]
fn host_allowlist_restricts_targets() {
    let policy = UrlPolicy::strict().with_allowed_hosts(["cdn.example.com"]);
    assert!(ValidatedUrl::parse("https://cdn.example.com/a.mp4", &policy).is_ok());
    assert!(matches!(
        ValidatedUrl::parse("https://other.example.com/a.mp4", &policy),
        Err(RemoteError::BlockedHost(_))
    ));
}

#[test]
fn redirect_guard_enforces_hops_loops_downgrade_ssrf_and_credential_stripping() {
    let mut policy = UrlPolicy::strict();
    policy.max_redirects = 3;

    let start = ValidatedUrl::parse("https://origin.example.com/v1/clip.mp4", &policy).unwrap();
    let mut guard = RedirectGuard::new(start);

    // Same-origin relative redirect preserves credentials.
    let step1 = guard.step("/v2/clip.mp4", &policy).unwrap();
    assert!(!step1.cross_origin);
    assert!(!step1.strip_credentials);
    assert_eq!(step1.next_url.as_str(), "https://origin.example.com/v2/clip.mp4");

    // Cross-origin HTTPS redirect strips credentials.
    let step2 = guard.step("https://cdn.example.net/blobs/abc.mp4", &policy).unwrap();
    assert!(step2.cross_origin);
    assert!(step2.strip_credentials);

    // HTTPS -> HTTP downgrade rejected.
    assert!(matches!(
        guard.step("http://cdn.example.net/blobs/abc.mp4", &policy),
        Err(RemoteError::RedirectRejected(_))
    ));

    // SSRF redirect rejected.
    assert!(matches!(
        guard.step("https://169.254.169.254/latest/meta-data/", &policy),
        Err(RemoteError::BlockedHost(_))
    ));

    // Loop back to visited URL rejected.
    assert!(matches!(
        guard.step("https://origin.example.com/v1/clip.mp4", &policy),
        Err(RemoteError::RedirectRejected(_))
    ));

    // 3rd hop succeeds; 4th exceeds max_redirects=3.
    let _step3 = guard.step("https://cdn2.example.net/blobs/abc.mp4", &policy).unwrap();
    assert!(matches!(
        guard.step("https://cdn3.example.net/blobs/abc.mp4", &policy),
        Err(RemoteError::RedirectRejected(_))
    ));

    // Hard ceiling clamps excessive max_redirects.
    policy.max_redirects = 999;
    assert_eq!(policy.effective_max_redirects(), MAX_REDIRECTS_CAP);
}

#[test]
fn header_validation_blocks_crlf_and_reserved_headers_and_debug_redacts_secrets() {
    assert!(validate_custom_header("Authorization", "Bearer secret-token-123").is_ok());
    assert!(validate_custom_header("X-Custom-Id", "abc\t123").is_ok());
    assert!(validate_custom_header("Authorization", "Bearer ok\r\nX-Evil: 1").is_err());
    assert!(validate_custom_header("X-Custom-Id", "bad\x7fvalue").is_err());
    assert!(validate_custom_header("X-Custom-Id", "bad\x01value").is_err());
    assert!(validate_custom_header("Bad Name", "value").is_err());
    assert!(validate_custom_header("Range", "bytes=0-10").is_err());
    assert!(validate_custom_header("Host", "evil.example.com").is_err());
    assert!(validate_custom_header("Transfer-Encoding", "chunked").is_err());

    let url = ValidatedUrl::parse("https://cdn.example.com/clip.mp4", &UrlPolicy::strict()).unwrap();
    let req = FetchRequest {
        method: FetchMethod::Get,
        url,
        range: None,
        headers: vec![("Authorization".into(), "Bearer super-secret-xyz".into())],
        if_range: None,
        timeout: Duration::from_secs(5),
        max_body_bytes: 4096,
    };
    let dbg = format!("{req:?}");
    assert!(dbg.contains("Authorization"));
    assert!(!dbg.contains("super-secret-xyz"));
}
