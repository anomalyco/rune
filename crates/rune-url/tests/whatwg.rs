//! RFC 3986 and WHATWG URL Standard conformance tests for `rune-url`.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

use rune_url::form::{self, Serializer};
use rune_url::percent::{
    COMPONENT, CONTROLS, FRAGMENT, NON_ALPHANUMERIC, PATH, PATH_SEGMENT, QUERY, SPECIAL_QUERY,
    UNRESERVED, USERINFO,
};
use rune_url::{
    AsciiSet, Host, Origin, ParseError, Url, percent_decode, percent_decode_str, percent_encode,
    percent_encode_byte, utf8_percent_encode,
};

#[test]
fn special_schemes_and_default_ports() {
    let cases = [
        ("http://EXAMPLE.COM:80/a", "http://example.com/a", "http", None, Some(80)),
        ("HTTP://Example.Com:0080", "http://example.com/", "http", None, Some(80)),
        ("http://example.com:8080", "http://example.com:8080/", "http", Some(8080), Some(8080)),
        ("http://example.com:/x", "http://example.com/x", "http", None, Some(80)),
        ("http://example.com:0/x", "http://example.com:0/x", "http", Some(0), Some(0)),
        ("https://example.com:443/x", "https://example.com/x", "https", None, Some(443)),
        ("https://example.com:8443/x", "https://example.com:8443/x", "https", Some(8443), Some(8443)),
        ("ws://example.com:80/sock", "ws://example.com/sock", "ws", None, Some(80)),
        ("wss://example.com:443/sock", "wss://example.com/sock", "wss", None, Some(443)),
        ("ftp://example.com:21/pub", "ftp://example.com/pub", "ftp", None, Some(21)),
        ("ftp://example.com:2121/pub", "ftp://example.com:2121/pub", "ftp", Some(2121), Some(2121)),
    ];
    for (input, expected, scheme, port, known) in cases {
        let url = Url::parse(input).unwrap_or_else(|e| panic!("failed to parse {input}: {e}"));
        assert_eq!(url.as_str(), expected, "input={input}");
        assert_eq!(url.scheme(), scheme);
        assert_eq!(url.port(), port);
        assert_eq!(url.port_or_known_default(), known);
        assert!(url.has_authority());
        assert!(url.has_host());
        assert!(!url.cannot_be_a_base());
    }
    assert_eq!(Url::default_port_for_scheme("http"), Some(80));
    assert_eq!(Url::default_port_for_scheme("https"), Some(443));
    assert_eq!(Url::default_port_for_scheme("ws"), Some(80));
    assert_eq!(Url::default_port_for_scheme("wss"), Some(443));
    assert_eq!(Url::default_port_for_scheme("ftp"), Some(21));
    assert_eq!(Url::default_port_for_scheme("file"), None);
    assert_eq!(Url::default_port_for_scheme("custom"), None);
}

#[test]
fn non_special_and_opaque_urls() {
    let mail = Url::parse("MAILTO:user@example.com?subject=hi#top").unwrap();
    assert_eq!(mail.as_str(), "mailto:user@example.com?subject=hi#top");
    assert_eq!(mail.scheme(), "mailto");
    assert!(mail.cannot_be_a_base());
    assert!(!mail.has_authority());
    assert!(!mail.has_host());
    assert_eq!(mail.host(), None);
    assert_eq!(mail.host_str(), None);
    assert_eq!(mail.path(), "user@example.com");
    assert!(mail.path_segments().is_none());
    assert_eq!(mail.query(), Some("subject=hi"));
    assert_eq!(mail.fragment(), Some("top"));
    assert_eq!(mail.join("#next").unwrap().as_str(), "mailto:user@example.com?subject=hi#next");
    assert_eq!(mail.join("other"), Err(ParseError::RelativeUrlWithCannotBeABaseBase));

    let data = Url::parse("data:text/plain;base64,SGVsbG8=").unwrap();
    assert!(data.cannot_be_a_base());
    assert_eq!(data.path(), "text/plain;base64,SGVsbG8=");

    let empty_opaque = Url::parse("foo:").unwrap();
    assert!(empty_opaque.cannot_be_a_base());
    assert_eq!(empty_opaque.path(), "");

    let custom_auth = Url::parse("custom+v1://OpaqueHost:9000/a/b").unwrap();
    assert!(!custom_auth.cannot_be_a_base());
    assert!(custom_auth.has_authority());
    assert_eq!(custom_auth.scheme(), "custom+v1");
    assert_eq!(custom_auth.host_str(), Some("OpaqueHost"));
    assert_eq!(custom_auth.port(), Some(9000));
    assert_eq!(custom_auth.path(), "/a/b");

    let custom_empty_path = Url::parse("foo://bar").unwrap();
    assert_eq!(custom_empty_path.as_str(), "foo://bar");
    assert_eq!(custom_empty_path.path(), "");

    let custom_empty_host = Url::parse("foo:///a/b").unwrap();
    assert!(custom_empty_host.has_authority());
    assert!(!custom_empty_host.has_host());
    assert_eq!(custom_empty_host.path(), "/a/b");

    let custom_no_auth = Url::parse("foo:/a/b").unwrap();
    assert!(!custom_no_auth.has_authority());
    assert!(!custom_no_auth.has_host());
    assert!(!custom_no_auth.cannot_be_a_base());
    assert_eq!(custom_no_auth.path(), "/a/b");

    let opaque_pct = Url::parse("foo://opaque%20host").unwrap();
    assert_eq!(opaque_pct.host_str(), Some("opaque%20host"));

    let dot_escaped = Url::parse("foo:/.//a").unwrap();
    assert_eq!(dot_escaped.as_str(), "foo:/.//a");
    assert_eq!(dot_escaped.path(), "//a");
    assert_eq!(dot_escaped.path_segments().unwrap().collect::<Vec<_>>(), vec!["", "a"]);
    assert!(!dot_escaped.has_authority());

    // Opaque path encodes trailing ASCII space before '?' or '#' per WHATWG URL §4.3.
    assert_eq!(Url::parse("data:x ?q").unwrap().as_str(), "data:x%20?q");
    assert_eq!(Url::parse("data:x #f").unwrap().as_str(), "data:x%20#f");
    assert_eq!(Url::parse("data:x y?q").unwrap().as_str(), "data:x y?q");
    assert_eq!(Url::parse("data:x  ?q").unwrap().as_str(), "data:x %20?q");

    // Non-special query does not encode single quote; special query does.
    assert_eq!(Url::parse("foo://bar?a='1'").unwrap().query(), Some("a='1'"));
    assert_eq!(Url::parse("https://example.com/?a='1'").unwrap().query(), Some("a=%271%27"));
}

