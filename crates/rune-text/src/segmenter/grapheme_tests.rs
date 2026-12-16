use rune_unicode::grapheme_boundaries;

use super::*;

#[test]
fn grapheme_indices_and_graphemes_match_uax29_edge_cases() {
    assert_eq!(graphemes("").collect::<Vec<_>>(), Vec::<&str>::new());
    assert_eq!(
        grapheme_indices("").collect::<Vec<_>>(),
        Vec::<(usize, &str)>::new()
    );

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
        // Under Unicode 15.1+ UAX #29 GB9c (Indic_Conjunct_Break), `स्` + `ते` joins via virama.
        ("नमस्ते", &["न", "म", "स्ते"]),
        ("🏴󠁧󠁢󠁥󠁮󠁧󠁿a", &["🏴󠁧󠁢󠁥󠁮󠁧󠁿", "a"]),
        (
            "ab\u{0600} cd \u{0301}ef",
            &["a", "b", "\u{0600} ", "c", "d", " \u{0301}", "e", "f"],
        ),
    ];

    for &(input, expected) in cases {
        let got: Vec<&str> = graphemes(input).collect();
        assert_eq!(got, expected, "graphemes mismatch for {input:?}");

        let got_indices: Vec<(usize, &str)> = grapheme_indices(input).collect();
        let mut offset = 0usize;
        let expected_indices: Vec<(usize, &str)> = expected
            .iter()
            .map(|&s| {
                let pair = (offset, s);
                offset += s.len();
                pair
            })
            .collect();
        assert_eq!(offset, input.len(), "expected slices must span {input:?}");
        assert_eq!(
            got_indices, expected_indices,
            "grapheme_indices mismatch for {input:?}"
        );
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
        "👍🏽👍🏽👍🏽",
        "👨‍👩‍👧‍👦👨‍👩‍👧‍👦",
        "한글테스트",
    ];

    for sample in samples {
        let expected_bounds: Vec<usize> = grapheme_boundaries(sample).collect();

        // Forward walk via next_grapheme_boundary.
        let mut forward = vec![0];
        let mut cur = 0;
        while cur < sample.len() {
            let next = next_grapheme_boundary(sample, cur);
            assert!(
                next > cur,
                "next_grapheme_boundary stalled at {cur} in {sample:?}"
            );
            forward.push(next);
            cur = next;
        }
        assert_eq!(
            forward, expected_bounds,
            "forward walk mismatch for {sample:?}"
        );
        assert_eq!(next_grapheme_boundary(sample, sample.len()), sample.len());

        // Backward walk via prev_grapheme_boundary.
        let mut backward = vec![sample.len()];
        let mut cur = sample.len();
        while cur > 0 {
            let prev = prev_grapheme_boundary(sample, cur);
            assert!(
                prev < cur,
                "prev_grapheme_boundary stalled at {cur} in {sample:?}"
            );
            backward.push(prev);
            cur = prev;
        }
        backward.reverse();
        assert_eq!(
            backward, expected_bounds,
            "backward walk mismatch for {sample:?}"
        );
        assert_eq!(prev_grapheme_boundary(sample, 0), 0);
    }
}

fn ref_ceil(s: &str, at: usize) -> usize {
    let at = s.ceil_char_boundary(at.min(s.len()));
    grapheme_boundaries(s).find(|&b| b >= at).unwrap_or(s.len())
}

