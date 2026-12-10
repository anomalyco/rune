use super::*;

#[test]
fn expanding_capitals_map_both_ways() {
    let (shown, source) = Source::new(TextCase::Uppercase, "aß b".into());
    assert_eq!(shown, "ASS B");
    assert_eq!(source.shown(1, false), 1, "ß starts where SS starts");
    assert_eq!(source.shown(3, false), 3, "the space follows SS");
    assert_eq!(source.shown(2, false), 1, "inside ß rounds down");
    assert_eq!(source.shown(2, true), 3, "and up for a range end");
    assert_eq!(source.shown(5, false), 5);
    assert_eq!(source.source(2, false), 1, "the second S is still ß");
    assert_eq!(source.source(2, true), 3);
    assert_eq!(source.source(4, false), 4);
    assert_eq!(source.source(5, false), 5);
}

#[test]
fn lower_case_keeps_final_sigma() {
    let (shown, source) = Source::new(TextCase::Lowercase, "ΟΔΟΣ Ω".into());
    assert_eq!(shown, "οδος ω");
    assert_eq!(source.shown(8, false), 8);
}

#[test]
fn per_range_casing_handles_length_changes_overrides_and_final_sigma() {
    let (shown, src) = Source::project(
        "hi İ ﬁle ΟΔΟΣ".into(),
        None,
        &[
            (3, 5, TextCase::Lowercase),   // İ (2 bytes) -> i\u{307} (3 bytes)
            (6, 9, TextCase::Uppercase),   // ﬁ (3 bytes) -> FI (2 bytes)
            (12, 16, TextCase::Lowercase), // ΟΔ (touching ΟΣ below -> merged for final sigma)
            (16, 20, TextCase::Lowercase), // ΟΣ
        ],
        &[],
        &[],
    );
    assert_eq!(shown, "hi i\u{307} FIle οδος");
    assert!(!src.has_concealed());
    assert_eq!(src.shown(5, false), 6);
    assert_eq!(src.shown(6, false), 7);
    assert_eq!(src.shown(9, true), 9);
    assert_eq!(src.source_range(0, shown.len() as u32), Some((0, src.text.len() as u32)));
    assert_eq!(src.source_range(7, 8), Some((6, 9)), "half of FI maps back to whole ligature");

    // Later overlapping range wins and overrides whole-element default_case.
    let (shown2, _) = Source::project(
        "Hello World!".into(),
        Some(TextCase::Uppercase),
        &[(0, 11, TextCase::Lowercase), (6, 11, TextCase::Uppercase)],
        &[],
        &[],
    );
    assert_eq!(shown2, "hello WORLD!");
}

#[test]
fn conceal_leading_interior_trailing_and_whole_string_map_cleanly() {
    // Trailing newline suppression: selecting to the end preserves `\n`.
    let (shown, src) = Source::project("hello\n".into(), None, &[], &[(5, 6)], &[]);
    assert_eq!(shown, "hello");
    assert!(src.has_concealed());
    assert_eq!(src.source_range(0, 5), Some((0, 6)));
    assert_eq!(src.source_range(0, 3), Some((0, 3)));
    assert_eq!(src.source_range(3, 5), Some((3, 6)));
    assert_eq!(src.inner_source_range(3, 5), Some((3, 5)));
    assert_eq!(src.shown(5, false), 5);
    assert_eq!(src.shown(6, true), 5);

    // Leading conceal: selecting from 0 includes leading hidden bytes.
    let (shown, src) = Source::project("**hello".into(), None, &[], &[(0, 2)], &[]);
    assert_eq!(shown, "hello");
    assert_eq!(src.source_range(0, 5), Some((0, 7)));
    assert_eq!(src.inner_source_range(0, 5), Some((2, 7)));
    assert_eq!(src.source_range(2, 5), Some((4, 7)));

    // Interior conceal: adjacent slices stay clean; crossing slice preserves hidden bytes;
    // empty slice at interior boundary never inverts.
    let (shown, src) = Source::project("a**b".into(), None, &[], &[(1, 3)], &[]);
    assert_eq!(shown, "ab");
    assert_eq!(src.source_range(0, 1), Some((0, 1)));
    assert_eq!(src.source_range(1, 2), Some((3, 4)));
    assert_eq!(src.source_range(0, 2), Some((0, 4)));
    assert_eq!(src.source_range(1, 1), Some((1, 1)));

    // Adjacent concealed ranges + empty replacement merge without duplicate bounds.
    let (shown, src) = Source::project(
        "a123b".into(),
        None,
        &[],
        &[(1, 2)],
        &[(2, 4, String::new())],
    );
    assert_eq!(shown, "ab");
    assert!(src.has_concealed());
    assert_eq!(src.source_range(0, 2), Some((0, 5)));
    assert_eq!(src.source_range(0, 1), Some((0, 1)));
    assert_eq!(src.source_range(1, 2), Some((4, 5)));

    // Whole string concealed.
    let (shown, src) = Source::project("\n".into(), None, &[], &[(0, 1)], &[]);
    assert_eq!(shown, "");
    assert_eq!(src.source_range(0, 0), Some((0, 1)));
}

#[test]
fn replacements_stay_literal_atomic_and_yield_to_overlapping_conceal() {
    let (shown, src) = Source::project(
        "hello -> world".into(),
        Some(TextCase::Uppercase),
        &[],
        &[(9, 14)],
        &[(6, 8, "→".into()), (10, 12, "IGNORED".into())],
    );
    assert_eq!(shown, "HELLO → ");
    assert_eq!(src.shown(6, false), 6);
    assert_eq!(src.shown(8, true), 9);
    assert_eq!(src.source_range(6, 9), Some((6, 8)));
    assert_eq!(src.source_range(0, shown.len() as u32), Some((0, 14)));
}
