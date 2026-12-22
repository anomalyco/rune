//! Keyword table, compile-time hash lookup, case classifier, and SWAR scanner parity tests.

use std::num::NonZeroU8;

use crate::session::LineEnding;
use crate::{HighlightSession, Highlighter, Lang, SessionConfig, SessionPhase, StepBudget, Token};

use super::{
    BUILTIN_CONSTANTS, BUILTIN_TYPES, CONTROL_KEYWORDS, KEYWORDS, KW_COUNT, KW_OFFS, KW_POOL,
    LexCtx, LineState, PLAIN_TAGS, PREPROC_DIRECTIVES, ScanState, TOK_CONSTANT,
    TOK_CONSTANT_BUILTIN, TOK_KEYWORD, TOK_KEYWORD_CONTROL, TOK_TYPE, is_plain_tag, kw_at,
    lex_line_slice, next_line_span, scan, take_scan_ops,
};

fn ref_lookup(word: &str) -> Option<(Token, bool)> {
    if CONTROL_KEYWORDS.contains(word) {
        return Some((TOK_KEYWORD_CONTROL, false));
    }
    if BUILTIN_CONSTANTS.contains(word) {
        return Some((TOK_CONSTANT_BUILTIN, false));
    }
    if KEYWORDS.contains(word) {
        let is_fn_def =
            matches!(word, "def" | "fn" | "fun" | "func" | "function" | "macro" | "proc" | "sub");
        return Some((TOK_KEYWORD, is_fn_def));
    }
    if BUILTIN_TYPES.contains(word) {
        return Some((TOK_TYPE, false));
    }
    None
}

fn ref_is_pascal(wb: &[u8]) -> bool {
    wb.len() >= 2 && wb[0].is_ascii_uppercase() && wb[1..].iter().any(u8::is_ascii_lowercase)
}

fn ref_is_screaming(wb: &[u8]) -> bool {
    wb.len() >= 2
        && wb.iter().all(|&b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && wb.iter().any(u8::is_ascii_uppercase)
}

fn ref_case(wb: &[u8]) -> Option<Token> {
    if ref_is_screaming(wb) {
        Some(TOK_CONSTANT)
    } else if ref_is_pascal(wb) {
        Some(TOK_TYPE)
    } else {
        None
    }
}

fn scalar_next_line_span(bytes: &[u8], from: usize) -> (usize, usize, LineEnding) {
    let mut i = from;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => return (i, i + 1, LineEnding::Lf),
            b'\r' => {
                return if bytes.get(i + 1) == Some(&b'\n') {
                    (i, i + 2, LineEnding::Crlf)
                } else {
                    (i, i + 1, LineEnding::Cr)
                };
            }
            _ => i += 1,
        }
    }
    (bytes.len(), bytes.len(), LineEnding::None)
}

#[test]
fn packed_keyword_sets_are_valid_sorted_and_complete() {
    assert_eq!(KW_OFFS.len(), KW_COUNT + 1);
    assert!(KW_POOL.is_ascii());
    assert_eq!(KW_OFFS[0], 0);
    assert_eq!(usize::from(KW_OFFS[KW_COUNT]), KW_POOL.len());
    for (i, pair) in KW_OFFS.windows(2).enumerate() {
        let a = usize::from(pair[0]);
        let b = usize::from(pair[1]);
        assert!(a < b, "KW_OFFS non-increasing at {i}: {a} >= {b}");
        assert!(KW_POOL.is_char_boundary(a));
        assert!(KW_POOL.is_char_boundary(b));
    }

    let sets = [
        ("PLAIN_TAGS", PLAIN_TAGS, 23usize),
        ("CONTROL_KEYWORDS", CONTROL_KEYWORDS, 34),
        ("BUILTIN_CONSTANTS", BUILTIN_CONSTANTS, 13),
        ("KEYWORDS", KEYWORDS, 144),
        ("BUILTIN_TYPES", BUILTIN_TYPES, 58),
        ("PREPROC_DIRECTIVES", PREPROC_DIRECTIVES, 34),
    ];
    let mut cursor = 0usize;
    for (label, set, expected_len) in sets {
        assert_eq!(set.start, cursor, "{label} start mismatch");
        assert_eq!(set.end - set.start, expected_len, "{label} len mismatch");
        cursor = set.end;
        let items: Vec<&str> = set.iter().collect();
        assert_eq!(items.len(), expected_len);
        for (i, &w) in items.iter().enumerate() {
            assert_eq!(w, kw_at(set.start + i));
            if i > 0 {
                assert!(items[i - 1] < w, "{label} out of order: {:?} >= {w:?}", items[i - 1]);
            }
            assert!(set.contains(w), "{label} missing {w:?}");
        }
        assert!(!set.contains(""), "{label} matched empty");
        assert!(!set.contains("zzzz_not_a_keyword"), "{label} matched sentinel");
    }
    assert_eq!(cursor, KW_COUNT);

    for tag in PLAIN_TAGS.iter() {
        assert!(is_plain_tag(tag), "missing plain tag {tag:?}");
        assert!(is_plain_tag(&tag.to_ascii_uppercase()), "missing upper plain tag {tag:?}");
    }
    assert!(!is_plain_tag("rust"));
}