fn ref_floor(s: &str, at: usize) -> usize {
    let at = s.floor_char_boundary(at.min(s.len()));
    let mut prev = 0;
    for b in grapheme_boundaries(s) {
        if b > at {
            break;
        }
        prev = b;
    }
    prev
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
        "日本語テスト",
        "👍🏽👍🏽👍🏽",
        "👨‍👩‍👧‍👦👨‍👩‍👧‍👦",
        "한글테스트",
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
fn next_and_prev_grapheme_boundary_match_whole_string_at_mid_cluster_offsets() {
    // Mid-cluster flag pair: "🇺🇸🇯🇵" has whole-string boundaries [0, 8, 16].
    // At byte 4 (between 🇺 and 🇸), next must advance to 8 (not 12 by re-pairing 🇸🇯).
    let pair = "🇺🇸🇯🇵";
    assert_eq!(next_grapheme_boundary(pair, 0), 8);
    assert_eq!(next_grapheme_boundary(pair, 4), 8);
    assert_eq!(next_grapheme_boundary(pair, 8), 16);
    assert_eq!(next_grapheme_boundary(pair, 12), 16);
    assert_eq!(prev_grapheme_boundary(pair, 4), 0);
    assert_eq!(prev_grapheme_boundary(pair, 8), 0);
    assert_eq!(prev_grapheme_boundary(pair, 12), 8);
    assert_eq!(prev_grapheme_boundary(pair, 16), 8);

    // 5 consecutive regional indicators pair from the left: [🇺🇸][🇺🇸][🇺].
    let flags = "🇺🇸🇺🇸🇺";
    let ri_len = '🇺'.len_utf8();
    assert_eq!(prev_grapheme_boundary(flags, flags.len()), 4 * ri_len);
    assert_eq!(prev_grapheme_boundary(flags, 4 * ri_len), 2 * ri_len);
    assert_eq!(prev_grapheme_boundary(flags, 2 * ri_len), 0);

    // Mid-cluster ZWJ family, Indic conjunct, and combining accent offsets match whole-string cuts.
    for sample in ["🇺🇸🇯🇵", "👨‍👩‍👧‍👦!", "नमस्ते!", "cafe\u{0301}!", "a\r\nb"]
    {
        let bounds: Vec<usize> = grapheme_boundaries(sample).collect();
        for byte in 0..=sample.len() {
            let expected_next = bounds
                .iter()
                .copied()
                .find(|&b| b > byte)
                .unwrap_or(sample.len());
            assert_eq!(
                next_grapheme_boundary(sample, byte),
                expected_next,
                "next_grapheme_boundary mismatch at byte {byte} in {sample:?}"
            );
            let expected_prev = bounds
                .iter()
                .copied()
                .rev()
                .find(|&b| b < byte.min(sample.len()))
                .unwrap_or(0);
            if sample.is_char_boundary(byte) {
                assert_eq!(
                    prev_grapheme_boundary(sample, byte),
                    expected_prev,
                    "prev_grapheme_boundary mismatch at byte {byte} in {sample:?}"
                );
            }
        }
    }
}

#[test]
fn unicode_random_access_boundaries_on_long_cjk_hangul_and_emoji_runs() {
    let cjk = "日本語".repeat(1000);
    let mid = cjk.floor_char_boundary(cjk.len() / 2);
    assert_eq!(mid - prev_grapheme_boundary(&cjk, mid), 3);
    assert_eq!(next_grapheme_boundary(&cjk, mid) - mid, 3);

    let hangul = "한글".repeat(1000);
    let h_mid = hangul.floor_char_boundary(hangul.len() / 2);
    assert_eq!(h_mid - prev_grapheme_boundary(&hangul, h_mid), 3);
    assert_eq!(next_grapheme_boundary(&hangul, h_mid) - h_mid, 3);

    let skin_emoji = "👍🏽".repeat(1000);
    let e_mid = (skin_emoji.len() / 16) * 8;
    assert_eq!(e_mid - prev_grapheme_boundary(&skin_emoji, e_mid), 8);
    assert_eq!(next_grapheme_boundary(&skin_emoji, e_mid) - e_mid, 8);
    assert_eq!(next_grapheme_boundary(&skin_emoji, e_mid + 4), e_mid + 8);

    // Decomposed Hangul (L + V jamo pairs, 6 bytes per syllable).
    let jamo = "가".repeat(1000);
    let j_mid = (jamo.len() / 12) * 6;
    assert_eq!(j_mid - prev_grapheme_boundary(&jamo, j_mid), 6);
    assert_eq!(next_grapheme_boundary(&jamo, j_mid) - j_mid, 6);

    // Ordinary Devanagari letters without virama: 3 bytes per cluster.
    let deva = "कखगघ".repeat(500);
    let d_mid = deva.floor_char_boundary(deva.len() / 2);
    assert_eq!(d_mid - prev_grapheme_boundary(&deva, d_mid), 3);
    assert_eq!(next_grapheme_boundary(&deva, d_mid) - d_mid, 3);
    // Verify GB9c conjuncts embedded in Devanagari text stay completely intact at every byte.
    let conjunct = "कखनमस्तेगघ";
    for byte in 0..=conjunct.len() {
        assert_eq!(
            ceil_grapheme_boundary(conjunct, byte),
            ref_ceil(conjunct, byte)
        );
        assert_eq!(
            floor_grapheme_boundary(conjunct, byte),
            ref_floor(conjunct, byte)
        );
    }
}

#[test]
fn split_word_bound_indices_matches_uax29_including_cjk() {
    assert_eq!(
        split_word_bound_indices("").collect::<Vec<_>>(),
        Vec::<(usize, &str)>::new()
    );

    let cases: &[(&str, &[&str])] = &[
        ("hello world", &["hello", " ", "world"]),
        ("can't stop, won't stop!", &["can't", " ", "stop", ",", " ", "won't", " ", "stop", "!"]),
        ("foo_bar 1,000.50 baz", &["foo_bar", " ", "1,000.50", " ", "baz"]),
        ("café résumé naïve", &["café", " ", "résumé", " ", "naïve"]),
        ("🚀 hello world", &["🚀", " ", "hello", " ", "world"]),
        ("👨‍👩‍👧‍👦 🇺🇸🇯🇵!", &["👨‍👩‍👧‍👦", " ", "🇺🇸", "🇯🇵", "!"]),
        ("  leading and trailing  ", &["  ", "leading", " ", "and", " ", "trailing", "  "]),
        ("alpha\r\nbeta\ngamma", &["alpha", "\r\n", "beta", "\n", "gamma"]),
        // CJK ideographs segment per ideograph under pure UAX #29 WB999.
        ("日本語", &["日", "本", "語"]),
        ("hello 世界 test", &["hello", " ", "世", "界", " ", "test"]),
        ("日本語、カタカナとひらがな！123円", &["日", "本", "語", "、", "カタカナ", "と", "ひ", "ら", "が", "な", "！", "123", "円"]),
        ("שלום עולם \"בדיקה\" 'א'", &["שלום", " ", "עולם", " ", "\"", "בדיקה", "\"", " ", "'", "א'"]),
        ("a\u{0301}b\u{0301} c\u{200D}d", &["a\u{0301}b\u{0301}", " ", "c\u{200D}d"]),
        ("\u{200D}ℹa", &["\u{200D}ℹa"]),
        ("foo.bar:baz 1.5 1,000", &["foo.bar:baz", " ", "1.5", " ", "1,000"]),
    ];
    for &(sample, expected) in cases {
        let got: Vec<(usize, &str)> = split_word_bound_indices(sample).collect();
        let mut offset = 0usize;
        let expected_indices: Vec<(usize, &str)> = expected
            .iter()
            .map(|&s| {
                let pair = (offset, s);
                offset += s.len();
                pair
            })
            .collect();
        assert_eq!(offset, sample.len());
        assert_eq!(got, expected_indices, "split_word_bound_indices mismatch for {sample:?}");
    }

    // Explicit per-ideograph assertion for "日本語" and "hello 世界 test".
    let jp: Vec<&str> = split_word_bound_indices("日本語").map(|(_, w)| w).collect();
    assert_eq!(jp, vec!["日", "本", "語"]);
    let mixed: Vec<&str> = split_word_bound_indices("hello 世界 test")
        .map(|(_, w)| w)
        .collect();
    assert_eq!(mixed, vec!["hello", " ", "世", "界", " ", "test"]);
}
