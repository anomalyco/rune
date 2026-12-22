//! Unit tests for inline 128-bit ASCII condition bitmasks and ASCII-fast byte cursors
//! (`#![no_std]` + `alloc`).

use alloc::format;
use alloc::string::String;
use core::mem::size_of;

use super::CondOp;
use super::Condition;
use super::ConditionPool;
use super::ascii_contains;
use super::set_ascii;
use crate::aff::AffixRule;
use crate::error::HunspellError;
use crate::error::MAX_CLASS_CHARS;
use crate::error::MAX_CONDITION_OPS;
use crate::error::MAX_CONDITION_POOL;

fn make_rule(cond: Condition) -> AffixRule {
    AffixRule {
        flag: 0,
        strip_off: 0,
        strip_len: 0,
        add_off: 0,
        add_len: 0,
        cont_flags: 0,
        cross: false,
        cond,
    }
}

fn repeat_char(ch: char, count: usize) -> String {
    core::iter::repeat_n(ch, count).collect()
}

fn assert_single_ascii_class(pool: &ConditionPool, cond: Condition, target: u8, negated: bool) {
    for probe in 0u8..=127u8 {
        let buf = [probe];
        let s = core::str::from_utf8(&buf).expect("valid ascii");
        let expected = (probe == target) != negated;
        assert_eq!(pool.matches_prefix(cond, s), expected);
        assert_eq!(pool.matches_suffix_parts(cond, s, ""), expected);
    }
    for extra in ["\u{00E9}", "\u{00FC}", "\u{03B1}", "\u{4E2D}", "\u{1F389}"] {
        assert_eq!(pool.matches_prefix(cond, extra), negated);
        assert_eq!(pool.matches_suffix_parts(cond, extra, ""), negated);
    }
}

#[test]
fn cond_op_and_condition_sizes_stay_compact() {
    assert!(size_of::<CondOp>() <= 24);
    assert_eq!(size_of::<Condition>(), 8);
}

#[test]
fn ascii_bitmask_helpers_cover_every_byte_and_word_boundary() {
    for target in 0u8..=127u8 {
        let mut mask = [0u64; 2];
        set_ascii(&mut mask, target);
        for probe in 0u8..=127u8 {
            assert_eq!(ascii_contains(mask, probe), probe == target);
        }
    }
    let boundaries = [0u8, 1u8, 31u8, 32u8, 63u8, 64u8, 65u8, 126u8, 127u8];
    let mut mask = [0u64; 2];
    for b in boundaries {
        set_ascii(&mut mask, b);
    }
    assert_eq!(mask[0], 1u64 | (1u64 << 1) | (1u64 << 31) | (1u64 << 32) | (1u64 << 63));
    assert_eq!(mask[1], 1u64 | (1u64 << 1) | (1u64 << 62) | (1u64 << 63));
    for probe in 0u8..=127u8 {
        assert_eq!(ascii_contains(mask, probe), boundaries.contains(&probe));
    }
}

#[test]
fn ascii_classes_match_exhaustively_without_touching_unicode_tables() {
    let mut pool = ConditionPool::new();
    for target in 0u8..=127u8 {
        if target == b']' {
            continue;
        }
        let ch = char::from(target);
        if target != b'^' {
            let pat = format!("[{ch}]");
            let cond = pool.parse(&pat, 1).expect("parse positive ascii class");
            assert_single_ascii_class(&pool, cond, target, false);
        }
        let neg_pat = format!("[^{ch}]");
        let neg_cond = pool.parse(&neg_pat, 2).expect("parse negated ascii class");
        assert_single_ascii_class(&pool, neg_cond, target, true);
    }

    // `^` in non-leading position of a positive class is a literal member.
    let caret_pos = pool.parse("[a^]", 3).expect("parse literal caret class");
    assert!(pool.matches_prefix(caret_pos, "^"));
    assert!(pool.matches_prefix(caret_pos, "a"));
    assert!(!pool.matches_prefix(caret_pos, "b"));
    assert!(!pool.matches_prefix(caret_pos, "\u{00E9}"));

    assert!(pool.unicode_classes.is_empty());
    assert!(pool.classes.is_empty());
    assert_eq!(pool.unicode_classes.capacity(), 0);
    assert_eq!(pool.classes.capacity(), 0);
}

