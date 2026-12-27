use super::{
    MAX_RICH_BYTES, css_is_inert, css_tokens_clean, eq_byte, is_drop_attribute, is_drop_tag,
    is_drop_with_content, is_url_attribute, sanitize_html, url_is_safe, write_attr_value,
};

#[test]
fn url_is_safe_streams_schemes_and_obfuscation() {
    for safe in [
        "",
        "/",
        "\\",
        "/path/to/page",
        "/path/with:colon",
        "/path:3?x=1&y=2",
        "relative/path:colon",
        "\\foo",
        "\\foo/bar:baz",
        "?query:value",
        "?a:1&b=2",
        "#frag:value",
        "#a:1&b=2",
        "http://example.com",
        "HTTPS://example.com/a?x=1&y=2&unknown=3",
        "  \t\u{00A0}\u{2003}Ht\u{0009}Tp&#x3a;//example.com/?a=1&b=2",
        "http&colon;//example.com",
        "\0https://example.com",
        "mailto:user@example.com?subject=a&body=b",
        "tel:+1-555-0100",
        "cid:part1@example.com",
        "ht\u{0085}\u{009F}tps://example.com",
        "café/path",
        "é//not-protocol-relative",
        "/\u{00A0}path?k=v",
    ] {
        assert!(url_is_safe(safe, false), "expected safe (non-image): {safe:?}");
        assert!(url_is_safe(safe, true), "expected safe (image): {safe:?}");
    }

    for unsafe_url in [
        ":",
        "://example.com",
        "&#x3a;",
        "javascript:alert(1)",
        "j\0avascript:alert(1)",
        "java\u{0009}\u{00A0}script:alert(1)",
        "JaVa\u{2003}\u{0085}ScRiPt&#x3a;alert(1)",
        "java\u{000B}\u{000C}\u{009F}script:alert(1)",
        "java&#00000000000000000000058;script:1",
        "vbscript:msgbox(1)",
        "file:///etc/passwd",
        "//",
        "\\\\",
        "/\\",
        "\\/",
        "/\\evil.example/phish",
        "\\/evil.example/track.png",
        "\\/javascript:alert(1)",
        "/\\javascript:alert(1)",
        "/&#92;evil.example/ent",
        "&#92;/evil.example/ent",
        "/&bsol;evil.example/ent",
        "&bsol;&sol;evil.example/ent",
        "/ \\evil.example",
        "\\ /evil.example",
        "//evil.example/x",
        "//evil.example/x:8080",
        "  \u{00A0}/ /evil.example",
        "\\\\evil.example\\share",
        "\\\\evil.example:8080",
        "\\ \\evil.example",
        "\\foo:bar",
        "/path?x=1&y=2",
        "/path?x=1&y=2:3",
        "?a=1&b=2",
        "#a=1&b=2",
        "foo&bar",
        "&amp;x",
        "http&amp;s://example.com",
        "javascript&unknown;alert(1)",
        "ht\u{200B}tp://example.com",
        "htép://example.com",
        "htt\u{0130}p://example.com",
        "data:text/html,<script>alert(1)</script>",
        "data:image/svg+xml;base64,PHN2Zz4=",
        "data:image/png.svg;base64,AAAA",
        "data:image/png",
        "data:image/jpeg",
        "data:image/png&x",
        "data:&image/png,",
        "data:image/png\u{00E9};base64,AAAA",
    ] {
        assert!(!url_is_safe(unsafe_url, false), "expected unsafe (non-image): {unsafe_url:?}");
        assert!(!url_is_safe(unsafe_url, true), "expected unsafe (image): {unsafe_url:?}");
    }

    assert!(!url_is_safe(&format!("{}:x", "http".repeat(4)), false));
    assert!(!url_is_safe(&format!("{}:x", "http".repeat(5)), false));
    assert!(!url_is_safe(&format!("{}:x", "a".repeat(16)), false));
    assert!(!url_is_safe(&format!("{}:x", "a".repeat(17)), false));
    assert!(!url_is_safe(&format!("//{}:x", "a".repeat(24)), false));
    assert!(!url_is_safe(&format!("\\\\{}", "a".repeat(24)), false));
    assert!(url_is_safe(&format!("{}/b:c", "a".repeat(24)), false));
}

