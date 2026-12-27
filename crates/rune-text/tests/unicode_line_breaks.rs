//! `set_unicode_line_breaks(true)` bypasses Chromium's ASCII override table in favour of
//! UAX #14. Lives in its own integration test binary so the process-wide switch cannot race
//! with unit tests that assert Chromium's default ASCII breaks.

use rune_core::tok::TextStyle;
use rune_text::{
    RichLayoutOptions, TextSystem, measure_lines_styled, set_system_fonts,
    set_unicode_line_breaks, unicode_line_breaks,
};

const INTER: &[u8] = include_bytes!("../../rune/assets/Inter-Regular.ttf");

fn pieces(text: &str, style: TextStyle) -> Vec<&str> {
    measure_lines_styled(text, &[], style, Some(1.0), RichLayoutOptions::default())
        .into_iter()
        .map(|(r, _)| &text[r])
        .collect()
}

#[test]
fn unicode_line_breaks_skips_chromium_ascii_table() {
    assert!(!unicode_line_breaks());
    set_system_fonts(false);
    let _text = TextSystem::new(&[INTER], ("Inter", "ui-monospace"));
    let style = TextStyle::new(14.0, 400.0);

    // Default: Chromium's ASCII override table.
    assert_eq!(pieces("and/or", style), vec!["and/or"]);
    assert_eq!(pieces("UTF-8", style), vec!["UTF-", "8"]);

    set_unicode_line_breaks(true);
    assert!(unicode_line_breaks());

    // Pure UAX #14 (matching ICU).
    assert_eq!(pieces("and/or", style), vec!["and/", "or"]);
    assert_eq!(
        pieces("https://a.b/guide/first", style),
        vec!["https://", "a.b/", "guide/", "first"]
    );
    assert_eq!(pieces("UTF-8", style), vec!["UTF-8"]);
    assert_eq!(pieces("2026-12-22", style), vec!["2026-12-22"]);
}
