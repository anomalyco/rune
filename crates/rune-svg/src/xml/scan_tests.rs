//! Unit tests for carry-free SWAR XML byte scanning and zero-recheck `XmlScanner` slicing.

use std::borrow::Cow;

use crate::limits::{CompileBudget, SvgError};
use crate::xml::XmlDoc;
use crate::xml::entity::{
    EntityTable, MAX_ENTITY_DEPTH, decode_xml_text, find_byte, find_byte2, find_bytes,
};

use super::{RawAttr, XmlScanner, XmlToken, find_lt_or_amp};

#[derive(Debug, PartialEq, Eq)]
enum Tok {
    Open {
        prefix: String,
        local: String,
        self_closing: bool,
        attrs: Vec<(String, String, String, bool)>,
    },
    Close(String, String),
    Text(String, bool),
}

fn collect_tokens(input: &str, max_bytes: usize) -> Result<Vec<Tok>, SvgError> {
    let mut scanner = XmlScanner::new(input, max_bytes);
    let mut raw_attrs: Vec<RawAttr<'_>> = Vec::new();
    let mut out: Vec<Tok> = Vec::new();
    while let Some(tok) = scanner.next_token(&mut raw_attrs)? {
        match tok {
            XmlToken::OpenTag {
                prefix,
                local,
                self_closing,
            } => {
                let attrs = raw_attrs
                    .iter()
                    .map(|a| {
                        (
                            a.prefix.to_owned(),
                            a.local.to_owned(),
                            a.value.as_ref().to_owned(),
                            matches!(a.value, Cow::Borrowed(_)),
                        )
                    })
                    .collect();
                out.push(Tok::Open {
                    prefix: prefix.to_owned(),
                    local: local.to_owned(),
                    self_closing,
                    attrs,
                });
            }
            XmlToken::CloseTag { prefix, local } => {
                out.push(Tok::Close(prefix.to_owned(), local.to_owned()));
            }
            XmlToken::Text(text) => {
                let borrowed = matches!(text, Cow::Borrowed(_));
                out.push(Tok::Text(text.into_owned(), borrowed));
            }
        }
    }
    Ok(out)
}

#[test]
fn find_byte_offsets_and_carry_free_lanes() {
    assert_eq!(find_byte(b"", b'&'), None);
    assert_eq!(find_byte(b"abcdefg", b'&'), None);
    assert_eq!(find_byte(b"abcdefgh", b'&'), None);

    for &needle in b"&<>\"\0\x7f\x80\xff" {
        for len in 1usize..=20 {
            for pos in 0..len {
                let mut buf = vec![b'a'; len];
                buf[pos] = needle;
                if pos + 2 < len {
                    buf[pos + 2] = needle;
                }
                assert_eq!(find_byte(&buf, needle), Some(pos));
            }
            let absent = vec![b'a'; len];
            assert_eq!(find_byte(&absent, needle), None);
        }
    }

    let edge = b"\x00\x01\x7f\x80\xfe\xff\x00\x80";
    assert_eq!(find_byte(edge, 0x00), Some(0));
    assert_eq!(find_byte(edge, 0x01), Some(1));
    assert_eq!(find_byte(edge, 0x7f), Some(2));
    assert_eq!(find_byte(edge, 0x80), Some(3));
    assert_eq!(find_byte(edge, 0xfe), Some(4));
    assert_eq!(find_byte(edge, 0xff), Some(5));
}

#[test]
fn find_byte2_same_word_ordering_and_boundaries() {
    assert_eq!(find_byte2(b"", b'"', b'&'), (0, false));
    assert_eq!(find_byte2(b"0123456789abcdef", b'"', b'&'), (16, false));
    assert_eq!(find_byte2(b"01234567&9abcdef", b'"', b'&'), (16, true));

    // Same 8-byte word (word 0 and word 1) plus equal stop/mark edge case.
    for word_base in [0usize, 8usize] {
        for mark_pos in 0usize..8 {
            for stop_pos in 0usize..8 {
                let mut buf = [b'x'; 20];
                buf[word_base + mark_pos] = b'&';
                buf[word_base + stop_pos] = b'"';
                assert_eq!(
                    find_byte2(&buf, b'"', b'&'),
                    (word_base + stop_pos, mark_pos < stop_pos),
                );
            }
            let mut same = [b'x'; 16];
            same[word_base + mark_pos] = b'"';
            assert_eq!(find_byte2(&same, b'"', b'"'), (word_base + mark_pos, false));
        }
    }

    // Offsets 0..=16 (word 0, word 1, and tail).
    for pos in 0usize..=16 {
        let mut stop_only = [b'z'; 17];
        stop_only[pos] = b'<';
        assert_eq!(find_byte2(&stop_only, b'<', b'&'), (pos, false));

        let mut mark_only = [b'z'; 17];
        mark_only[pos] = b'&';
        assert_eq!(find_byte2(&mark_only, b'<', b'&'), (17, true));
    }

    // Multibyte UTF-8 and raw CR/LF/TAB/NUL bytes do not trigger false mark hits.
    let utf8_clean = "café naïve — 🚀\r\n\r\t\0\"after&";
    let quote_idx = utf8_clean.find('"').expect("closing quote");
    assert_eq!(
        find_byte2(utf8_clean.as_bytes(), b'"', b'&'),
        (quote_idx, false),
    );
    assert_eq!(find_bytes(b"01234567--x-->tail", b"-->"), Some(11));
    assert_eq!(find_bytes(b"abc]]x]]>end", b"]]>"), Some(6));
    assert_eq!(find_bytes(b"ab?x?>end", b"?>"), Some(4));
    assert_eq!(find_bytes(b"short", b"longer"), None);
    assert_eq!(find_bytes(b"abc", b""), None);
}

