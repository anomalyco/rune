//! Unit tests for reusable `CheckScratch`, `Dictionary::check_with_scratch`, and
//! `Dictionary::suggest` n-gram parity (`#![no_std]` + `alloc`).

use alloc::string::String;
use alloc::vec::Vec;

use crate::CheckScratch;
use crate::Dictionary;
use crate::error::MAX_WORD_BYTES;

fn repeat_str(s: &str, count: usize) -> String {
    let mut out = String::with_capacity(s.len().saturating_mul(count));
    for _ in 0..count {
        out.push_str(s);
    }
    out
}

fn suggest(dict: &Dictionary, word: &str) -> Vec<String> {
    let mut out = Vec::new();
    dict.suggest(word, &mut out);
    out
}

fn assert_scratch_empty(scratch: &CheckScratch) {
    assert!(scratch.0.stem.is_empty(), "stem must be empty");
    assert!(scratch.0.mid.is_empty(), "mid must be empty");
    assert!(scratch.0.case_a.is_empty(), "case_a must be empty");
    assert!(scratch.0.case_b.is_empty(), "case_b must be empty");
    assert!(scratch.0.cleaned.is_empty(), "cleaned must be empty");
}

#[test]
fn check_with_scratch_matches_check_across_cases_affixes_compounds_and_ignore() {
    let aff = "\
SET UTF-8
IGNORE '
ICONV 1
ICONV \u{2019} '
KEEPCASE K
FORBIDDENWORD !
NEEDAFFIX N
CIRCUMFIX X
COMPOUNDMIN 2
COMPOUNDFLAG C
BREAK 1
BREAK -
PFX U Y 1
PFX U 0 un .
PFX G Y 1
PFX G 0 ge/X .
SFX E Y 1
SFX E 0 ed/X .
SFX S Y 1
SFX S 0 s .
";
    let dic = "\
10
hello
cat/SC
dog/SC
happy/U
mach/NGE
iPhone/S
keep/K
bad/!
badword/!
cafe\u{0301}
";
    let dict = Dictionary::new(aff, dic).expect("parse parity dict");
    let probes = [
        ("", false),
        ("hello", true),
        ("Hello", true),
        ("HELLO", true),
        ("hElLo", false),
        ("iPhone", true),
        ("Iphone", false),
        ("IPHONE", true),
        ("iPhones", true),
        ("cats", true),
        ("Cats", true),
        ("CATS", true),
        ("unhappy", true),
        ("Unhappy", true),
        ("UNHAPPY", true),
        ("catdog", true),
        ("CATDOG", true),
        ("cat-dog", true),
        ("cat-missing", false),
        ("keep", true),
        ("Keep", false),
        ("KEEP", false),
        ("bad", false),
        ("Bad", false),
        ("BAD", false),
        ("badword", false),
        ("he'llo", true),
        ("he\u{2019}llo", true),
        ("'cat's'", true),
        ("'''", false),
        ("gemached", true),
        ("gemach", false),
        ("mached", false),
        ("mach", false),
        ("cafe\u{0301}", true),
        ("unknown", false),
    ];

    let mut scratch = CheckScratch::new();
    for &(word, expected) in &probes {
        let via_check = dict.check(word);
        let via_scratch = dict.check_with_scratch(word, &mut scratch);
        assert_eq!(via_check, expected, "check({word:?})");
        assert_eq!(via_scratch, via_check, "forward parity for {word:?}");
        assert_scratch_empty(&scratch);
    }
    // Reverse order with the same scratch confirms prior buffers never leak across words.
    for &(word, _) in probes.iter().rev() {
        assert_eq!(
            dict.check_with_scratch(word, &mut scratch),
            dict.check(word),
            "reverse parity for {word:?}"
        );
        assert_scratch_empty(&scratch);
    }
}

#[test]
fn check_with_scratch_matches_compoundrule_nfa() {
    let aff = "\
SET UTF-8
COMPOUNDMIN 1
ONLYINCOMPOUND c
COMPOUNDRULE 2
COMPOUNDRULE n*1t
COMPOUNDRULE n*mp
";
    let dic = "7\n0/nm\n0th/pt\n1/n1\n1st/p\n1th/tc\n2/nm\n2nd/p\n";
    let dict = Dictionary::new(aff, dic).expect("parse compoundrule dict");
    let mut scratch = CheckScratch::default();
    for word in ["1st", "21st", "21ST", "100th", "1th", "11st", "211st", ""] {
        assert_eq!(
            dict.check_with_scratch(word, &mut scratch),
            dict.check(word),
            "compoundrule parity for {word:?}"
        );
        assert_scratch_empty(&scratch);
    }
}

