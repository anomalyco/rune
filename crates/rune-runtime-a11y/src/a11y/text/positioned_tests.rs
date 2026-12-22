//! Unit tests for `WORD_STARTS` thread rest-hook clearing and `is_continuation_word_start` parity.

use rune_text::PositionedText;

use super::{
    WORD_STARTS, cache_builds_for_test, is_continuation_word_start, positioned_lines,
    reset_cache_for_test,
};
use crate::runtime::selection::positioned::PositionedTransform;

fn scalar_is_continuation_word_start(
    text: &str,
    line_start: usize,
    split_byte: usize,
    line_vis_end: usize,
) -> bool {
    if split_byte <= line_start || split_byte >= line_vis_end {
        return false;
    }
    let before = &text[line_start..split_byte];
    let after = &text[split_byte..line_vis_end];
    let left_start = before
        .char_indices()
        .rev()
        .nth(1)
        .map_or(line_start, |(i, _)| line_start + i);
    let right_end = after
        .char_indices()
        .nth(2)
        .map_or(line_vis_end, |(i, _)| split_byte + i);
    let window = &text[left_start..right_end];
    let mut lengths = Vec::with_capacity(4);
    let mut split_char = 0usize;
    for (off, ch) in window.char_indices() {
        if left_start + off < split_byte {
            split_char += 1;
        }
        lengths.push(ch.len_utf8() as u8);
    }
    rune_text::segmenter::word_starts_for_lengths(window, &lengths).contains(&(split_char as u8))
}

#[test]
fn is_continuation_word_start_matches_vec_reference() {
    let long_ascii = "alpha ".repeat(60);
    let long_unicode = "αβγδ 😀 ".repeat(55);
    let samples = [
        "",
        "a",
        "ab",
        "a ",
        " a",
        "hello world",
        "foo  bar\tbaz",
        "can't stop",
        "foo.bar 1.5",
        "café naïve",
        "日本語 テスト",
        "a😀b c😀d",
        "😀😀😀😀",
        "e\u{0301} x",
        long_ascii.as_str(),
        long_unicode.as_str(),
    ];

    for sample in samples {
        let wrapped = format!("prefix\n{sample}\nsuffix");
        let line_start = "prefix\n".len();
        let line_vis_end = line_start + sample.len();

        // Out-of-bounds and boundary splits are always false.
        assert!(!is_continuation_word_start(&wrapped, line_start, 0, line_vis_end));
        assert!(!is_continuation_word_start(&wrapped, line_start, line_start, line_vis_end));
        assert!(!is_continuation_word_start(&wrapped, line_start, line_vis_end, line_vis_end));
        assert!(!is_continuation_word_start(&wrapped, line_start, wrapped.len(), line_vis_end));

        for (off, _) in sample.char_indices() {
            let split = line_start + off;
            assert_eq!(
                is_continuation_word_start(&wrapped, line_start, split, line_vis_end),
                scalar_is_continuation_word_start(&wrapped, line_start, split, line_vis_end),
                "sample len={} off={off}",
                sample.len(),
            );
        }
    }

    assert!(is_continuation_word_start("hello world", 0, 6, 11));
    assert!(!is_continuation_word_start("hello world", 0, 3, 11));
    assert!(is_continuation_word_start("café naïve", 0, "café ".len(), "café naïve".len()));
    assert!(!is_continuation_word_start("café naïve", 0, "caf".len(), "café naïve".len()));
}

#[test]
fn word_starts_rest_hook_clears_and_shrinks_cache_and_skips_active_borrow() {
    reset_cache_for_test();
    let base_builds = cache_builds_for_test();
    let text = "hello world again";
    let rects: Vec<[f32; 4]> =
        (0..text.chars().count()).map(|i| [i as f32 * 8.0, 0.0, 8.0, 12.0]).collect();
    let pt = PositionedText::new(text, rects);
    let tf = PositionedTransform { ox: 0.0, oy: 0.0, sx: 1.0, sy: 1.0 };

    assert!(positioned_lines(&pt, tf).is_some());
    assert_eq!(cache_builds_for_test(), base_builds + 1);
    WORD_STARTS.with_borrow(|c| {
        assert_eq!(c.len(), 1);
        assert!(c.bytes() > 0);
        assert!(c.entries.capacity() > 0);
        assert!(c.order.capacity() > 0);
    });

    // An overlapping mutable borrow must skip cleanly instead of panicking.
    WORD_STARTS.with(|cell| {
        let _guard = cell.borrow_mut();
        rune_core::rest_hooks::run_thread_rest_hooks();
    });
    WORD_STARTS.with_borrow(|c| assert_eq!(c.len(), 1));

    rune_core::rest_hooks::run_thread_rest_hooks();
    WORD_STARTS.with_borrow(|c| {
        assert_eq!((c.len(), c.bytes(), c.entries.capacity(), c.order.capacity()), (0, 0, 0, 0));
    });

    // The one-shot registration survives rest reset and clears subsequent inserts.
    assert!(positioned_lines(&pt, tf).is_some());
    assert_eq!(cache_builds_for_test(), base_builds + 2);
    rune_core::rest_hooks::run_thread_rest_hooks();
    WORD_STARTS.with_borrow(|c| {
        assert_eq!((c.len(), c.bytes(), c.entries.capacity(), c.order.capacity()), (0, 0, 0, 0));
    });
}
