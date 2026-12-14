use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete, UnicodeSegmentation};

use super::*;

#[test]
fn grapheme_indices_and_graphemes_match_uax29_edge_cases() {
    assert_eq!(graphemes("").collect::<Vec<_>>(), Vec::<&str>::new());
    assert_eq!(grapheme_indices("").collect::<Vec<_>>(), Vec::<(usize, &str)>::new());

    let cases: &[(&str, &[&str])] = &[
        ("hello", &["h", "e", "l", "l", "o"]),
        ("a\r\nb\nc\rd", &["a", "\r\n", "b", "\n", "c", "\r", "d"]),
        ("\r\n", &["\r\n"]),
        ("cafe\u{0301}", &["c", "a", "f", "e\u{0301}"]),
        ("a\u{0301}\u{0327}b", &["a\u{0301}\u{0327}", "b"]),
        ("👨‍👩‍👧‍👦!", &["👨‍👩‍👧‍👦", "!"]),
        ("👩‍👩‍👧‍👦", &["👩‍👩‍👧‍👦"]),
        ("🇺🇸🇯🇵🇫🇷", &["🇺🇸", "🇯🇵", "🇫🇷"]),
        ("🇺🇸🇺🇸🇺🇸", &["🇺🇸", "🇺🇸", "🇺🇸"]),
        ("👍🏽1\u{FE0F}\u{20E3}", &["👍🏽", "1\u{FE0F}\u{20E3}"]),
        ("日本語テスト", &["日", "本", "語", "テ", "ス", "ト"]),
        ("한글", &["한", "글"]),
        ("नमस्ते", &["न", "म", "स्", "ते"]),
        ("🏴󠁧󠁢󠁥󠁮󠁧󠁿a", &["🏴󠁧󠁢󠁥󠁮󠁧󠁿", "a"]),
        ("ab\u{0600} cd \u{0301}ef", &["a", "b", "\u{0600} ", "c", "d", " \u{0301}", "e", "f"]),
    ];

    for &(input, expected) in cases {
        let got: Vec<&str> = graphemes(input).collect();
        assert_eq!(got, expected, "graphemes mismatch for {input:?}");

        let got_indices: Vec<(usize, &str)> = grapheme_indices(input).collect();
        let ref_indices: Vec<(usize, &str)> = input.grapheme_indices(true).collect();
        assert_eq!(got_indices, ref_indices, "grapheme_indices mismatch vs reference for {input:?}");
    }
}

#[test]
fn prev_and_next_grapheme_boundary_round_trip() {
    let samples = [
        "",
        "a",
        "\r\n",
        "a\r\nb\r\n",
        "cafe\u{0301} 👨‍👩‍👧‍👦 🇺🇸🇯🇵🇫🇷 日本語 नमस्ते",
        "🇺🇸🇺🇸🇺🇸🇺🇸🇺🇸",
        "aaaa\r\nbbbb👨‍👩‍👧‍👦cccc🇺🇸🇯🇵dddd",
        "e\u{0301}e\u{0301}e\u{0301}",
        "ab\u{0600} cd \u{0301}ef",
        "x1\u{FE0F}\u{20E3}y",
        "xx1\u{FE0F}\u{20E3}yy",
        "\r\n\u{0301}a",
        "\u{0600}\r\n\u{0301}",
        "日\r\n本\r\n語",
    ];

    for sample in samples {
        let expected_bounds: Vec<usize> = sample
            .grapheme_indices(true)
            .map(|(i, _)| i)
            .chain([sample.len()])
            .collect();

        // Forward walk via next_grapheme_boundary.
        let mut forward = vec![0];
        let mut cur = 0;
        while cur < sample.len() {
            let next = next_grapheme_boundary(sample, cur);
            assert!(next > cur, "next_grapheme_boundary stalled at {cur} in {sample:?}");
            forward.push(next);
            cur = next;
        }
        assert_eq!(forward, expected_bounds, "forward walk mismatch for {sample:?}");
        assert_eq!(next_grapheme_boundary(sample, sample.len()), sample.len());

        // Backward walk via prev_grapheme_boundary.
        let mut backward = vec![sample.len()];
        let mut cur = sample.len();
        while cur > 0 {
            let prev = prev_grapheme_boundary(sample, cur);
            assert!(prev < cur, "prev_grapheme_boundary stalled at {cur} in {sample:?}");
            backward.push(prev);
            cur = prev;
        }
        backward.reverse();
        assert_eq!(backward, expected_bounds, "backward walk mismatch for {sample:?}");
        assert_eq!(prev_grapheme_boundary(sample, 0), 0);
    }
}

