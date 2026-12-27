//! Parity tests comparing the extended ASCII+punct/isolate fast paths against the full analyzer.

#![forbid(unsafe_code)]

use rune_unicode::Script as UnicodeScript;

use super::super::ascii_table::{PUNCT_CHARS, UI_PUNCT_COUNT};
use super::super::break_table::chromium_break_override;
use super::super::unicode::{EmojiSegmentationCategory, Whitespace};
use super::punct::{
    ASCII_PAIR_WB, FLB_COUNT, WB_ASCII_COUNT, chromium_break_override_ascii,
    extend_printable_ascii_tail, fast_ext_lb, scan_printable_ascii_prefix,
};
use super::{
    ASCII_BASE_INFO, ASCII_WB, Analysis, AnalysisMode, Analyzer, BaseDirection, BidiLevel,
    CharInfo, F_GRAPHEME_START, F_SOFT_WRAP, F_WORD_BOUNDARY, LATIN_ASCII_INFO, LineBreakConfig,
    LineBreakStrictness, WB_ALETTER, WB_LF, WB_NUMERIC, WB_OTHER, WordBreakMode, ascii_base_info,
    ascii_is_word_boundary, compute_ascii_base_info, is_plain_ascii_bytes,
};

type InfoTuple = (UnicodeScript, Whitespace, EmojiSegmentationCategory, u16);

fn info_tuples(info: &[CharInfo]) -> Vec<InfoTuple> {
    info.iter().map(|ci| (ci.script, ci.whitespace, ci.emoji_cat, ci.flags)).collect()
}

fn expected_plain_flags(text: &str) -> (bool, bool) {
    if text.is_empty() {
        return (false, false);
    }
    if text.is_ascii() {
        let plain = text.bytes().all(|b| matches!(b, 0x20..=0x7E | b'\r' | b'\n'));
        return (plain, plain);
    }
    let ui_only = text.chars().all(|c| {
        (c.is_ascii() && matches!(c as u8, 0x20..=0x7E | b'\r' | b'\n'))
            || PUNCT_CHARS[..UI_PUNCT_COUNT].contains(&c)
    });
    (false, ui_only)
}

fn assert_parity(
    fast: &mut Analyzer,
    oracle: &mut Analyzer,
    text: &str,
    base_dir: BaseDirection,
    mode: AnalysisMode,
    line_break: LineBreakConfig,
    no_wrap_ranges: &[(usize, usize)],
    expect_fast_hit: bool,
) {
    let mut got = Analysis::default();
    let mut want = Analysis::default();
    let hits_before = fast.fast_punct_hits;
    fast.analyze(text, base_dir, mode, line_break, no_wrap_ranges, &mut got);
    let hit = fast.fast_punct_hits - hits_before;
    assert_eq!(
        hit,
        usize::from(expect_fast_hit),
        "fast-path hit mismatch for text={text:?} dir={base_dir:?} mode={mode:?} lb={line_break:?}",
    );

    if text.is_empty() {
        if !mode.byte_order_ltr && base_dir == BaseDirection::Rtl {
            want.paragraph_level = BidiLevel::new(1);
        }
    } else if mode.no_wrap {
        oracle.analyze_no_wrap(text, base_dir, mode.byte_order_ltr, None, &mut want);
    } else {
        oracle.analyze_full_with(
            text,
            0,
            base_dir,
            mode.byte_order_ltr,
            line_break,
            no_wrap_ranges,
            &mut want,
            &mut |_, _, _| false,
        );
    }

    let (exp_ascii, exp_ui_punct) = expected_plain_flags(text);
    assert_eq!(got.is_plain_ascii, exp_ascii, "is_plain_ascii for text={text:?}");
    assert_eq!(
        got.is_plain_ascii_or_ui_punct, exp_ui_punct,
        "is_plain_ascii_or_ui_punct for text={text:?}",
    );
    assert_eq!(got.analyzed_text_len(), Some(text.len()), "analyzed_text_len for text={text:?}");
    assert_eq!(
        info_tuples(&got.info),
        info_tuples(&want.info),
        "info mismatch for text={text:?} dir={base_dir:?} mode={mode:?} lb={line_break:?} nw={no_wrap_ranges:?}",
    );
    assert_eq!(
        got.levels, want.levels,
        "levels mismatch for text={text:?} dir={base_dir:?} mode={mode:?}",
    );
    assert_eq!(
        got.paragraph_level, want.paragraph_level,
        "paragraph_level mismatch for text={text:?} dir={base_dir:?} mode={mode:?}",
    );
    assert_eq!(
        got.para_levels, want.para_levels,
        "para_levels mismatch for text={text:?} dir={base_dir:?} mode={mode:?}",
    );
    assert_eq!(
        got.para_byte_levels, want.para_byte_levels,
        "para_byte_levels mismatch for text={text:?} dir={base_dir:?} mode={mode:?}",
    );
}

