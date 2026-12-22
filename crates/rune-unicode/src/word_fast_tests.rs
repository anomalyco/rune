use alloc::string::String;
use alloc::vec::Vec;

use crate::lookup;

use super::{
    SWAR_HI, SWAR_LO7, eq_byte, expected_ascii_wb, in_range_lo7, is_ascii_ident, not_ident_mask,
    not_space_mask, split_word_bound_indices, word_break_boundaries,
};

fn assert_words(input: &str, expected: &[&str]) {
    let pairs: Vec<(usize, &str)> = split_word_bound_indices(input).collect();
    let slices: Vec<&str> = pairs.iter().map(|&(_, s)| s).collect();
    assert_eq!(slices.as_slice(), expected, "segments for {input:?}");

    let mut pos = 0usize;
    let mut expected_bounds = Vec::with_capacity(pairs.len() + 1);
    expected_bounds.push(0usize);
    for &(off, seg) in &pairs {
        assert_eq!(off, pos, "offset for {input:?}");
        pos += seg.len();
        expected_bounds.push(pos);
    }
    assert_eq!(pos, input.len(), "total byte length for {input:?}");

    let bounds: Vec<usize> = word_break_boundaries(input).collect();
    assert_eq!(bounds, expected_bounds, "boundaries for {input:?}");
}

#[test]
fn ascii_word_break_table_matches_fast_path() {
    for b in 0u8..128u8 {
        let props = lookup(char::from(b));
        assert_eq!(
            props.word_break(),
            expected_ascii_wb(b),
            "WordBreak mismatch for ASCII {b:#04x}",
        );
        assert!(
            !props.is_extended_pictographic(),
            "ASCII {b:#04x} must not be Extended_Pictographic",
        );
    }
}

#[test]
fn swar_masks_are_carry_free_and_exact() {
    const BOUNDARIES: &[u8] = &[
        0x00, 0x01, 0x1F, 0x20, 0x21, 0x2F, 0x30, 0x39, 0x3A, 0x40, 0x41, 0x5A, 0x5B, 0x5E, 0x5F,
        0x60, 0x61, 0x7A, 0x7B, 0x7F, 0x80, 0xA0, 0xBF, 0xC1, 0xDF, 0xE1, 0xFE, 0xFF,
    ];

    for b in 0u8..=u8::MAX {
        for lane in 0usize..8usize {
            let mut lanes = [b'a'; 8];
            lanes[lane] = b;
            let w = u64::from_le_bytes(lanes);
            let want_not_ident = if is_ascii_ident(b) {
                0u64
            } else {
                0x80u64 << (lane * 8)
            };
            assert_eq!(not_ident_mask(w), want_not_ident, "b={b:#04x} lane={lane}");
            if !is_ascii_ident(b) {
                assert_eq!((not_ident_mask(w).trailing_zeros() >> 3) as usize, lane);
            }
        }
    }

    for &a in BOUNDARIES {
        for &b in BOUNDARIES {
            let lanes = [a, b, a, b, 0xFF, 0x00, 0x7F, 0x80];
            let w = u64::from_le_bytes(lanes);
            let mut exp_ident = 0u64;
            let mut exp_space = 0u64;
            let mut exp_eq = 0u64;
            let mut exp_range = 0u64;
            for (i, &x) in lanes.iter().enumerate() {
                let bit = 0x80u64 << (i * 8);
                if !is_ascii_ident(x) {
                    exp_ident |= bit;
                }
                if x != b' ' {
                    exp_space |= bit;
                }
                if x == a {
                    exp_eq |= bit;
                }
                let lo = x & 0x7F;
                if lo.is_ascii_uppercase() {
                    exp_range |= bit;
                }
            }
            assert_eq!(not_ident_mask(w), exp_ident, "a={a:#04x} b={b:#04x}");
            assert_eq!(not_space_mask(w), exp_space, "a={a:#04x} b={b:#04x}");
            assert_eq!(eq_byte(w, a), exp_eq, "a={a:#04x} b={b:#04x}");
            assert_eq!(
                in_range_lo7(w & SWAR_LO7, b'A', b'Z'),
                exp_range,
                "a={a:#04x} b={b:#04x}",
            );
            assert_eq!(not_ident_mask(w) & !SWAR_HI, 0u64);
            assert_eq!(not_space_mask(w) & !SWAR_HI, 0u64);
        }
    }
}

