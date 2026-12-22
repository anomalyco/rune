//! Alignment, boundary, parity, and scratch-reuse tests for inline SWAR scanners and label pooling.

use alloc::borrow::Cow;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::ops::Range;

use crate::Parser;
use crate::blocks::SpanLine;
use crate::event::{Event, LinkDef, LinkType, ReferenceDefinitions, Tag, TagEnd};
use crate::options::Options;
use crate::util::{
    MAX_LABEL_CHARS, find_byte, find_byte2, find_line_ending, normalize_label, normalize_label_into,
};

use super::links::{extract_footnote_label, is_valid_raw_label, parse_link_label};
use super::scan::{BacktickIndex, FailCache, scan_math};
use super::segmap::SegMap;
use super::{
    InlineCtx, InlineScratch, default_ref_budget, normalize_code_span, parse_inline, parse_lines,
};

fn parse_line<'a>(
    src: &'a str,
    options: Options,
    refdefs: &ReferenceDefinitions<'a>,
    footnotes: &BTreeSet<String>,
    scratch: &mut InlineScratch<'a>,
) -> Vec<(Event<'a>, Range<usize>)> {
    let mut ctx = InlineCtx {
        options,
        refdefs,
        footnotes,
        ref_budget: default_ref_budget(src.len()),
    };
    let line = SpanLine {
        start: 0,
        end: src.len(),
        nl_end: src.len(),
    };
    let mut out = Vec::new();
    parse_lines(src, &[line], &mut ctx, scratch, &mut out);
    out
}

fn push_prefix<'a>(out: &mut Vec<(Event<'a>, Range<usize>)>, prefix: &'a str) {
    if !prefix.is_empty() {
        out.push((Event::Text(Cow::Borrowed(prefix)), 0..prefix.len()));
    }
}

#[test]
fn swar_find_byte_and_find_byte2_alignments_and_carry_isolation() {
    assert_eq!(find_byte(b"", b'`'), None);
    assert_eq!(find_byte2(b"", b'$', b'\\'), None);
    assert_eq!(find_line_ending(b""), 0);

    // Adjacent 0x00/0x01/0x7F/0x80/0xFE/0xFF lanes must not leak carries into neighbors.
    let noisy = [
        0x00u8, 0x01, 0x7F, 0x80, 0xFE, 0xFF, 0x20, 0x7E, 0x81, 0xFF, 0x00, 0x02, 0x24, 0x5C, 0x60,
        0x2E, 0x2D,
    ];
    for needle in [0x00u8, 0x01, 0x7F, 0x80, 0xFE, 0xFF, b'$', b'\\', b'`', b'x'] {
        assert_eq!(find_byte(&noisy, needle), noisy.iter().position(|&b| b == needle));
    }
    for (a, b) in [(b'$', b'\\'), (b'.', b'-'), (b'\n', 0u8), (0xFFu8, 0x01u8)] {
        assert_eq!(find_byte2(&noisy, a, b), noisy.iter().position(|&x| x == a || x == b));
    }

    for len in 0usize..=24 {
        for pos in 0..=len {
            let mut buf = vec![b'a'; len];
            if pos < len {
                for (byte, kind) in [(b'`', 0u8), (b'$', 1), (b'\\', 1), (b'\n', 2), (b'\r', 2)] {
                    buf[pos] = byte;
                    match kind {
                        0 => assert_eq!(find_byte(&buf, b'`'), Some(pos)),
                        1 => assert_eq!(find_byte2(&buf, b'$', b'\\'), Some(pos)),
                        _ => assert_eq!(find_line_ending(&buf), pos),
                    }
                }
            } else {
                assert_eq!(find_byte(&buf, b'`'), None);
                assert_eq!(find_byte2(&buf, b'$', b'\\'), None);
                assert_eq!(find_line_ending(&buf), len);
            }
        }
    }

    let mut both = [b'x'; 24];
    both[15] = b'\\';
    both[7] = b'$';
    assert_eq!(find_byte2(&both, b'$', b'\\'), Some(7));
    both[7] = b'x';
    both[8] = b'\\';
    assert_eq!(find_byte2(&both, b'$', b'\\'), Some(8));
}

