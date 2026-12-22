//! Unit tests covering `SmallScheme`, flat path normalization, exact serialization,
//! ASCII fast-forward scanning, and bulk percent-decoding under `#![no_std]` + `alloc`.

use alloc::borrow::Cow;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::builder::{
    BuilderPath, FlatUrlBuilder, SmallScheme, parse_path_override, push_flat_path_segment,
    shorten_flat_path,
};
use crate::percent::{percent_decode, percent_decode_str};
use crate::{ParseError, Url};

fn push_seg(scheme: &str, flat: &mut String, buf: &mut String, seg: &str, is_sep: bool) {
    buf.push_str(seg);
    push_flat_path_segment(scheme, flat, buf, is_sep);
    assert!(buf.is_empty());
}

fn ref_is_single_dot(seg: &str) -> bool {
    seg == "." || seg.eq_ignore_ascii_case("%2e")
}

fn ref_is_double_dot(seg: &str) -> bool {
    seg == ".."
        || seg.eq_ignore_ascii_case(".%2e")
        || seg.eq_ignore_ascii_case("%2e.")
        || seg.eq_ignore_ascii_case("%2e%2e")
}

fn ref_is_drive(seg: &str, normalized_only: bool) -> bool {
    let b = seg.as_bytes();
    b.len() == 2
        && b[0].is_ascii_alphabetic()
        && if normalized_only {
            b[1] == b':'
        } else {
            matches!(b[1], b':' | b'|')
        }
}

fn ref_shorten(scheme: &str, segments: &mut Vec<String>) {
    if scheme == "file" && segments.len() == 1 && ref_is_drive(&segments[0], true) {
        return;
    }
    segments.pop();
}

fn ref_push(scheme: &str, segments: &mut Vec<String>, seg: &str, is_sep: bool) {
    if ref_is_double_dot(seg) {
        ref_shorten(scheme, segments);
        if !is_sep {
            segments.push(String::new());
        }
    } else if ref_is_single_dot(seg) {
        if !is_sep {
            segments.push(String::new());
        }
    } else if scheme == "file" && segments.is_empty() && ref_is_drive(seg, false) {
        let mut owned = seg.to_string();
        owned.replace_range(1..2, ":");
        segments.push(owned);
    } else {
        segments.push(seg.to_string());
    }
}

fn ref_to_flat(segments: &[String]) -> String {
    let mut out = String::new();
    for seg in segments {
        out.push('/');
        out.push_str(seg);
    }
    out
}

#[test]
fn small_scheme_inline_boundary_and_spill() {
    let mut scheme = SmallScheme::new();
    assert_eq!(scheme.as_str(), "");
    assert!(matches!(scheme, SmallScheme::Inline { len: 0, .. }));

    for &b in b"abcdefghijklmnop" {
        scheme.push_ascii(b);
    }
    assert_eq!(scheme.as_str(), "abcdefghijklmnop");
    assert!(matches!(scheme, SmallScheme::Inline { len: 16, .. }));

    scheme.push_ascii(b'q');
    assert_eq!(scheme.as_str(), "abcdefghijklmnopq");
    assert!(matches!(scheme, SmallScheme::Heap(_)));

    scheme.clear();
    assert_eq!(scheme.as_str(), "");
    scheme.set_str("https");
    assert_eq!(scheme.as_str(), "https");
    assert!(matches!(scheme, SmallScheme::Inline { len: 5, .. }));

    scheme.set_str("0123456789abcdef");
    assert!(matches!(scheme, SmallScheme::Inline { len: 16, .. }));

    scheme.set_str("a2345678901234567890");
    assert!(matches!(scheme, SmallScheme::Heap(_)));
    assert_eq!(scheme.as_str(), "a2345678901234567890");

    let u16_scheme = Url::parse("AbCdEfGhIjKlMnOp:payload").expect("16-byte scheme");
    assert_eq!(u16_scheme.scheme(), "abcdefghijklmnop");
    assert_eq!(u16_scheme.as_str(), "abcdefghijklmnop:payload");

    let u17_scheme = Url::parse("AbCdEfGhIjKlMnOpQ:payload").expect("17-byte scheme");
    assert_eq!(u17_scheme.scheme(), "abcdefghijklmnopq");
    assert_eq!(u17_scheme.as_str(), "abcdefghijklmnopq:payload");

    // Relative path with >16 scheme-valid bytes must spill and cleanly reset on '/'.
    let base = Url::parse("https://example.com/dir/page").expect("base");
    let joined = base
        .join("abcdefghijklmnopqrstuv/next")
        .expect("relative join after long prefix");
    assert_eq!(
        joined.as_str(),
        "https://example.com/dir/abcdefghijklmnopqrstuv/next"
    );

    let long_base = Url::parse("a2345678901234567890://example.com/dir/page").expect("long base");
    let long_joined = long_base.join("other").expect("join on long base");
    assert_eq!(
        long_joined.as_str(),
        "a2345678901234567890://example.com/dir/other"
    );
}