fn ref_ceil(s: &str, at: usize) -> usize {
    let at = s.ceil_char_boundary(at.min(s.len()));
    if at == 0 || at >= s.len() {
        return at;
    }
    let mut cursor = GraphemeCursor::new(at, s.len(), true);
    let is_b = loop {
        match cursor.is_boundary(s, 0) {
            Ok(b) => break b,
            Err(GraphemeIncomplete::PreContext(n)) => cursor.provide_context(&s[..n], 0),
            Err(_) => break true,
        }
    };
    if is_b {
        return at;
    }
    loop {
        match cursor.next_boundary(s, 0) {
            Ok(Some(n)) => return n,
            Ok(None) => return s.len(),
            Err(GraphemeIncomplete::PreContext(n)) => cursor.provide_context(&s[..n], 0),
            Err(_) => return s.len(),
        }
    }
}

fn ref_floor(s: &str, at: usize) -> usize {
    let at = s.floor_char_boundary(at.min(s.len()));
    if at == 0 || at >= s.len() {
        return at;
    }
    let mut cursor = GraphemeCursor::new(at, s.len(), true);
    let is_b = loop {
        match cursor.is_boundary(s, 0) {
            Ok(b) => break b,
            Err(GraphemeIncomplete::PreContext(n)) => cursor.provide_context(&s[..n], 0),
            Err(_) => break true,
        }
    };
    if is_b {
        return at;
    }
    loop {
        match cursor.prev_boundary(s, 0) {
            Ok(Some(p)) => return p,
            Ok(None) => return 0,
            Err(GraphemeIncomplete::PreContext(n)) => cursor.provide_context(&s[..n], 0),
            Err(_) => return 0,
        }
    }
}

#[test]
fn ceil_and_floor_grapheme_boundary_match_reference_at_every_byte() {
    let samples = [
        "",
        "hello\r\nworld",
        "aa\r\nbb",
        "cafe\u{0301} 👨‍👩‍👧‍👦 🇺🇸🇯🇵🇫🇷",
        "prefix__🇺🇸🇺🇸🇺🇸__suffix",
        "ab\u{0600} cd \u{0301}ef",
        "1\u{FE0F}\u{20E3}2\u{FE0F}\u{20E3}",
        "xx1\u{FE0F}\u{20E3}yy",
        "नमस्ते!",
        "🏴󠁧󠁢󠁥󠁮󠁧󠁿!",
    ];

    for sample in samples {
        for byte in 0..=sample.len() + 2 {
            assert_eq!(
                ceil_grapheme_boundary(sample, byte),
                ref_ceil(sample, byte),
                "ceil mismatch at byte {byte} in {sample:?}"
            );
            assert_eq!(
                floor_grapheme_boundary(sample, byte),
                ref_floor(sample, byte),
                "floor mismatch at byte {byte} in {sample:?}"
            );
        }
    }
}

#[test]
fn prev_grapheme_boundary_handles_mid_cluster_and_regional_indicator_runs() {
    // 5 consecutive regional indicators pair from the left: [🇺🇸][🇺🇸][🇺].
    let flags = "🇺🇸🇺🇸🇺";
    let ri_len = '🇺'.len_utf8();
    assert_eq!(prev_grapheme_boundary(flags, flags.len()), 4 * ri_len);
    assert_eq!(prev_grapheme_boundary(flags, 4 * ri_len), 2 * ri_len);
    assert_eq!(prev_grapheme_boundary(flags, 2 * ri_len), 0);

    // Mid-cluster offset (after base 'e' before combining acute '\u{0301}'):
    let accented = "cafe\u{0301}";
    let after_e = "cafe".len();
    assert_eq!(floor_grapheme_boundary(accented, after_e), 3);
    assert_eq!(ceil_grapheme_boundary(accented, after_e), accented.len());
    // prev_grapheme_boundary at `after_e` returns the start of 'e' (matching `s[..at].grapheme_indices(true).next_back()`).
    assert_eq!(prev_grapheme_boundary(accented, after_e), 3);
}

#[test]
fn split_word_bound_indices_matches_uax29_non_complex() {
    assert_eq!(split_word_bound_indices("").collect::<Vec<_>>(), Vec::<(usize, &str)>::new());

    let samples = [
        "hello world",
        "can't stop, won't stop!",
        "foo_bar 1,000.50 baz",
        "café résumé naïve",
        "🚀 hello world",
        "  leading and trailing  ",
        "alpha\r\nbeta\ngamma",
    ];
    for sample in samples {
        let got: Vec<(usize, &str)> = split_word_bound_indices(sample).collect();
        let expected: Vec<(usize, &str)> = sample.split_word_bound_indices().collect();
        assert_eq!(got, expected, "split_word_bound_indices mismatch for {sample:?}");
    }
}