#[test]
fn scanner_borrows_clean_path_cdata_comments_pi_and_crlf() {
    let svg = concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
        "<!-- leading comment spanning past eight bytes -->",
        "<!ELEMENT svg ANY>",
        "<svg viewBox=\"0 0 24 24\">",
        "<path d=\"M0 0 L12 12 L24 0 Z\" fill='none' data-note=\"line1\r\nline2\"/>",
        "<![CDATA[a < b & c \"café\"]]>",
        "<text title=\"a &amp; &#65; &#x42;\">hello 🚀\r\n</text>",
        "</svg>",
    );
    let tokens = collect_tokens(svg, 4096).expect("valid SVG");
    assert_eq!(tokens.len(), 7);
    assert_eq!(
        tokens[1],
        Tok::Open {
            prefix: String::new(),
            local: String::from("path"),
            self_closing: true,
            attrs: vec![
                (String::new(), String::from("d"), String::from("M0 0 L12 12 L24 0 Z"), true),
                (String::new(), String::from("fill"), String::from("none"), true),
                (String::new(), String::from("data-note"), String::from("line1\r\nline2"), true),
            ],
        },
    );
    assert_eq!(tokens[2], Tok::Text(String::from("a < b & c \"café\""), true));
    assert_eq!(
        tokens[3],
        Tok::Open {
            prefix: String::new(),
            local: String::from("text"),
            self_closing: false,
            attrs: vec![(String::new(), String::from("title"), String::from("a & A B"), false)],
        },
    );
    assert_eq!(tokens[4], Tok::Text(String::from("hello 🚀\r\n"), true));

    let entities = EntityTable::default();
    let mut expanded = 0usize;
    let preserved = decode_xml_text("a\r\nb\rc\td", &entities, 1024, &mut expanded).unwrap();
    assert_eq!(preserved, "a\r\nb\rc\td");
    assert_eq!(expanded, 0);

    for bad in [
        "<!-- unterminated",
        "<![CDATA[unterminated",
        "<?pi unterminated",
        "<!ELEMENT unterminated",
        "<svg a=\"unterminated>",
    ] {
        assert!(collect_tokens(bad, 1024).is_err(), "expected error for {bad}");
    }
}

#[test]
fn scanner_dtd_entity_expansion_depth_and_budget() {
    let svg = concat!(
        "<!DOCTYPE svg [",
        "<!ENTITY box \"<rect w='10'/>\">",
        "<!ENTITY box \"<ignored/>\">",
        "<!ENTITY label \"café &amp; tea\">",
        "]><svg title=\"&label;\">&box;pre&amp;mid&label;post</svg>",
    );
    let tokens = collect_tokens(svg, 4096).expect("valid DTD entity expansion");
    assert_eq!(
        tokens,
        vec![
            Tok::Open {
                prefix: String::new(),
                local: String::from("svg"),
                self_closing: false,
                attrs: vec![(
                    String::new(),
                    String::from("title"),
                    String::from("café & tea"),
                    false,
                )],
            },
            Tok::Open {
                prefix: String::new(),
                local: String::from("rect"),
                self_closing: true,
                attrs: vec![(String::new(), String::from("w"), String::from("10"), true)],
            },
            Tok::Text(String::from("pre&mid"), false),
            Tok::Text(String::from("café & tea"), false),
            Tok::Text(String::from("post"), true),
            Tok::Close(String::new(), String::from("svg")),
        ],
    );

    let build_chain = |depth: usize| -> String {
        let mut s = String::from("<!DOCTYPE svg [");
        for i in 0..depth {
            if i + 1 == depth {
                s.push_str(&format!("<!ENTITY e{i} \"ok\">"));
            } else {
                s.push_str(&format!("<!ENTITY e{i} \"&e{};\">", i + 1));
            }
        }
        s.push_str("]><svg>&e0;</svg>");
        s
    };

    let at_limit = build_chain(MAX_ENTITY_DEPTH);
    let ok_tokens = collect_tokens(&at_limit, 4096).expect("exact MAX_ENTITY_DEPTH allowed");
    assert!(ok_tokens.contains(&Tok::Text(String::from("ok"), true)));

    let over_limit = build_chain(MAX_ENTITY_DEPTH + 1);
    let depth_err = collect_tokens(&over_limit, 4096).unwrap_err();
    assert!(depth_err.as_str().contains("depth"), "unexpected error: {depth_err}");

    let over_budget = "<!DOCTYPE svg [<!ENTITY big \"0123456789\">]><svg>&big;&big;</svg>";
    let budget_err = collect_tokens(over_budget, 15).unwrap_err();
    assert!(budget_err.as_str().contains("budget"), "unexpected error: {budget_err}");

    // Confirm arena pre-sized `raw_attrs` (8) and `stack` (16) grow cleanly past initial capacity.
    let mut wide_deep = String::from("<svg");
    for i in 0usize..12 {
        wide_deep.push_str(&format!(" a{i}=\"v{i}\""));
    }
    wide_deep.push('>');
    for _ in 0usize..20 {
        wide_deep.push_str("<g>");
    }
    for _ in 0usize..20 {
        wide_deep.push_str("</g>");
    }
    wide_deep.push_str("</svg>");
    let mut budget = CompileBudget::default();
    let doc = XmlDoc::parse(&wide_deep, &mut budget).expect("wide and deep SVG");
    assert_eq!(doc.attr(doc.root, "a11"), Some("v11"));
}