#[test]
fn mixed_and_pure_non_ascii_classes_and_utf8_widths() {
    let mut pool = ConditionPool::new();
    let mixed = pool.parse("[a\u{00E9}\u{00FC}]", 1).expect("mixed");
    let mixed_neg = pool.parse("[^a\u{00E9}\u{00FC}]", 2).expect("mixed neg");
    let greek = pool.parse("[\u{03B1}\u{03B2}\u{03B3}]", 3).expect("greek");
    let greek_neg = pool.parse("[^\u{03B1}\u{03B2}\u{03B3}]", 4).expect("greek neg");
    let multi = pool.parse(".\u{4E2D}[^x]\u{1F389}", 5).expect("multi");

    for hit in ["a", "\u{00E9}", "\u{00FC}"] {
        assert!(pool.matches_prefix(mixed, hit));
        assert!(pool.matches_suffix_parts(mixed, "", hit));
        assert!(!pool.matches_prefix(mixed_neg, hit));
        assert!(!pool.matches_suffix_parts(mixed_neg, "", hit));
    }
    for miss in ["b", "A", "\u{00E8}", "\u{03B1}", "\u{4E2D}", "\u{1F389}"] {
        assert!(!pool.matches_prefix(mixed, miss));
        assert!(!pool.matches_suffix_parts(mixed, miss, ""));
        assert!(pool.matches_prefix(mixed_neg, miss));
        assert!(pool.matches_suffix_parts(mixed_neg, miss, ""));
    }
    for hit in ["\u{03B1}", "\u{03B2}", "\u{03B3}"] {
        assert!(pool.matches_prefix(greek, hit));
        assert!(!pool.matches_prefix(greek_neg, hit));
    }
    for miss in ["a", "z", "\u{03B4}", "\u{00E9}", "\u{1F389}"] {
        assert!(!pool.matches_prefix(greek, miss));
        assert!(pool.matches_prefix(greek_neg, miss));
    }

    // `.` matches 1-byte ASCII and 4-byte emoji alike, never a single UTF-8 byte.
    assert!(pool.matches_prefix(multi, "q\u{4E2D}y\u{1F389}!"));
    assert!(pool.matches_prefix(multi, "\u{1F600}\u{4E2D}\u{00E9}\u{1F389}"));
    assert!(!pool.matches_prefix(multi, "q\u{4E2D}x\u{1F389}"));
    assert!(pool.matches_suffix_parts(multi, "pre\u{1F600}\u{4E2D}", "\u{00E9}\u{1F389}"));
    assert!(pool.matches_prefix_parts(multi, "\u{1F600}\u{4E2D}", "y\u{1F389}tail"));

    let two_dots = pool.parse("..", 6).expect("two dots");
    for short in ["", "a", "\u{00E9}", "\u{1F389}"] {
        assert!(!pool.matches_prefix(two_dots, short));
        assert!(!pool.matches_suffix_parts(two_dots, short, ""));
    }
    assert!(pool.matches_prefix(two_dots, "\u{00E9}\u{1F389}"));
    assert!(pool.matches_suffix_parts(two_dots, "\u{00E9}", "\u{1F389}"));

    let two_dots_c = pool.parse("..c", 7).expect("two dots c");
    assert!(!pool.matches_suffix_parts(two_dots_c, "\u{00E9}", "c"));
    assert!(!pool.matches_suffix_parts(two_dots_c, "\u{1F389}", "c"));
    assert!(pool.matches_suffix_parts(two_dots_c, "a\u{1F389}", "c"));

    let e_xy = pool.parse("\u{00E9}xy", 8).expect("e_xy");
    assert!(!pool.matches_prefix_parts(e_xy, "\u{00E9}", "x"));
    assert!(pool.matches_prefix_parts(e_xy, "\u{00E9}", "xy"));
}