#[test]
fn backtick_find_close_alignments_overflow_and_parse_parity() {
    let refdefs = ReferenceDefinitions::new();
    for pad in 0usize..=24 {
        let prefix = "p".repeat(pad);
        let body = "c".repeat(pad.max(1));
        for ticks in 1usize..=3 {
            let fence = "`".repeat(ticks);
            let src = format!("{prefix}{fence}{body}{fence}z");
            let open_end = pad + ticks;
            let close_start = open_end + body.len();
            let close_end = close_start + ticks;

            let mut idx = BacktickIndex::default();
            assert_eq!(idx.find_close(src.as_bytes(), open_end, ticks), Some((close_start, close_end)));
            assert_eq!(idx.find_close(src.as_bytes(), close_end, ticks), None);

            let mut expected = Vec::new();
            push_prefix(&mut expected, &prefix);
            expected.push((Event::Code(Cow::Borrowed(body.as_str())), pad..close_end));
            expected.push((Event::Text(Cow::Borrowed("z")), close_end..src.len()));
            assert_eq!(parse_inline(&src, Options::empty(), &refdefs), expected);
        }

        // Exercise overflow (> 32 backticks) with an interleaved smaller run.
        let big = "`".repeat(33);
        let src = format!("{prefix}{big}ab``{body}{big}!");
        let open_end = pad + 33;
        let close_start = open_end + 4 + body.len();
        let mut idx = BacktickIndex::default();
        assert_eq!(idx.find_close(src.as_bytes(), open_end, 33), Some((close_start, close_start + 33)));
        assert_eq!(idx.find_close(src.as_bytes(), close_start + 33, 33), None);
        idx.clear();
        assert!(idx.is_clean());
    }
}

#[test]
fn scan_math_alignments_escapes_and_cache_bounds() {
    let refdefs = ReferenceDefinitions::new();
    for pad in 0usize..=24 {
        let pre = "a".repeat(pad);
        let inner = "x".repeat(pad.max(1));

        let inline_src = format!("{pre}${inner}$q");
        let close = pad + 1 + inner.len();
        let mut cache = FailCache::default();
        assert_eq!(scan_math(&inline_src, pad, inline_src.len(), &mut cache), Some((false, pad + 1, close, close + 1)));
        let mut expected = Vec::new();
        push_prefix(&mut expected, &pre);
        expected.push((Event::InlineMath(Cow::Borrowed(inner.as_str())), pad..close + 1));
        expected.push((Event::Text(Cow::Borrowed("q")), close + 1..inline_src.len()));
        assert_eq!(parse_inline(&inline_src, Options::ENABLE_MATH, &refdefs), expected);

        let disp_src = format!("{pre}$${inner}$$q");
        let dclose = pad + 2 + inner.len();
        let mut dcache = FailCache::default();
        assert_eq!(scan_math(&disp_src, pad, disp_src.len(), &mut dcache), Some((true, pad + 2, dclose, dclose + 2)));
        let mut dexpected = Vec::new();
        push_prefix(&mut dexpected, &pre);
        dexpected.push((Event::DisplayMath(Cow::Borrowed(inner.as_str())), pad..dclose + 2));
        dexpected.push((Event::Text(Cow::Borrowed("q")), dclose + 2..disp_src.len()));
        assert_eq!(parse_inline(&disp_src, Options::ENABLE_MATH, &refdefs), dexpected);
    }

    let mut cache = FailCache::default();
    assert_eq!(scan_math("$$$$", 0, 4, &mut cache), Some((true, 2, 2, 4)));
    assert_eq!(scan_math("$a\\$b$", 0, 6, &mut cache), Some((false, 1, 5, 6)));
    assert_eq!(scan_math("$a\\\\$", 0, 5, &mut cache), Some((false, 1, 4, 5)));
    assert_eq!(scan_math("$$a\\$b$$", 0, 8, &mut cache), Some((true, 2, 6, 8)));
    assert_eq!(scan_math("$$a\\é$$", 0, 8, &mut cache), Some((true, 2, 6, 8)));
    assert_eq!(scan_math("$a\\é$", 0, 6, &mut cache), Some((false, 1, 5, 6)));
    assert_eq!(scan_math("$a $", 0, 4, &mut cache), None);
    assert_eq!(cache.no_single_dollar, 0);

    // Trailing `\$` inside display math advances `i` to `end` (`> end - 1`) without panicking.
    let mut c2 = FailCache::default();
    assert_eq!(scan_math("$$a\\$", 0, 5, &mut c2), None);
    assert_eq!(c2.no_double_dollar, 5);
    assert_eq!(scan_math("$$a\\$", 0, 5, &mut c2), None);

    let mut c3 = FailCache::default();
    assert_eq!(scan_math("$$a$b", 0, 5, &mut c3), None);
    assert_eq!(c3.no_double_dollar, 2);

    let mut c4 = FailCache::default();
    assert_eq!(scan_math("$a\\", 0, 3, &mut c4), None);
    assert_eq!(c4.no_single_dollar, 3);
}