#[test]
fn url_is_safe_streams_raster_data_prefixes_without_scanning_tail() {
    for ok in [
        "data:image/png;base64,AAAA",
        "data:image/png,AAAA",
        "data:image/png\0,AAAA",
        "data:image/jpeg;base64,AAAA",
        "data:image/jpeg,AAAA",
        "data:image/jpg;base64,AAAA",
        "data:image/jpg,AAAA",
        "data:image/gif;base64,AAAA",
        "data:image/gif,AAAA",
        "data:image/webp;base64,AAAA",
        "data:image/webp,AAAA",
        "  Da\u{00A0}Ta : \u{2003}IMAGE/WEBP\u{0085};base64,AAAA",
        "data:image/png;a=1&b=2",
    ] {
        assert!(url_is_safe(ok, true), "expected raster data allowed for image: {ok:?}");
        assert!(!url_is_safe(ok, false), "expected raster data blocked for non-image: {ok:?}");
    }

    let pad_ws = " \u{00A0}\t".repeat(128);
    assert!(url_is_safe(&format!("data:{pad_ws}image/jpeg{pad_ws},AAAA"), true));

    let huge_png = format!("data:image/png;base64,{}", "A".repeat(65_536));
    assert!(url_is_safe(&huge_png, true));
    assert!(!url_is_safe(&huge_png, false));
    assert!(!url_is_safe(&format!("data:image/svg+xml;base64,{}", "A".repeat(65_536)), true));

    let img_html = format!("<img src=\"{huge_png}\"><a href=\"{huge_png}\">x</a>");
    assert_eq!(sanitize_html(&img_html), format!("<img src=\"{huge_png}\"><a>x</a>"));
}

