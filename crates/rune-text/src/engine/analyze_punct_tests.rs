//! Parity tests comparing the extended ASCII+punct/isolate fast paths against the full analyzer.

#![forbid(unsafe_code)]

use rune_unicode::Script as UnicodeScript;

use super::super::ascii_table::{PUNCT_CHARS, UI_PUNCT_COUNT};
use super::super::unicode::{EmojiSegmentationCategory, Whitespace};
use super::{
    Analysis, AnalysisMode, Analyzer, BaseDirection, BidiLevel, CharInfo, LineBreakConfig,
    LineBreakStrictness, WordBreakMode,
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