#[test]
fn extended_scalars_and_edge_cases_match_full_oracle() {
    let mut fast = Analyzer::new();
    let mut oracle = Analyzer::new();

    let samples: &[&str] = &[
        "\u{202f}",
        "\u{200b}",
        "\u{2066}",
        "\u{2069}",
        "\u{202f}\u{200b}\u{2066}\u{2069}",
        // Unpaired PDI and unclosed LRI.
        "a\u{2069}b",
        "\u{2069}\u{2069}   ",
        "\u{2066}a",
        "\u{2066}\u{2066}a",
        "\u{2066}a\u{2069}\u{2069}b",
        "\u{2066}a \u{2069}\u{2066}b",
        // ZWSP (BN / X9) re-inheritance and L1 trailing reset across \r, \n, \r\n, EOF.
        "\u{2066}\u{200b}a\u{2069}",
        "\u{2066}a   \u{2069}",
        "\u{2066}a\u{200b}   \n",
        "\u{2066}a \u{200b} \r\n",
        "\u{2066}a\u{202f} \r",
        "\u{2066}\u{200b}   ",
        "\u{200b}   \r\u{2066}a\u{2069}",
        "\u{2066}a \u{200b}\u{2069}",
        "\u{2066}a\u{2069}\nb",
        "\r\u{2066}\n",
        "\r\u{200b}\n",
        "\u{202f}\u{202f}\u{2066}123\u{2069}\u{202f}\u{202f}",
        // WB4 / WB3d / WB13a-b (ExtendNumLet).
        " \u{2066} ",
        "  \u{2066}  ",
        " \u{2066}  ",
        "\u{2066}  ",
        "a.\u{2066}b",
        "a.\u{2066}!",
        "a.\u{2066}",
        "a\u{2066}.\u{2066}b",
        "1\u{2066}.\u{2066}2",
        "a'\u{2066}b",
        "a:\u{2066}b",
        "a\u{00b7}\u{2066}b",
        "a\u{202f}b",
        "\u{202f}\u{2066}123\u{2069}\u{202f}",
        // LB7..LB31 including LB20a, LB22 Loose, LB25, LB30, and lazy fallback pairs.
        "a-\u{2066}b",
        " -\u{2066}b",
        "a-\u{2066}1",
        "-\u{2066}\u{202f}",
        "|\u{202f}",
        "\u{2013}\u{202f}",
        "$(\u{2066}1)",
        "$(\u{2066}.1)",
        "$(\u{2066}a)",
        "$\u{2066}(1)",
        "$\u{2066}(.1)",
        "$\u{2066}(a)",
        "\u{200b}\u{202f}",
        "\u{200b}\u{200b}",
        "\u{200b}\u{2066}a",
        "\u{2026}\u{2066}\u{2026}",
        "\u{2014}\u{2066}\u{2014}",
        " \u{2066}1.0\u{2069}:",
        "(\u{200b}\u{2066}\u{202f}x\u{202f}\u{2069}\u{200b})",
        "a/\u{2066}b",
        "a.\u{2066}2",
        "a)\u{2066}%",
        "1)\u{2066}%",
        "\u{2018}\u{2066}a\u{2069}\u{2019}",
        // UI punct 0..10 only stays on fast path with `is_plain_ascii_or_ui_punct == true`.
        "a \u{00b7} b \u{2014} c\u{2026}",
    ];

    for &text in samples {
        for base_dir in [BaseDirection::Ltr, BaseDirection::Auto, BaseDirection::Rtl] {
            for byte_order_ltr in [false, true] {
                for no_wrap in [false, true] {
                    let mode = AnalysisMode { byte_order_ltr, no_wrap };
                    assert_parity(
                        &mut fast,
                        &mut oracle,
                        text,
                        base_dir,
                        mode,
                        LineBreakConfig::default(),
                        &[],
                        true,
                    );
                }
            }
        }
        for strictness in [
            LineBreakStrictness::Strict,
            LineBreakStrictness::Normal,
            LineBreakStrictness::Loose,
            LineBreakStrictness::Anywhere,
        ] {
            for word_break in [WordBreakMode::Normal, WordBreakMode::BreakAll, WordBreakMode::KeepAll]
            {
                for is_cj in [false, true] {
                    let cfg = LineBreakConfig { strictness, word_break, is_cj };
                    let expect_hit = strictness != LineBreakStrictness::Anywhere
                        && word_break == WordBreakMode::Normal;
                    assert_parity(
                        &mut fast,
                        &mut oracle,
                        text,
                        BaseDirection::Ltr,
                        AnalysisMode::default(),
                        cfg,
                        &[],
                        expect_hit,
                    );
                }
            }
        }
    }

    assert!(fast.fast_punct_lb_fallbacks > 0, "expected rare contextual pairs to exercise lb_iter");

    // Specific bidi level spot-checks.
    let mut out = Analysis::default();
    fast.analyze(
        "\u{2066}\u{200b}a\u{2069}",
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        &[],
        &mut out,
    );
    assert_eq!(out.levels, [0, 0, 2, 0].map(BidiLevel::new));

    fast.analyze(
        "\u{2066}a   \u{2069}",
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        &[],
        &mut out,
    );
    assert_eq!(out.levels, [0, 2, 0, 0, 0, 0].map(BidiLevel::new));

    // Unpaired PDI leaves `levels` empty.
    fast.analyze(
        "a\u{2069}b",
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        &[],
        &mut out,
    );
    assert!(out.levels.is_empty());

    // Tab and non-admitted scalars must bypass the punct fast path.
    for rejected in ["", "a\tb\u{2066}c\u{2069}", "\u{2067}a\u{2069}", "\u{2060}a", "caf\u{00e9}"] {
        for no_wrap in [false, true] {
            let mode = AnalysisMode { byte_order_ltr: false, no_wrap };
            assert_parity(
                &mut fast,
                &mut oracle,
                rejected,
                BaseDirection::Ltr,
                mode,
                LineBreakConfig::default(),
                &[],
                false,
            );
        }
    }
}