#[test]
fn credentials_and_authority() {
    let full = Url::parse("https://alice:s3cr3t@example.com:8443/p").unwrap();
    assert_eq!(full.username(), "alice");
    assert_eq!(full.password(), Some("s3cr3t"));
    assert_eq!(full.authority(), "alice:s3cr3t@example.com:8443");

    let user_only = Url::parse("https://alice@example.com/p").unwrap();
    assert_eq!(user_only.username(), "alice");
    assert_eq!(user_only.password(), None);
    assert_eq!(user_only.as_str(), "https://alice@example.com/p");

    let empty_pw = Url::parse("https://alice:@example.com/p").unwrap();
    assert_eq!(empty_pw.username(), "alice");
    assert_eq!(empty_pw.password(), None);
    assert_eq!(empty_pw.as_str(), "https://alice@example.com/p");

    let pw_only = Url::parse("https://:secret@example.com/p").unwrap();
    assert_eq!(pw_only.username(), "");
    assert_eq!(pw_only.password(), Some("secret"));
    assert_eq!(pw_only.as_str(), "https://:secret@example.com/p");

    let empty_creds = Url::parse("https://@example.com/p").unwrap();
    assert_eq!(empty_creds.username(), "");
    assert_eq!(empty_creds.password(), None);
    assert_eq!(empty_creds.as_str(), "https://example.com/p");

    let multi_at = Url::parse("https://a@b:p@ss@example.com/").unwrap();
    assert_eq!(multi_at.as_str(), "https://a%40b:p%40ss@example.com/");
    assert_eq!(multi_at.username(), "a%40b");
    assert_eq!(multi_at.password(), Some("p%40ss"));

    let encoded_user = Url::parse("https://user name:p%2Fw@example.com/").unwrap();
    assert_eq!(encoded_user.username(), "user%20name");
    assert_eq!(encoded_user.password(), Some("p%2Fw"));
    let mut encoded_pw = Url::parse("https://example.com/").unwrap();
    encoded_pw.set_password(Some("p/w")).unwrap();
    assert_eq!(encoded_pw.password(), Some("p%2Fw"));
}

#[test]
fn whitespace_and_control_stripping() {
    let url = Url::parse(" \x00\x1fhttps://ex\tam\nple.co\rm/pa\tth?q=1\n#f\r ").unwrap();
    assert_eq!(url.as_str(), "https://example.com/path?q=1#f");

    let backslashes = Url::parse(r"https:\\example.com\a\b").unwrap();
    assert_eq!(backslashes.as_str(), "https://example.com/a/b");

    let extra_slashes = Url::parse("http:////example.com/x").unwrap();
    assert_eq!(extra_slashes.as_str(), "http://example.com/x");

    let missing_slashes = Url::parse("http:example.com/x").unwrap();
    assert_eq!(missing_slashes.as_str(), "http://example.com/x");
}

#[test]
fn ipv4_parsing_and_normalization() {
    let cases = [
        ("http://127.0.0.1/", Ipv4Addr::new(127, 0, 0, 1), "http://127.0.0.1/"),
        ("http://127.0.0.1./", Ipv4Addr::new(127, 0, 0, 1), "http://127.0.0.1/"),
        ("http://127.1/", Ipv4Addr::new(127, 0, 0, 1), "http://127.0.0.1/"),
        ("http://1.2.65535/", Ipv4Addr::new(1, 2, 255, 255), "http://1.2.255.255/"),
        ("http://2130706433/", Ipv4Addr::new(127, 0, 0, 1), "http://127.0.0.1/"),
        ("http://0x7f000001/", Ipv4Addr::new(127, 0, 0, 1), "http://127.0.0.1/"),
        ("http://0X7F.0x00.0X00.0x01/", Ipv4Addr::new(127, 0, 0, 1), "http://127.0.0.1/"),
        ("http://0177.0.0.1/", Ipv4Addr::new(127, 0, 0, 1), "http://127.0.0.1/"),
        ("http://0x/", Ipv4Addr::new(0, 0, 0, 0), "http://0.0.0.0/"),
        ("http://0/", Ipv4Addr::new(0, 0, 0, 0), "http://0.0.0.0/"),
        ("http://00/", Ipv4Addr::new(0, 0, 0, 0), "http://0.0.0.0/"),
        ("http://0xffffffff/", Ipv4Addr::new(255, 255, 255, 255), "http://255.255.255.255/"),
        ("http://%31%32%37.0.0.1/", Ipv4Addr::new(127, 0, 0, 1), "http://127.0.0.1/"),
    ];
    for (input, addr, expected) in cases {
        let url = Url::parse(input).unwrap_or_else(|e| panic!("failed {input}: {e}"));
        assert_eq!(url.host(), Some(Host::Ipv4(addr)), "input={input}");
        assert_eq!(url.domain(), None);
        assert_eq!(url.as_str(), expected);
    }

    let invalid = [
        "http://256.0.0.1/",
        "http://1.2.65536/",
        "http://1.2.3.4.5/",
        "http://0177.0.0.08/",
        "http://0x100000000/",
        "http://4294967296/",
        "http://example.123/",
        "http://example.99999999999999999999999/",
        "http://0xgg.1/",
        "http://127.0.0.0x100/",
    ];
    for input in invalid {
        assert_eq!(Url::parse(input), Err(ParseError::InvalidIpv4Address), "input={input}");
    }
}