#[test]
fn flat_path_bijection_and_dot_segments() {
    let mut flat = String::new();
    let mut buf = String::new();

    push_seg("http", &mut flat, &mut buf, "", false);
    assert_eq!(flat, "/");
    shorten_flat_path("http", &mut flat);
    assert_eq!(flat, "");
    shorten_flat_path("http", &mut flat);
    assert_eq!(flat, "");

    push_seg("foo", &mut flat, &mut buf, "", true);
    push_seg("foo", &mut flat, &mut buf, "", false);
    assert_eq!(flat, "//");
    assert!(flat.starts_with("//"));
    shorten_flat_path("foo", &mut flat);
    assert_eq!(flat, "/");

    flat.clear();
    push_seg("https", &mut flat, &mut buf, "a", true);
    push_seg("https", &mut flat, &mut buf, "b", true);
    push_seg("https", &mut flat, &mut buf, "%2E", true);
    push_seg("https", &mut flat, &mut buf, ".%2e", false);
    assert_eq!(flat, "/a/");

    flat.clear();
    push_seg("https", &mut flat, &mut buf, "a", true);
    push_seg("https", &mut flat, &mut buf, "%2e%2E", true);
    push_seg("https", &mut flat, &mut buf, "c", false);
    assert_eq!(flat, "/c");

    let opaque = Url::parse("data:text/plain,hi").expect("opaque");
    assert!(matches!(
        BuilderPath::from_url(&opaque),
        BuilderPath::Opaque(s) if s == "text/plain,hi"
    ));
    let empty_auth = Url::parse("foo://host").expect("empty authority path");
    assert!(matches!(
        BuilderPath::from_url(&empty_auth),
        BuilderPath::List(s) if s.is_empty()
    ));
    let dot_prefixed = Url::parse("foo:/.//a/b").expect("dot prefixed");
    assert!(matches!(
        BuilderPath::from_url(&dot_prefixed),
        BuilderPath::List(s) if s == "//a/b"
    ));
}

#[test]
fn file_windows_drive_letter_floor_and_normalization() {
    let cases = [
        ("file:///C:/a/..", "file:///C:/"),
        ("file:///C:/..", "file:///C:/"),
        ("file:///C:/../../x", "file:///C:/x"),
        ("file:///C|", "file:///C:"),
        ("file:///C|/", "file:///C:/"),
        ("file:///C|/a/..", "file:///C:/"),
        ("file:///C|a", "file:///C|a"),
        ("file:///a/C|", "file:///a/C|"),
        ("file://C:/a", "file:///C:/a"),
        ("file://C|/a", "file:///C:/a"),
        ("file://localhost/a/b", "file:///a/b"),
        ("file:///", "file:///"),
    ];
    for (input, expected) in cases {
        let parsed = Url::parse(input).unwrap_or_else(|e| panic!("failed {input}: {e}"));
        assert_eq!(parsed.as_str(), expected, "input={input}");
    }

    let base = Url::parse("file:///C:/dir/file.txt").expect("file base");
    let joins = [
        ("/other", "file:///C:/other"),
        ("/D:/other", "file:///D:/other"),
        ("D|/other", "file:///D:/other"),
        ("../other", "file:///C:/other"),
        ("../../other", "file:///C:/other"),
        (".", "file:///C:/dir/"),
        ("..", "file:///C:/"),
        ("?q", "file:///C:/dir/file.txt?q"),
        ("#h", "file:///C:/dir/file.txt#h"),
    ];
    for (rel, expected) in joins {
        let joined = base.join(rel).unwrap_or_else(|e| panic!("join {rel}: {e}"));
        assert_eq!(joined.as_str(), expected, "rel={rel}");
    }

    let mut drive = String::from("/C:");
    shorten_flat_path("file", &mut drive);
    assert_eq!(drive, "/C:");
    shorten_flat_path("http", &mut drive);
    assert_eq!(drive, "");

    let mut pipe_drive = String::from("/C|");
    shorten_flat_path("file", &mut pipe_drive);
    assert_eq!(pipe_drive, "");

    let mut drive_slash = String::from("/C:/");
    shorten_flat_path("file", &mut drive_slash);
    assert_eq!(drive_slash, "/C:");
}