#[test]
fn lri_nesting_past_max_depth_and_no_wrap_ranges_match_oracle() {
    let mut fast = Analyzer::new();
    let mut oracle = Analyzer::new();

    for depth in [1_usize, 2, 61, 62, 63, 64, 125, 130] {
        let balanced = format!("{}a{}", "\u{2066}".repeat(depth), "\u{2069}".repeat(depth));
        let with_tail = format!("{}a {}b", "\u{2066}".repeat(depth), "\u{2069}".repeat(depth));
        let unclosed = format!("{}a", "\u{2066}".repeat(depth));
        let all_open = "\u{2066}".repeat(depth);
        for text in [&balanced, &with_tail, &unclosed, &all_open] {
            for base_dir in [BaseDirection::Ltr, BaseDirection::Auto, BaseDirection::Rtl] {
                for no_wrap in [false, true] {
                    let mode = AnalysisMode { byte_order_ltr: false, no_wrap };
                    assert_parity(
                        &mut fast,
                        &mut oracle,
                        text,
                        base_dir,
                        mode,
                        LineBreakConfig::default(),
                        &[],
                        true,
                    );
                }
            }
        }
    }

    let text = "a \u{2066}\u{202f}code\u{202f}\u{2069} \u{200b}b \u{2014} c";
    let range_cases: &[&[(usize, usize)]] = &[
        &[],
        &[(0, text.len())],
        &[(1, 4), (4, 10)],
        &[(2, 20)],
        &[(10, 22), (0, 12), (5, 5), (9, 3), (18, usize::MAX)],
    ];
    for &ranges in range_cases {
        assert_parity(
            &mut fast,
            &mut oracle,
            text,
            BaseDirection::Ltr,
            AnalysisMode::default(),
            LineBreakConfig::default(),
            ranges,
            true,
        );
    }
}

#[test]
fn markdown_inline_code_shapes_avoid_lb_and_bidi_fallbacks() {
    let shapes = [
        "Paragraph \u{2066}1.0\u{2069} describes the key invariants for \
         \u{2066}\u{202f}\u{202f}\u{2066}subsystem_1\u{2069}\u{202f}\u{202f}\u{2069} \
         including incremental layout, \u{2066}reference links\u{2069}, \
         \u{2066}\u{202f}\u{202f}\u{2066}inline_code_token_0\u{2069}\u{202f}\u{202f}\u{2069}, \
         and bounded caches.",
        "Item \u{2066}1.a\u{2069}: validate \
         \u{2066}\u{202f}\u{202f}\u{2066}FrameBudget\u{2069}\u{202f}\u{202f}\u{2069} and \
         \u{2066}\u{202f}\u{202f}\u{2066}CacheLimit\u{2069}\u{202f}\u{202f}\u{2069} \
         on every state transition.",
        "Item \u{2066}1.c\u{2069}: track \
         \u{2066}\u{202f}\u{202f}\u{2066}layout_pass\u{2069}\u{202f}\u{202f}\u{2069}, \
         \u{2066}\u{202f}\u{202f}\u{2066}paint_pass\u{2069}\u{202f}\u{202f}\u{2069}, and \
         \u{2066}\u{202f}\u{202f}\u{2066}text_shape\u{2069}\u{202f}\u{202f}\u{2069} \
         counts per commit.",
        "\u{2066}\u{202f}\u{202f}\u{2066}subsystem_1\u{2069}\u{202f}\u{202f}\u{2069}",
        "(\u{200b}\u{2066}\u{202f}\u{202f}\u{2066}code\u{2069}\u{202f}\u{202f}\u{2069}\u{200b})",
    ];
    let mut oracle = Analyzer::new();
    for text in shapes {
        let mut fast = Analyzer::new();
        assert_parity(
            &mut fast,
            &mut oracle,
            text,
            BaseDirection::Ltr,
            AnalysisMode::default(),
            LineBreakConfig::default(),
            &[],
            true,
        );
        assert_eq!(fast.fast_punct_hits, 1, "expected fast hit for {text:?}");
        assert_eq!(fast.fast_punct_lb_fallbacks, 0, "unexpected lb fallback for {text:?}");
        assert_eq!(fast.line_bounds.capacity(), 0, "line_bounds allocated for {text:?}");
        assert_eq!(fast.bidi.levels.capacity(), 0, "bidi resolver allocated for {text:?}");
    }
}