#[test]
fn kw_hash_matches_all_306_pool_entries_and_mutations() {
    assert_eq!(scan::KW_HASH.len(), 1024);
    assert!(scan::KW_HASH_MAX_PROBE >= 1 && scan::KW_HASH_MAX_PROBE <= 8);

    let occupied = scan::KW_HASH.iter().filter(|&&entry| entry != 0).count();
    assert_eq!(occupied, 249);
    let mut seen = [false; KW_COUNT];
    for &entry in &scan::KW_HASH {
        if entry == 0 {
            continue;
        }
        let idx = (entry >> 3) as usize;
        let tag = entry & 0b111;
        assert!(idx >= CONTROL_KEYWORDS.start && idx < BUILTIN_TYPES.end, "bad idx {idx}");
        assert!(tag >= 1 && tag <= 5, "bad tag {tag}");
        assert!(!seen[idx], "duplicate kw idx {idx}");
        seen[idx] = true;
    }

    let dot_ctx = LexCtx { after_dot: true, ..LexCtx::default() };
    for idx in 0..KW_COUNT {
        let word = kw_at(idx);
        let wb = word.as_bytes();
        let want = ref_lookup(word);
        assert_eq!(scan::lookup_keyword(wb), want, "lookup mismatch for {word:?}");
        let want_ident = want.unwrap_or_else(|| (ref_case(wb).unwrap_or(Token::NONE), false));
        assert_eq!(
            scan::classify_ident(word, wb, wb.len(), LexCtx::default()),
            want_ident,
            "classify mismatch for {word:?}"
        );
        let want_dot = if word == "await" {
            (TOK_KEYWORD_CONTROL, false)
        } else {
            (ref_case(wb).unwrap_or(Token::NONE), false)
        };
        assert_eq!(
            scan::classify_ident(word, wb, wb.len(), dot_ctx),
            want_dot,
            "after_dot mismatch for {word:?}"
        );

        let mutations = [
            format!("{word}x"),
            format!("x{word}"),
            format!("{word}_"),
            word[..word.len() - 1].to_string(),
            word[1..].to_string(),
            word.to_ascii_uppercase(),
        ];
        for cand in &mutations {
            assert_eq!(
                scan::lookup_keyword(cand.as_bytes()),
                ref_lookup(cand),
                "mutation {cand:?} of {word:?}"
            );
        }
        for pos in 0..wb.len() {
            for replacement in [b'z', b'0', b'_'] {
                let mut mutated = wb.to_vec();
                mutated[pos] = replacement;
                if let Ok(text) = std::str::from_utf8(&mutated) {
                    assert_eq!(scan::lookup_keyword(&mutated), ref_lookup(text), "mut {text:?}");
                }
            }
        }
    }

    assert_eq!(scan::lookup_keyword(b""), None);
    for b in [b'a', b'f', b'i', b'z', b'A', b'Z', b'_'] {
        assert_eq!(scan::lookup_keyword(&[b]), None);
    }
    assert_eq!(scan::lookup_keyword(b"fallthroughs"), None);
    assert_eq!(scan::lookup_keyword(b"restructuredtext"), None);
    assert_eq!(scan::lookup_keyword(b"no_bounds_check"), None);
}

#[test]
fn classify_ident_case_matches_reference_rules() {
    let starts = [b'a', b'z', b'A', b'Z', b'_'];
    let conts = [b'a', b'z', b'A', b'Z', b'0', b'9', b'_'];
    for a in starts {
        assert_eq!(scan::classify_ident_case(&[a]), ref_case(&[a]));
        for b in conts {
            let pair = [a, b];
            assert_eq!(scan::classify_ident_case(&pair), ref_case(&pair));
            for c in conts {
                let triple = [a, b, c];
                assert_eq!(scan::classify_ident_case(&triple), ref_case(&triple));
            }
        }
    }
    let edges = [
        "",
        "A",
        "_",
        "__",
        "___",
        "_0",
        "_A",
        "A0",
        "A_",
        "FOO",
        "FOO_BAR",
        "_FOO",
        "Foo",
        "_Foo",
        "FooBar",
        "fooBar",
        "FOO_2_BAR",
        "F\u{00e9}",
        "A_\u{00e9}",
        "FOO_\u{00e9}",
        "Foo_\u{00e9}",
        "_\u{00c9}",
        "_\u{00e9}",
    ];
    for word in edges {
        assert_eq!(
            scan::classify_ident_case(word.as_bytes()),
            ref_case(word.as_bytes()),
            "edge {word:?}"
        );
    }
}