#[test]
fn ipv6_parsing_compression_and_embedded_ipv4() {
    let cases = [
        ("http://[::]/", Ipv6Addr::UNSPECIFIED, "http://[::]/"),
        ("http://[0:0:0:0:0:0:0:0]/", Ipv6Addr::UNSPECIFIED, "http://[::]/"),
        ("http://[::1]:8080/", Ipv6Addr::LOCALHOST, "http://[::1]:8080/"),
        (
            "http://[2001:0DB8:0000:0000:0000:0000:0000:0001]/",
            Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 1),
            "http://[2001:db8::1]/",
        ),
        (
            "http://[2001:db8:0:1:1:1:1:1]/",
            Ipv6Addr::new(0x2001, 0x0db8, 0, 1, 1, 1, 1, 1),
            "http://[2001:db8:0:1:1:1:1:1]/",
        ),
        (
            "http://[2001:db8:0:0:1:0:0:1]/",
            Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 1, 0, 0, 1),
            "http://[2001:db8::1:0:0:1]/",
        ),
        (
            "http://[2001:0:0:1:0:0:0:1]/",
            Ipv6Addr::new(0x2001, 0, 0, 1, 0, 0, 0, 1),
            "http://[2001:0:0:1::1]/",
        ),
        (
            "http://[2001:db8::]/",
            Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 0),
            "http://[2001:db8::]/",
        ),
        (
            "http://[::ffff:192.0.2.128]/",
            Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xc000, 0x0280),
            "http://[::ffff:c000:280]/",
        ),
        (
            "http://[1:2:3:4:5:6:192.0.2.1]/",
            Ipv6Addr::new(1, 2, 3, 4, 5, 6, 0xc000, 0x0201),
            "http://[1:2:3:4:5:6:c000:201]/",
        ),
        (
            "foo://[::1]/non-special",
            Ipv6Addr::LOCALHOST,
            "foo://[::1]/non-special",
        ),
    ];
    for (input, addr, expected) in cases {
        let url = Url::parse(input).unwrap_or_else(|e| panic!("failed {input}: {e}"));
        assert_eq!(url.host(), Some(Host::Ipv6(addr)), "input={input}");
        assert_eq!(url.domain(), None);
        assert_eq!(url.as_str(), expected);
    }

    let invalid = [
        "http://[]/",
        "http://[::1/",
        "http://[:1]/",
        "http://[1:]/",
        "http://[:::]/",
        "http://[1::2::3]/",
        "http://[1:2:3:4:5:6:7]/",
        "http://[1:2:3:4:5:6:7:8:9]/",
        "http://[12345::]/",
        "http://[::ffff:192.0.2.256]/",
        "http://[::ffff:01.0.2.1]/",
        "http://[::ffff:192.0.2]/",
        "http://[::ffff:192.0.2.1.5]/",
        "http://[1:2:3:4:5:6:7:192.0.2.1]/",
    ];
    for input in invalid {
        assert_eq!(Url::parse(input), Err(ParseError::InvalidIpv6Address), "input={input}");
    }
}

#[test]
fn dot_segments_and_rfc3986_relative_joins() {
    let base = Url::parse("http://a/b/c/d;p?q").unwrap();
    let cases = [
        ("g:h", "g:h"),
        ("g", "http://a/b/c/g"),
        ("./g", "http://a/b/c/g"),
        ("g/", "http://a/b/c/g/"),
        ("/g", "http://a/g"),
        ("//g", "http://g/"),
        ("?y", "http://a/b/c/d;p?y"),
        ("g?y", "http://a/b/c/g?y"),
        ("#s", "http://a/b/c/d;p?q#s"),
        ("g#s", "http://a/b/c/g#s"),
        ("g?y#s", "http://a/b/c/g?y#s"),
        (";x", "http://a/b/c/;x"),
        ("g;x", "http://a/b/c/g;x"),
        ("g;x?y#s", "http://a/b/c/g;x?y#s"),
        ("", "http://a/b/c/d;p?q"),
        (".", "http://a/b/c/"),
        ("./", "http://a/b/c/"),
        ("..", "http://a/b/"),
        ("../", "http://a/b/"),
        ("../g", "http://a/b/g"),
        ("../..", "http://a/"),
        ("../../", "http://a/"),
        ("../../g", "http://a/g"),
        ("../../../g", "http://a/g"),
        ("/./g", "http://a/g"),
        ("/../g", "http://a/g"),
        ("g.", "http://a/b/c/g."),
        (".g", "http://a/b/c/.g"),
        ("g..", "http://a/b/c/g.."),
        ("..g", "http://a/b/c/..g"),
        ("./../g", "http://a/b/g"),
        ("./g/.", "http://a/b/c/g/"),
        ("g/./h", "http://a/b/c/g/h"),
        ("g/../h", "http://a/b/c/h"),
        ("http:g", "http://a/b/c/g"),
        ("https:g", "https://g/"),
        ("%2e/g", "http://a/b/c/g"),
        ("%2E%2e/g", "http://a/b/g"),
        (".%2e/g", "http://a/b/g"),
        ("%2e./g", "http://a/b/g"),
    ];
    for (rel, expected) in cases {
        let joined = base.join(rel).unwrap_or_else(|e| panic!("join({rel}) failed: {e}"));
        assert_eq!(joined.as_str(), expected, "rel={rel}");
    }

    let with_frag = Url::parse("https://example.com/a/b?x=1#old").unwrap();
    assert_eq!(with_frag.join("").unwrap().as_str(), "https://example.com/a/b?x=1");
    assert_eq!(
        Url::options().base_url(Some(&with_frag)).parse("c").unwrap().as_str(),
        "https://example.com/a/c"
    );
}

