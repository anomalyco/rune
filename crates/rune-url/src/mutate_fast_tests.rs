//! Unit tests covering single-pass `@`-free authority fast-forward, in-place host parsing and
//! stack-buffered IPv4/IPv6 formatting, flat path override normalization, and borrowed-slice
//! `Url` setters under `#![no_std]` + `alloc`.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::net::{Ipv4Addr, Ipv6Addr};

use crate::host::{HostInternal, parse_host, parse_host_into, write_ipv4_into, write_ipv6_into};
use crate::parser::builder::parse_flat_path_override;
use crate::{Host, ParseError, Url};

fn ref_whatwg_ipv6(addr: Ipv6Addr) -> String {
    let segs = addr.segments();
    let (mut best_start, mut best_len) = (0usize, 0usize);
    let (mut cur_start, mut cur_len) = (0usize, 0usize);
    for (i, seg) in segs.into_iter().enumerate() {
        if seg == 0 {
            if cur_len == 0 {
                cur_start = i;
            }
            cur_len += 1;
            if cur_len > best_len {
                best_start = cur_start;
                best_len = cur_len;
            }
        } else {
            cur_len = 0;
        }
    }
    let compress = (best_len > 1).then_some(best_start);
    let mut skip = false;
    let mut out = String::from("[");
    for (i, seg) in segs.into_iter().enumerate() {
        if skip && seg == 0 {
            continue;
        }
        skip = false;
        if compress == Some(i) {
            out.push_str(if i == 0 { "::" } else { ":" });
            skip = true;
            continue;
        }
        out.push_str(&format!("{seg:x}"));
        if i != 7 {
            out.push(':');
        }
    }
    out.push(']');
    out
}