#[test]
fn non_authority_dot_prefix_and_mutators() {
    let cases = [
        ("foo:/.//a/b", "foo:/.//a/b", "//a/b", false),
        ("foo:/.//", "foo:/.//", "//", false),
        ("foo:/", "foo:/", "/", false),
        ("foo:/a/b", "foo:/a/b", "/a/b", false),
        ("foo:///", "foo:///", "/", false),
        ("foo:////", "foo:////", "//", false),
        ("foo://host", "foo://host", "", false),
        ("foo:", "foo:", "", true),
        ("foo:opaque?q#f", "foo:opaque?q#f", "opaque", true),
    ];
    for (input, expected, path, opaque) in cases {
        let url = Url::parse(input).unwrap_or_else(|e| panic!("failed {input}: {e}"));
        assert_eq!(url.as_str(), expected, "input={input}");
        assert_eq!(url.path(), path, "input={input}");
        assert_eq!(url.cannot_be_a_base(), opaque, "input={input}");
    }

    let base = Url::parse("foo:/.//a").expect("non-authority double-slash base");
    assert_eq!(base.join("b").expect("join b").as_str(), "foo:/.//b");

    let mut auth = Url::parse("foo://host").expect("foo://host");
    auth.set_host(None).expect("clear non-special host");
    assert_eq!(auth.as_str(), "foo:");
    assert!(auth.cannot_be_a_base());

    let mut with_path = Url::parse("foo://host/a/b").expect("with_path");
    with_path.set_path("");
    assert_eq!(with_path.as_str(), "foo://host");
    assert!(!with_path.cannot_be_a_base());

    let mut no_auth = Url::parse("foo:/a/b").expect("no_auth");
    no_auth.set_path("");
    assert_eq!(no_auth.as_str(), "foo:/");

    let mut special = Url::parse("https://example.com/a/b").expect("special");
    special.set_path("");
    assert_eq!(special.as_str(), "https://example.com/");
    special.set_scheme("http").expect("set_scheme http");
    assert_eq!(special.as_str(), "http://example.com/");

    assert!(parse_path_override("foo", true, "").is_empty());
    assert_eq!(parse_path_override("foo", false, ""), [""]);
    assert_eq!(parse_path_override("http", true, "a/.."), [""]);

    let mut builder = FlatUrlBuilder::new();
    builder.scheme.set_str("foo");
    builder.path = BuilderPath::List(String::from("//x"));
    let built = builder.finish().expect("flat builder finish");
    assert_eq!(built.as_str(), "foo:/.//x");
    assert_eq!(built.path(), "//x");
}

#[test]
fn port_stack_formatting_and_exact_serialization() {
    let ports = [
        ("http://example.com:0/x", "http://example.com:0/x", Some(0)),
        ("http://example.com:1/x", "http://example.com:1/x", Some(1)),
        ("http://example.com:9/x", "http://example.com:9/x", Some(9)),
        ("http://example.com:10/x", "http://example.com:10/x", Some(10)),
        ("http://example.com:80/x", "http://example.com/x", None),
        ("https://example.com:80/x", "https://example.com:80/x", Some(80)),
        ("https://example.com:443/x", "https://example.com/x", None),
        ("http://example.com:443/x", "http://example.com:443/x", Some(443)),
        ("http://example.com:9999/x", "http://example.com:9999/x", Some(9999)),
        ("http://example.com:10000/x", "http://example.com:10000/x", Some(10000)),
        ("http://example.com:65535/x", "http://example.com:65535/x", Some(65535)),
        ("https://user@example.com:8443/?#", "https://user@example.com:8443/?#", Some(8443)),
        ("https://:pass@127.0.0.1:8080/p", "https://:pass@127.0.0.1:8080/p", Some(8080)),
        ("https://u:p@[::1]:65535/p?q=1#f", "https://u:p@[::1]:65535/p?q=1#f", Some(65535)),
    ];
    for (input, expected, port) in ports {
        let url = Url::parse(input).unwrap_or_else(|e| panic!("failed {input}: {e}"));
        assert_eq!(url.as_str(), expected, "input={input}");
        assert_eq!(url.port(), port, "input={input}");
    }

    assert_eq!(Url::parse("http://example.com:65536/"), Err(ParseError::InvalidPort));
    assert_eq!(Url::parse("http://example.com:80a/"), Err(ParseError::InvalidPort));

    let seg = "a".repeat(200);
    let long = format!("https://example.com/{seg}/{seg}?k={seg}#f{seg}");
    let parsed = Url::parse(&long).expect("long url");
    assert_eq!(parsed.as_str(), long);
    let owned = parsed.into_string();
    assert_eq!(owned.len(), long.len());
    assert!(owned.capacity() >= owned.len());
}