#[test]
fn literal_hyphen_brackets_duplicates_and_part_boundaries() {
    let mut pool = ConditionPool::new();
    let hyphen = pool.parse("[a-z]", 1).expect("hyphen");
    assert!(pool.matches_prefix(hyphen, "a"));
    assert!(pool.matches_prefix(hyphen, "-"));
    assert!(pool.matches_prefix(hyphen, "z"));
    assert!(!pool.matches_prefix(hyphen, "m"));

    let dup = pool.parse("[aaabbb\u{00E9}\u{00E9}]", 2).expect("dup");
    assert!(pool.matches_prefix(dup, "a"));
    assert!(pool.matches_prefix(dup, "b"));
    assert!(pool.matches_prefix(dup, "\u{00E9}"));
    assert!(!pool.matches_prefix(dup, "c"));

    let open_bracket = pool.parse("[[]", 3).expect("open bracket");
    assert!(pool.matches_prefix(open_bracket, "["));
    assert!(!pool.matches_prefix(open_bracket, "]"));
    let close_lit = pool.parse("]", 4).expect("close lit");
    assert!(pool.matches_prefix(close_lit, "]"));
    let dot_in_class = pool.parse("[.]", 5).expect("dot in class");
    assert!(pool.matches_prefix(dot_in_class, "."));
    assert!(!pool.matches_prefix(dot_in_class, "a"));

    let pfx = pool.parse("ab[cd]", 6).expect("pfx");
    assert!(pool.matches_prefix_parts(pfx, "", "abc"));
    assert!(pool.matches_prefix_parts(pfx, "a", "bd"));
    assert!(pool.matches_prefix_parts(pfx, "ab", "c"));
    assert!(pool.matches_prefix_parts(pfx, "abcd", ""));
    assert!(!pool.matches_prefix_parts(pfx, "a", "b"));
    assert!(!pool.matches_prefix_parts(pfx, "", ""));

    let sfx = pool.parse("[^aeiou]y", 7).expect("sfx");
    assert!(pool.matches_suffix_parts(sfx, "cit", "y"));
    assert!(!pool.matches_suffix_parts(sfx, "bo", "y"));
    assert!(pool.matches_suffix_parts(sfx, "sky", ""));
    assert!(pool.matches_suffix_parts(sfx, "", "by"));
    assert!(!pool.matches_suffix_parts(sfx, "", "y"));
    assert!(!pool.matches_suffix_parts(sfx, "t", "x"));

    // All 127 representable ASCII bytes (everything except `]`, with `^` non-leading).
    let mut all_ascii = String::with_capacity(130);
    all_ascii.push_str("[a");
    for b in 0u8..=127u8 {
        if b != b']' && b != b'a' {
            all_ascii.push(char::from(b));
        }
    }
    all_ascii.push(']');
    let all_cond = pool.parse(&all_ascii, 8).expect("all ascii");
    for b in 0u8..=127u8 {
        let buf = [b];
        let s = core::str::from_utf8(&buf).expect("ascii");
        assert_eq!(pool.matches_prefix(all_cond, s), b != b']');
    }
    assert!(!pool.matches_prefix(all_cond, "\u{0080}"));
}

#[test]
fn invalid_conditions_any_and_limits_preserve_errors() {
    let mut pool = ConditionPool::new();
    let empty = pool.parse("", 1).expect("empty");
    let dot = pool.parse(".", 2).expect("dot");
    assert_eq!(empty, Condition::ANY);
    assert_eq!(dot, Condition::ANY);
    assert!(empty.is_any());
    assert!(pool.matches_prefix(empty, ""));
    assert!(pool.matches_prefix_parts(empty, "", ""));
    assert!(pool.matches_suffix_parts(dot, "", ""));

    for bad in ["[", "[^", "[]", "[^]", "[abc", "[^abc", "a[", "[]]", "[^]]"] {
        assert_eq!(
            pool.parse(bad, 42),
            Err(HunspellError::InvalidCondition { line: 42 }),
            "pattern {bad:?} must fail with InvalidCondition"
        );
    }

    assert!(pool.parse(&format!("[{}]", repeat_char('a', MAX_CLASS_CHARS)), 3).is_ok());
    assert_eq!(
        pool.parse(&format!("[{}]", repeat_char('a', MAX_CLASS_CHARS + 1)), 4),
        Err(HunspellError::LimitExceeded)
    );
    assert!(pool.parse(&repeat_char('a', MAX_CONDITION_OPS), 5).is_ok());
    assert_eq!(
        pool.parse(&repeat_char('a', MAX_CONDITION_OPS + 1), 6),
        Err(HunspellError::LimitExceeded)
    );
}