#[test]
fn smart_punctuation_alignments_and_runs() {
    let refdefs = ReferenceDefinitions::new();
    let opts = Options::ENABLE_SMART_PUNCTUATION;
    for pad in 0usize..=24 {
        let pre = "w".repeat(pad);

        for (raw, glyph, glyph_len, tail) in [
            ("....z", "\u{2026}", 3usize, ".z"),
            ("--z", "\u{2013}", 2, "z"),
            ("---z", "\u{2014}", 3, "z"),
        ] {
            let src = format!("{pre}{raw}");
            let mut expected = Vec::new();
            push_prefix(&mut expected, &pre);
            expected.push((Event::Text(Cow::Borrowed(glyph)), pad..pad + glyph_len));
            expected.push((Event::Text(Cow::Borrowed(tail)), pad + glyph_len..src.len()));
            assert_eq!(parse_inline(&src, opts, &refdefs), expected);
        }

        let plain = format!("{pre}.-..z");
        assert_eq!(
            parse_inline(&plain, opts, &refdefs),
            vec![(Event::Text(Cow::Borrowed(plain.as_str())), 0..plain.len())]
        );
    }

    assert_eq!(
        parse_inline("-----", opts, &refdefs),
        vec![
            (Event::Text(Cow::Borrowed("\u{2014}")), 0..3),
            (Event::Text(Cow::Borrowed("\u{2013}")), 3..5),
        ]
    );
    assert_eq!(
        parse_inline("-------", opts, &refdefs),
        vec![
            (Event::Text(Cow::Borrowed("\u{2014}")), 0..3),
            (Event::Text(Cow::Borrowed("\u{2013}")), 3..5),
            (Event::Text(Cow::Borrowed("\u{2013}")), 5..7),
        ]
    );
}

#[test]
fn normalize_code_span_alignments_nul_and_multiline() {
    let cases = [
        ("", "", true),
        (" ", " ", true),
        ("  ", "  ", true),
        ("   ", "   ", true),
        (" a ", "a", true),
        ("  a  ", " a ", true),
        ("\n", " ", false),
        ("\n\n", "  ", false),
        ("\na\n", "a", false),
        ("\n\x00\n", "\u{FFFD}", false),
        ("a\nb\x00c", "a b\u{FFFD}c", false),
        ("é\n🦀\x00", "é 🦀\u{FFFD}", false),
    ];
    for (raw, expected, is_borrowed) in cases {
        let segs = SegMap::from_borrowed(raw, 0, raw.len());
        let got = normalize_code_span(&segs, 0, raw.len());
        assert_eq!(got.as_ref(), expected, "raw={raw:?}");
        assert_eq!(matches!(got, Cow::Borrowed(_)), is_borrowed, "raw={raw:?}");
    }

    let refdefs = ReferenceDefinitions::new();
    for pad in 0usize..=24 {
        let pre = "m".repeat(pad);
        let src = format!("`{pre}\n{pre}\x00{pre}`");
        let expected = format!("{pre} {pre}\u{FFFD}{pre}");
        assert_eq!(
            parse_inline(&src, Options::empty(), &refdefs),
            vec![(Event::Code(Cow::Owned(expected)), 0..src.len())]
        );

        let body = "m".repeat(pad.max(1));
        let clean = format!("`{body}`");
        assert_eq!(
            parse_inline(&clean, Options::empty(), &refdefs),
            vec![(Event::Code(Cow::Borrowed(body.as_str())), 0..clean.len())]
        );
    }
}

