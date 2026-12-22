use alloc::borrow::Cow;
use alloc::string::String;

use super::{compose_canonical, decompose_nfd, normalize_nfc, to_nfc, to_nfd};

fn assert_nfc_borrowed(input: &str) {
    assert!(
        matches!(to_nfc(input), Cow::Borrowed(borrowed) if borrowed == input),
        "expected Cow::Borrowed for {input:?}",
    );
    let mut out = String::from("stale");
    normalize_nfc(input, &mut out);
    assert_eq!(out, input, "normalize_nfc mismatch for {input:?}");
}

fn assert_nfc_owned(input: &str, expected: &str) {
    assert!(
        matches!(to_nfc(input), Cow::Owned(owned) if owned == expected),
        "expected Cow::Owned({expected:?}) for {input:?}",
    );
    let mut out = String::from("stale");
    normalize_nfc(input, &mut out);
    assert_eq!(out, expected, "normalize_nfc mismatch for {input:?}");
}

#[test]
fn ascii_lengths_and_swar_boundaries() {
    for len in 0..=65 {
        let mut s = String::with_capacity(len);
        for i in 0..len {
            s.push(char::from(b'a' + (i % 26) as u8));
        }
        assert_nfc_borrowed(&s);
        assert!(matches!(to_nfd(&s), Cow::Borrowed(b) if b == s.as_str()));
        let mut nfd = String::from("dirty");
        decompose_nfd(&s, &mut nfd);
        assert_eq!(nfd, s);
    }

    for offset in 0..=17 {
        let mut nfc_str = String::new();
        for _ in 0..offset {
            nfc_str.push('x');
        }
        nfc_str.push_str("\u{2014}");
        nfc_str.push_str("tail0123456789");
        assert_nfc_borrowed(&nfc_str);

        let mut nfd_str = String::new();
        for _ in 0..offset {
            nfd_str.push('x');
        }
        nfd_str.push_str("e\u{0301}tail0123456789");
        let mut expected = String::new();
        for _ in 0..offset {
            expected.push('x');
        }
        expected.push_str("\u{00E9}tail0123456789");
        assert_nfc_owned(&nfd_str, &expected);
    }
}

#[test]
fn ascii_holds_back_final_byte_before_combining_mark() {
    assert_nfc_owned("a\u{0301}", "\u{00E1}");
    assert_nfc_owned("ba\u{0301}", "b\u{00E1}");
    assert_nfc_owned("hello\u{0301}", "hell\u{00F3}");
    assert_nfc_owned("a\u{0301}b", "\u{00E1}b");
    assert_nfc_owned("hello\u{0301} world", "hell\u{00F3} world");
    assert_nfc_owned("1234567e\u{0301}", "1234567\u{00E9}");
    assert_nfc_owned("12345678e\u{0301}", "12345678\u{00E9}");
    assert_nfc_owned("123456789e\u{0301}", "123456789\u{00E9}");
}

#[test]
fn already_nfc_prose_and_scripts_borrow() {
    let samples = [
        "",
        "a",
        "caf\u{00E9}",
        "na\u{00EF}ve fa\u{00E7}ade r\u{00E9}sum\u{00E9}",
        "caf\u{00E9} \u{2014} great",
        "Wait\u{2026} don\u{2019}t go!",
        "日本語テスト",
        "한국어 가나다 각",
        "Привет мир",
        "emoji \u{1F389}\u{1F680} ok",
        "mixed ASCII \u{2014} caf\u{00E9} \u{2014} 日本語 \u{2014} 각 \u{2014} ok",
        "ab\u{0301}",
        "x\u{00E9}\u{0301}y",
        "boundary\u{02FF}ok",
    ];
    for sample in samples {
        assert_nfc_borrowed(sample);
    }
}