#[test]
fn deterministic_prng_fuzz_matches_full_oracle() {
    let mut alphabet: Vec<char> = vec![
        'a', '1', '_', ' ', '\r', '\n', '(', ')', '}', '"', '\'', '-', '|', '!', ',', '.', ':',
        '/', '$', '%',
    ];
    alphabet.extend_from_slice(&PUNCT_CHARS);
    // Bias sampling toward the four extended slots (10..14).
    for _ in 0..4 {
        alphabet.extend_from_slice(&PUNCT_CHARS[UI_PUNCT_COUNT..]);
    }

    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    let mut fast = Analyzer::new();
    let mut oracle = Analyzer::new();
    let mut buf = String::with_capacity(48);
    let dirs = [BaseDirection::Ltr, BaseDirection::Auto, BaseDirection::Rtl];
    let stricts = [LineBreakStrictness::Strict, LineBreakStrictness::Normal, LineBreakStrictness::Loose];

    for case in 0..2_000_usize {
        buf.clear();
        let len = (next_u64() as usize % 20) + 1;
        for _ in 0..len {
            let idx = next_u64() as usize % alphabet.len();
            buf.push(alphabet[idx]);
        }
        let expect_hit = !buf.is_ascii();
        let dir = dirs[case % dirs.len()];
        let strictness = stricts[(case / 3) % stricts.len()];
        let no_wrap = (case % 7) == 0;
        let byte_order_ltr = (case % 11) == 0;
        let cfg = LineBreakConfig { strictness, word_break: WordBreakMode::Normal, is_cj: (case % 5) == 0 };
        assert_parity(
            &mut fast,
            &mut oracle,
            &buf,
            dir,
            AnalysisMode { byte_order_ltr, no_wrap },
            cfg,
            &[],
            expect_hit,
        );
    }
}

#[test]
fn single_pass_rollback_leaves_zero_stale_state_on_reused_analysis() {
    let mut fast = Analyzer::new();
    let mut oracle = Analyzer::new();
    let mut got = Analysis::default();

    let long_reject = format!("{}\u{2066}{}\u{4e2d}tail", "word ".repeat(20), "code ".repeat(20));
    let rejected: &[&str] = &[
        "\u{202f}abc\u{4e2d}def",
        "\u{2066}abc\u{4e2d}def",
        "\u{2066}abc\tdef",
        "\u{2066}abc\u{007f}def",
        "\u{2066}abc\x0bdef",
        "\u{2066}a\u{2069}\n\u{4e2d}",
        "\u{2014}abc\u{00e9}",
        "a\tb",
        "abc\0\u{202f}",
        &long_reject,
    ];

    for &text in rejected {
        for base_dir in [BaseDirection::Ltr, BaseDirection::Auto, BaseDirection::Rtl] {
            for no_wrap in [false, true] {
                let mode = AnalysisMode { byte_order_ltr: false, no_wrap };
                // Dirty `got` with an RTL/LRI multi-paragraph result before each rejected call.
                fast.analyze(
                    "\u{2066}dirty\u{2069}\n\u{0645}\u{0631}\u{062d}\u{0628}\u{0627}",
                    BaseDirection::Rtl,
                    AnalysisMode::default(),
                    LineBreakConfig::default(),
                    &[],
                    &mut got,
                );
                let hits_before = fast.fast_punct_hits;
                fast.analyze(text, base_dir, mode, LineBreakConfig::default(), &[], &mut got);
                assert_eq!(fast.fast_punct_hits, hits_before, "must not hit for {text:?}");

                let mut want = Analysis::default();
                if no_wrap {
                    oracle.analyze_no_wrap(text, base_dir, false, None, &mut want);
                } else {
                    oracle.analyze_full_with(
                        text,
                        0,
                        base_dir,
                        false,
                        LineBreakConfig::default(),
                        &[],
                        &mut want,
                        &mut |_, _, _| false,
                    );
                }
                assert!(!got.is_plain_ascii, "is_plain_ascii for {text:?}");
                assert!(!got.is_plain_ascii_or_ui_punct, "is_plain_ascii_or_ui_punct for {text:?}");
                assert_eq!(got.analyzed_text_len(), Some(text.len()));
                assert_eq!(info_tuples(&got.info), info_tuples(&want.info), "info for {text:?}");
                assert_eq!(got.levels, want.levels, "levels for {text:?}");
                assert_eq!(got.paragraph_level, want.paragraph_level, "para_lvl for {text:?}");
                assert_eq!(got.para_levels, want.para_levels, "para_levels for {text:?}");
                assert_eq!(got.para_byte_levels, want.para_byte_levels, "para_bytes for {text:?}");
            }
        }
    }

    // Non-default line-break/word-break modes must preserve `is_plain_ascii_or_ui_punct`.
    for cfg in [
        LineBreakConfig { strictness: LineBreakStrictness::Anywhere, ..LineBreakConfig::default() },
        LineBreakConfig { word_break: WordBreakMode::BreakAll, ..LineBreakConfig::default() },
        LineBreakConfig { word_break: WordBreakMode::KeepAll, ..LineBreakConfig::default() },
    ] {
        for text in ["a \u{2014} b", "a \u{202f} b", "\u{202f}abc\u{4e2d}", "a\tb"] {
            assert_parity(&mut fast, &mut oracle, text, BaseDirection::Ltr, AnalysisMode::default(), cfg, &[], false);
        }
    }
}