#[test]
fn label_scanners_ascii_fast_path_and_999_char_boundary() {
    for unit in ["a", "é", "あ", "🦀"] {
        let ok = unit.repeat(MAX_LABEL_CHARS);
        let too_long = format!("{ok}{unit}");
        assert!(is_valid_raw_label(&ok));
        assert!(!is_valid_raw_label(&too_long));

        let bracket_ok = format!("[{ok}]");
        let mut cache = FailCache::default();
        assert_eq!(
            parse_link_label(&bracket_ok, 0, bracket_ok.len(), &mut cache),
            Some((1, 1 + ok.len(), bracket_ok.len()))
        );
        let bracket_long = format!("[{too_long}]");
        assert_eq!(parse_link_label(&bracket_long, 0, bracket_long.len(), &mut cache), None);
        assert_eq!(cache.no_close_bracket, 0);

        let fn_ok = format!("^{ok}");
        let fn_long = format!("^{too_long}");
        assert_eq!(extract_footnote_label(&fn_ok), Some(ok.as_str()));
        assert_eq!(extract_footnote_label(&fn_long), None);
    }

    // Escaped ASCII punctuation counts as 2 chars; non-punctuation backslash counts as 1.
    let pad997 = format!("{}\\[", "a".repeat(MAX_LABEL_CHARS - 2));
    let pad998 = format!("{}\\[", "a".repeat(MAX_LABEL_CHARS - 1));
    assert!(is_valid_raw_label(&pad997));
    assert!(!is_valid_raw_label(&pad998));
    assert!(is_valid_raw_label("a\\b\\"));
    assert!(!is_valid_raw_label("a[b"));
    assert!(!is_valid_raw_label("a]b"));

    assert_eq!(extract_footnote_label(""), None);
    assert_eq!(extract_footnote_label("^"), None);
    for bad in [' ', '\t', '\n', '\r', '[', ']', '^'] {
        assert_eq!(extract_footnote_label(&format!("^ab{bad}cd")), None);
    }
    assert_eq!(extract_footnote_label("^a\\b\x0Bc\x0Cd"), Some("a\\b\x0Bc\x0Cd"));

    let mut unclosed = FailCache::default();
    assert_eq!(parse_link_label("[abc", 0, 4, &mut unclosed), None);
    assert_eq!(unclosed.no_close_bracket, 4);
}