#[test]
fn latin_precomposed_plus_mark_reorders_and_recomposes() {
    assert_nfc_owned("\u{00E9}\u{0323}", "\u{1EB9}\u{0301}");
    assert_nfc_owned("caf\u{00E9}\u{0323}!", "caf\u{1EB9}\u{0301}!");
    assert_nfc_owned("\u{1E0A}\u{0323}", "\u{1E0C}\u{0307}");
    assert_nfc_owned("e\u{0301}\u{0301}", "\u{00E9}\u{0301}");
    assert_nfc_borrowed("\u{00E9}\u{0301}");
    assert_nfc_owned("a\u{0302}\u{0301}", "\u{1EA5}");
    assert_nfc_owned("a\u{0301}\u{0302}", "\u{00E1}\u{0302}");
    assert_nfc_owned("A\u{0302}\u{0301}", "\u{1EA4}");
    assert_nfc_owned("A\u{0301}\u{0302}", "\u{00C1}\u{0302}");
    assert_nfc_owned("e\u{0302}\u{0323}", "\u{1EC7}");
}

#[test]
fn hangul_composition_and_blocking() {
    assert_nfc_owned("\u{1100}\u{1161}", "\u{AC00}");
    assert_nfc_owned("\u{1100}\u{1161}\u{11A8}", "\u{AC01}");
    assert_nfc_owned("\u{AC00}\u{11A8}", "\u{AC01}");
    assert_nfc_borrowed("\u{AC00}");
    assert_nfc_borrowed("\u{AC01}");
    assert_nfc_borrowed("\u{AC01}\u{11A8}");
    assert_nfc_borrowed("\u{AC00}\u{0301}\u{11A8}");
    assert_nfc_borrowed("\u{1100}\u{0301}\u{1161}");
    assert_nfc_owned("hi \u{1100}\u{1161}\u{11A8} bye", "hi \u{AC01} bye");
    assert_nfc_owned("\u{AC00} \u{AC00}\u{11A8}", "\u{AC00} \u{AC01}");
}

#[test]
fn multi_starter_and_composition_exclusions() {
    assert_nfc_owned("\u{09C7}\u{09BE}", "\u{09CB}");
    assert_nfc_borrowed("\u{09CB}");
    assert_nfc_borrowed("\u{09C7}\u{0301}\u{09BE}");
    assert_nfc_owned("\u{0CC6}\u{0CC2}\u{0CD5}", "\u{0CCB}");
    assert_nfc_owned("\u{0DD9}\u{0DCF}\u{0DCA}", "\u{0DDD}");
    assert_nfc_owned("\u{0F43}", "\u{0F42}\u{0FB7}");
    assert_nfc_owned("\u{0F43}a", "\u{0F42}\u{0FB7}a");
    assert_nfc_owned("x\u{0F43}y", "x\u{0F42}\u{0FB7}y");
    assert_nfc_borrowed("x\u{0F42}\u{0FB7}y");
    assert_nfc_owned("\u{1D15E}", "\u{1D157}\u{1D165}");
    assert_nfc_borrowed("\u{1D157}\u{1D165}");
    assert_nfc_owned("\u{2126}", "\u{03A9}");
    assert_nfc_owned("\u{212B}", "\u{00C5}");
    assert_nfc_owned("\u{212A}", "K");
    assert_nfc_owned("\u{F900}", "\u{8C48}");
    assert_nfc_owned("\u{2F800}", "\u{4E3D}");
    assert_nfc_owned(
        "pre \u{2126} \u{2014} \u{212B} post",
        "pre \u{03A9} \u{2014} \u{00C5} post",
    );
}

#[test]
fn non_starter_decomposables_and_leading_marks() {
    assert_nfc_owned("\u{0344}", "\u{0308}\u{0301}");
    assert_nfc_borrowed("\u{0308}\u{0301}");
    assert_nfc_owned("a\u{0344}b", "\u{00E4}\u{0301}b");
    assert_nfc_owned("\u{0F73}", "\u{0F71}\u{0F72}");
    assert_nfc_owned("a\u{0F73}b", "a\u{0F71}\u{0F72}b");
    assert_nfc_owned("a\u{0301}\u{0F73}b", "\u{00E1}\u{0F71}\u{0F72}b");
    assert_nfc_owned("a\u{0301}\u{0F75}", "\u{00E1}\u{0F71}\u{0F74}");
    assert_nfc_owned("a\u{0301}\u{0F81}", "\u{00E1}\u{0F71}\u{0F80}");
    assert_nfc_borrowed("\u{0301}");
    assert_nfc_borrowed("\u{0301}a");
    assert_nfc_borrowed("\u{0323}\u{0301}a");
    assert_nfc_owned("\u{0301}\u{0323}", "\u{0323}\u{0301}");
    assert_nfc_owned("\u{0301}\u{0323}a", "\u{0323}\u{0301}a");
    assert_nfc_owned("\u{0301}\u{0323} \u{2014} ok", "\u{0323}\u{0301} \u{2014} ok");
}