#[test]
fn lookup_tables_and_plain_ascii_scanner_match_reference() {
    let mut oracle = Analyzer::new();
    let dyn_mask = F_GRAPHEME_START | F_WORD_BOUNDARY | F_SOFT_WRAP;
    for b in 0_u8..128 {
        let got = info_tuples(&[ascii_base_info(b)])[0];
        let tbl = info_tuples(&[ASCII_BASE_INFO[usize::from(b)]])[0];
        let computed = info_tuples(&[compute_ascii_base_info(b)])[0];
        assert_eq!(got, tbl, "table entry mismatch for {b:#04x}");
        assert_eq!(got, computed, "compute mismatch for {b:#04x}");

        let buf = [b];
        let s = std::str::from_utf8(&buf).unwrap();
        let mut full = Analysis::default();
        oracle.analyze_full_with(
            s,
            0,
            BaseDirection::Ltr,
            false,
            LineBreakConfig::default(),
            &[],
            &mut full,
            &mut |_, _, _| false,
        );
        let ref_t = info_tuples(&full.info)[0];
        assert_eq!(
            (got.0, got.1, got.2, got.3),
            (ref_t.0, ref_t.1, ref_t.2, ref_t.3 & !dyn_mask),
            "full-analyzer mismatch for {b:#04x}",
        );
        if b.is_ascii_alphabetic() {
            let lat = info_tuples(&[LATIN_ASCII_INFO])[0];
            assert_eq!(lat, (got.0, got.1, got.2, got.3 | F_GRAPHEME_START), "latin for {b:#04x}");
        }
    }

    for b in 0x20_u8..=0x7E {
        for a in 0x20_u8..=0x7E {
            for pp in [None, Some('a'), Some('9'), Some(' '), Some('-'), Some('\u{2066}')] {
                let want = chromium_break_override(pp, char::from(b), char::from(a));
                if b != b' ' && a != b' ' {
                    assert!(want.is_some(), "missing override for ({b:#04x}, {a:#04x})");
                }
                let got = chromium_break_override_ascii(
                    pp.is_some_and(|c| c.is_ascii_alphanumeric()),
                    b,
                    a,
                );
                assert_eq!(got, want.unwrap_or(false), "mismatch for ({pp:?}, {b:#04x}, {a:#04x})");
            }
        }
    }

    let ref_fast_ext_lb = |eff_lb: u8, cur_lb: u8, is_loose: bool| -> Option<bool> {
        match cur_lb {
            2 => Some(false),
            _ if eff_lb == 2 => Some(true),
            11 => Some(false),
            _ if matches!(eff_lb, 3 | 5 | 6) => Some(false),
            3 => Some(eff_lb == 7),
            6 | 10 | 7 | 13 => Some(false),
            8 => Some(is_loose && eff_lb == 8),
            9 => Some(eff_lb != 9),
            _ if eff_lb == 4 => Some(false),
            _ => None,
        }
    };
    for e in 0..FLB_COUNT as u8 {
        for c in 0..FLB_COUNT as u8 {
            for is_loose in [false, true] {
                assert_eq!(
                    fast_ext_lb(e, c, is_loose),
                    ref_fast_ext_lb(e, c, is_loose),
                    "FAST_EXT_LB mismatch for ({e}, {c}, {is_loose})",
                );
            }
        }
    }

    assert!(is_plain_ascii_bytes(&[]));
    for len in 1..=25_usize {
        for fill in [0x20_u8, b'a', 0x7E] {
            let mut buf = vec![fill; len];
            assert!(is_plain_ascii_bytes(&buf));
            for pos in [0, len / 2, len - 1] {
                for b in 0..=255_u8 {
                    buf[pos] = b;
                    let want = matches!(b, 0x20..=0x7E | b'\r' | b'\n');
                    assert_eq!(is_plain_ascii_bytes(&buf), want, "len={len} pos={pos} b={b:#04x}");
                }
                buf[pos] = fill;
            }
        }
    }

    // Pure-ASCII fast path parity across newlines, hyphens, digits, and punctuation.
    let mut fast = Analyzer::new();
    for text in [
        "hello world",
        "a-1 -1  -1 9-0",
        "line1\r\nline2\nline3\r",
        "Section 123: Subsystem (Design) & [Invariants]?",
        "a.b, c:d; e'f \"g\" 1,234.56",
    ] {
        assert_parity(
            &mut fast,
            &mut oracle,
            text,
            BaseDirection::Ltr,
            AnalysisMode::default(),
            LineBreakConfig::default(),
            &[],
            false,
        );
    }
}
#[test]
fn ascii_pair_wb_break_rows_and_all_128x128_pairs_parity() {
    for pp in 0..WB_ASCII_COUNT as u8 {
        for p in 0..WB_ASCII_COUNT as u8 {
            for c in 0..WB_ASCII_COUNT as u8 {
                for n in 0..WB_ASCII_COUNT as u8 {
                    let want = ascii_is_word_boundary(pp, p, c, n);
                    let got = match ASCII_PAIR_WB[usize::from(p)][usize::from(c)] {
                        0 => false,
                        1 => true,
                        2 => pp != c,
                        3 => n != p,
                        code => panic!("unexpected ASCII_PAIR_WB code {code} for ({p}, {c})"),
                    };
                    assert_eq!(got, want, "ASCII_PAIR_WB mismatch ({pp}, {p}, {c}, {n})");
                }
            }
        }
    }

    assert_eq!(scan_printable_ascii_prefix(&[]), 0);
    for len in 1..=25_usize {
        let mut buf = vec![b'x'; len];
        assert_eq!(scan_printable_ascii_prefix(&buf), len);
        for pos in 0..len {
            for b in [0x00_u8, b'\t', b'\n', b'\r', 0x1F, 0x20, 0x7E, 0x7F, 0x80, 0xE2, 0xFF] {
                buf[pos] = b;
                let want = if b.wrapping_sub(0x20) < 0x5F { len } else { pos };
                assert_eq!(
                    scan_printable_ascii_prefix(&buf),
                    want,
                    "len={len} pos={pos} b={b:#04x}",
                );
            }
            buf[pos] = b'x';
        }
    }

    let mut fast = Analyzer::new();
    let mut oracle = Analyzer::new();
    let mode = AnalysisMode::default();
    let lb = LineBreakConfig::default();
    let afters: &[(&[u8], u8)] = &[
        (b"", WB_OTHER),
        (b"\n", WB_LF),
        ("\u{2069}0".as_bytes(), WB_NUMERIC),
        ("\u{2069}a".as_bytes(), WB_ALETTER),
    ];
    let mut got_tail = Vec::new();
    let mut isolated = String::with_capacity(8);

    for b in 0_u8..128 {
        let b_plain = matches!(b, 0x20..=0x7E | b'\r' | b'\n');
        for a in 0_u8..128 {
            let pair = [b, a];
            let pair_str = std::str::from_utf8(&pair).unwrap();
            assert_parity(&mut fast, &mut oracle, pair_str, BaseDirection::Ltr, mode, lb, &[], false);

            let a_plain = matches!(a, 0x20..=0x7E | b'\r' | b'\n');
            isolated.clear();
            isolated.push('\u{2066}');
            isolated.push(char::from(b));
            isolated.push(char::from(a));
            isolated.push('\u{2069}');
            assert_parity(
                &mut fast,
                &mut oracle,
                &isolated,
                BaseDirection::Ltr,
                mode,
                lb,
                &[],
                b_plain && a_plain,
            );

            if b.wrapping_sub(0x20) < 0x5F && a.wrapping_sub(0x20) < 0x5F {
                for pp_alnum in [false, true] {
                    let pp_ch = pp_alnum.then_some('a');
                    let want_sw =
                        chromium_break_override(pp_ch, char::from(b), char::from(a)).unwrap_or(false);
                    assert_eq!(
                        chromium_break_override_ascii(pp_alnum, b, a),
                        want_sw,
                        "break row mismatch ({pp_alnum}, {b:#04x}, {a:#04x})",
                    );
                    if b == b' ' {
                        assert_eq!(want_sw, a != b' ');
                    } else if b.is_ascii_alphanumeric() {
                        assert!(!want_sw);
                    }
                    for pp_wb in [WB_OTHER, WB_ALETTER, WB_NUMERIC] {
                        for &(after_bytes, after_wb) in afters {
                            got_tail.clear();
                            let (mut g_pp, mut g_p) = (pp_wb, ASCII_WB[usize::from(b)]);
                            extend_printable_ascii_tail(
                                &mut got_tail,
                                &[a],
                                b,
                                pp_alnum,
                                &mut g_pp,
                                &mut g_p,
                                after_bytes,
                            );
                            let want_wb = ascii_is_word_boundary(
                                pp_wb,
                                ASCII_WB[usize::from(b)],
                                ASCII_WB[usize::from(a)],
                                after_wb,
                            );
                            let mut want_info = ascii_base_info(a);
                            want_info.flags |= F_GRAPHEME_START
                                | if want_wb { F_WORD_BOUNDARY } else { 0 }
                                | if want_sw { F_SOFT_WRAP } else { 0 };
                            assert_eq!(
                                (info_tuples(&got_tail), g_pp, g_p),
                                (info_tuples(&[want_info]), ASCII_WB[usize::from(b)], ASCII_WB[usize::from(a)]),
                                "tail mismatch ({b:#04x}, {a:#04x}, pp_alnum={pp_alnum}, pp_wb={pp_wb})",
                            );
                        }
                    }
                }
            }
        }
    }

    for text in [
        "1.\u{2069}0",
        "a.\u{2069}b",
        " \u{2066} ",
        "\u{2066}a-1 -1  -1\u{2069}",
        "\u{2066}\u{202F}a\u{200B}b\u{202F}\u{2069}",
        "a\u{2066}'b",
        "\r\n-1",
        "a.\nb",
    ] {
        let expect_fast = !text.is_ascii();
        assert_parity(&mut fast, &mut oracle, text, BaseDirection::Ltr, mode, lb, &[], expect_fast);
    }
}

