use super::{MAX_RICH_BYTES, is_cf_html, pack_cf_html, sanitize_html as clean, unpack_cf_html};

#[test]
fn formatting_survives() {
    let html = r#"<p class="p1"><b>Bold</b> <i>it</i> <a href="https://example.com/a?b=1">link</a><br/><span style="font-weight: 700; color: #333">x</span></p>"#;
    assert_eq!(clean(html), r#"<p class="p1"><b>Bold</b> <i>it</i> <a href="https://example.com/a?b=1">link</a><br /><span style="font-weight: 700; color: #333">x</span></p>"#);
    assert_eq!(clean("<ul><li>1 &lt; 2 &amp; 3 > 0</li></ul>"), "<ul><li>1 &lt; 2 &amp; 3 > 0</li></ul>");
    assert_eq!(clean("<style>p.p1 {margin: 0; font: 12px Helvetica}</style><p>a</p>"), "<style>p.p1 {margin: 0; font: 12px Helvetica}</style><p>a</p>");
    assert_eq!(clean("a < b"), "a &lt; b");
    assert_eq!(clean(r#"<img src="data:image/png;base64,AAAA" alt='a "q"'>"#), r#"<img src="data:image/png;base64,AAAA" alt="a &quot;q&quot;">"#);
    assert_eq!(clean(r#"<img srcset="data:image/png;base64,AAAA 1x, https://example.com/a.png 2x">"#), r#"<img srcset="data:image/png;base64,AAAA 1x, https://example.com/a.png 2x">"#);
}

#[test]
fn active_content_goes() {
    let cases = [
        ("<p>a<script>alert(1)</script>b</p>", "<p>ab</p>"),
        ("<p>a<SCRIPT type=x>alert(1)</ScRiPt >b</p>", "<p>ab</p>"),
        ("<script/src=x></script>ok", "ok"),
        ("<scr\0ipt>alert(1)</scr\0ipt>ok", "ok"),
        ("<img src=x onerror=alert(1)>", "<img src=\"x\">"),
        ("<img src=x on\0error=alert(1)>", "<img src=\"x\">"),
        ("<img src=x OnError = 'alert(1)' >", "<img src=\"x\">"),
        ("<a href=\"javascript:alert(1)\">x</a>", "<a>x</a>"),
        ("<a href=\" JaVa&#x09;Script&colon;alert(1)\">x</a>", "<a>x</a>"),
        ("<a href=\"jav&#97;script:alert(1)\">x</a>", "<a>x</a>"),
        ("<a href=\"javascript&#0000000000000000000000000000000000058;alert(1)\">x</a>", "<a>x</a>"),
        ("<a href=\"javascript&#x00000000000000000000000000000000003a;alert(1)\">x</a>", "<a>x</a>"),
        ("<a href=\"javascript&unknownentity;alert(1)\">x</a>", "<a>x</a>"),
        ("<a href=\"//evil.example/x\">x</a>", "<a>x</a>"),
        ("<a href=\"/\\evil.example/phish\">a</a>", "<a>a</a>"),
        ("<a href=\"\\/javascript:alert(1)\">b</a>", "<a>b</a>"),
        ("<a href=\"/&#92;evil.example/ent\">c</a>", "<a>c</a>"),
        ("<a href=\"/&bsol;evil.example/ent\">d</a>", "<a>d</a>"),
        ("<a href='vbscript:x'>x</a>", "<a>x</a>"),
        ("<img src=\"data:image/svg+xml;base64,AAAA\">", "<img>"),
        ("<img src=\"data:image/png.svg;base64,AAAA\">", "<img>"),
        ("<a href=\"data:text/html,<script>\">x</a>", "<a>x</a>"),
        ("<iframe srcdoc=\"<script>\"></iframe>t", "t"),
        ("<svg><a xlink:href=\"javascript:x\"/><script>x</script></svg>t", "t"),
        ("<math><mi href=javascript:x>x</mi></math>t", "t"),
        ("<meta http-equiv=refresh content=\"0;url=javascript:x\"><base href=//evil><link rel=import href=x>t", "t"),
        ("<embed src=x.swf><object data=x>fallback</object>t", "t"),
        ("<div style=\"background:url(javascript:x)\">t</div>", "<div>t</div>"),
        ("<div style=\"width: expression(alert(1))\">t</div>", "<div>t</div>"),
        ("<div style=\"x: ex/**/pression(1)\">t</div>", "<div>t</div>"),
        ("<div style=\"font-family:'/*';background:url(https://evil.example/x);/*'\">t</div>", "<div>t</div>"),
        ("<div style=\"&commat;import 'https://evil.example/x.css'\">t</div>", "<div>t</div>"),
        ("<div style=\"background:u\\72l(x)\">t</div>", "<div>t</div>"),
        ("<div style=\"background:u\0rl(x)\">t</div>", "<div>t</div>"),
        ("<style>@import 'x.css';</style>t", "t"),
        ("<style>a{font-family:'/*'}@import 'x.css';/*'}*/</style>t", "t"),
        ("<style>a{background:&#x75;rl(x)}</style>t", "t"),
        ("<style>p{}</style><script>x</script>t", "<style>p{}</style>t"),
        ("<style>p{}</style ><b>t</b>", "<style>p{}</style><b>t</b>"),
        ("<!--<script>x</script>-->t", "t"),
        ("<!--><script>x</script>t", "t"),
        ("<!---><script>x</script>t", "t"),
        ("<!-- --!><script>x</script>t", "t"),
        ("<![CDATA[<script>x</script>]]>t", "t"),
        ("<!--[if gte mso 9]><xml>x</xml><![endif]-->t", "t"),
        ("<![if !supportLists]>t<![endif]>", "t"),
        ("<!DOCTYPE html><html><body>t</body></html>", "<html><body>t</body></html>"),
        ("<title><!--</title><script>x</script>-->t", "t"),
        ("<textarea><div title=\"</textarea><script>x</script>\"></div></textarea>t", "<div title=\"&lt;/textarea&gt;&lt;script&gt;x&lt;/script&gt;\"></div>t"),
        ("<xmp><script>x</script></xmp>t", "t"),
        ("<plaintext><script>x</script>", ""),
        ("<form action=https://evil.example><button formaction=javascript:y>b</button></form>", "<button>b</button>"),
        ("<details open ontoggle=x>t</details>", "<details open>t</details>"),
        ("<scr<script>ipt>alert(1)</script>", "<scr>ipt>alert(1)"),
        ("<img srcset=\"a.png 1x, javascript:x 2x\">", "<img>"),
        ("t<script>never closed", "t"),
        ("t<img src=x", "t"),
        ("t<a href=\"unterminated>", "t"),
        ("a\0b", "ab"),
    ];
    for (dirty, want) in cases { assert_eq!(clean(dirty), want, "{dirty}"); }
}

#[test]
fn srcset_validates_every_candidate_and_rejects_malformed_data_urls() {
    let blocked = [
        r#"<img srcset="data:image/png; 1x, javascript:void(0)">"#,
        r#"<img srcset="data:image/png; 1x,javascript:void(0)">"#,
        r#"<img srcset="data:image/png; 1x, data:image/svg+xml,<svg/onload=alert(1)>">"#,
        r#"<img srcset="data:image/png; 1x">"#,
        r#"<img srcset="DATA:IMAGE/PNG; 1x, javascript:void(0)">"#,
        r#"<img srcset="data&#x3a;image/png; 1x, javascript:void(0)">"#,
        r#"<img srcset="data:image/png;&#x20;1x&#x2c;&#x20;javascript:void(0)">"#,
        "<img srcset=\"data:image/png;\t1x,\njavascript:void(0)\">",
        r#"<img srcset="data:image/png;base64, 1x, javascript:void(0)">"#,
        r#"<img srcset="data:image/png;base64,AAAA, javascript:void(0)">"#,
        r#"<img srcset="data:image/png;base64,AAAA,javascript:void(0)">"#,
        "<img srcset=\"data:image/png;\u{00A0}1x,javascript:void(0)\">",
        r#"<img srcset="a.png (1x, javascript:void(0))">"#,
        r#"<img srcset="a.png (1x, 2x), javascript:void(0)">"#,
        r#"<img srcset="java&#x09;script:alert(1)">"#,
        r#"<img srcset=", ,">"#,
        r#"<img srcset="   ">"#,
    ];
    for dirty in blocked {
        assert_eq!(clean(dirty), "<img>", "expected unsafe srcset stripped: {dirty:?}");
    }

    let kept = [
        r#"<img srcset="data:image/png;base64,AAAA 1x, https://example.com/a.png 2x">"#,
        r#"<img srcset="data:image/png;base64,AAAA, https://example.com/a.png">"#,
        r#"<img srcset="data:image/png,AAAA 1x, data:image/webp;base64,BBBB 2x">"#,
        r#"<img srcset="https://example.com/img?crop=0,0&amp;w=640 640w, https://example.com/img?crop=0,0&amp;w=1280 1280w">"#,
        r#"<img srcset="https://cdn.example.com/w_300,c_fill/pic.jpg 1x, https://cdn.example.com/w_600,c_fill/pic.jpg 2x">"#,
        r#"<img srcset="a.png 1x, b.png 2x,">"#,
    ];
    for safe in kept {
        assert_eq!(clean(safe), safe, "expected valid srcset preserved: {safe:?}");
    }
}

#[test]
fn clean_is_stable() {
    for html in [
        "<p><b>x</b><img src=y onload=z></p>",
        "<a href='mailto:a@b.c'>m</a>",
        "<style>a{}</style>",
        "<div title=\"<script>alert(1)</script>\">x</div>",
        "<scr<script>ipt>alert(1)</script>",
    ] {
        let once = clean(html);
        assert_eq!(clean(&once), once, "{html}");
    }
}

#[test]
fn stays_linear_and_panic_free_on_huge_and_nested_inputs() {
    let start = rune_core::time::now();
    let many_scripts = "<script>alert(1)</script><b>ok</b>".repeat(5_000);
    assert_eq!(clean(&many_scripts), "<b>ok</b>".repeat(5_000));

    let deep = format!("{}text{}", "<div>".repeat(5_000), "</div>".repeat(5_000));
    assert_eq!(clean(&deep), deep);

    let unclosed = "<a href=\"https://example.com\" ".repeat(5_000);
    assert_eq!(clean(&unclosed), "");

    let multibyte = "café 🦀 <b title=\"🎉\">bold</b>".repeat(2_000);
    assert!(clean(&multibyte).contains("🦀"));
    assert!(start.elapsed() < std::time::Duration::from_secs(2), "sanitizer took {:?}", start.elapsed());
}

#[test]
fn cf_html_uses_utf8_byte_offsets_and_tolerates_minus_one_offsets() {
    let fragment = "<b>Héllo 🦀</b> <i>world</i>";
    let packed = pack_cf_html(fragment);
    assert_eq!(unpack_cf_html(packed.as_bytes()).as_deref(), Some(fragment));
    let mut nul_padded = packed.into_bytes();
    nul_padded.extend_from_slice(b"\0\0\0");
    assert_eq!(unpack_cf_html(&nul_padded).as_deref(), Some(fragment));

    // Apps that omit context or fragment offsets write -1 (or -000000001) and rely on the markers or StartHTML.
    let minus_one_context = "Version:0.9\r\nStartHTML:-1\r\nEndHTML:-1\r\nStartFragment:0000000109\r\nEndFragment:0000000124\r\n<!--StartFragment--><b>Hi café</b><!--EndFragment-->";
    assert_eq!(unpack_cf_html(minus_one_context.as_bytes()).as_deref(), Some("<b>Hi café</b>"));

    let minus_one_frag = "Version:0.9\r\nStartHTML:-000000001\r\nEndHTML:-000000001\r\nStartFragment:-000000001\r\nEndFragment:-000000001\r\n<html><body><!--StartFragment--><i>markers</i><!--EndFragment--></body></html>";
    assert_eq!(unpack_cf_html(minus_one_frag.as_bytes()).as_deref(), Some("<i>markers</i>"));

    let html_offsets_only = "Version:0.9\r\nStartHTML:0000000043\r\nEndHTML:0000000059\r\n<p>doc slice</p>";
    assert_eq!(unpack_cf_html(html_offsets_only.as_bytes()).as_deref(), Some("<p>doc slice</p>"));

    let out_of_bounds = "Version:0.9\r\nStartHTML:0000000100\r\nEndHTML:0000099999\r\nStartFragment:0000000500\r\nEndFragment:0000099999\r\n<b>fallback</b>";
    assert_eq!(unpack_cf_html(out_of_bounds.as_bytes()).as_deref(), Some("<b>fallback</b>"));
}

#[test]
fn pack_cf_html_avoids_double_wrapping_and_emits_exact_utf8_offsets() {
    let fragment = "<b>Café 🦀</b>";
    let packed = pack_cf_html(fragment);
    assert!(is_cf_html(&packed));
    assert!(!is_cf_html(fragment));

    let parse_header = |key: &str| -> usize {
        packed
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .expect(key)
            .parse()
            .expect("numeric CF_HTML offset")
    };
    let start_html = parse_header("StartHTML:");
    let end_html = parse_header("EndHTML:");
    let start_frag = parse_header("StartFragment:");
    let end_frag = parse_header("EndFragment:");

    assert_eq!(end_html, packed.len());
    assert!(packed[start_html..end_html].starts_with("<html>\r\n<body>\r\n<!--StartFragment-->"));
    assert!(packed[start_html..end_html].ends_with("<!--EndFragment-->\r\n</body>\r\n</html>"));
    assert_eq!(&packed[start_frag..end_frag], fragment);

    let repacked = pack_cf_html(&packed);
    assert_eq!(repacked, packed);
    assert_eq!(repacked.matches("Version:0.9\r\nStartHTML:").count(), 1);
    assert_eq!(unpack_cf_html(repacked.as_bytes()).as_deref(), Some(fragment));

    let v1 = packed.replacen("Version:0.9\r\n", "Version:1.0\r\n", 1);
    assert!(is_cf_html(&v1));
    assert_eq!(pack_cf_html(&v1), v1);
}

fn build_lf_cf_html(version: &str, extra_header: &str, fragment: &str) -> String {
    const PREFIX: &str = "<html>\n<body>\n<!--StartFragment-->";
    const SUFFIX: &str = "<!--EndFragment-->\n</body>\n</html>";
    let start_html = version.len() + 9 + 21 + 19 + 25 + 23 + extra_header.len();
    let start_frag = start_html + PREFIX.len();
    let end_frag = start_frag + fragment.len();
    let end_html = end_frag + SUFFIX.len();
    let out = format!(
        "Version:{version}\nStartHTML:{start_html:010}\nEndHTML:{end_html:010}\nStartFragment:{start_frag:010}\nEndFragment:{end_frag:010}\n{extra_header}{PREFIX}{fragment}{SUFFIX}"
    );
    assert_eq!(out.len(), end_html);
    assert_eq!(&out[start_frag..end_frag], fragment);
    out
}

#[test]
fn is_cf_html_accepts_lf_headers_without_double_wrapping() {
    let fragment = "<b>Café 🦀</b>";
    for lf in [
        build_lf_cf_html("0.9", "", fragment),
        build_lf_cf_html("1.0", "", fragment),
        build_lf_cf_html("0.9", "SourceURL:https://example.com/\n", fragment),
    ] {
        assert!(is_cf_html(&lf), "{lf}");
        assert_eq!(pack_cf_html(&lf), lf);
        assert_eq!(unpack_cf_html(lf.as_bytes()).as_deref(), Some(fragment));
    }
}

#[test]
fn is_cf_html_rejects_malformed_headers_and_wraps_them_cleanly() {
    let valid_lf = build_lf_cf_html("0.9", "", "<b>Café</b>");
    // Valid LF offsets: start_html=100, start_frag=134, "é" at 140..142, end_frag=146, end_html=180.
    let stale_lf = pack_cf_html("<b>hi</b>").replace("\r\n", "\n");
    let mid_utf8 = valid_lf.replacen("EndFragment:0000000146", "EndFragment:0000000141", 1);
    let inside_header = valid_lf.replacen("StartHTML:0000000100", "StartHTML:0000000050", 1);
    let frag_before_html = valid_lf.replacen("StartHTML:0000000100", "StartHTML:0000000135", 1);
    let reversed_frag = valid_lf
        .replacen("StartFragment:0000000134", "StartFragment:0000000140", 1)
        .replacen("EndFragment:0000000146", "EndFragment:0000000134", 1);
    let end_before_frag = valid_lf.replacen("EndHTML:0000000180", "EndHTML:0000000140", 1);
    let past_eof = valid_lf.replacen("EndHTML:0000000180", "EndHTML:0000000181", 1);
    let duplicate_key = valid_lf.replacen("StartHTML:0000000100\n", "StartHTML:0000000100\nStartHTML:0000000100\n", 1);
    let signed_offset = valid_lf.replacen("StartHTML:0000000100", "StartHTML:+000000100", 1);
    let bad_version = valid_lf.replacen("Version:0.9\n", "Version:2.0\n", 1);

    let malformed_cases = [
        "Version:0.9\r\nStartHTML:0000000035\r\n<b>missing fields</b>",
        "Version:0.9\r\nStartHTML:notanumber\r\nEndHTML:0000000120\r\nStartFragment:0000000105\r\nEndFragment:0000000110\r\n<b>bad</b>",
        "Version:0.9\r\nStartHTML:-1\r\nEndHTML:-1\r\nStartFragment:-1\r\nEndFragment:-1\r\n<b>neg</b>",
        "Version:0.9\nStartHTML:0000000100\nEndHTML:0000099999\nStartFragment:0000000100\nEndFragment:0000000105\n<b>oob</b>",
        &stale_lf,
        &mid_utf8,
        &inside_header,
        &frag_before_html,
        &reversed_frag,
        &end_before_frag,
        &past_eof,
        &duplicate_key,
        &signed_offset,
        &bad_version,
    ];

    for bad in malformed_cases {
        assert!(!is_cf_html(bad), "expected malformed CF_HTML to be rejected: {bad}");
        let wrapped = pack_cf_html(bad);
        assert_ne!(wrapped, bad, "malformed header must not pass through unchecked: {bad}");
        assert!(is_cf_html(&wrapped), "re-wrapped payload must be valid CF_HTML");
        assert_eq!(unpack_cf_html(wrapped.as_bytes()).as_deref(), Some(bad));
    }
}

#[test]
fn unpack_cf_html_preserves_multibyte_utf8_across_rich_limit_and_clamps_fragment() {
    let empty_packed = pack_cf_html("");
    let start_frag = empty_packed.find("<!--EndFragment-->").expect("fragment marker");
    let pad = MAX_RICH_BYTES - start_frag - 2;
    let mut fragment = String::with_capacity(MAX_RICH_BYTES);
    for _ in 0..pad {
        fragment.push('a');
    }
    fragment.push('🦀'); // 4 bytes straddling byte offset MAX_RICH_BYTES in the envelope
    fragment.push_str("<b>tail</b>");
    assert!(fragment.len() <= MAX_RICH_BYTES);

    let packed = pack_cf_html(&fragment);
    assert!(start_frag + fragment.len() > MAX_RICH_BYTES);
    assert!(!packed.is_char_boundary(MAX_RICH_BYTES));
    let unpacked = unpack_cf_html(packed.as_bytes()).expect("valid envelope within 2x limit");
    assert_eq!(unpacked.len(), fragment.len());
    assert!(unpacked == fragment, "unpacked fragment differed from original");
    drop(packed);
    drop(fragment);
    drop(unpacked);

    // Fragment exceeding MAX_RICH_BYTES inside a <= 2x envelope is clamped on a UTF-8 boundary.
    let mut oversized = String::with_capacity(MAX_RICH_BYTES + 16);
    for _ in 0..(MAX_RICH_BYTES - 1) {
        oversized.push('b');
    }
    oversized.push('🦀');
    oversized.push('z');
    let packed_over = pack_cf_html(&oversized);
    assert!(packed_over.len() <= MAX_RICH_BYTES * 2);
    let clamped = unpack_cf_html(packed_over.as_bytes()).expect("oversized fragment clamps");
    assert_eq!(clamped.len(), MAX_RICH_BYTES - 1);
    drop(packed_over);
    drop(oversized);
    drop(clamped);

    // Truncation at MAX_RICH_BYTES * 2 backs up across a split multibyte code point.
    let max_env = MAX_RICH_BYTES * 2;
    let mut huge = vec![b'c'; max_env + 8];
    huge[max_env - 1..max_env + 3].copy_from_slice("🦀".as_bytes());
    let huge_unpacked = unpack_cf_html(&huge).expect("envelope truncation backs up cleanly");
    assert_eq!(huge_unpacked.len(), MAX_RICH_BYTES);
    drop(huge_unpacked);

    // Genuinely invalid UTF-8 is still rejected (both within and beyond MAX_RICH_BYTES * 2).
    assert_eq!(unpack_cf_html(b"<b>bad\xFF</b>"), None);
    assert_eq!(unpack_cf_html(b"<b>truncated\xF0\x9F"), None);
    huge[12] = 0xFF;
    assert_eq!(unpack_cf_html(&huge), None);
    huge[12] = b'c';
    huge[max_env - 1] = 0xC3;
    huge[max_env] = b'x';
    assert_eq!(unpack_cf_html(&huge), None);
    // Multi-byte lead sequence whose first byte past the boundary is a continuation byte (0xA6)
    // but whose remaining bytes are malformed, NUL-terminated, or hit EOF.
    huge[max_env - 2..max_env + 2].copy_from_slice(&[0xF0, 0x9F, 0xA6, 0xFF]);
    assert_eq!(unpack_cf_html(&huge), None);
    huge[max_env - 2..max_env + 2].copy_from_slice(&[0xF0, 0x9F, 0xA6, 0x00]);
    assert_eq!(unpack_cf_html(&huge), None);
    assert_eq!(unpack_cf_html(&huge[..max_env + 1]), None);
    huge[max_env - 2..max_env + 2].copy_from_slice(&[0xF0, 0x9F, 0xFF, 0x80]);
    assert_eq!(unpack_cf_html(&huge), None);
}
