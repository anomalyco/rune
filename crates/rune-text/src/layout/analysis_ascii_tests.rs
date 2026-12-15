//! First-party `engine::Analyzer` ASCII Chromium line-break & `TextSystem::layout_rich` tests.

use crate::engine::{
    Analysis, AnalysisMode, Analyzer, BaseDirection, LineBreakConfig,
};
use crate::{TextStyle, TextSystem};

#[test]
fn analyzer_ascii_chromium_preserves_hyphen_digit_and_lb13_rules() {
    let mut analyzer = Analyzer::default();
    let mut analysis = Analysis::default();
    let text = "foo-bar 123-456 a! b? c, d; (test) [1,2] x/y";
    analyzer.analyze(
        text,
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        &[],
        &mut analysis,
    );
    assert_eq!(analysis.info.len(), text.len());
    // Must allow break after hyphen in words, forbid breaking before punctuation (LB13).
    let after_hyphen = text.find("bar").unwrap();
    assert!(analysis.info[after_hyphen].is_soft_wrap_before());
    let bang = text.find('!').unwrap();
    assert!(!analysis.info[bang].is_soft_wrap_before());
    let close_paren = text.find(')').unwrap();
    assert!(!analysis.info[close_paren].is_soft_wrap_before());
}

#[test]
fn layout_rich_preserves_chromium_hyphen_digit_and_lb13_wraps() {
    let mut ts = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);
    let sample = "alpha-beta 2026-12-16 hello! (wrapped)";
    let layout = ts.layout_rich(sample, &[], style, 1.0, Some(90.0));
    assert!(layout.len() >= 2);
    // No line may start with `!` or `)`.
    for line in layout.lines() {
        let r = line.text_range();
        if let Some(ch) = sample.get(r).and_then(|s| s.chars().next()) {
            assert_ne!(ch, '!', "LB13 forbids breaking before '!'");
            assert_ne!(ch, ')', "LB13 forbids breaking before ')'");
        }
    }
}