#[test]
fn percent_encoding_and_decoding() {
    assert_eq!(percent_encode_byte(0x00), "%00");
    assert_eq!(percent_encode_byte(0x20), "%20");
    assert_eq!(percent_encode_byte(0xAB), "%AB");
    assert_eq!(percent_encode_byte(0xFF), "%FF");

    assert_eq!(utf8_percent_encode("hello world! <`>", FRAGMENT).to_string(), "hello%20world!%20%3C%60%3E");
    assert_eq!(utf8_percent_encode("a 'b' #c", QUERY).to_string(), "a%20'b'%20%23c");
    assert_eq!(utf8_percent_encode("a 'b' #c", SPECIAL_QUERY).to_string(), "a%20%27b%27%20%23c");
    assert_eq!(utf8_percent_encode("a?b^c{d}e/f", PATH).to_string(), "a%3Fb%5Ec%7Bd%7De/f");
    assert_eq!(utf8_percent_encode("a/b%c", PATH_SEGMENT).to_string(), "a%2Fb%25c");
    assert_eq!(utf8_percent_encode("u:p@h", USERINFO).to_string(), "u%3Ap%40h");
    assert_eq!(utf8_percent_encode("a+b=c&d,e$f", COMPONENT).to_string(), "a%2Bb%3Dc%26d%2Ce%24f");
    assert_eq!(utf8_percent_encode("a-b_c.d~e!1", UNRESERVED).to_string(), "a-b_c.d~e%211");
    assert_eq!(utf8_percent_encode("Az09-_", NON_ALPHANUMERIC).to_string(), "Az09%2D%5F");
    assert_eq!(utf8_percent_encode("caf\u{00e9}", CONTROLS).to_string(), "caf%C3%A9");

    const CUSTOM: &AsciiSet = &AsciiSet::EMPTY.add(b'x').add(b'y').remove(b'y');
    assert_eq!(percent_encode(b"xyz", CUSTOM).to_string(), "%78yz");

    let borrowed: Cow<'_, str> = utf8_percent_encode("plain", CONTROLS).into();
    assert!(matches!(borrowed, Cow::Borrowed("plain")));
    let owned: Cow<'_, str> = utf8_percent_encode("a b", FRAGMENT).into();
    assert!(matches!(owned, Cow::Owned(ref s) if s == "a%20b"));

    let dec_borrowed = percent_decode_str("plain%zz%2").decode_utf8().unwrap();
    assert!(matches!(dec_borrowed, Cow::Borrowed("plain%zz%2")));
    assert_eq!(percent_decode_str("caf%C3%a9%20ok").decode_utf8().unwrap(), "caf\u{00e9} ok");
    assert!(percent_decode(b"%FF").decode_utf8().is_err());
    assert_eq!(percent_decode(b"a%FFb").decode_utf8_lossy(), "a\u{FFFD}b");
    let raw: Cow<'_, [u8]> = percent_decode(b"%00%7F%80").into();
    assert_eq!(raw.as_ref(), &[0x00, 0x7F, 0x80]);
}

#[test]
fn form_urlencoded_parse_and_serialize() {
    let encoded = Serializer::new(String::new())
        .append_pair("foo", "bar & baz")
        .append_pair("star", "*-._~!")
        .append_key_only("flag")
        .append_pair("utf8", "caf\u{00e9}")
        .finish();
    assert_eq!(encoded, "foo=bar+%26+baz&star=*-._%7E%21&flag&utf8=caf%C3%A9");

    let parsed: Vec<(String, String)> = form::parse(encoded.as_bytes()).into_owned().collect();
    assert_eq!(
        parsed,
        vec![
            ("foo".to_owned(), "bar & baz".to_owned()),
            ("star".to_owned(), "*-._~!".to_owned()),
            ("flag".to_owned(), String::new()),
            ("utf8".to_owned(), "caf\u{00e9}".to_owned()),
        ]
    );

    let skipped: Vec<(String, String)> = form::parse(b"&&a=1&b&&c=d=e&").into_owned().collect();
    assert_eq!(
        skipped,
        vec![
            ("a".to_owned(), "1".to_owned()),
            ("b".to_owned(), String::new()),
            ("c".to_owned(), "d=e".to_owned()),
        ]
    );

    let direct: String = form::byte_serialize(b"a b+c").collect();
    assert_eq!(direct, "a+b%2Bc");

    assert_eq!(form::encode_pairs([("k", "v 1")]), "k=v+1");

    let mut url = Url::parse_with_params("https://example.com/search", [("q", "hello world")]).unwrap();
    assert_eq!(url.as_str(), "https://example.com/search?q=hello+world");
    url.query_pairs_mut().append_pair("page", "2");
    assert_eq!(url.as_str(), "https://example.com/search?q=hello+world&page=2");
    let qp: Vec<(String, String)> = url.query_pairs().into_owned().collect();
    assert_eq!(qp.len(), 2);
    url.query_pairs_mut().clear().finish();
    assert_eq!(url.as_str(), "https://example.com/search");
    assert_eq!(url.query(), None);

    let mut prefixed = String::from("https://example.com/search?");
    let start = prefixed.len();
    Serializer::for_suffix(&mut prefixed, start)
        .append_pair("a", "1")
        .clear()
        .append_pair("b", "2");
    assert_eq!(prefixed, "https://example.com/search?b=2");
}