#[test]
fn swar_eq_byte_and_ident_mask_are_carry_free() {
    let targets = [0x00u8, b'\n', b'\r', b'"', b'\'', b'`', b'\\', b'/', b'*', b'_', 0x7f, 0x80, 0xff];
    for target in targets {
        for byte in 0u8..=255 {
            for lane in 0..8usize {
                let w = u64::from(byte) << (lane * 8);
                let mask = scan::eq_byte(w, target);
                for k in 0..8usize {
                    let lane_byte = if k == lane { byte } else { 0 };
                    let hit = ((mask >> (k * 8)) & 0x80) != 0;
                    assert_eq!(hit, lane_byte == target, "target={target} byte={byte} lane={lane} k={k}");
                }
            }
        }
    }
    for a in 0u8..=255 {
        for b in 0u8..=255 {
            let w = u64::from(a) | (u64::from(b) << 8);
            let eq = scan::eq_byte(w, b'_');
            assert_eq!((eq & 0x80) != 0, a == b'_', "pair ({a}, {b}) lane 0");
            assert_eq!((eq & 0x8000) != 0, b == b'_', "pair ({a}, {b}) lane 1");
            let id = scan::non_ascii_ident_mask(w);
            assert_eq!((id & 0x80) != 0, !scan::is_ascii_ident_continue(a));
            assert_eq!((id & 0x8000) != 0, !scan::is_ascii_ident_continue(b));
        }
    }
    // Guard against Mycroft borrow false positives on adjacent `('_' = 0x5f, '^' = 0x5e)`.
    for k in 0..7usize {
        let mut arr = [b'a'; 8];
        arr[k] = b'_';
        arr[k + 1] = b'^';
        let w = u64::from_le_bytes(arr);
        assert_eq!(scan::eq_byte(w, b'_'), 0x80u64 << (k * 8));
        assert_eq!(scan::non_ascii_ident_mask(w), 0x80u64 << ((k + 1) * 8));
        assert_eq!(scan::skip_ascii_ident_tail(&arr), k + 1);
    }
}

#[test]
fn swar_scanners_match_scalar_across_alignments_and_utf8() {
    for len in 0..=64usize {
        let mut buf = vec![b'x'; len];
        assert_eq!(next_line_span(&buf, len), (len, len, LineEnding::None));
        assert_eq!(next_line_span(&buf, len + 5), (len, len, LineEnding::None));
        for from in 0..=len.min(8) {
            assert_eq!(next_line_span(&buf, from), scalar_next_line_span(&buf, from));
        }
        for pos in 0..len {
            for marker in [b'\n', b'\r', 0x8a, 0x8d, 0xff] {
                buf[pos] = marker;
                let from = pos % 8;
                if from <= len {
                    assert_eq!(next_line_span(&buf, from), scalar_next_line_span(&buf, from));
                }
                if marker == b'\r' && pos + 1 < len {
                    buf[pos + 1] = b'\n';
                    assert_eq!(next_line_span(&buf, 0), scalar_next_line_span(&buf, 0));
                    buf[pos + 1] = b'x';
                }
                buf[pos] = b'x';
            }
        }
        for (a, b) in [(b'"', b'\\'), (b'/', b'*'), (b'\\', b'\''), (b'\\', b'`')] {
            assert_eq!(scan::skip_ascii_except2(&buf, a, b), len);
            for pos in 0..len {
                for stop in [a, b, 0x80, 0xc3, 0xff] {
                    buf[pos] = stop;
                    assert_eq!(scan::skip_ascii_except2(&buf, a, b), pos);
                    buf[pos] = b'x';
                }
            }
        }
        buf.fill(b'_');
        assert_eq!(scan::skip_ascii_ident_tail(&buf), len);
        for pos in 0..len {
            for stop in [b'^', b'-', b' ', b'/', b':', b'@', b'[', b'`', b'{', 0x00, 0x7f, 0x80, 0xff] {
                buf[pos] = stop;
                assert_eq!(scan::skip_ascii_ident_tail(&buf), pos);
                buf[pos] = b'_';
            }
        }
    }

    for n in 0..=32usize {
        let prefix = format!("a{}", "b".repeat(n));
        let with_xid = format!("{prefix}\u{00e9}_tail123456789!end");
        let want_xid = prefix.len() + "\u{00e9}_tail123456789".len();
        assert_eq!(scan::scan_ascii_or_unicode_ident(&with_xid, 0), want_xid);
        assert_eq!(scan::scan_ident_from(&with_xid, 1), want_xid);

        let with_dash = format!("{prefix}\u{2014}dash");
        assert_eq!(scan::scan_ascii_or_unicode_ident(&with_dash, 0), prefix.len());

        let with_caret = format!("{prefix}_^tail");
        assert_eq!(scan::scan_ascii_or_unicode_ident(&with_caret, 0), prefix.len() + 1);
    }
}