#[test]
fn css_tokens_clean_handles_stack_spill_and_all_forbidden_tokens() {
    assert!(css_tokens_clean(""));
    assert!(css_tokens_clean(&"a".repeat(256)));
    assert!(css_tokens_clean(&format!("{}{}", " \t\n\u{00A0}\u{2003}\u{0085}\u{009F}".repeat(100), "b".repeat(256))));
    assert!(css_tokens_clean(&"color:#333;margin:0;".repeat(40)));

    // Non-ASCII non-whitespace scalars fold to 0x80 and never spoof ASCII tokens.
    assert!(css_tokens_clean("u\u{00E9}rl(x)"));
    assert!(css_tokens_clean("u\u{200B}rl(x)"));
    assert!(css_tokens_clean("content:'café 🦀'"));

    let forbidden = [
        "expression(1)",
        "javascript:x",
        "vbscript:x",
        "data:image/png;base64,AA==",
        "@import 'a.css'",
        "url(a.png)",
        "image-set('a.png' 1x)",
        "behavior:url",
        "-moz-binding:none",
        "</style>",
        "<",
        "\\",
        "EX\u{00A0}\u{0009}PRESSION(1)",
        "U\u{2003}R\u{0085}L\u{009F}(x)",
        "-MOZ-\u{3000}BINDING",
        "uurl(x)",
        "eeexpression(1)",
    ];
    for bad in forbidden {
        assert!(!css_tokens_clean(bad), "expected forbidden CSS: {bad:?}");
        for pad in [240usize, 250, 255, 256, 300] {
            let padded = format!("{}{bad}", "a".repeat(pad));
            assert!(!css_tokens_clean(&padded), "expected forbidden CSS at pad {pad}: {bad:?}");
        }
    }

    // Pre/post-comment and pre/post-entity CSS validation stay intact.
    assert!(!css_is_inert("x: ex/**/pression(1)"));
    assert!(!css_is_inert("a:'/*';url(x);/*'"));
    assert!(!css_is_inert("color:red;/* unclosed"));
    assert!(css_is_inert("color:/* ok */#333"));
    assert_eq!(sanitize_html("<style>a{content:'&lt;/style&gt;'}</style>ok"), "ok");
    assert_eq!(sanitize_html("<div style=\"color:</style>\">x</div>"), "<div>x</div>");
    assert_eq!(sanitize_html(r#"<div style="a:b;\">x</div>"#), "<div>x</div>");
}

#[test]
fn swar_attr_escaping_matches_scalar_across_alignments_and_lanes() {
    for target in 0u8..=255 {
        for val in 0u8..=255 {
            let lane = ((target as usize).wrapping_add(val as usize)) & 7;
            let mut bytes = [0xffu8, 0x80, 0x7f, 0x01, 0x00, 0xfe, 0x55, 0xaa];
            bytes[lane] = val;
            let w = u64::from_le_bytes(bytes);
            let mask = eq_byte(w, target);
            let mut want = 0u64;
            for (k, &b) in bytes.iter().enumerate() {
                if b == target {
                    want |= 0x80u64 << (k * 8);
                }
            }
            assert_eq!(mask, want, "target={target:#x} val={val:#x} lane={lane}");
        }
    }

    let scalar = |s: &str| -> String {
        let mut out = String::new();
        for c in s.chars() {
            match c {
                '"' => out.push_str("&quot;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                _ => out.push(c),
            }
        }
        out
    };

    for prefix_len in 0usize..=64 {
        let pre = "x".repeat(prefix_len);
        for body in ["", "\"", "<", ">", "\"\"<>", "><\"a'&", "é\"🦀<é>z", "a\u{00A0}b'c&d"] {
            let input = format!("{pre}{body}tail");
            let mut got = String::new();
            write_attr_value(&input, &mut got);
            assert_eq!(got, scalar(&input), "prefix_len={prefix_len} body={body:?}");
        }
    }

    assert_eq!(
        sanitize_html("<div title=\"a'b&amp;c<d>e\">ok</div>"),
        "<div title=\"a'b&amp;c&lt;d&gt;e\">ok</div>"
    );
    assert_eq!(
        sanitize_html("<div title='a\"b<c>d'>ok</div>"),
        "<div title=\"a&quot;b&lt;c&gt;d\">ok</div>"
    );
}

#[test]
fn relocation_free_matchers_cover_every_entry_and_security_invariants() {
    for tag in [
        "script", "iframe", "object", "applet", "noscript", "noembed", "noframes", "template",
        "frameset", "svg", "math", "xml", "portal", "fencedframe",
    ] {
        assert!(is_drop_with_content(tag), "missing drop-with-content tag: {tag}");
        assert!(!is_drop_tag(tag), "unexpected overlap in drop-tag: {tag}");
        assert_eq!(sanitize_html(&format!("<{tag}>secret</{tag}>ok")), "ok", "tag={tag}");
        assert_eq!(sanitize_html(&format!("</{tag}>ok")), "ok", "close tag={tag}");
    }

    for tag in [
        "base", "link", "meta", "embed", "frame", "param", "form", "title", "textarea", "xmp",
        "plaintext", "listing",
    ] {
        assert!(is_drop_tag(tag), "missing drop-tag: {tag}");
        assert!(!is_drop_with_content(tag), "unexpected overlap in drop-with-content: {tag}");
        assert_eq!(sanitize_html(&format!("<{tag}>ok</{tag}>")), "ok", "tag={tag}");
    }

    for kept in ["div", "span", "p", "a", "img", "style", "SCRIPT", "BASE", ""] {
        assert!(!is_drop_with_content(kept), "unexpected drop-with-content: {kept}");
        assert!(!is_drop_tag(kept), "unexpected drop-tag: {kept}");
    }

    for attr in [
        "href", "src", "xlink:href", "background", "poster", "cite", "longdesc", "lowsrc",
        "dynsrc", "data", "codebase", "ping", "srcset", "manifest", "icon", "profile", "classid",
        "archive",
    ] {
        assert!(is_url_attribute(attr), "missing url attr: {attr}");
        assert_eq!(sanitize_html(&format!("<a {attr}=\"javascript:1\">x</a>")), "<a>x</a>", "attr={attr}");
        let probe = format!("<img {attr}=\"data:image/png;base64,AA==\">");
        let want = if attr == "src" || attr == "srcset" { probe.as_str() } else { "<img>" };
        assert_eq!(sanitize_html(&probe), want, "data attr={attr}");
    }

    for attr in ["srcdoc", "http-equiv", "action", "formaction"] {
        assert!(is_drop_attribute(attr), "missing drop attr: {attr}");
        assert_eq!(sanitize_html(&format!("<div {attr}=\"https://example.com\">x</div>")), "<div>x</div>", "attr={attr}");
    }

    for kept in ["class", "id", "title", "alt", "style", "HREF", "ACTION", ""] {
        assert!(!is_url_attribute(kept), "unexpected url attr: {kept}");
        assert!(!is_drop_attribute(kept), "unexpected drop attr: {kept}");
    }

    // NUL stripping before tokenization and MAX_RICH_BYTES UTF-8 boundary clamping stay intact.
    assert_eq!(sanitize_html("<scr\0ipt>x</scr\0ipt><p style=\"u\0rl(x)\">ok</p>"), "<p>ok</p>");
    let mut big = "a".repeat(MAX_RICH_BYTES - 1);
    big.push('🦀');
    assert_eq!(sanitize_html(&big).len(), MAX_RICH_BYTES - 1);
}