fn next_u64(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
fn parse_host_into_matches_parse_host_and_preserves_buf_on_error() {
    let inputs = [
        "",
        "example.com",
        "EXAMPLE.COM",
        "ExAmPlE.CoM",
        "localhost",
        "LOCALHOST",
        "127.0.0.1",
        "127.0.0.1.",
        "0x7f.1",
        "0X7F.0x00.0X00.0x01",
        "0177.0.0.1.",
        "0177.0.0.08",
        "0x",
        "0X",
        "0",
        "00",
        "0xffffffff",
        "0x100000000",
        "4294967296",
        "256.0.0.1",
        "1.2.65536",
        "1.2.3.4.5",
        "0xgg",
        "0xGG",
        "0xgg.1",
        "example.com.",
        "example..com",
        ".",
        "..",
        "127.0.0.1..",
        "example.123",
        "%65xample.com",
        "%41%42.COM",
        "%6cocalhost",
        "%31%32%37.0.0.1",
        "foo%25bar",
        "foo%2Fbar",
        "example%ZZ.com",
        "%5B::1%5D",
        "bad%FF",
        "bad host",
        "a/b",
        "a:b",
        r"a\b",
        "a\x00b",
        "a\x01b",
        "a\x7fb",
        "caf\u{00e9}.com",
        "bad host\u{00e9}",
        "bad%20host%C3%A9",
        "bad host%FF",
        "example]\u{00e9}",
        "[example]\u{00e9}",
        "ok%20host",
        "[::]",
        "[::1]",
        "[2001:DB8::1]",
        "[::ffff:192.0.2.128]",
        "[]",
        "[::1",
        "[::1]x",
        "[1::2::3]",
        "[[::1]]",
        "a[b]c",
        "%",
        "%2",
    ];
    for input in inputs {
        for is_opaque in [false, true] {
            let mut buf = String::from("sentinel");
            let got = parse_host_into(input, is_opaque, &mut buf);
            match parse_host(input, is_opaque) {
                Ok(Host::Domain(d)) if d.is_empty() => {
                    assert_eq!(got, Ok(HostInternal::None), "input={input:?} op={is_opaque}");
                    assert!(buf.is_empty(), "input={input:?} op={is_opaque}");
                }
                Ok(Host::Domain(d)) => {
                    assert_eq!(got, Ok(HostInternal::Domain), "input={input:?} op={is_opaque}");
                    assert_eq!(buf, d, "input={input:?} op={is_opaque}");
                }
                Ok(Host::Ipv4(addr)) => {
                    assert_eq!(got, Ok(HostInternal::Ipv4(addr)), "input={input:?} op={is_opaque}");
                    assert_eq!(buf, addr.to_string(), "input={input:?} op={is_opaque}");
                }
                Ok(Host::Ipv6(addr)) => {
                    assert_eq!(got, Ok(HostInternal::Ipv6(addr)), "input={input:?} op={is_opaque}");
                    assert_eq!(buf, Host::<String>::Ipv6(addr).to_string(), "input={input:?}");
                }
                Err(err) => {
                    assert_eq!(got, Err(err), "input={input:?} op={is_opaque}");
                    assert_eq!(buf, "sentinel", "error must not mutate buf for {input:?}");
                }
            }
        }
    }

    let mut reused = String::with_capacity(64);
    let base_ptr = reused.as_ptr();
    for sample in ["example.com", "EXAMPLE.COM", "0x7f.1", "[2001:DB8::1]"] {
        reused.push_str("previous");
        assert!(parse_host_into(sample, false, &mut reused).is_ok());
        assert_eq!(reused.as_ptr(), base_ptr, "reused buffer for {sample}");
    }
}

#[test]
fn write_ipv4_and_ipv6_into_parity() {
    let octets = [0u8, 1, 9, 10, 11, 99, 100, 101, 199, 200, 254, 255];
    let mut state = 0x51a7_c0de_1234_5678u64;
    let mut out = String::with_capacity(64);
    for idx in 0..120usize {
        let addr = if idx < 80 {
            Ipv4Addr::new(
                octets[(next_u64(&mut state) as usize) % octets.len()],
                octets[(next_u64(&mut state) as usize) % octets.len()],
                octets[(next_u64(&mut state) as usize) % octets.len()],
                octets[(next_u64(&mut state) as usize) % octets.len()],
            )
        } else {
            Ipv4Addr::from(next_u64(&mut state) as u32)
        };
        out.clear();
        out.push_str("p:");
        write_ipv4_into(addr, &mut out);
        assert_eq!(out, format!("p:{addr}"), "ipv4={addr}");
    }

    let fixed_v6 = [
        (Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, 0), "[::]"),
        (Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, 1), "[::1]"),
        (Ipv6Addr::new(1, 0, 0, 0, 0, 0, 0, 0), "[1::]"),
        (Ipv6Addr::new(1, 0, 0, 1, 0, 0, 1, 0), "[1::1:0:0:1:0]"),
        (Ipv6Addr::new(0, 0, 1, 0, 0, 0, 1, 0), "[0:0:1::1:0]"),
        (Ipv6Addr::new(0, 0, 1, 0, 0, 1, 0, 0), "[::1:0:0:1:0:0]"),
        (Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xc000, 0x0201), "[::ffff:c000:201]"),
        (Ipv6Addr::new(1, 0, 2, 0, 3, 0, 4, 0), "[1:0:2:0:3:0:4:0]"),
        (Ipv6Addr::new(0, 1, 0, 2, 0, 3, 0, 4), "[0:1:0:2:0:3:0:4]"),
        (Ipv6Addr::new(0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff, 0xffff), "[ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff]"),
        (Ipv6Addr::new(1, 0x10, 0x100, 0x1000, 0xf, 0xff, 0xfff, 0xffff), "[1:10:100:1000:f:ff:fff:ffff]"),
    ];
    for (addr, expected) in fixed_v6 {
        out.clear();
        write_ipv6_into(addr, &mut out);
        assert_eq!(out, expected);
        assert_eq!(Host::<String>::Ipv6(addr).to_string(), expected);
    }

    let pool = [0u16, 0, 0, 0, 1, 9, 0xa, 0xf, 0x10, 0xff, 0x100, 0xfff, 0x1000, 0x2001, 0xdb8, 0xffff];
    for idx in 0..120usize {
        let mut segs = [0u16; 8];
        for slot in &mut segs {
            *slot = if idx < 90 {
                pool[(next_u64(&mut state) as usize) % pool.len()]
            } else {
                next_u64(&mut state) as u16
            };
        }
        let addr = Ipv6Addr::from(segs);
        let expected = ref_whatwg_ipv6(addr);
        out.clear();
        write_ipv6_into(addr, &mut out);
        assert_eq!(out, expected, "segs={segs:?}");
        assert_eq!(Host::<String>::Ipv6(addr).to_string(), expected, "segs={segs:?}");
    }
}