#[test]
fn ident_and_space_alignment_sweeps() {
    assert_words("", &[]);
    for len in 1usize..=24usize {
        let mut ident = String::with_capacity(len);
        for i in 0usize..len {
            let ch = match i % 4 {
                0 => 'a',
                1 => 'Z',
                2 => '7',
                _ => '_',
            };
            ident.push(ch);
        }
        assert_words(&ident, &[ident.as_str()]);

        let mut ident_bang = ident.clone();
        ident_bang.push('!');
        assert_words(&ident_bang, &[ident.as_str(), "!"]);

        let mut ident_crlf = ident.clone();
        ident_crlf.push_str("\r\n");
        assert_words(&ident_crlf, &[ident.as_str(), "\r\n"]);

        let spaces = " ".repeat(len);
        assert_words(&spaces, &[spaces.as_str()]);

        let mut spaced = spaces.clone();
        spaced.push_str(&ident);
        spaced.push(' ');
        assert_words(&spaced, &[spaces.as_str(), ident.as_str(), " "]);
    }
}

#[test]
fn ascii_bridges_and_non_bridges() {
    let cases: &[(&str, &[&str])] = &[
        ("a.b", &["a.b"]),
        ("a..b", &["a", ".", ".", "b"]),
        ("a.", &["a", "."]),
        (".a", &[".", "a"]),
        ("a.1", &["a", ".", "1"]),
        ("1.a", &["1", ".", "a"]),
        ("a_b.c", &["a_b.c"]),
        ("a_.c", &["a_", ".", "c"]),
        ("1_2,3", &["1_2,3"]),
        ("1_,3", &["1_", ",", "3"]),
        ("a1.2", &["a1.2"]),
        ("1a.b", &["1a.b"]),
        ("1a,2", &["1a", ",", "2"]),
        ("1,234.56", &["1,234.56"]),
        ("can't", &["can't"]),
        ("'quoted'", &["'", "quoted", "'"]),
        ("1'2", &["1'2"]),
        ("1'a", &["1", "'", "a"]),
        ("a'1", &["a", "'", "1"]),
        ("a:b", &["a:b"]),
        ("a:1", &["a", ":", "1"]),
        ("1:2", &["1", ":", "2"]),
        ("a;b", &["a", ";", "b"]),
        ("1;2", &["1;2"]),
        ("a,b", &["a", ",", "b"]),
        ("a\"b", &["a", "\"", "b"]),
        ("1\"2", &["1", "\"", "2"]),
        ("\"hello\"", &["\"", "hello", "\""]),
    ];
    for &(input, expected) in cases {
        assert_words(input, expected);
    }

    for len in [7usize, 8, 9, 15, 16, 17] {
        let letters = "x".repeat(len);
        let mut joined = letters.clone();
        joined.push_str(".y");
        assert_words(&joined, &[joined.as_str()]);

        let mut dotted = letters.clone();
        dotted.push('.');
        assert_words(&dotted, &[letters.as_str(), "."]);

        let mut doubled = letters.clone();
        doubled.push_str("..");
        assert_words(&doubled, &[letters.as_str(), ".", "."]);

        let digits = "1".repeat(len);
        let mut num_joined = digits.clone();
        num_joined.push_str(",2");
        assert_words(&num_joined, &[num_joined.as_str()]);

        let mut num_split = digits.clone();
        num_split.push_str(",a");
        assert_words(&num_split, &[digits.as_str(), ",", "a"]);
    }
}