#[test]
fn check_scratch_clears_stale_contents_and_shrinks_after_oversized_word() {
    let dict = Dictionary::new("SET UTF-8\nIGNORE '\n", "1\nhello\n").expect("parse dict");
    let mut scratch = CheckScratch::new();
    scratch.0.stem.push_str("stale_hello");
    scratch.0.mid.push_str("stale_mid");
    scratch.0.case_a.push_str("stale_a");
    scratch.0.case_b.push_str("stale_b");
    scratch.0.cleaned.push_str("hello");

    assert!(!dict.check_with_scratch("nope", &mut scratch));
    assert_scratch_empty(&scratch);

    // Words strictly larger than MAX_WORD_BYTES are rejected and leave scratch empty.
    let too_long = repeat_str("A", MAX_WORD_BYTES + 128);
    assert!(!dict.check_with_scratch(&too_long, &mut scratch));
    assert_scratch_empty(&scratch);

    // 2,048 copies of U+0130 ('İ') are 4,096 UTF-8 bytes and expand to 6,144 bytes when lowercased;
    // check_with_scratch shrinks retained buffers back to at most MAX_WORD_BYTES.
    let expanding = repeat_str("\u{0130}", MAX_WORD_BYTES / 2);
    assert_eq!(expanding.len(), MAX_WORD_BYTES);
    assert!(!dict.check_with_scratch(&expanding, &mut scratch));
    assert_scratch_empty(&scratch);
    for cap in [
        scratch.0.stem.capacity(),
        scratch.0.mid.capacity(),
        scratch.0.case_a.capacity(),
        scratch.0.case_b.capacity(),
        scratch.0.cleaned.capacity(),
    ] {
        assert!(cap <= MAX_WORD_BYTES, "capacity {cap} exceeded MAX_WORD_BYTES");
    }

    // Exercise retained capacity reuse on both case folding and IGNORE stripping, then shrink.
    let long_ascii = repeat_str("A", 1_024);
    assert!(!dict.check_with_scratch(&long_ascii, &mut scratch));
    assert!(scratch.0.case_a.capacity() >= 1_024);
    let mut long_ignored = repeat_str("a", 512);
    long_ignored.push('\'');
    assert!(!dict.check_with_scratch(&long_ignored, &mut scratch));
    assert!(scratch.0.cleaned.capacity() >= 512);

    scratch.clear_and_shrink(32);
    assert_scratch_empty(&scratch);
    assert!(scratch.0.case_a.capacity() <= 32);
    assert!(scratch.0.cleaned.capacity() <= 32);

    scratch.clear_and_shrink(0);
    assert_eq!(scratch.0.case_a.capacity(), 0);
    assert_eq!(scratch.0.cleaned.capacity(), 0);
}

#[test]
fn ngram_suggest_preserves_order_and_ascii_length_bound() {
    let stem_64 = repeat_str("ab", 32);
    let mut over_64 = repeat_str("cd", 32);
    over_64.push('c');
    assert_eq!(stem_64.len(), 64);
    assert_eq!(over_64.len(), 65);

    let mut dic = String::from(
        "10\ntomorrow\ntomorrows\ndisappoint\nrestaurant\nrhythm\n\
         r\u{00e9}sum\u{00e9}\n\
         \u{043f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}\nbizarre\n",
    );
    dic.push_str(&stem_64);
    dic.push('\n');
    dic.push_str(&over_64);
    dic.push('\n');

    let dict = Dictionary::new("SET UTF-8\n", &dic).expect("parse ngram dict");
    assert_eq!(suggest(&dict, "tommorow"), ["tomorrow", "tomorrows"]);
    assert_eq!(suggest(&dict, "dissapoint"), ["disappoint"]);
    assert_eq!(suggest(&dict, "r\u{00e9}summe"), ["r\u{00e9}sum\u{00e9}"]);
    assert_eq!(
        suggest(&dict, "\u{043f}\u{0440}\u{0438}\u{0435}\u{0435}\u{0442}"),
        ["\u{043f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442}"]
    );
    assert!(suggest(&dict, "zzzzzz").is_empty());

    // Exact 64-char ASCII stem survives the pre-filter; 65-char ASCII stem is excluded.
    let mut query_64 = repeat_str("ab", 31);
    query_64.push_str("xy");
    assert_eq!(suggest(&dict, &query_64), [stem_64.as_str()]);
    let query_over = repeat_str("cd", 32);
    assert!(suggest(&dict, &query_over).is_empty());
}
