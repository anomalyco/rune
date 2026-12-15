use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use parley::style::{LineBreak, WordBreak};
use parley_engine::break_overrides::{CHROMIUM_LINE_BREAK_OVERRIDE, LineBreakContext};
use parley_engine::{
    Analysis, AnalysisOptions, Analyzer, BaseDirection, LineBreakConfig, with_byte_order_ltr,
    with_no_wrap_analysis,
};

use crate::{TextStyle, TextSystem};

fn assert_analysis_eq(actual: &Analysis, expected: &Analysis, label: &str) {
    assert_eq!(
        actual.paragraph_level(),
        expected.paragraph_level(),
        "paragraph_level mismatch ({label})"
    );
    assert_eq!(
        actual.bidi_levels(),
        expected.bidi_levels(),
        "bidi_levels mismatch ({label})"
    );
    assert_eq!(
        actual.char_info(),
        expected.char_info(),
        "char_info mismatch ({label})"
    );
}

fn assert_direct_matches_wrapped(
    text: &str,
    base_direction: BaseDirection,
    line_break: &[(Range<usize>, LineBreakConfig)],
    break_spaces: &[Range<usize>],
    expect_wrapped_calls: bool,
    label: &str,
) -> Analysis {
    let mut fast_analyzer = Analyzer::new();
    let mut icu_analyzer = Analyzer::new();
    let mut fast = Analysis::new();
    let mut icu = Analysis::new();

    let fast_options = AnalysisOptions {
        base_direction,
        line_break,
        break_spaces,
        line_break_override: Some(CHROMIUM_LINE_BREAK_OVERRIDE),
    };
    fast_analyzer.analyze(text, &fast_options, &mut fast);

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&calls);
    let wrapped = move |cx: LineBreakContext| -> Option<bool> {
        calls_cb.fetch_add(1, Ordering::Relaxed);
        CHROMIUM_LINE_BREAK_OVERRIDE(cx)
    };
    let icu_options = AnalysisOptions {
        base_direction,
        line_break,
        break_spaces,
        line_break_override: Some(&wrapped),
    };
    icu_analyzer.analyze(text, &icu_options, &mut icu);

    if expect_wrapped_calls {
        assert!(
            calls.load(Ordering::Relaxed) > 0,
            "wrapped closure must force the ICU reference path ({label})"
        );
    } else {
        assert_eq!(
            calls.load(Ordering::Relaxed),
            0,
            "wrapped closure must not run when skipped ({label})"
        );
    }
    assert_analysis_eq(&fast, &icu, label);
    fast
}

#[test]
fn ascii_direct_chromium_matches_wrapped_icu_bit_for_bit() {
    let mut all_pairs = String::with_capacity(95 * 95 * 2);
    for a in 0x20_u8..=0x7E_u8 {
        for b in 0x20_u8..=0x7E_u8 {
            all_pairs.push(char::from(a));
            all_pairs.push(char::from(b));
        }
    }

    let mut hyphen_digits = String::with_capacity(95 * 10 * 4 + 12);
    hyphen_digits.push_str("-0 -5 -9 ");
    for bb in 0x20_u8..=0x7E_u8 {
        for digit in b'0'..=b'9' {
            hyphen_digits.push(char::from(bb));
            hyphen_digits.push('-');
            hyphen_digits.push(char::from(digit));
            hyphen_digits.push(' ');
        }
    }

    let samples = [
        ("all_printable_pairs", all_pairs.as_str(), true),
        ("all_hyphen_digit_triplets", hyphen_digits.as_str(), true),
        ("lb13_single_space", "number }", true),
        ("lb13_multi_space", "number   } a   ) b  ! c  .", true),
        ("mandatory_cr", "a\rb\r\r-5\rA-2", true),
        ("mandatory_lf", "a\nb\n\n-5\nA-2", true),
        ("mandatory_crlf", "a\r\nb\r\n\r\nSubtract -5\r\nAAAA-2222", true),
        ("bare_mandatory", "\r\n", false),
    ];

    for base in [BaseDirection::Auto, BaseDirection::Ltr, BaseDirection::Rtl] {
        for (name, sample, expect_calls) in samples {
            let label = format!("{name}/{base:?}");
            let normal = assert_direct_matches_wrapped(sample, base, &[], &[], expect_calls, &label);
            if name == "mandatory_crlf" {
                assert!(!normal.char_info()[2].is_grapheme_start(), "LF joins CR in CRLF");
                assert!(!normal.char_info()[1].is_soft_wrap_opportunity(), "no soft wrap before CR");
                assert!(!normal.char_info()[3].is_soft_wrap_opportunity(), "no soft wrap after CRLF");
            }
            if name == "lb13_multi_space" {
                assert!(!normal.char_info()[7].is_soft_wrap_opportunity(), "LB7 suppresses before space");
                assert!(normal.char_info()[9].is_soft_wrap_opportunity(), "Chromium LB13 breaks before '}}'");
            }

            let ltr = with_byte_order_ltr(true, || {
                assert_direct_matches_wrapped(
                    sample,
                    base,
                    &[],
                    &[],
                    expect_calls,
                    &format!("{label}/byte_order_ltr"),
                )
            });
            assert!(ltr.bidi_levels().is_empty(), "byte_order_ltr leaves bidi levels empty");

            let no_wrap = with_no_wrap_analysis(true, || {
                assert_direct_matches_wrapped(
                    sample,
                    base,
                    &[],
                    &[],
                    false,
                    &format!("{label}/no_wrap"),
                )
            });
            assert!(
                no_wrap.char_info().iter().all(|c| !c.is_soft_wrap_opportunity()),
                "no_wrap leaves all soft wrap flags false ({label})"
            );
        }
    }
}

