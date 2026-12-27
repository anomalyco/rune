//! Unit tests for `.aff` `TRY`, `IGNORE`, and `MAP` deduplication and parser caps
//! (`#![no_std]` + `alloc`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

use crate::Dictionary;
use crate::error::HunspellError;
use crate::error::MAX_IGNORE_CHARS;
use crate::error::MAX_MAP_GROUPS;
use crate::error::MAX_MAP_ITEMS;
use crate::error::MAX_MAP_ITEMS_PER_GROUP;
use crate::error::MAX_TRY_CHARS;

/// Produces `count` distinct non-whitespace Unicode scalars (starting with ASCII printable bytes
/// and continuing into Latin-1 / BMP scalars).
fn distinct_scalars(count: usize) -> String {
    let mut out = String::with_capacity(count * 3);
    let mut code = 0x21u32; // '!'
    while out.chars().count() < count {
        if let Some(ch) = char::from_u32(code) {
            if !ch.is_ascii_whitespace() {
                out.push(ch);
            }
        }
        code += 1;
    }
    out
}

#[test]
fn try_deduplicates_in_order_and_enforces_cap() {
    let dict = Dictionary::new("TRY zba\u{00E9}az\u{00E9}c\u{03B1}b\u{03B1}\n", "0\n")
        .expect("parse deduplicated TRY");
    assert_eq!(&*dict.aff.try_chars, "zba\u{00E9}c\u{03B1}");

    // Empty TRY clears a previous TRY directive.
    let cleared = Dictionary::new("TRY abc\nTRY\n", "0\n").expect("parse cleared TRY");
    assert!(cleared.aff.try_chars.is_empty());

    // Exact cap (plus repeated duplicates) succeeds and preserves first-seen order.
    let at_cap = distinct_scalars(MAX_TRY_CHARS);
    let with_dups = format!("TRY {at_cap}{at_cap}\n");
    let ok = Dictionary::new(&with_dups, "0\n").expect("TRY at cap with duplicates");
    assert_eq!(&*ok.aff.try_chars, at_cap.as_str());

    // One distinct scalar over the cap fails with `LimitExceeded`.
    let over_cap = distinct_scalars(MAX_TRY_CHARS + 1);
    assert_eq!(
        Dictionary::new(&format!("TRY {over_cap}\n"), "0\n").unwrap_err(),
        HunspellError::LimitExceeded
    );

    // Issue #12273 repro: 20k distinct Unicode scalars is rejected immediately.
    let repro = distinct_scalars(20_000);
    assert_eq!(
        Dictionary::new(&format!("TRY {repro}\n"), "0\n").unwrap_err(),
        HunspellError::LimitExceeded
    );
}

#[test]
fn ignore_deduplicates_in_order_and_enforces_cap() {
    let dict = Dictionary::new("IGNORE \u{00AD}a\u{064E}a\u{00AD}b\u{064E}\n", "0\n")
        .expect("parse deduplicated IGNORE");
    assert_eq!(&*dict.aff.ignore_chars, &['\u{00AD}', 'a', '\u{064E}', 'b']);

    // Empty IGNORE clears a previous IGNORE directive.
    let cleared = Dictionary::new("IGNORE abc\nIGNORE\n", "0\n").expect("parse cleared IGNORE");
    assert!(cleared.aff.ignore_chars.is_empty());

    // Exact cap (plus repeated duplicates) succeeds and preserves first-seen order.
    let at_cap = distinct_scalars(MAX_IGNORE_CHARS);
    let expected: Vec<char> = at_cap.chars().collect();
    let with_dups = format!("IGNORE {at_cap}{at_cap}\n");
    let ok = Dictionary::new(&with_dups, "0\n").expect("IGNORE at cap with duplicates");
    assert_eq!(&*ok.aff.ignore_chars, expected.as_slice());

    // One distinct scalar over the cap fails with `LimitExceeded`.
    let over_cap = distinct_scalars(MAX_IGNORE_CHARS + 1);
    assert_eq!(
        Dictionary::new(&format!("IGNORE {over_cap}\n"), "0\n").unwrap_err(),
        HunspellError::LimitExceeded
    );

    // Issue #12273 repro: 20k distinct Unicode scalars is rejected immediately.
    let repro = distinct_scalars(20_000);
    assert_eq!(
        Dictionary::new(&format!("IGNORE {repro}\n"), "0\n").unwrap_err(),
        HunspellError::LimitExceeded
    );
}