#[test]
fn analyze_with_hint_and_multibyte_tail_match_unhinted() {
    use crate::layout::shape::prepare::TextScanFlags;

    let mut hinted = Analyzer::new();
    let mut plain = Analyzer::new();
    let mut oracle = Analyzer::new();
    let (mut out_h, mut out_p, mut out_o) =
        (Analysis::default(), Analysis::default(), Analysis::default());
    let samples = [
        "",
        "hello world 123",
        "ab-1 12-3 -1  -1 --1 a_b_1 a  b",
        "a.b a'b a:b 1,234.56 12;34 can't",
        "hello\nworld\r\nfoo",
        "Ran 1 command \u{00B7} Read 2 files",
        "a\u{2014}b\u{2013}c\u{2026}\u{2018}d\u{2019}\u{201C}e\u{201D}\u{00D7}f\u{2022}g",
        "100\u{202F}ms",
        "a\u{200B}b",
        "\u{2066}code\u{2069}",
        "\u{2066}a\u{2066}b\u{2069}\u{2069}",
        "\u{2069}unpaired",
        "\u{2066}a\nb\u{2069}",
        "a\x01b",
        "a\x7Fb",
        "caf\u{00E9}",
        "\u{05E9}\u{05DC}\u{05D5}\u{05DD} \u{05E2}\u{05D5}\u{05DC}\u{05DD}",
        "abc \u{05E9}\u{05DC}\u{05D5}\u{05DD} def",
        "hi \u{1F680}",
    ];
    let lbs = [
        LineBreakConfig::default(),
        LineBreakConfig { strictness: LineBreakStrictness::Strict, word_break: WordBreakMode::Normal, is_cj: false },
        LineBreakConfig { strictness: LineBreakStrictness::Loose, word_break: WordBreakMode::Normal, is_cj: false },
        LineBreakConfig { strictness: LineBreakStrictness::Anywhere, word_break: WordBreakMode::Normal, is_cj: false },
        LineBreakConfig { strictness: LineBreakStrictness::Normal, word_break: WordBreakMode::BreakAll, is_cj: false },
    ];
    for text in samples {
        let hint = TextScanFlags::scan(text).analysis_hint();
        for dir in [BaseDirection::Ltr, BaseDirection::Auto, BaseDirection::Rtl] {
            for byte_order_ltr in [false, true] {
                for no_wrap in [false, true] {
                    let mode = AnalysisMode { byte_order_ltr, no_wrap };
                    for lb in lbs {
                        hinted.analyze_with_hint(text, dir, mode, lb, &[], Some(hint), &mut out_h);
                        plain.analyze(text, dir, mode, lb, &[], &mut out_p);
                        assert_eq!(out_h.is_plain_ascii, out_p.is_plain_ascii, "text={text:?}");
                        assert_eq!(out_h.is_plain_ascii_or_ui_punct, out_p.is_plain_ascii_or_ui_punct, "text={text:?}");
                        assert_eq!(out_h.analyzed_text_len(), out_p.analyzed_text_len(), "text={text:?}");
                        assert_eq!(out_h.l1_count, out_p.l1_count, "text={text:?}");
                        assert_eq!(out_h.isolate_count, out_p.isolate_count, "text={text:?}");
                        assert_eq!(info_tuples(&out_h.info), info_tuples(&out_p.info), "text={text:?}");
                        assert_eq!(out_h.levels, out_p.levels, "text={text:?}");
                        assert_eq!(out_h.paragraph_level, out_p.paragraph_level, "text={text:?}");
                        assert_eq!(out_h.para_levels, out_p.para_levels, "text={text:?}");
                        assert_eq!(out_h.para_byte_levels, out_p.para_byte_levels, "text={text:?}");
                    }
                }
            }
        }
        if !text.is_empty() && text.is_ascii() {
            let lb = LineBreakConfig::default();
            hinted.analyze_with_hint(text, BaseDirection::Ltr, AnalysisMode::default(), lb, &[], Some(hint), &mut out_h);
            out_o.clear();
            oracle.analyze_full_with(text, 0, BaseDirection::Ltr, false, lb, &[], &mut out_o, &mut |_, _, _| false);
            assert_eq!(info_tuples(&out_h.info), info_tuples(&out_o.info), "full oracle text={text:?}");
        }
    }
    for orig in ["a\tb\tc", "a\t\u{2066}b\u{2069}", "a\t\x01b", "\t\n"] {
        let hint = TextScanFlags { first_tab: None, ..TextScanFlags::scan(orig) }.analysis_hint();
        let replaced = orig.replace('\t', " ");
        let (mode, lb) = (AnalysisMode::default(), LineBreakConfig::default());
        hinted.analyze_with_hint(&replaced, BaseDirection::Ltr, mode, lb, &[], Some(hint), &mut out_h);
        plain.analyze(&replaced, BaseDirection::Ltr, mode, lb, &[], &mut out_p);
        assert_eq!(info_tuples(&out_h.info), info_tuples(&out_p.info), "orig={orig:?}");
        assert_eq!(out_h.is_plain_ascii, out_p.is_plain_ascii, "orig={orig:?}");
    }
}