#[test]
fn non_ascii_hebrew_combining_and_zwj_transitions() {
    let cases: &[(&str, &[&str])] = &[
        ("\"\u{05E9}\u{05DC}\u{05D5}\u{05DD}\"", &["\"", "\u{05E9}\u{05DC}\u{05D5}\u{05DD}", "\""]),
        ("\u{05E9}\"\u{05DD}", &["\u{05E9}\"\u{05DD}"]),
        ("a\u{05E9}\"\u{05DD}", &["a\u{05E9}\"\u{05DD}"]),
        ("a\u{05E9}'", &["a\u{05E9}'"]),
        ("a'", &["a", "'"]),
        ("a\"\u{05E9}", &["a", "\"", "\u{05E9}"]),
        ("foo_\u{30AB}\u{30BF}", &["foo_\u{30AB}\u{30BF}"]),
        ("foo\u{00E9}", &["foo\u{00E9}"]),
        ("foo\u{65E5}", &["foo", "\u{65E5}"]),
        (" \u{200D} ", &[" \u{200D}", " "]),
        ("  \u{0301}", &["  \u{0301}"]),
        ("  \u{0301} ", &["  \u{0301}", " "]),
        ("  \u{2000} ", &["  \u{2000} "]),
        (".\u{0301}", &[".\u{0301}"]),
        (".\u{200D}\u{1F600}", &[".\u{200D}\u{1F600}"]),
        ("a:\u{200D}\u{1F600}", &["a", ":\u{200D}\u{1F600}"]),
        ("12345678:\u{200D}\u{1F600}", &["12345678", ":\u{200D}\u{1F600}"]),
        ("abcdefgh:\u{200D}\u{1F600}", &["abcdefgh", ":\u{200D}\u{1F600}"]),
        ("\u{200D}\u{1F600}a", &["\u{200D}\u{1F600}", "a"]),
        ("a.\u{0301}b", &["a.\u{0301}b"]),
        ("a:\u{0301}", &["a", ":\u{0301}"]),
        ("1,\u{0301}2", &["1,\u{0301}2"]),
    ];
    for &(input, expected) in cases {
        assert_words(input, expected);
    }

    for len in [1usize, 7, 8, 9, 15, 16, 17] {
        let mut word_mark = "a".repeat(len);
        word_mark.push('\u{0301}');
        assert_words(&word_mark, &[word_mark.as_str()]);

        let mut word_mark_bang = word_mark.clone();
        word_mark_bang.push('!');
        assert_words(&word_mark_bang, &[word_mark.as_str(), "!"]);

        let mut sp_mark = " ".repeat(len);
        sp_mark.push('\u{0301}');
        assert_words(&sp_mark, &[sp_mark.as_str()]);

        let mut sp_zwj = " ".repeat(len);
        sp_zwj.push('\u{200D}');
        let mut sp_zwj_sp = sp_zwj.clone();
        sp_zwj_sp.push(' ');
        assert_words(&sp_zwj_sp, &[sp_zwj.as_str(), " "]);
    }
}

#[test]
fn linebreaks_and_cached_lookahead_handoffs() {
    let cases: &[(&str, &[&str])] = &[
        ("\r\n", &["\r\n"]),
        ("\r", &["\r"]),
        ("\n", &["\n"]),
        ("\r\r\n", &["\r", "\r\n"]),
        ("\n\r", &["\n", "\r"]),
        ("\x0B", &["\x0B"]),
        ("\x0C", &["\x0C"]),
        ("\r\u{0301}", &["\r", "\u{0301}"]),
        ("\n\u{0301}", &["\n", "\u{0301}"]),
        ("\x0B\u{0301}", &["\x0B", "\u{0301}"]),
        ("\x0C\u{0301}", &["\x0C", "\u{0301}"]),
        ("a\r\nb", &["a", "\r\n", "b"]),
        ("\t\t", &["\t", "\t"]),
        ("!!", &["!", "!"]),
        ("\t ", &["\t", " "]),
        (" \t", &[" ", "\t"]),
        ("\u{65E5}hello", &["\u{65E5}", "hello"]),
        ("\u{65E5}   !", &["\u{65E5}", "   ", "!"]),
        ("\u{65E5}\r\n", &["\u{65E5}", "\r\n"]),
        ("\u{65E5}!", &["\u{65E5}", "!"]),
        ("\u{65E5}a.b", &["\u{65E5}", "a.b"]),
        ("\u{65E5}a\u{00E9}", &["\u{65E5}", "a\u{00E9}"]),
        ("\u{65E5}  \u{0301} ", &["\u{65E5}", "  \u{0301}", " "]),
        ("a..", &["a", ".", "."]),
        ("a.\u{0301}", &["a", ".\u{0301}"]),
        ("\u{05E9}\u{05DC}\u{05D5}\u{05DD}..", &["\u{05E9}\u{05DC}\u{05D5}\u{05DD}", ".", "."]),
        ("a:\u{65E5}", &["a", ":", "\u{65E5}"]),
        ("\u{1F1FA}\u{1F1F8}hello", &["\u{1F1FA}\u{1F1F8}", "hello"]),
        ("\u{200D}hello", &["\u{200D}", "hello"]),
        ("a.\u{200D}\u{1F600}", &["a", ".\u{200D}\u{1F600}"]),
    ];
    for &(input, expected) in cases {
        assert_words(input, expected);
    }
}