#[test]
fn file_urls_and_paths() {
    assert_eq!(Url::parse("file:").unwrap().as_str(), "file:///");
    assert_eq!(Url::parse("file:/tmp/a").unwrap().as_str(), "file:///tmp/a");
    assert_eq!(Url::parse("FILE://localhost/tmp/a").unwrap().as_str(), "file:///tmp/a");
    assert_eq!(Url::parse("file:///tmp/a").unwrap().host(), None);
    assert_eq!(Url::parse("file:///C|/work/a").unwrap().as_str(), "file:///C:/work/a");
    assert_eq!(Url::parse("file://C:/work/a").unwrap().as_str(), "file:///C:/work/a");
    assert_eq!(Url::parse("file:///C:/../../work").unwrap().as_str(), "file:///C:/work");
    assert_eq!(Url::parse("file:///C:/dir/f").unwrap().join("/other").unwrap().as_str(), "file:///C:/other");
    assert_eq!(Url::parse("file:///C:/dir/f").unwrap().join("/D:/other").unwrap().as_str(), "file:///D:/other");
    assert_eq!(Url::parse("file://fileserver/share/a").unwrap().host_str(), Some("fileserver"));

    #[cfg(feature = "std")]
    {
        let unix = Url::from_unix_file_path("/tmp/my doc #1?2%3.txt").unwrap();
        assert_eq!(unix.as_str(), "file:///tmp/my%20doc%20%231%3F2%253.txt");
        assert_eq!(unix.to_unix_file_path().unwrap(), "/tmp/my doc #1?2%3.txt");
        let unix_backslash = Url::from_unix_file_path(r"/tmp/a\b").unwrap();
        assert_eq!(unix_backslash.as_str(), "file:///tmp/a%5Cb");
        assert_eq!(unix_backslash.to_unix_file_path().unwrap(), r"/tmp/a\b");
        assert_eq!(Url::from_unix_file_path("/").unwrap().as_str(), "file:///");
        assert!(Url::from_unix_file_path("relative/path").is_err());
        assert!(Url::from_unix_file_path("/tmp/bad\0").is_err());
        assert!(Url::parse("file://other/tmp/a").unwrap().to_unix_file_path().is_err());
        assert!(Url::parse("file:///tmp/%00").unwrap().to_unix_file_path().is_err());
        assert!(Url::parse("file:///tmp/%ZZ").unwrap().to_unix_file_path().is_err());
        assert!(Url::parse("https://example.com/a").unwrap().to_unix_file_path().is_err());
        assert_eq!(Url::parse("file:///").unwrap().to_unix_file_path().unwrap(), "/");
        assert_eq!(Url::parse("file:///a/").unwrap().to_unix_file_path().unwrap(), "/a/");
        assert_eq!(Url::parse("file:///a//b").unwrap().to_unix_file_path().unwrap(), "/a//b");
        assert_eq!(
            Url::parse("file:///tmp/a%5Cb").unwrap().to_unix_file_path().unwrap(),
            r"/tmp/a\b"
        );
        for raw in ["file:///srv/sandbox/..%2F..%2Fetc%2Fpasswd", "file:///tmp/a%2fb"] {
            assert_eq!(Url::parse(raw).unwrap().to_unix_file_path(), Err(()), "raw={raw}");
        }

        let win = Url::from_windows_file_path(r"C:\work\my doc #1%2.txt").unwrap();
        assert_eq!(win.as_str(), "file:///C:/work/my%20doc%20%231%252.txt");
        assert_eq!(win.to_windows_file_path().unwrap(), r"C:\work\my doc #1%2.txt");
        assert_eq!(Url::from_windows_file_path(r"C:\").unwrap().as_str(), "file:///C:/");
        assert_eq!(Url::parse("file:///C:/").unwrap().to_windows_file_path().unwrap(), r"C:\");
        assert_eq!(Url::parse("file:///C:").unwrap().to_windows_file_path().unwrap(), r"C:\");
        assert_eq!(Url::parse("file:///C|/foo").unwrap().to_windows_file_path().unwrap(), r"C:\foo");
        assert_eq!(Url::parse("file:///C:/foo/").unwrap().to_windows_file_path().unwrap(), r"C:\foo\");
        assert_eq!(Url::from_windows_file_path(r"\\?\D:\repo\x").unwrap().as_str(), "file:///D:/repo/x");

        let unc = Url::from_windows_file_path(r"\\fileserver\share\a b\c.txt").unwrap();
        assert_eq!(unc.as_str(), "file://fileserver/share/a%20b/c.txt");
        assert_eq!(unc.to_windows_file_path().unwrap(), r"\\fileserver\share\a b\c.txt");
        assert_eq!(
            Url::parse("file://127.0.0.1/share/a%20b")
                .unwrap()
                .to_windows_file_path()
                .unwrap(),
            r"\\127.0.0.1\share\a b"
        );
        assert_eq!(
            Url::from_windows_file_path(r"\\?\UNC\fileserver\share\x").unwrap().as_str(),
            "file://fileserver/share/x"
        );
        assert_eq!(
            Url::from_windows_file_path(r"\\?\UNC\server\share\a").unwrap().as_str(),
            "file://server/share/a"
        );
        assert!(Url::from_windows_file_path(r"C:relative").is_err());
        assert!(Url::from_windows_file_path(r"\\fileserver").is_err());
        assert!(Url::from_windows_file_path(r"\\.\PhysicalDrive0").is_err());
        assert_eq!(Url::from_windows_file_path(r"\\?\\\fileserver\share\a"), Err(()));
        assert_eq!(Url::from_windows_file_path(r"\\?\//fileserver/share/a"), Err(()));
        assert!(Url::parse("file:///tmp/no-drive").unwrap().to_windows_file_path().is_err());
        for raw in [
            "file:///C:/a/b%2fc",
            "file:///C:/a/b%2Fc",
            "file:///C:/sandbox/..%5C..%5CWindows%5Cwin.ini",
            "file:///C:/a/b%5cc",
            "file:///C%3A/foo",
            "file:///C%3a/foo",
            "file:///%43:/foo",
            "file://[2001:db8::1]/share/a",
            "file://fileserver",
            "file://fileserver/",
            "file://fileserver//a",
            "file://fileserver/share%5Cevil/a",
            "file://fileserver/share%2Fevil/a",
        ] {
            assert_eq!(Url::parse(raw).unwrap().to_windows_file_path(), Err(()), "raw={raw}");
        }

        #[cfg(unix)]
        {
            let p = std::path::Path::new("/tmp/rune url test.txt");
            let u = Url::from_file_path(p).unwrap();
            assert_eq!(u.to_file_path().unwrap(), p);
            let d = Url::from_directory_path("/tmp/rune-dir").unwrap();
            assert_eq!(d.as_str(), "file:///tmp/rune-dir/");
        }
        #[cfg(windows)]
        {
            let p = std::path::Path::new(r"C:\work\rune url test.txt");
            let u = Url::from_file_path(p).unwrap();
            assert_eq!(u.to_file_path().unwrap(), p);
            let d = Url::from_directory_path(r"C:\work\rune-dir").unwrap();
            assert_eq!(d.as_str(), "file:///C:/work/rune-dir/");
        }
    }
}

#[test]
fn setters_origins_and_traits() {
    let mut url = Url::parse("http://example.com:443/").unwrap();
    url.set_scheme("https").unwrap();
    assert_eq!(url.as_str(), "https://example.com/");
    assert!(url.set_scheme("custom").is_err());
    assert!(url.set_scheme("1bad").is_err());

    url.set_username("al:ice").unwrap();
    url.set_password(Some("s/ecret")).unwrap();
    url.set_port(Some(8443)).unwrap();
    url.set_host(Some("API.EXAMPLE.COM")).unwrap();
    assert_eq!(url.as_str(), "https://al%3Aice:s%2Fecret@api.example.com:8443/");

    url.set_port(Some(443)).unwrap();
    url.set_password(None).unwrap();
    url.set_username("").unwrap();
    url.set_query(Some("a=1"));
    url.set_fragment(Some("sec 1"));
    assert_eq!(url.as_str(), "https://api.example.com/?a=1#sec%201");

    url.path_segments_mut()
        .unwrap()
        .push("v1")
        .push("a/b")
        .pop()
        .push(".")
        .push("..")
        .push("%2e%2e")
        .push(r"x\y")
        .push("items");
    assert_eq!(url.path(), "/v1/%252e%252e/x%5Cy/items");
    assert_eq!(
        url.path_segments().unwrap().collect::<Vec<_>>(),
        vec!["v1", "%252e%252e", "x%5Cy", "items"]
    );

    let mut untouched = Url::parse("foo:/").unwrap();
    drop(untouched.path_segments_mut().unwrap());
    assert_eq!(untouched.as_str(), "foo:/");
    assert!(!untouched.cannot_be_a_base());
    untouched.path_segments_mut().unwrap().clear();
    assert_eq!(untouched.as_str(), "foo:/");

    let mut non_special = Url::parse("foo://host//b").unwrap();
    non_special.set_host(None).unwrap();
    assert_eq!(non_special.as_str(), "foo:/.//b");
    assert_eq!(non_special.path(), "//b");

    let o1 = Url::parse("https://example.com:443/a").unwrap().origin();
    let o2 = Url::parse("https://example.com/b").unwrap().origin();
    assert_eq!(o1, o2);
    assert!(o1.is_tuple());
    assert_eq!(o1.ascii_serialization(), "https://example.com");
    assert_eq!(
        Url::parse("http://[::1]:8080/").unwrap().origin().ascii_serialization(),
        "http://[::1]:8080"
    );
    let f1 = Url::parse("file:///a").unwrap().origin();
    let f2 = Url::parse("file:///a").unwrap().origin();
    assert!(!f1.is_tuple());
    assert_eq!(f1.ascii_serialization(), "null");
    assert_ne!(f1, f2);
    assert!(matches!(f1, Origin::Opaque(_)));

    let mut set = BTreeSet::new();
    set.insert(Url::from_str("https://b.example/").unwrap());
    set.insert(Url::try_from("https://a.example/").unwrap());
    let ordered: Vec<String> = set.into_iter().map(String::from).collect();
    assert_eq!(ordered, vec!["https://a.example/", "https://b.example/"]);

    let err = Url::parse("not a url").unwrap_err();
    let _: &dyn core::error::Error = &err;
    assert_eq!(format!("{err}"), "relative URL without a base");
}

#[test]
fn invalid_urls() {
    assert_eq!(Url::parse(""), Err(ParseError::RelativeUrlWithoutBase));
    assert_eq!(Url::parse("/relative"), Err(ParseError::RelativeUrlWithoutBase));
    assert_eq!(Url::parse("://example.com"), Err(ParseError::RelativeUrlWithoutBase));
    assert_eq!(Url::parse("1http://example.com"), Err(ParseError::RelativeUrlWithoutBase));
    assert_eq!(Url::parse("http://"), Err(ParseError::EmptyHost));
    assert_eq!(Url::parse("http:///"), Err(ParseError::EmptyHost));
    assert_eq!(Url::parse("http://:80/"), Err(ParseError::EmptyHost));
    assert_eq!(Url::parse("foo://:80/"), Err(ParseError::EmptyHost));
    assert_eq!(Url::parse("http://user@/"), Err(ParseError::EmptyHost));
    assert_eq!(Url::parse("http://example.com:65536/"), Err(ParseError::InvalidPort));
    assert_eq!(Url::parse("http://example.com:abc/"), Err(ParseError::InvalidPort));
    assert_eq!(Url::parse("http://example.com:80:80/"), Err(ParseError::InvalidPort));
    assert_eq!(Url::parse("http://exa mple.com/"), Err(ParseError::InvalidDomainCharacter));
    assert_eq!(Url::parse("http://foo%2Fbar/"), Err(ParseError::InvalidDomainCharacter));
    assert_eq!(Url::parse("http://foo%25bar/"), Err(ParseError::InvalidDomainCharacter));
    assert_eq!(Url::parse("foo://bad host/"), Err(ParseError::InvalidDomainCharacter));
    #[cfg(not(feature = "idna"))]
    assert_eq!(Url::parse("http://caf\u{00e9}.example/"), Err(ParseError::IdnaError));
    #[cfg(feature = "idna")]
    assert_eq!(
        Url::parse("http://caf\u{00e9}.example/").unwrap().as_str(),
        "http://xn--caf-dma.example/"
    );
    assert_eq!(Host::parse("bad host"), Err(ParseError::InvalidDomainCharacter));
    assert_eq!(Host::parse_opaque("ok%20host"), Ok(Host::Domain("ok%20host".to_owned())));
}

#[test]
#[should_panic(expected = "start_position")]
fn form_for_suffix_panics_on_non_char_boundary() {
    let mut s = String::from("caf\u{00e9}");
    Serializer::for_suffix(&mut s, 4).finish();
}

#[test]
fn non_special_empty_paths_and_component_setter_edge_cases() {
    let bare = Url::parse("foo://bar").unwrap();
    assert_eq!(bare.path(), "");
    assert!(bare.path_segments().is_none());
    let rooted = Url::parse("foo://bar/").unwrap();
    assert_eq!(rooted.path(), "/");
    assert_eq!(rooted.path_segments().unwrap().collect::<Vec<_>>(), vec![""]);

    let mut bare_mut = Url::parse("foo://bar").unwrap();
    drop(bare_mut.path_segments_mut().unwrap());
    assert_eq!(bare_mut.as_str(), "foo://bar");
    assert!(bare_mut.path_segments().is_none());
    bare_mut.path_segments_mut().unwrap().clear();
    assert_eq!(bare_mut.as_str(), "foo://bar");
    bare_mut.path_segments_mut().unwrap().push("x");
    assert_eq!(bare_mut.as_str(), "foo://bar/x");

    let mut with_host = Url::parse("foo://bar/old").unwrap();
    with_host.set_path("");
    assert_eq!(with_host.as_str(), "foo://bar");
    assert_eq!(with_host.path(), "");
    assert!(with_host.path_segments().is_none());
    with_host.set_path("/");
    assert_eq!(with_host.as_str(), "foo://bar/");
    assert_eq!(with_host.path_segments().unwrap().collect::<Vec<_>>(), vec![""]);

    let mut empty_host = Url::parse("foo:///old").unwrap();
    empty_host.set_path("");
    assert_eq!(empty_host.as_str(), "foo://");
    assert!(empty_host.has_authority());
    assert!(!empty_host.has_host());
    assert_eq!(empty_host.path(), "");
    assert!(empty_host.path_segments().is_none());

    let mut no_auth = Url::parse("foo:/old").unwrap();
    no_auth.set_path("");
    assert_eq!(no_auth.as_str(), "foo:/");
    assert!(!no_auth.has_authority());
    assert!(!no_auth.cannot_be_a_base());
    assert_eq!(no_auth.path(), "/");
    assert_eq!(no_auth.path_segments().unwrap().collect::<Vec<_>>(), vec![""]);

    let mut special = Url::parse("http://example.com/old").unwrap();
    special.set_path("");
    assert_eq!(special.as_str(), "http://example.com/");

    for input in ["http://localhost/dir/a", "http://LOCALHOST/dir/a", "http://localhost:80/dir/a"] {
        let mut local = Url::parse(input).unwrap();
        local.set_scheme("file").unwrap();
        assert_eq!(local.as_str(), "file:///dir/a", "input={input}");
        assert_eq!(local.host(), None);
        assert!(local.has_authority());
    }
    let mut local_port = Url::parse("http://localhost:8080/dir/a").unwrap();
    assert_eq!(local_port.set_scheme("file"), Err(()));
    let mut remote = Url::parse("http://example.com/dir/a").unwrap();
    remote.set_scheme("file").unwrap();
    assert_eq!(remote.as_str(), "file://example.com/dir/a");

    let mut ctrl = Url::parse("https://example.com/").unwrap();
    ctrl.set_username("a\tb\nc\rd").unwrap();
    assert_eq!(ctrl.username(), "a%09b%0Ac%0Dd");
    ctrl.set_password(Some("p\tq\nr\rs")).unwrap();
    assert_eq!(ctrl.password(), Some("p%09q%0Ar%0Ds"));
    ctrl.path_segments_mut().unwrap().push("s\t1\n2\r3").push(".\t");
    assert_eq!(ctrl.path(), "/s%091%0A2%0D3/.%09");
    let mut tab_pw = Url::parse("https://example.com/").unwrap();
    tab_pw.set_password(Some("\t")).unwrap();
    assert_eq!(tab_pw.password(), Some("%09"));

    let mut non_special_ctrl = Url::parse("foo://bar/").unwrap();
    non_special_ctrl.path_segments_mut().unwrap().push("s\t1\n2\r3");
    assert_eq!(non_special_ctrl.path(), "/s%091%0A2%0D3");

    #[cfg(feature = "std")]
    {
        let pipe = Url::from_unix_file_path("/C|/foo").unwrap();
        assert_eq!(pipe.as_str(), "file:///C%7C/foo");
        assert_eq!(pipe.to_unix_file_path().unwrap(), "/C|/foo");
        assert_eq!(Url::from_unix_file_path("/a/b/..").unwrap().as_str(), "file:///a/");
        assert_eq!(Url::from_unix_file_path("/a/.").unwrap().as_str(), "file:///a/");
        assert_eq!(Url::from_unix_file_path("/a/..").unwrap().as_str(), "file:///");
        assert_eq!(Url::from_unix_file_path("/C|/..").unwrap().as_str(), "file:///");

        assert_eq!(
            Url::from_windows_file_path(r"\\fileserver\share").unwrap().as_str(),
            "file://fileserver/share"
        );
        assert_eq!(
            Url::from_windows_file_path(r"\\fileserver\share\").unwrap().as_str(),
            "file://fileserver/share/"
        );
        assert_eq!(
            Url::from_windows_file_path(r"\\fileserver\share\..\other\a.txt")
                .unwrap()
                .as_str(),
            "file://fileserver/share/other/a.txt"
        );
        assert_eq!(
            Url::from_windows_file_path(r"\\fileserver\share\..").unwrap().as_str(),
            "file://fileserver/share/"
        );
        let unc_pipe = Url::from_windows_file_path(r"\\fileserver\C|\a.txt").unwrap();
        assert_eq!(unc_pipe.as_str(), "file://fileserver/C%7C/a.txt");
        assert_eq!(unc_pipe.to_windows_file_path().unwrap(), r"\\fileserver\C|\a.txt");
        assert_eq!(Url::from_windows_file_path(r"C:\..").unwrap().as_str(), "file:///C:/");
        assert_eq!(Url::from_windows_file_path(r"C:\a\..\b").unwrap().as_str(), "file:///C:/b");

        for bad in [
            r"\\localhost\share\a.txt",
            r"\\LOCALHOST\share\a.txt",
            r"\\?\UNC\localhost\share\a.txt",
            r"\\?\unc\LOCALHOST\share\a.txt",
            r"\\[::1]\share\a.txt",
            r"\\file%73erver\share\a.txt",
            r"\\%6cocalhost\share\a.txt",
            r"\\fileserver\",
            r"\\fileserver\\share\a.txt",
            r"\\fileserver\.\a.txt",
            r"\\fileserver\..\a.txt",
            r"\\fileserver\..",
            r"\\fileserver\share:ads\a.txt",
            r"\\fileserver\C:\a.txt",
            r"\\fileserver\share\file:stream",
            r"C:\dir\file:stream",
            r"\\?\C:\dir\file:stream",
        ] {
            assert_eq!(Url::from_windows_file_path(bad), Err(()), "bad={bad}");
        }

        for raw in [
            "file:///C:/dir/file%3Astream",
            "file:///C:/dir/file%3astream",
            "file:///C:/dir/file:stream",
            "file://fileserver/share/file%3Astream",
            "file://fileserver/share%3Aads/a",
        ] {
            assert_eq!(Url::parse(raw).unwrap().to_windows_file_path(), Err(()), "raw={raw}");
        }
    }
}

#[test]
fn set_host_strips_tab_and_newline_before_empty_guard() {
    let mut http = Url::parse("http://example.com/p").unwrap();
    assert_eq!(http.set_host(Some("\t\n\r")), Err(ParseError::EmptyHost));
    assert_eq!(http.as_str(), "http://example.com/p");
    http.set_host(Some("ex\tam\nple.org\r")).unwrap();
    assert_eq!(http.as_str(), "http://example.org/p");

    let mut custom = Url::parse("foo://bar/p").unwrap();
    custom.set_host(Some("\t")).unwrap();
    assert_eq!(custom.as_str(), "foo:///p");
    assert!(custom.has_authority());
    assert!(!custom.has_host());
    custom.set_host(Some("new\thost\n")).unwrap();
    assert_eq!(custom.as_str(), "foo://newhost/p");

    for raw in ["foo://user@bar/p", "foo://:secret@bar/p", "foo://bar:8080/p"] {
        let mut url = Url::parse(raw).unwrap();
        assert_eq!(url.set_host(Some("\t\r\n")), Err(ParseError::EmptyHost), "raw={raw}");
        assert_eq!(url.as_str(), raw, "raw={raw}");
    }

    let mut file = Url::parse("file://fileserver/share/a").unwrap();
    file.set_host(Some("\t\n")).unwrap();
    assert_eq!(file.as_str(), "file:///share/a");
    assert!(file.has_authority());
    assert!(!file.has_host());
}

#[test]
fn set_host_none_empty_path_sets_cannot_be_a_base() {
    for (input, expected) in [
        ("foo://bar", "foo:"),
        ("foo://", "foo:"),
        ("foo://bar?q=1", "foo:?q=1"),
        ("foo://bar#f", "foo:#f"),
    ] {
        let mut url = Url::parse(input).unwrap();
        assert!(!url.cannot_be_a_base(), "input={input}");
        url.set_host(None).unwrap();
        assert_eq!(url.as_str(), expected, "input={input}");
        assert!(!url.has_authority(), "input={input}");
        assert!(!url.has_host(), "input={input}");
        assert!(url.cannot_be_a_base(), "input={input}");
        assert_eq!(url.path(), "", "input={input}");
        assert!(url.path_segments().is_none(), "input={input}");
        assert!(url.path_segments_mut().is_err(), "input={input}");
        assert_eq!(url.join("other"), Err(ParseError::RelativeUrlWithCannotBeABaseBase));
        assert_eq!(url.set_host(Some("baz")), Err(ParseError::SetHostOnCannotBeABaseUrl));
    }

    let mut bare = Url::parse("foo://bar").unwrap();
    bare.set_host(None).unwrap();
    assert_eq!(bare.join("#frag").unwrap().as_str(), "foo:#frag");

    let mut rooted = Url::parse("foo://bar/").unwrap();
    rooted.set_host(None).unwrap();
    assert_eq!(rooted.as_str(), "foo:/");
    assert!(!rooted.has_authority());
    assert!(!rooted.cannot_be_a_base());
    assert_eq!(rooted.join("other").unwrap().as_str(), "foo:/other");
    rooted.set_host(Some("baz")).unwrap();
    assert_eq!(rooted.as_str(), "foo://baz/");
}

#[cfg(feature = "std")]
#[test]
fn windows_file_path_rejects_dot_hosts_and_accepts_mixed_case_verbatim_unc() {
    for raw in [
        "file://./PhysicalDrive0",
        "file://../share/a",
        "file://.../share/a",
        "file://%2e/PhysicalDrive0",
        "file://%2e%2e/share/a",
        "file://localhost/share/a",
    ] {
        assert_eq!(Url::parse(raw).unwrap().to_windows_file_path(), Err(()), "raw={raw}");
    }
    assert_eq!(
        Url::parse("file://localhost/C:/foo").unwrap().to_windows_file_path().unwrap(),
        r"C:\foo"
    );
    assert_eq!(
        Url::parse("file://LOCALHOST/C:/foo").unwrap().to_windows_file_path().unwrap(),
        r"C:\foo"
    );

    for raw in [
        r"\\?\Unc\fileserver\share\a.txt",
        r"\\?\uNc\fileserver\share\a.txt",
        r"\\?\UNC/fileserver/share/a.txt",
        r"\\?\Unc/fileserver/share/a.txt",
    ] {
        assert_eq!(
            Url::from_windows_file_path(raw).unwrap().as_str(),
            "file://fileserver/share/a.txt",
            "raw={raw}"
        );
    }
    for bad in [
        r"\\?\Unc",
        r"\\?\Unc\",
        r"\\?\Unc\localhost\share\a.txt",
        r"\\?\Unc\.\PhysicalDrive0",
        r"\\?\Unc\..\share\a",
        r"\\..\share\a",
        r"\\...\share\a",
        r"\\?\é",
    ] {
        assert_eq!(Url::from_windows_file_path(bad), Err(()), "bad={bad}");
    }
}
