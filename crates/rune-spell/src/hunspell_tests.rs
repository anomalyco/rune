//! Unit tests for per-call SipHash word deduplication (capped at `MAX_WORD_CACHE_ENTRIES`) and
//! scratch-reusing `misspelled` checks.

use std::collections::HashMap;

use super::{MAX_WORD_CACHE_ENTRIES, misspelled, misspelled_with, parse};

fn alpha_word(mut n: usize) -> String {
    let mut out = String::with_capacity(4);
    for _ in 0..4 {
        out.push(char::from(b'a' + (n % 26) as u8));
        n /= 26;
    }
    out
}

#[test]
fn misspelled_with_deduplicates_repeated_words_and_skips_non_prose() {
    assert!(misspelled_with("", |_| false).is_empty());
    assert!(misspelled_with("   \t\n  ", |_| false).is_empty());

    let text =
        "hello helo, hello! helo https://example.com foo_bar a::b a 123 HTTP camelCase hello";
    let mut calls: HashMap<String, usize> = HashMap::new();
    let bad = misspelled_with(text, |word| {
        *calls.entry(word.to_owned()).or_insert(0) += 1;
        word == "hello"
    });
    assert_eq!(bad, [(6, 10), (19, 23)]);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls.get("hello"), Some(&1));
    assert_eq!(calls.get("helo"), Some(&1));
}

#[test]
fn misspelled_with_caps_word_cache_and_preserves_parity_beyond_limit() {
    assert_eq!(MAX_WORD_CACHE_ENTRIES, 2048);
    let total = MAX_WORD_CACHE_ENTRIES + 32;
    let words: Vec<String> = (0..total).map(alpha_word).collect();

    let mut text = String::with_capacity(total * 10);
    let mut expected = Vec::new();
    for pass in 0..2 {
        for (i, w) in words.iter().enumerate() {
            if pass > 0 || i > 0 {
                text.push(' ');
            }
            let start = text.len();
            text.push_str(w);
            if w.as_bytes()[0] % 2 != 0 {
                expected.push((start, text.len()));
            }
        }
    }

    let mut calls: HashMap<String, usize> = HashMap::new();
    let got = misspelled_with(&text, |word| {
        *calls.entry(word.to_owned()).or_insert(0) += 1;
        word.as_bytes()[0] % 2 == 0
    });
    assert_eq!(got, expected);
    for w in &words[..MAX_WORD_CACHE_ENTRIES] {
        assert_eq!(calls.get(w), Some(&1), "cached word {w} should be checked once");
    }
    for w in &words[MAX_WORD_CACHE_ENTRIES..] {
        assert_eq!(calls.get(w), Some(&2), "overflow word {w} should not enter full cache");
    }
}

#[test]
fn misspelled_reuses_scratch_and_matches_multilingual_parity() {
    let en = parse(b"SET UTF-8\nSFX S Y 1\nSFX S 0 s .\n", b"3\nhello\nworld\ncat/S\n")
        .expect("parse en");
    let de = parse(b"SET UTF-8\n", b"2\nhallo\nwelt\n").expect("parse de");
    assert!(misspelled(&[], "helo wrld").is_empty());

    let text = "Hello hallo helo world welt helo cats CATS";
    let bad = misspelled(&[&en, &de], text);
    let words: Vec<&str> = bad.iter().map(|&(a, b)| &text[a..b]).collect();
    assert_eq!(words, ["helo", "helo"]);
}