#[test]
fn mark_runs_exceeding_inline_capacity_spill_and_sort() {
    for count in [31usize, 32, 33, 34, 40, 45] {
        let mut borrowed = String::from("\u{00E1}");
        for _ in 0..count {
            borrowed.push('\u{0301}');
        }
        assert_nfc_borrowed(&borrowed);

        let mut composable = String::from("a");
        for _ in 0..count {
            composable.push('\u{0301}');
        }
        let mut expected_comp = String::from("\u{00E1}");
        for _ in 0..count - 1 {
            expected_comp.push('\u{0301}');
        }
        assert_nfc_owned(&composable, &expected_comp);

        let mut unsorted = String::from("a");
        for _ in 0..count {
            unsorted.push('\u{0301}');
        }
        unsorted.push('\u{0323}');
        unsorted.push('z');
        let mut expected_unsorted = String::from("\u{1EA1}");
        for _ in 0..count {
            expected_unsorted.push('\u{0301}');
        }
        expected_unsorted.push('z');
        assert_nfc_owned(&unsorted, &expected_unsorted);

        let mut leading_unsorted = String::new();
        for _ in 0..count {
            leading_unsorted.push('\u{0301}');
        }
        leading_unsorted.push('\u{0323}');
        let mut leading_expected = String::from("\u{0323}");
        for _ in 0..count {
            leading_expected.push('\u{0301}');
        }
        assert_nfc_borrowed(&leading_expected);
        assert_nfc_owned(&leading_unsorted, &leading_expected);
    }
}

#[test]
fn mixed_nfc_nfd_runs_and_nfd_swar_and_compose_guard() {
    assert_nfc_owned(
        "long ASCII prefix \u{2014} caf\u{00E9} \u{2014} 각 \u{1F389} e\u{0301}",
        "long ASCII prefix \u{2014} caf\u{00E9} \u{2014} 각 \u{1F389} \u{00E9}",
    );
    assert_nfc_owned(
        "e\u{0301} then long ASCII tail 0123456789 \u{2014} caf\u{00E9}",
        "\u{00E9} then long ASCII tail 0123456789 \u{2014} caf\u{00E9}",
    );
    assert_nfc_owned("e\u{0301}xe\u{0301}", "\u{00E9}x\u{00E9}");
    assert_nfc_owned("\u{00E9}a\u{0301}", "\u{00E9}\u{00E1}");

    let nfd_clean = "prefix0123456789 e\u{0301} middle0123456789 \u{1100}\u{1161}\u{11A8} end";
    assert!(matches!(to_nfd(nfd_clean), Cow::Borrowed(b) if b == nfd_clean));
    let nfc_mixed = "prefix0123456789 \u{00E9} middle0123456789 \u{AC01} end";
    assert!(matches!(to_nfd(nfc_mixed), Cow::Owned(o) if o == nfd_clean));
    let mut buf = String::from("stale");
    decompose_nfd(nfc_mixed, &mut buf);
    assert_eq!(buf, nfd_clean);

    assert_eq!(compose_canonical('A', '\0'), None);
    assert_eq!(compose_canonical('A', 'a'), None);
    assert_eq!(compose_canonical('e', '\u{02FF}'), None);
    assert_eq!(compose_canonical('\u{1100}', '\u{007F}'), None);
    assert_eq!(compose_canonical('\u{AC00}', 'A'), None);
}