#[test]
fn normalize_label_into_parity_and_bracket_scratch_reuse() {
    let mut buf = String::new();
    let samples = [
        ("", None),
        (" \t\n\r\x0B\x0C", None),
        ("  Foo \t\n  BAR  ", Some("foo bar")),
        ("Straße \u{0130} \u{0390}", Some("strasse i\u{0307} \u{03B9}\u{0308}\u{0301}")),
        ("\u{13F8} \u{AB70}", Some("\u{13F0} \u{13A0}")),
    ];
    for (sample, expected) in samples {
        assert_eq!(normalize_label(sample).as_deref(), expected, "sample={sample:?}");
        assert_eq!(normalize_label_into(sample, &mut buf), expected.is_some());
        assert_eq!(buf.as_str(), expected.unwrap_or(""));
    }

    // Over-length labels (> 999 * 4 bytes) fail without allocating; 1,000 ASCII chars clear `fresh`.
    let huge = "x".repeat(MAX_LABEL_CHARS * 4 + 16);
    let mut fresh = String::new();
    assert!(!normalize_label_into(&huge, &mut fresh));
    assert!(fresh.is_empty() && fresh.capacity() == 0);
    assert_eq!(normalize_label(&huge), None);
    assert!(!normalize_label_into(&"z".repeat(MAX_LABEL_CHARS + 1), &mut fresh));
    assert!(fresh.is_empty());

    // Empty refdefs & footnotes skip normalization while keeping inline links intact.
    let empty_refs = ReferenceDefinitions::new();
    let empty_fns = BTreeSet::new();
    let mut empty_scratch = InlineScratch::default();
    let literal = "[foo] [a][b] [a][] [^fn] ![alt]";
    assert_eq!(
        parse_line(literal, Options::all(), &empty_refs, &empty_fns, &mut empty_scratch),
        vec![(Event::Text(Cow::Borrowed(literal)), 0..literal.len())]
    );
    let inline = "[outer [go](https://x.test)]";
    assert_eq!(
        parse_line(inline, Options::all(), &empty_refs, &empty_fns, &mut empty_scratch),
        vec![
            (Event::Text(Cow::Borrowed("[outer ")), 0..7),
            (
                Event::Start(Tag::Link {
                    link_type: LinkType::Inline,
                    dest_url: Cow::Borrowed("https://x.test"),
                    title: Cow::Borrowed(""),
                    id: Cow::Borrowed(""),
                }),
                7..27,
            ),
            (Event::Text(Cow::Borrowed("go")), 8..10),
            (Event::End(TagEnd::Link), 7..27),
            (Event::Text(Cow::Borrowed("]")), 27..28),
        ]
    );
    assert_eq!(empty_scratch.parse.label_buf.capacity(), 0);

    // Populated refdefs & footnotes resolve accurately and reuse `scratch.parse.label_buf`.
    let mut refs = ReferenceDefinitions::new();
    for (k, url) in [
        ("long reference label name for buffer reuse", "https://long.test"),
        ("alpha beta", "https://alpha.test"),
        ("^fallback", "https://fb.test"),
        ("t", "https://t.test"),
    ] {
        assert!(refs.insert(k, LinkDef { dest: Cow::Borrowed(url), title: None, span: 0..0 }));
    }
    let mut fns = BTreeSet::new();
    assert!(fns.insert("note1".to_string()));

    let mut scratch = InlineScratch::default();
    let warm = "[Long   Reference   Label   Name   For   Buffer   Reuse]";
    let warm_events = parse_line(warm, Options::all(), &refs, &fns, &mut scratch);
    assert!(matches!(
        warm_events.first(),
        Some((Event::Start(Tag::Link { link_type: LinkType::Shortcut, .. }), r)) if *r == (0..warm.len())
    ));
    let warmed = (scratch.parse.label_buf.as_ptr().addr(), scratch.parse.label_buf.capacity());
    assert!(warmed.1 >= warm.len() - 2);

    let follow = "[t][ALPHA beta] [Alpha Beta][] [t][miss] [^Note1] [^Note1](https://u.test) [^fallback] ![p][alpha beta]";
    let evs = parse_line(follow, Options::all(), &refs, &fns, &mut scratch);
    assert_eq!((scratch.parse.label_buf.as_ptr().addr(), scratch.parse.label_buf.capacity()), warmed);
    for (kind, url) in [
        (LinkType::Reference, "https://alpha.test"),
        (LinkType::Collapsed, "https://alpha.test"),
        (LinkType::Shortcut, "https://fb.test"),
        (LinkType::Inline, "https://u.test"),
    ] {
        assert!(evs.iter().any(|(e, _)| matches!(
            e, Event::Start(Tag::Link { link_type, dest_url, .. }) if *link_type == kind && dest_url.as_ref() == url
        )));
    }
    // `[t][miss]` must not fall back to shortcut `[t]`.
    assert!(!evs.iter().any(|(e, _)| matches!(
        e, Event::Start(Tag::Link { dest_url, .. }) if dest_url.as_ref() == "https://t.test"
    )));
    assert!(evs.iter().any(|(e, _)| matches!(
        e, Event::Start(Tag::Image { link_type: LinkType::Reference, dest_url, .. }) if dest_url.as_ref() == "https://alpha.test"
    )));
    assert!(evs.contains(&(Event::FootnoteReference(Cow::Borrowed("Note1")), 41..49)));

    let doc = "See [^n] and [k].\n\n[^n]: body\n\n[k]: https://k.test\n";
    let parsed: Vec<_> = Parser::new_ext(doc, Options::ENABLE_FOOTNOTES).into_offset_iter().collect();
    assert!(parsed.contains(&(Event::FootnoteReference(Cow::Borrowed("n")), 4..8)));
    assert!(parsed.iter().any(|(e, r)| matches!(
        e, Event::Start(Tag::Link { link_type: LinkType::Shortcut, dest_url, .. }) if dest_url.as_ref() == "https://k.test"
    ) && *r == (13..16)));
}