#[test]
fn scanner_repeated_dtd_entities_stay_forward_only() {
    // `find_lt_or_amp` stops strictly at whichever of `<` or `&` occurs first (word 0, word 1, tail).
    assert_eq!(find_lt_or_amp(b""), 0);
    assert_eq!(find_lt_or_amp(b"0123456789abcdefg"), 17);
    assert_eq!(find_lt_or_amp(b"\x00\x25\x27\x3b\x3d\x7f\x80\xa6\xbc\xff"), 10);
    for word_base in [0usize, 8usize] {
        for lt_pos in 0usize..8 {
            for amp_pos in 0usize..8 {
                if lt_pos == amp_pos {
                    continue;
                }
                let mut buf = [b'x'; 20];
                buf[word_base + lt_pos] = b'<';
                buf[word_base + amp_pos] = b'&';
                assert_eq!(find_lt_or_amp(&buf), word_base + lt_pos.min(amp_pos));
            }
        }
    }
    for pos in 0usize..=16 {
        let mut amp = [b'x'; 17];
        amp[pos] = b'&';
        assert_eq!(find_lt_or_amp(&amp), pos);
        let mut lt = [b'x'; 17];
        lt[pos] = b'<';
        assert_eq!(find_lt_or_amp(&lt), pos);
    }

    // Contrast: empty-entities fast path skips straight to `<`, while `find_lt_or_amp` stops at `&`.
    let sample = b"ab&x;&x;<end>";
    assert_eq!(find_lt_or_amp(sample), 2);
    assert_eq!(find_byte2(sample, b'<', b'&'), (8, true));

    // 2,000 consecutive DTD entity references in a single `<text>` node.
    let repeated = format!(
        "<!DOCTYPE svg [<!ENTITY x \"a\">]><svg><text>{}</text></svg>",
        "&x;".repeat(2_000),
    );
    let rep_tokens = collect_tokens(&repeated, 16_384).expect("2,000 DTD entities");
    let mut joined = String::new();
    for tok in rep_tokens {
        if let Tok::Text(text, borrowed) = tok {
            assert!(borrowed);
            joined.push_str(&text);
        }
    }
    assert_eq!(joined, "a".repeat(2_000));

    // Built-in `&amp;` interleaved with DTD `&x;` preserves token boundaries and decoded text.
    let interleaved =
        "<!DOCTYPE svg [<!ENTITY x \"ab\">]><svg><text>0&amp;1&x;2&amp;&x;&amp;3</text></svg>";
    let mix_tokens = collect_tokens(interleaved, 4096).expect("interleaved entities");
    let text_runs: Vec<(String, bool)> = mix_tokens
        .into_iter()
        .filter_map(|tok| match tok {
            Tok::Text(text, borrowed) => Some((text, borrowed)),
            _ => None,
        })
        .collect();
    assert_eq!(
        text_runs,
        vec![
            (String::from("0&1"), false),
            (String::from("ab"), true),
            (String::from("2&"), false),
            (String::from("ab"), true),
            (String::from("&3"), false),
        ],
    );

    // Without DTD declarations, `<text>` with `&amp;` stays one single text token.
    let no_dtd = "<svg><text>0&amp;1&lt;2</text></svg>";
    let no_dtd_tokens = collect_tokens(no_dtd, 1024).expect("built-in entities only");
    assert_eq!(no_dtd_tokens[2], Tok::Text(String::from("0&1<2"), false));
}