#[test]
fn map_deduplicates_in_order_and_enforces_per_group_and_total_caps() {
    let dict = Dictionary::new(
        "MAP 3\nMAP (ss)\u{00DF}()s(ss)(s)a\u{00DF}\nMAP a\nMAP (a)a\n",
        "0\n",
    )
    .expect("parse deduplicated MAP");
    assert_eq!(dict.aff.map_groups.groups().len(), 1);
    let group: Vec<&str> = dict.aff.map_groups.groups()[0]
        .iter()
        .map(|s| &**s)
        .collect();
    assert_eq!(group, ["ss", "\u{00DF}", "s", "a"]);

    // Unclosed parenthesis still reports `InvalidMap` with the 1-based line number.
    assert_eq!(
        Dictionary::new("MAP 1\nMAP (ab)(cd\n", "0\n").unwrap_err(),
        HunspellError::InvalidMap { line: 2 }
    );

    // Exact per-group cap (with trailing duplicates) succeeds and preserves order.
    let mut row_ok = String::new();
    for i in 0..MAX_MAP_ITEMS_PER_GROUP {
        write!(row_ok, "(a{i})").ok();
    }
    let mut row_with_dups = row_ok.clone();
    row_with_dups.push_str(&row_ok);
    let ok = Dictionary::new(&format!("MAP 1\nMAP {row_with_dups}\n"), "0\n")
        .expect("MAP group at cap with duplicates");
    assert_eq!(ok.aff.map_groups.groups().len(), 1);
    assert_eq!(ok.aff.map_groups.groups()[0].len(), MAX_MAP_ITEMS_PER_GROUP);
    assert_eq!(&*ok.aff.map_groups.groups()[0][0], "a0");
    assert_eq!(
        &*ok.aff.map_groups.groups()[0][MAX_MAP_ITEMS_PER_GROUP - 1],
        format!("a{}", MAX_MAP_ITEMS_PER_GROUP - 1)
    );

    // One distinct item over the per-group cap fails with `LimitExceeded`.
    let mut row_over = row_ok.clone();
    write!(row_over, "(a{MAX_MAP_ITEMS_PER_GROUP})").ok();
    assert_eq!(
        Dictionary::new(&format!("MAP 1\nMAP {row_over}\n"), "0\n").unwrap_err(),
        HunspellError::LimitExceeded
    );

    // Issue #12273 repro: 20k parenthesized MAP entries is rejected immediately.
    let mut repro = String::from("MAP 1\nMAP ");
    for i in 0..20_000 {
        write!(repro, "(a{i})").ok();
    }
    repro.push('\n');
    assert_eq!(
        Dictionary::new(&repro, "0\n").unwrap_err(),
        HunspellError::LimitExceeded
    );

    // Total MAP item cap across groups (`256 * 256 = 65_536` allowed, `257 * 256` rejected).
    let full_groups = MAX_MAP_ITEMS / MAX_MAP_ITEMS_PER_GROUP;
    let mut total_ok = format!("MAP {full_groups}\n");
    for _ in 0..full_groups {
        total_ok.push_str("MAP ");
        total_ok.push_str(&row_ok);
        total_ok.push('\n');
    }
    assert!(Dictionary::new(&total_ok, "0\n").is_ok());

    let mut total_over = format!("MAP {}\n", full_groups + 1);
    for _ in 0..=full_groups {
        total_over.push_str("MAP ");
        total_over.push_str(&row_ok);
        total_over.push('\n');
    }
    assert_eq!(
        Dictionary::new(&total_over, "0\n").unwrap_err(),
        HunspellError::LimitExceeded
    );

    // Group count cap (`MAX_MAP_GROUPS` allowed, `MAX_MAP_GROUPS + 1` rejected).
    let mut groups_ok = format!("MAP {MAX_MAP_GROUPS}\n");
    for _ in 0..MAX_MAP_GROUPS {
        groups_ok.push_str("MAP ab\n");
    }
    assert!(Dictionary::new(&groups_ok, "0\n").is_ok());

    let mut groups_over = format!("MAP {}\n", MAX_MAP_GROUPS + 1);
    for _ in 0..=MAX_MAP_GROUPS {
        groups_over.push_str("MAP ab\n");
    }
    assert_eq!(
        Dictionary::new(&groups_over, "0\n").unwrap_err(),
        HunspellError::LimitExceeded
    );
}
