use super::{clean, clean_quoted, ends_with_entity, eq_byte, find_clean_trigger, parse_title_rest, statements};

fn ref_clean(s: &str) -> String {
    let s = s.trim();
    let s = s
        .strip_prefix('`')
        .and_then(|s| s.strip_suffix('`'))
        .filter(|s| !s.contains('`'))
        .unwrap_or(s);
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(['<', '#', '&', '\\']) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let bytes = rest.as_bytes();
        let (rep, len) = if bytes.get(..4).is_some_and(|b| b.eq_ignore_ascii_case(b"<br>")) {
            ("\n", 4)
        } else if bytes.get(..5).is_some_and(|b| b.eq_ignore_ascii_case(b"<br/>")) {
            ("\n", 5)
        } else if bytes.get(..6).is_some_and(|b| b.eq_ignore_ascii_case(b"<br />")) {
            ("\n", 6)
        } else if rest.starts_with("\\n") {
            ("\n", 2)
        } else if rest.starts_with("#quot;") || rest.starts_with("&quot;") {
            ("\"", 6)
        } else if rest.starts_with("#59;") {
            (";", 4)
        } else if rest.starts_with("#35;") {
            ("#", 4)
        } else if rest.starts_with("&amp;") {
            ("&", 5)
        } else if rest.starts_with("&lt;") {
            ("<", 4)
        } else if rest.starts_with("&gt;") {
            (">", 4)
        } else if rest.starts_with("&apos;") || rest.starts_with("#apos;") {
            ("'", 6)
        } else {
            (&rest[..1], 1)
        };
        out.push_str(rep);
        rest = &rest[len..];
    }
    out.push_str(rest);
    let mut trimmed = String::with_capacity(out.len());
    for (i, line) in out.lines().enumerate() {
        if i > 0 {
            trimmed.push('\n');
        }
        trimmed.push_str(line.trim());
    }
    trimmed
}

fn ref_clean_quoted(s: &str) -> String {
    let t = s.trim();
    if let Some(inner) = t.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        return ref_clean(&inner.replace("\\\"", "\""));
    }
    ref_clean(t)
}