#[test]
fn compact_fast_flags_swar_and_materialize_match_info_bit_for_bit() {
    use super::{
        F_L1_RESETTABLE, F_L1_X9_TRANSPARENT, FF_GRAPHEME_START, FF_L1_RESETTABLE,
        FF_L1_X9_TRANSPARENT, FF_SOFT_WRAP, FF_WORD_BOUNDARY,
    };
    use crate::layout::shape::prepare::TextScanFlags;

    let mut compact_a = Analyzer::new();
    let mut full_a = Analyzer::new();
    let mut out_c = Analysis::default();
    let mut out_f = Analysis::default();
    let mut cases: Vec<String> = vec![
        String::new(),
        "a".into(),
        "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ".into(),
        "abcdefgh@ijklmno[pqrstuv`wxyzabcd{efghijkl~mnopqrst".into(),
        "  alpha   beta-123  a-4  don't  foo_bar  1,234.56  ".into(),
        "line1\r\nline2\nline3\r".into(),
        "\u{202f}\u{202f}\u{2066}code_ident\u{2069}\u{202f}\u{202f}".into(),
        "Before \u{202f}\u{202f}\u{2066}veryLongIdentifierName123\u{2069}\u{202f}\u{202f}\u{200b}, and bounded caches.".into(),
        "\u{2066}a \u{200b}\u{2069} \u{200b}\r\n\u{2066}b \u{200b}".into(),
        "em\u{2014}dash en\u{2013}dash \u{00b7} \u{2022} 2\u{00d7}3 \u{2026} \u{2018}q\u{2019} \u{201c}d\u{201d}".into(),
        "non-ascii fallback \u{05e9}\u{05dc}\u{05d5}\u{05dd}".into(),
    ];
    for n in 0..=24 {
        cases.push(format!("{} {}_{}-1", "a".repeat(n), "Z".repeat(n), "m".repeat(n)));
    }
    let no_wrap: &[(usize, usize)] = &[(2, 12)];
    for text in &cases {
        let hint = TextScanFlags::scan(text).analysis_hint().with_compact(true);
        let nw = if text.len() >= 12 && text.is_char_boundary(2) && text.is_char_boundary(12) {
            no_wrap
        } else {
            &[]
        };
        for dir in [BaseDirection::Ltr, BaseDirection::Auto, BaseDirection::Rtl] {
            for mode in [AnalysisMode::default(), AnalysisMode { byte_order_ltr: true, no_wrap: false }] {
                compact_a.analyze_with_hint(text, dir, mode, LineBreakConfig::default(), nw, Some(hint), &mut out_c);
                full_a.analyze(text, dir, mode, LineBreakConfig::default(), nw, &mut out_f);
                assert_eq!(out_c.char_len(), out_f.info.len(), "len text={text:?}");
                assert_eq!(out_c.levels, out_f.levels, "levels text={text:?} dir={dir:?}");
                assert_eq!(out_c.is_plain_ascii, out_f.is_plain_ascii);
                assert_eq!(out_c.is_plain_ascii_or_ui_punct, out_f.is_plain_ascii_or_ui_punct);
                let expect_compact = !text.is_empty()
                    && (hint.is_plain_ascii || hint.is_plain_ascii_or_ext_punct)
                    && (mode.byte_order_ltr || dir != BaseDirection::Rtl);
                assert_eq!(!out_c.fast_flags.is_empty(), expect_compact, "compact text={text:?} dir={dir:?}");
                if expect_compact {
                    assert!(out_c.info.is_empty());
                    for (&ff, ci) in out_c.fast_flags.iter().zip(&out_f.info) {
                        assert_eq!((ff & FF_GRAPHEME_START) != 0, (ci.flags & F_GRAPHEME_START) != 0);
                        assert_eq!((ff & FF_WORD_BOUNDARY) != 0, (ci.flags & F_WORD_BOUNDARY) != 0);
                        assert_eq!((ff & FF_SOFT_WRAP) != 0, (ci.flags & F_SOFT_WRAP) != 0);
                        assert_eq!((ff & FF_L1_RESETTABLE) != 0, (ci.flags & F_L1_RESETTABLE) != 0);
                        assert_eq!((ff & FF_L1_X9_TRANSPARENT) != 0, (ci.flags & F_L1_X9_TRANSPARENT) != 0);
                    }
                    out_c.ensure_info(text);
                    assert!(out_c.fast_flags.is_empty());
                }
                assert_eq!(info_tuples(&out_c.info), info_tuples(&out_f.info), "mat text={text:?}");
            }
        }
    }
    out_c.clear();
    assert!(out_c.fast_flags.is_empty() && out_c.info.is_empty());
}
