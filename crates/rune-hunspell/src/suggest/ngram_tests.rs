//! Unit tests for ASCII n-gram pre-filter parity and `NeedleNgrams` bloom-gated `ngram_3`
//! scoring against a naive reference (`#![no_std]` + `alloc`).

use alloc::vec::Vec;

use super::MAX_SUGGEST_CHARS;
use super::NeedleNgrams;
use super::ascii_char_mask;
use super::char_bit;
use super::fold_lowercase;
use super::ngram_3;

fn ngram_3_ref(needle: &[char], haystack: &[char], hay_mask: u64, any_mismatch: bool) -> i32 {
    let l1 = needle.len();
    let l2 = haystack.len();
    let max_n = l1.min(l2).min(3);
    let mut score = 0i32;
    for n in 1..=max_n {
        let mut matches = 0i32;
        if n == 1 {
            for &ch in needle {
                if (hay_mask & char_bit(ch)) != 0 && haystack.contains(&ch) {
                    matches += 1;
                }
            }
        } else {
            for sub in needle.windows(n) {
                if sub.iter().all(|&ch| (hay_mask & char_bit(ch)) != 0)
                    && haystack.windows(n).any(|w| w == sub)
                {
                    matches += 1;
                }
            }
        }
        score += matches;
        if matches == 0 {
            break;
        }
    }
    let excess = if any_mismatch {
        l2.abs_diff(l1) as i32 - 2
    } else {
        l2 as i32 - l1 as i32 - 2
    };
    if excess > 0 {
        score -= excess;
    }
    score
}

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn slice_mask(chars: &[char]) -> u64 {
    chars.iter().fold(0u64, |m, &c| m | char_bit(c))
}

#[test]
fn ascii_char_mask_matches_fold_lowercase_for_all_ascii_bytes() {
    let mut lc = Vec::new();
    for b in 0u8..=127u8 {
        let buf = [b];
        let s = core::str::from_utf8(&buf).expect("valid ascii");
        let expected = fold_lowercase(s, &mut lc);
        assert_eq!(ascii_char_mask(&buf), expected, "byte={b}");
        assert_eq!(lc.len(), 1, "byte={b}");
        assert_eq!(lc[0], char::from(b.to_ascii_lowercase()), "byte={b}");
    }
    let sample = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789'-";
    assert_eq!(ascii_char_mask(sample.as_bytes()), fold_lowercase(sample, &mut lc));
}

#[test]
fn ngram_3_matches_naive_reference_across_ascii_utf8_and_overflow_len() {
    let words = [
        "",
        "a",
        "ab",
        "abc",
        "\0\x7f",
        "\u{0080}\u{00ff}",
        "tommorow",
        "tomorrow",
        "dissapoint",
        "disappoint",
        "restaraunt",
        "restaurant",
        "caf\u{00e9}",
        "cafe\u{0301}",
        "stra\u{00df}e",
        "strasse",
        "i\u{0307}stanbul",
        "\u{043f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}",
        "\u{4e2d}\u{6587}\u{6e2c}\u{8a66}",
        "\u{1f980}\u{1f525}\u{2728}",
        "abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz01",
        "abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxyz01234567",
    ];
    let parsed: Vec<Vec<char>> = words.iter().map(|w| w.chars().collect()).collect();
    for needle in &parsed {
        let pre = NeedleNgrams::new(needle);
        assert_eq!(pre.is_some(), needle.len() <= MAX_SUGGEST_CHARS);
        for hay in &parsed {
            let hm = slice_mask(hay);
            for any_mm in [false, true] {
                let expected = ngram_3_ref(needle, hay, hm, any_mm);
                assert_eq!(ngram_3(needle, pre.as_ref(), hay, hm, any_mm), expected);
                assert_eq!(ngram_3(needle, None, hay, hm, any_mm), expected);
            }
        }
    }

    // Mismatched-length precomputed NeedleNgrams falls back safely without panicking.
    let short_pre = NeedleNgrams::new(&['a', 'b']);
    let long = ['a', 'b', 'c', 'd'];
    let hm = slice_mask(&long);
    assert_eq!(
        ngram_3(&long, short_pre.as_ref(), &long, hm, true),
        ngram_3_ref(&long, &long, hm, true)
    );

    // Deterministic randomized parity over ASCII + multi-byte UTF-8 scalars.
    let alphabet = [
        'a', 'b', 'c', 'e', 'i', 'o', 'r', 's', 't', 'z', '\0', '\x7f', '\u{0080}', '\u{00e9}',
        '\u{00df}', '\u{0436}', '\u{4e2d}', '\u{1f980}',
    ];
    let mut seed = 0x5EED_CAFE_1234_5678u64;
    let mut needle = Vec::new();
    let mut hay = Vec::new();
    for i in 0..2_000usize {
        needle.clear();
        hay.clear();
        let l1 = (next_u64(&mut seed) as usize) % 25;
        let l2 = (next_u64(&mut seed) as usize) % 25;
        for _ in 0..l1 {
            needle.push(alphabet[(next_u64(&mut seed) as usize) % alphabet.len()]);
        }
        for _ in 0..l2 {
            hay.push(alphabet[(next_u64(&mut seed) as usize) % alphabet.len()]);
        }
        let pre = NeedleNgrams::new(&needle);
        let hm = slice_mask(&hay);
        let any_mm = (i & 1) == 1;
        assert_eq!(
            ngram_3(&needle, pre.as_ref(), &hay, hm, any_mm),
            ngram_3_ref(&needle, &hay, hm, any_mm)
        );
    }
}