#[test]
fn step_budget_one_byte_and_varied_preemption_parity() {
    let long = "abcd_0123".repeat(12);
    let samples = [
        format!("let s = \"{long}\\\"esc\\\\\\u{{1F600}}caf\u{00e9}{long}\";"),
        format!("let u = \"{long}unclosed"),
        format!("let m = \"\"\"{long}'`\"\"\\\nline2\r\nline3\rcaf\u{00e9}\"\"\";"),
        format!("let t = '''{long}\"`''\\nnext\r\ncaf\u{00e9}''';"),
        format!("let b = `{long}\"'\\\\next\ncaf\u{00e9}`;"),
        format!("/* {long} /* /** doc */ / * /*/ caf\u{00e9} */ {long} */ let x = 1;"),
        format!("fn {long}(){{ return foo.await + foo.type + foo.None + _FOO + FooBar + {long}_^1; }}"),
    ];

    let mut highlighter = Highlighter::new();
    for src in &samples {
        let want = highlighter.highlight(Lang::AUTO, src);
        for budget_bytes in [1usize, 2, 3, 7, 8, 9, 16, 31, 64] {
            let mut session = HighlightSession::with_config(
                Lang::AUTO,
                src,
                SessionConfig::new().with_max_line_bytes(None),
            );
            let mut steps = 0usize;
            while session.is_pending() {
                let res = session.step(0..session.line_count(), StepBudget::new(1, budget_bytes));
                assert_eq!(res.pending, session.is_pending());
                steps += 1;
                assert!(steps <= src.len() * 4 + 32, "stalled for budget={budget_bytes}");
            }
            assert_eq!(
                session.doc_tokens_in_lines(0..session.line_count()),
                want,
                "parity mismatch for budget={budget_bytes}"
            );
        }
    }

    let mid_cases = [
        "\"abcdefghijklmnopqrstuvwxyz0123456789\"",
        "\"\"\"abcdefghijklmnopqrstuvwxyz0123456789\"\"\"",
        "`abcdefghijklmnopqrstuvwxyz0123456789`",
        "/* abcdefghijklmnopqrstuvwxyz0123456789 */",
    ];
    for src in mid_cases {
        let mut session = HighlightSession::with_config(
            Lang::AUTO,
            src,
            SessionConfig::new().with_max_line_bytes(None),
        );
        let mut saw_mid = false;
        while session.is_pending() {
            let res = session.step(0..1, StepBudget::new(1, 1));
            assert_eq!(res.pending, session.is_pending());
            if matches!(session.phase(), SessionPhase::Pending { mid_line: true, .. }) {
                saw_mid = true;
            }
        }
        assert!(saw_mid, "expected mid-line preemption for {src}");
    }

    let line = "abcdefghijklmnop\"";
    for lim in 0..=17usize {
        let _cleared = take_scan_ops();
        let (next_i, next_state, _ctx) = lex_line_slice(
            line,
            0,
            ScanState::SingleLineDoubleQuote,
            LexCtx::default(),
            Some(lim),
            None,
        );
        let ops = take_scan_ops();
        if lim == 17 {
            assert_eq!((next_i, next_state, ops), (17, ScanState::Line(LineState::Normal), 1));
        } else {
            let expected_i = lim.max(1);
            assert_eq!((next_i, next_state, ops), (expected_i, ScanState::SingleLineDoubleQuote, 2));
        }
    }

    let _cleared = take_scan_ops();
    let (utf_i, utf_state, _ctx) = lex_line_slice(
        "a\u{00e9}bc",
        0,
        ScanState::SingleLineDoubleQuote,
        LexCtx::default(),
        Some(2),
        None,
    );
    assert_eq!((utf_i, utf_state, take_scan_ops()), (3, ScanState::SingleLineDoubleQuote, 2));

    let one = NonZeroU8::new(1).unwrap();
    let two = NonZeroU8::new(2).unwrap();
    let _cleared = take_scan_ops();
    let (cmt_i, cmt_state, _ctx) = lex_line_slice(
        "/*",
        0,
        ScanState::Line(LineState::BlockComment { depth: one, doc: false }),
        LexCtx::default(),
        Some(1),
        None,
    );
    assert_eq!(
        (cmt_i, cmt_state, take_scan_ops()),
        (2, ScanState::Line(LineState::BlockComment { depth: two, doc: false }), 1)
    );
}