#[test]
fn custom_stateful_line_break_override_runs_once_per_pair() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&calls);
    let cb = move |cx: LineBreakContext| -> Option<bool> {
        calls_cb.fetch_add(1, Ordering::Relaxed);
        (cx.before == '/').then_some(true)
    };
    let text = "alpha/beta gamma-2 number }";
    let mut analyzer = Analyzer::new();
    let mut analysis = Analysis::new();
    let options = AnalysisOptions {
        line_break_override: Some(&cb),
        ..AnalysisOptions::default()
    };
    analyzer.analyze(text, &options, &mut analysis);
    assert_eq!(
        calls.load(Ordering::Relaxed),
        text.len() - 1,
        "custom override must run exactly once per adjacent pair"
    );
    assert!(
        analysis.char_info()[6].is_soft_wrap_opportunity(),
        "custom override break after '/' must take effect"
    );
}

#[test]
fn ascii_fast_path_guard_fallbacks_match_wrapped_icu() {
    assert_direct_matches_wrapped("alpha\tbeta\t-5\tA-2", BaseDirection::Auto, &[], &[], true, "tab");
    assert_direct_matches_wrapped("café naïve -5 A-2 日本語", BaseDirection::Auto, &[], &[], true, "non_ascii");

    let bs = assert_direct_matches_wrapped("a   b", BaseDirection::Auto, &[], &[0..5], true, "break_spaces");
    assert!(
        bs.char_info()[2].is_soft_wrap_opportunity(),
        "break_spaces must allow wrapping between consecutive spaces"
    );

    let anywhere = [(
        0..3,
        LineBreakConfig {
            line_break: LineBreak::Anywhere,
            ..LineBreakConfig::default()
        },
    )];
    let aw = assert_direct_matches_wrapped("a b", BaseDirection::Auto, &anywhere, &[], true, "line_break_anywhere");
    assert!(
        aw.char_info()[1].is_soft_wrap_opportunity(),
        "LineBreak::Anywhere must bypass ASCII fast path before space"
    );

    let break_all = [(
        0..10,
        LineBreakConfig {
            word_break: WordBreak::BreakAll,
            ..LineBreakConfig::default()
        },
    )];
    assert_direct_matches_wrapped("alpha beta", BaseDirection::Auto, &break_all, &[], true, "word_break_all");
}

#[test]
fn layout_rich_preserves_chromium_hyphen_digit_and_lb13_wraps() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let scale = 1.0;

    let neg = "Subtract -5 from X";
    let w_sub_minus = ts.layout_rich("Subtract -", &[], style, scale, None).full_width();
    let w_sub_minus5 = ts.layout_rich("Subtract -5", &[], style, scale, None).full_width();
    let neg_layout = ts.layout_rich(neg, &[], style, scale, Some(0.5 * (w_sub_minus + w_sub_minus5)));
    let neg_lines: Vec<&str> = neg_layout.lines().map(|l| &neg[l.text_range()]).collect();
    assert!(neg_lines.len() >= 2, "expected wrapped lines for {neg:?}, got {neg_lines:?}");
    assert_eq!(neg_lines[0], "Subtract ", "negative '-5' must not split across lines");
    assert!(neg_lines[1].starts_with("-5"), "second line must begin with '-5', got {:?}", neg_lines[1]);

    let code = "AAAA-2222";
    let w_dash = ts.layout_rich("AAAA-", &[], style, scale, None).full_width();
    let w_dash2 = ts.layout_rich("AAAA-2", &[], style, scale, None).full_width();
    let code_layout = ts.layout_rich(code, &[], style, scale, Some(0.5 * (w_dash + w_dash2)));
    let code_lines: Vec<&str> = code_layout.lines().map(|l| &code[l.text_range()]).collect();
    assert_eq!(code_lines, ["AAAA-", "2222"], "alphanumeric hyphen-digit must break after '-'");

    let lb13 = "number }";
    let w_num = ts.layout_rich("number", &[], style, scale, None).full_width();
    let w_lb13 = ts.layout_rich(lb13, &[], style, scale, None).full_width();
    let lb13_layout = ts.layout_rich(lb13, &[], style, scale, Some(0.5 * (w_num + w_lb13)));
    let lb13_lines: Vec<&str> = lb13_layout.lines().map(|l| &lb13[l.text_range()]).collect();
    assert_eq!(lb13_lines, ["number ", "}"], "Chromium LB13 override must allow break before '}}'");
}