#[test]
fn strip_ignores_handles_ascii_mixed_and_emptied_classes() {
    let mut pool = ConditionPool::new();
    let mut rules = [
        make_rule(pool.parse("[a]", 1).expect("pos ascii")),
        make_rule(pool.parse("[^a]", 2).expect("neg ascii")),
        make_rule(pool.parse("a", 3).expect("lit ascii")),
        make_rule(pool.parse("[a\u{00AD}]", 4).expect("mixed empty")),
        make_rule(pool.parse("[^a\u{00AD}]", 5).expect("mixed neg empty")),
        make_rule(pool.parse("[b\u{00AD}]", 6).expect("mixed to ascii")),
        make_rule(pool.parse("[^b\u{00AD}]", 7).expect("mixed neg to ascii")),
        make_rule(pool.parse("[a\u{00E9}]", 8).expect("mixed strip ascii")),
    ];

    pool.strip_ignores(&mut rules, &['a', '\u{00AD}']);
    pool.shrink_to_fit();

    // Emptied positive classes never match, while dropped literal becomes ANY.
    for s in ["", "a", "b", "\u{00AD}", "\u{00E9}"] {
        assert!(!pool.matches_prefix(rules[0].cond, s));
        assert!(!pool.matches_prefix(rules[3].cond, s));
    }
    assert_eq!(rules[2].cond, Condition::ANY);
    assert!(pool.matches_prefix(rules[2].cond, ""));

    // Emptied negated classes collapse to `.` (require one char, match anything).
    for idx in [1usize, 4usize] {
        assert!(!pool.matches_prefix(rules[idx].cond, ""));
        assert!(pool.matches_prefix(rules[idx].cond, "a"));
        assert!(pool.matches_prefix(rules[idx].cond, "\u{1F389}"));
        assert_eq!(pool.ops[rules[idx].cond.offset as usize], CondOp::Any);
    }

    assert!(matches!(pool.ops[rules[5].cond.offset as usize], CondOp::AsciiClass(_)));
    assert!(pool.matches_prefix(rules[5].cond, "b"));
    assert!(!pool.matches_prefix(rules[5].cond, "\u{00AD}"));
    assert!(matches!(pool.ops[rules[6].cond.offset as usize], CondOp::AsciiNegClass(_)));
    assert!(!pool.matches_prefix(rules[6].cond, "b"));
    assert!(pool.matches_prefix(rules[6].cond, "\u{00AD}"));
    assert!(pool.matches_prefix(rules[6].cond, "\u{1F389}"));
    assert!(!pool.matches_prefix(rules[7].cond, "a"));
    assert!(pool.matches_prefix(rules[7].cond, "\u{00E9}"));

    let cloned = pool.clone();
    assert!(!format!("{:?}", rules[5].cond).is_empty());
    assert!(cloned.matches_prefix(rules[7].cond, "\u{00E9}"));
    assert_eq!(pool.ops[rules[5].cond.offset as usize], cloned.ops[rules[5].cond.offset as usize]);
}

#[test]
fn class_pool_limit_counts_ascii_duplicates_and_failed_parses() {
    let mut pool = ConditionPool::new();
    let full = format!("[{}]", repeat_char('a', MAX_CLASS_CHARS));
    for _ in 0..(MAX_CONDITION_POOL / MAX_CLASS_CHARS) {
        assert!(pool.parse(&full, 1).is_ok());
    }
    assert_eq!(pool.class_chars_used, MAX_CONDITION_POOL);
    assert!(pool.classes.is_empty() && pool.classes.capacity() == 0);
    assert!(pool.unicode_classes.is_empty() && pool.unicode_classes.capacity() == 0);
    assert_eq!(pool.parse("[a]", 2), Err(HunspellError::LimitExceeded));
    assert_eq!(pool.parse("[\u{00E9}]", 3), Err(HunspellError::LimitExceeded));
    assert_eq!(pool.parse("[]", 4), Err(HunspellError::InvalidCondition { line: 4 }));
    assert!(pool.parse("a", 5).is_ok());

    let mut partial = ConditionPool::new();
    assert_eq!(partial.parse("[abc", 6), Err(HunspellError::InvalidCondition { line: 6 }));
    assert_eq!(partial.class_chars_used, 3);
    assert_eq!(partial.parse(&format!("[{}]", repeat_char('x', MAX_CLASS_CHARS + 1)), 7), Err(HunspellError::LimitExceeded));
    assert_eq!(partial.class_chars_used, 3 + MAX_CLASS_CHARS);
    let cond = partial.parse("[a\u{00AD}]", 8).expect("parse before strip");
    let used = partial.class_chars_used;
    let mut rules = [make_rule(cond)];
    partial.strip_ignores(&mut rules, &['a', '\u{00AD}']);
    assert_eq!(partial.class_chars_used, used);
    partial.class_chars_used = MAX_CONDITION_POOL - 1;
    assert_eq!(partial.parse("[ab", 9), Err(HunspellError::LimitExceeded));
    assert_eq!(partial.class_chars_used, MAX_CONDITION_POOL);
}