fn ref_statements(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut quoted, mut escaped, mut brackets) = (0usize, false, false, 0usize);
    for (i, c) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if quoted {
            match c {
                '\\' => escaped = true,
                '"' => quoted = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            '[' | '(' | '{' => brackets += 1,
            ']' | ')' | '}' => brackets = brackets.saturating_sub(1),
            ';' if brackets == 0 && !ends_with_entity(&line[start..i]) => {
                out.push(&line[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&line[start..]);
    out.into_iter().map(str::trim).filter(|s| !s.is_empty() && !s.starts_with("%%")).collect()
}

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

#[test]
fn eq_byte_is_carry_free_across_all_bytes_and_lanes() {
    let neighbors = [0x00u8, 0x01, 0x7e, 0x7f, 0x80, 0x81, 0xfe, 0xff];
    for needle in 0u8..=255 {
        for &fill in &neighbors {
            let base = [fill; 8];
            let mut want_base = 0u64;
            if fill == needle {
                want_base = 0x8080_8080_8080_8080u64;
            }
            assert_eq!(eq_byte(u64::from_le_bytes(base), needle), want_base);
            for lane in 0usize..8 {
                let mut arr = base;
                arr[lane] = needle;
                let want = want_base | (0x80u64 << (lane * 8));
                assert_eq!(eq_byte(u64::from_le_bytes(arr), needle), want);
            }
        }
    }
}

#[test]
fn find_clean_trigger_matches_scalar_across_alignments() {
    let triggers = [b'<', b'#', b'&', b'\\', b'\n'];
    for len in 0usize..=24 {
        let plain = vec![b'a'; len];
        assert_eq!(find_clean_trigger(&plain), None);
        for &trig in &triggers {
            for pos in 0usize..len {
                let mut buf = vec![b'a'; len];
                buf[pos] = trig;
                if pos > 0 {
                    buf[pos - 1] = trig.wrapping_add(1);
                }
                if pos + 1 < len {
                    buf[pos + 1] = 0xff;
                }
                assert_eq!(find_clean_trigger(&buf), Some(pos), "len={len} pos={pos} trig={trig}");
            }
        }
    }
}

#[test]
fn clean_and_clean_quoted_edge_cases_match_reference() {
    let cases = [
        "",
        " ",
        "   \t\r\n  ",
        "plain",
        "plain label longer than sixteen bytes",
        "caf\u{00e9} \u{2248} Cappuccino \u{1f680}",
        "\"",
        "\"\"",
        "\"   \"",
        "\"plain quoted\"",
        "\"a\\\"b\"",
        "\"a\\\\\\\"b\"",
        "\"a\\\\\\\"\\\"b\"",
        "\"\\\"",
        "\"\\\\\"",
        "\"trailing \\",
        "trailing \\",
        "`",
        "``",
        "```",
        "`plain`",
        "`  padded  `",
        "`\n`",
        "` \n `",
        "`\n  a  <br/>  b  \n`",
        "`a\n `",
        "`a\r\n`",
        "`a\n\r`",
        "`a\r`",
        "`a\r<br>`",
        "`  &amp;  `",
        "`inner ` backtick`",
        "  \"  `  a  <br/>  \\\"b\\\"  `  \"  ",
        "a<br>b<br/>c<br />d<BR>e<Br/>f<bR />g",
        "a<br >b<br/ >c<br",
        "<br>",
        "<br><br>",
        "<br>a",
        "a<br>",
        "a<br><br>",
        "a   <br>   <br>",
        "a   <br>   b",
        "a\r<br>b",
        "a\r\rb",
        "a \r\n b",
        "a \r\n\r\n b",
        "a\r\n\rb",
        "a\r\r\nb",
        "a\\nb",
        "a\\\\nb",
        "a\\\\\\nb",
        "a\\<br>b",
        "a\\\\<br>b",
        "a\\\"b",
        "a\\x",
        "&amp;&lt;&gt;&quot;&apos;#quot;#apos;#59;#35;",
        "&amp;lt; &amp;#59; #35;59; &lt;br>",
        "&AMP; &LT; &GT; &QUOT; &APOS; #QUOT; #APOS;",
        "&#35; &#x35; &unknown; #unknown; & # <",
        "a  \u{00a0}  <br>  \u{2003}  b",
        "a\u{000b}b\u{000c}c\u{0085}d",
        "\"`a\\\"b`\"",
        "\"`a\\nb`\"",
        "\"\\n\"",
        "\"\\\\n\"",
        "\"a\\nb\\r\\n\"",
        "\"\\\"n\"",
        "\"\\n\\\"\"",
        "\"<b\\\"r>\"",
    ];
    for &s in &cases {
        let got = clean(s);
        let want = ref_clean(s);
        assert_eq!(got, want, "clean({s:?})");
        assert!(got.capacity() >= got.len(), "clean cap({s:?})");

        let got_q = clean_quoted(s);
        let want_q = ref_clean_quoted(s);
        assert_eq!(got_q, want_q, "clean_quoted({s:?})");
        assert!(got_q.capacity() >= got_q.len(), "clean_quoted cap({s:?})");
    }
    assert_eq!(clean("").capacity(), 0);
    assert_eq!(clean("   ").capacity(), 0);
    assert_eq!(clean_quoted("\"\"").capacity(), 0);
    assert_eq!(parse_title_rest("title   "), None);
    assert_eq!(parse_title_rest("title \"Hello \\\"World\\\"\"").as_deref(), Some("Hello \"World\""));
}

#[test]
fn statements_edge_cases_match_reference() {
    let cases = [
        "",
        "   \t\r\n  ",
        "%% only comment",
        "  %% indented comment  ",
        "A --> B",
        "A --> B\r\n",
        ";",
        ";;;",
        "  ;  ;  ",
        " ; %% comment ; ",
        "A; B; C",
        "A; ; B;;",
        "A; %% hidden; B",
        "A; %% \"quoted; not split\"; B",
        "%% foo \"bar; baz\"; qux",
        "A \"%%\"; B",
        "\"a;b\"; c",
        "\"a\\\";b\"; c",
        "\"a\\\\\"; b",
        "\"a\\\\\\\";b\"; c",
        "\"unclosed; b",
        "\"unclosed\\",
        "\"unclosed;\\",
        "\"\\\u{00e9}\"; b",
        "\"\\\u{1f680};still\"; b",
        "a[b;c]; d",
        "a(b;c); d",
        "a{b;c}; d",
        "a([b;{c}]); d",
        "a]; b",
        "a))); b",
        "a[b; \"c];d\"]; e",
        "A &amp; B; C",
        "A &AMP; B; C",
        "A &lt; B &gt; C &quot; D &apos; E #quot; F #apos; G #59; H #35; I; J",
        "caf\u{00e9}; #123456; #1234567; #;",
        "style A fill:#333; A --> B",
        "CLASSDEF c fill:#123456; A --> B",
        "linkStyle 0 stroke:#222; A --> B",
        "background-color: #1234; A --> B",
        "style A&amp;B fill:#333; A --> B",
        "mycolor:#333; ok",
        "caf\u{00e9}color:#333; ok",
        "a\r\n;\r\nb",
        "\u{00a0};\u{00a0}",
    ];
    for &line in &cases {
        assert_eq!(statements(line), ref_statements(line), "statements({line:?})");
    }
    assert_eq!(statements("").capacity(), 0);
    assert_eq!(statements("   ").capacity(), 0);
    assert_eq!(statements("%% comment").capacity(), 0);
    assert_eq!(statements(" ; %% c ; ").capacity(), 0);
    assert!(statements("A --> B").capacity() >= 1);
}

#[test]
fn fuzz_clean_and_statements_match_reference() {
    let label_tokens = [
        "a", "bc", " ", "  ", "\t", "\r", "\n", "\r\n", "\u{00a0}", "\u{00e9}", "\u{1f680}", "`",
        "\"", "\\", "\\\\", "\\\"", "\\n", "\\\\n", "<", "<br>", "<br/>", "<br />", "<BR>",
        "<Br/>", "<bR />", "<br >", "<br", "#", "#quot;", "#apos;", "#59;", "#35;", "#999;", "&",
        "&amp;", "&lt;", "&gt;", "&quot;", "&apos;", "&amp;lt;", "&amp;#59;", "#35;59;", "&lt;br>",
        "&AMP;", ";",
    ];
    let stmt_tokens = [
        "A", " --> ", "B", " ", "\t", "\r", "\n", "\u{00a0}", "\u{00e9}", ";", ";;", "%%", "\"",
        "\\", "\\\\", "\\\"", "[", "]", "(", ")", "{", "}", "&amp;", "&AMP;", "#quot;", "#59;",
        "#333;", "#123456;", "#1234567;", "#;", "style ", "classDef ", "linkStyle ", "fill:",
        "color:", "background-color: ",
    ];
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut buf = String::new();
    for _ in 0usize..2_000 {
        buf.clear();
        let count = (next_u64(&mut seed) % 18) as usize;
        for _ in 0..count {
            let idx = (next_u64(&mut seed) as usize) % label_tokens.len();
            buf.push_str(label_tokens[idx]);
        }
        assert_eq!(clean(&buf), ref_clean(&buf), "fuzz clean({buf:?})");
        assert_eq!(clean_quoted(&buf), ref_clean_quoted(&buf), "fuzz clean_quoted({buf:?})");
    }
    for _ in 0usize..1_500 {
        buf.clear();
        let count = (next_u64(&mut seed) % 20) as usize;
        for _ in 0..count {
            let idx = (next_u64(&mut seed) as usize) % stmt_tokens.len();
            buf.push_str(stmt_tokens[idx]);
        }
        assert_eq!(statements(&buf), ref_statements(&buf), "fuzz statements({buf:?})");
    }
}