#[test]
fn ascii_fast_forward_path_query_fragment() {
    let cases = [
        ("https://example.com/a/b/c", "https://example.com/a/b/c"),
        ("https://example.com/index.html", "https://example.com/index.html"),
        ("https://example.com/.hidden/..dots", "https://example.com/.hidden/..dots"),
        ("https://example.com/a\\b\\..\\c", "https://example.com/a/c"),
        ("foo://example.com/a\\b\\..\\c", "foo://example.com/a\\b\\..\\c"),
        ("  ht\ttp\ns://exa\rmple.com/a\tb?x=\ny#z\r  ", "https://example.com/ab?x=y#z"),
        (
            "https://example.com/hello world?a=1 &b='c'#f g`#h",
            "https://example.com/hello%20world?a=1%20&b=%27c%27#f%20g%60#h",
        ),
        ("foo://example.com/a?b='c'&d= ", "foo://example.com/a?b='c'&d="),
        ("foo://example.com/a?b='c' #x", "foo://example.com/a?b='c'%20#x"),
        (
            "https://example.com/caf\u{00e9}/?\u{1f600}#\u{4e2d}",
            "https://example.com/caf%C3%A9/?%F0%9F%98%80#%E4%B8%AD",
        ),
        ("https://example.com/a^b`c{d}e", "https://example.com/a%5Eb%60c%7Bd%7De"),
        ("https://example.com/a\x01b\x7fc", "https://example.com/a%01b%7Fc"),
        ("data:text/plain ?a", "data:text/plain%20?a"),
        ("data:text/plain #a", "data:text/plain%20#a"),
    ];
    for (input, expected) in cases {
        let url = Url::parse(input).unwrap_or_else(|e| panic!("failed {input:?}: {e}"));
        assert_eq!(url.as_str(), expected, "input={input:?}");
    }
}

#[test]
fn percent_decode_bulk_if_any_and_strict() {
    assert_eq!(percent_decode(b"").if_any(), None);
    assert_eq!(percent_decode(b"plain-ascii-run").if_any(), None);
    assert!(matches!(
        percent_decode(b"plain-ascii-run").decode_strict(),
        Some(Cow::Borrowed(b"plain-ascii-run"))
    ));

    for bad in [&b"%"[..], b"%2", b"abc%", b"abc%F", b"%ZZ", b"%2G", b"%G2", b"%%20", b"%20%2"] {
        assert_eq!(percent_decode(bad).decode_strict(), None, "bad={bad:?}");
    }

    let cases: &[(&[u8], Option<&[u8]>)] = &[
        (b"%20", Some(b" ")),
        (b"%00%7f%80%FF", Some(&[0x00, 0x7f, 0x80, 0xff])),
        (b"%%20", Some(b"% ")),
        (b"%20%%20%", Some(b" % %")),
        (b"%ZZ%GG%2", None),
        (b"a%2520b", Some(b"a%20b")),
        (b"abc%20def%2fghi%ZZjkl%2", Some(b"abc def/ghi%ZZjkl%2")),
    ];
    for &(input, expected) in cases {
        assert_eq!(percent_decode(input).if_any().as_deref(), expected, "input={input:?}");
        let iter_out: Vec<u8> = percent_decode(input).collect();
        let expected_bytes = expected.unwrap_or(input);
        assert_eq!(iter_out.as_slice(), expected_bytes, "iter parity input={input:?}");
    }

    let pad = "x".repeat(160);
    let long = format!("{pad}%20{pad}%2F{pad}");
    let expected_long = format!("{pad} {pad}/{pad}");
    assert_eq!(
        percent_decode_str(&long).decode_strict().as_deref(),
        Some(expected_long.as_bytes())
    );
    assert_eq!(
        percent_decode_str(&long).decode_utf8().expect("valid utf8").as_ref(),
        expected_long
    );
}

#[test]
fn deterministic_flat_path_sequence_parity() {
    let schemes = ["http", "https", "file", "foo"];
    let tokens = [
        "", ".", "..", "%2e", "%2E", ".%2e", "%2e.", "%2e%2e", "C:", "C|", "c:", "a", "seg", "%2F",
    ];
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut buf = String::new();
    for _ in 0..200 {
        let scheme = schemes[(next() as usize) % schemes.len()];
        let mut flat = String::new();
        let mut segments = Vec::new();
        for _ in 0..16 {
            if (next() & 7) == 0 {
                shorten_flat_path(scheme, &mut flat);
                ref_shorten(scheme, &mut segments);
            } else {
                let seg = tokens[(next() as usize) % tokens.len()];
                let is_sep = (next() & 1) == 0;
                push_seg(scheme, &mut flat, &mut buf, seg, is_sep);
                ref_push(scheme, &mut segments, seg, is_sep);
            }
            assert_eq!(flat, ref_to_flat(&segments), "scheme={scheme}");
            assert_eq!(flat.is_empty(), segments.is_empty());
            assert_eq!(flat.starts_with("//"), segments.len() > 1 && segments[0].is_empty());
        }
    }
}