#[test]
fn authority_fast_forward_and_at_fallback() {
    let ok_cases = [
        ("http://[::1]:8080/p", "http://[::1]:8080/p", Some(8080)),
        ("https://[2001:DB8::1]:443/", "https://[2001:db8::1]/", None),
        ("http://[::]:80", "http://[::]/", None),
        ("http://example.com:/", "http://example.com/", None),
        ("foo://example.com:/p", "foo://example.com/p", None),
        ("http://example.com:00000000000000000080/", "http://example.com/", None),
        ("http://example.com:0/", "http://example.com:0/", Some(0)),
        ("http://example.com:65535/", "http://example.com:65535/", Some(65535)),
        ("ws://example.com:80/s", "ws://example.com/s", None),
        ("wss://example.com:443/s", "wss://example.com/s", None),
        ("ftp://example.com:21/f", "ftp://example.com/f", None),
        ("http://example.com/a@b", "http://example.com/a@b", None),
        ("http://example.com?a@b", "http://example.com/?a@b", None),
        ("http://example.com#a@b", "http://example.com/#a@b", None),
        (r"http://example.com\a@b", "http://example.com/a@b", None),
        (r"foo://example.com\a@b", "foo://example.com%5Ca@b", None),
        ("http://example.com:8080@other.com/", "http://example.com:8080@other.com/", None),
        ("http://[::1]@example.com/", "http://%5B:%3A1%5D@example.com/", None),
        ("http://a@b:c@d@example.com:81/", "http://a%40b:c%40d@example.com:81/", Some(81)),
        ("http:///foo", "http://foo/", None),
        ("foo:///", "foo:///", None),
        ("foo://", "foo://", None),
        ("file://localhost/a/b", "file:///a/b", None),
        ("file://LOCALHOST/a", "file:///a", None),
        ("file://%6cocalhost/a", "file:///a", None),
        ("file://127.0.0.1/a", "file://127.0.0.1/a", None),
        ("file://[::1]/a", "file://[::1]/a", None),
    ];
    for (input, expected, port) in ok_cases {
        let url = Url::parse(input).unwrap_or_else(|e| panic!("parse {input}: {e}"));
        assert_eq!(url.as_str(), expected, "input={input}");
        assert_eq!(url.port(), port, "input={input}");
        assert!(url.has_authority(), "input={input}");
    }
    let file_local = Url::parse("file://localhost/a").expect("file localhost");
    assert_eq!(file_local.host(), None);
    assert!(file_local.has_authority());

    let err_cases = [
        ("http://", ParseError::EmptyHost),
        ("http:///", ParseError::EmptyHost),
        ("http://?q", ParseError::EmptyHost),
        ("http://#f", ParseError::EmptyHost),
        ("http://:80/", ParseError::EmptyHost),
        ("http://:/", ParseError::EmptyHost),
        ("foo://:80/", ParseError::EmptyHost),
        ("foo://:/", ParseError::EmptyHost),
        ("http://user@/", ParseError::EmptyHost),
        ("http://example.com:65536/", ParseError::InvalidPort),
        ("http://example.com:99999999999999999999/", ParseError::InvalidPort),
        ("http://example.com:+80/", ParseError::InvalidPort),
        ("http://example.com:-1/", ParseError::InvalidPort),
        ("http://example.com:80a/", ParseError::InvalidPort),
        ("http://[::1]:80:90/", ParseError::InvalidPort),
        (r"foo://example.com:80\", ParseError::InvalidPort),
        ("http://bad host:abc/", ParseError::InvalidDomainCharacter),
        ("http://[a@b]:80/", ParseError::InvalidDomainCharacter),
        ("http://[::1/", ParseError::InvalidIpv6Address),
        ("http://[[::1]]:80/", ParseError::InvalidIpv6Address),
        ("foo://a[b]c:80/", ParseError::InvalidDomainCharacter),
        #[cfg(feature = "idna")]
        ("http://bad host\u{00e9}/", ParseError::InvalidDomainCharacter),
        #[cfg(not(feature = "idna"))]
        ("http://bad host\u{00e9}/", ParseError::IdnaError),
    ];
    for (input, expected) in err_cases {
        assert_eq!(Url::parse(input), Err(expected), "input={input}");
    }
}

#[test]
fn borrowed_setters_preserve_semantics_and_errors() {
    let mut url = Url::parse("https://user:pass@example.com:8443/a/b?k=1#f").expect("rich");
    url.set_query(Some("x=2&y=3"));
    assert_eq!(url.as_str(), "https://user:pass@example.com:8443/a/b?x=2&y=3#f");
    url.set_query(Some("a\tb"));
    assert_eq!(url.query(), Some("ab"));
    url.set_query(Some("a\t'b "));
    assert_eq!(url.query(), Some("a%27b%20"));
    url.set_query(Some(""));
    assert_eq!(url.query(), Some(""));
    url.set_query(None);
    assert_eq!(url.query(), None);
    url.set_fragment(Some("s\t1`#x"));
    assert_eq!(url.fragment(), Some("s1%60#x"));
    url.set_fragment(Some(""));
    assert_eq!(url.fragment(), Some(""));
    url.set_fragment(None);
    assert_eq!(url.fragment(), None);

    url.set_port(Some(0)).expect("port 0");
    assert_eq!(url.port(), Some(0));
    url.set_port(Some(443)).expect("default port");
    assert_eq!(url.port(), None);
    url.set_port(Some(65535)).expect("port max");
    url.set_port(None).expect("clear port");
    assert_eq!(url.as_str(), "https://user:pass@example.com/a/b");

    url.set_username("").expect("empty user");
    assert_eq!(url.as_str(), "https://:pass@example.com/a/b");
    url.set_password(Some("")).expect("empty pass");
    assert_eq!(url.as_str(), "https://example.com/a/b");
    url.set_password(Some("s\t/p")).expect("pw with tab");
    assert_eq!(url.password(), Some("s%09%2Fp"));
    assert_eq!(url.set_scheme("file"), Err(()));
    assert_eq!(url.as_str(), "https://:s%09%2Fp@example.com/a/b");
    url.set_password(None).expect("clear pw");
    url.set_host(Some("0x7f.1")).expect("ipv4 host");
    assert_eq!(url.as_str(), "https://127.0.0.1/a/b");
    url.set_host(Some("[::ffff:192.0.2.128]")).expect("ipv6 host");
    assert_eq!(url.as_str(), "https://[::ffff:c000:280]/a/b");
    assert_eq!(url.set_host(Some("bad host")), Err(ParseError::InvalidDomainCharacter));
    assert_eq!(url.as_str(), "https://[::ffff:c000:280]/a/b");
    assert_eq!(url.set_host(None), Err(ParseError::EmptyHost));
    assert_eq!(url.as_str(), "https://[::ffff:c000:280]/a/b");

    let mut local = Url::parse("http://localhost:80/dir").expect("local");
    local.set_scheme("FILE").expect("to file");
    assert_eq!(local.as_str(), "file:///dir");
    assert_eq!(local.set_scheme("http"), Err(()));
    assert_eq!(local.set_username("u"), Err(()));
    assert_eq!(local.set_password(Some("p")), Err(()));
    assert_eq!(local.set_port(Some(80)), Err(()));
    local.set_host(Some("fileserver")).expect("file host");
    assert_eq!(local.as_str(), "file://fileserver/dir");
    local.set_host(Some("%6cocalhost")).expect("file encoded localhost");
    assert_eq!(local.as_str(), "file:///dir");
    assert!(local.has_authority());

    let mut dot = Url::parse("foo://host//a/b?q='1'#h").expect("dot");
    dot.set_host(None).expect("drop host");
    assert_eq!(dot.as_str(), "foo:/.//a/b?q='1'#h");
    assert_eq!(dot.path(), "//a/b");
    dot.set_query(Some("k\t='v'"));
    assert_eq!(dot.as_str(), "foo:/.//a/b?k='v'#h");
    dot.set_host(Some("next")).expect("restore host");
    assert_eq!(dot.as_str(), "foo://next//a/b?k='v'#h");
    dot.set_scheme("AbCdEfGhIjKlMnOp").expect("16-byte scheme");
    assert_eq!(dot.scheme(), "abcdefghijklmnop");
    dot.set_scheme("AbCdEfGhIjKlMnOpQ").expect("17-byte scheme");
    assert_eq!(dot.scheme(), "abcdefghijklmnopq");
    dot.set_path("\t\n");
    assert_eq!(dot.path(), "");
    assert!(!dot.cannot_be_a_base());
    dot.set_host(None).expect("becomes opaque");
    assert!(dot.cannot_be_a_base());
    dot.set_path("/ignored");
    assert_eq!(dot.path(), "");
    assert_eq!(dot.set_host(Some("x")), Err(ParseError::SetHostOnCannotBeABaseUrl));

    assert_eq!(parse_flat_path_override("foo", false, "//a/b"), "//a/b");
    assert_eq!(parse_flat_path_override("foo", false, "\t\n"), "/");
    assert_eq!(parse_flat_path_override("foo", true, "\t\n"), "");
    assert_eq!(parse_flat_path_override("http", true, r"\a\b\..\c d"), "/a/c%20d");
    assert_eq!(parse_flat_path_override("file", true, "C|/a/.."), "/C:/");

    let mut qp = Url::parse("https://example.com/p#h").expect("qp");
    qp.query_pairs_mut().append_pair("a", "1 2").append_pair("b", "3").finish();
    assert_eq!(qp.as_str(), "https://example.com/p?a=1+2&b=3#h");
    {
        let mut ser = qp.query_pairs_mut();
        ser.append_pair("c", "4");
    }
    assert_eq!(qp.as_str(), "https://example.com/p?a=1+2&b=3&c=4#h");
    qp.query_pairs_mut().clear().finish();
    assert_eq!(qp.as_str(), "https://example.com/p#h");

    let mut segs = Url::parse("foo:/a/b?q=1#h").expect("segs");
    segs.path_segments_mut().expect("mut").clear().push("x").push("y");
    assert_eq!(segs.as_str(), "foo:/x/y?q=1#h");
    let collected: Vec<&str> = segs.path_segments().expect("iter").collect();
    assert_eq!(collected, ["x", "y"]);
    segs.path_segments_mut().expect("mut").clear();
    assert_eq!(segs.as_str(), "foo:/?q=1#h");
    segs.set_path("//x");
    assert_eq!(segs.as_str(), "foo:/.//x?q=1#h");
    let mut bare = Url::parse("foo:/a").expect("bare");
    drop(bare.path_segments_mut().expect("mut"));
    assert_eq!(bare.as_str(), "foo:/a");
}
