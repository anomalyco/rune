use std::borrow::Cow;

use super::{
    collapse_alloc, collapse_whitespace, collapse_whitespace_owned, is_whitespace_collapsed,
};

#[test]
fn fast_path_borrows_normalized_strings_without_allocation() {
    for s in [
        "",
        "hello",
        "hello world",
        "a b c",
        "cafe\u{0301} latte",
        "10\u{202F}000\u{00A0}€",
        "\u{00A0}padded\u{00A0}",
        "a \u{00A0} b",
        "1\u{2007}234",
        " \u{0301}",
        " \u{0301}abc",
        " \u{20DD}ring",
        " \u{093E}sign",
        "family \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}",
        "zero\u{200B}width",
    ] {
        assert!(is_whitespace_collapsed(s), "expected normalized: {s:?}");
        assert_eq!(collapse_alloc(s), s, "slow path must agree for {s:?}");
        let out = collapse_whitespace(s);
        assert!(
            matches!(out, Cow::Borrowed(b) if b.as_ptr() == s.as_ptr() && b.len() == s.len()),
            "expected Cow::Borrowed for {s:?}, got {out:?}"
        );

        let owned = String::from(s);
        let ptr = owned.as_ptr();
        let cap = owned.capacity();
        let reused = collapse_whitespace_owned(owned);
        assert_eq!(reused, s);
        assert_eq!(
            reused.as_ptr(),
            ptr,
            "owned fast path must not reallocate {s:?}"
        );
        assert_eq!(reused.capacity(), cap);
    }
}

#[test]
fn collapses_ascii_newlines_tabs_and_vertical_whitespace() {
    let cases = [
        (" ", ""),
        ("   \t\r\n\x0B\x0C  ", ""),
        ("  hello  ", "hello"),
        ("hello   world", "hello world"),
        ("line1\nline2", "line1 line2"),
        ("line1\r\nline2", "line1 line2"),
        ("line1\rline2", "line1 line2"),
        ("line1\r\n\r\n  \tline2\n", "line1 line2"),
        ("col1\t\tcol2\tcol3", "col1 col2 col3"),
        ("a\x0Bb", "a b"),
        ("a\x0Cb", "a b"),
        ("\x0Blead", "lead"),
        ("trail\x0B", "trail"),
    ];
    for (input, want) in cases {
        assert!(
            !is_whitespace_collapsed(input),
            "expected unnormalized: {input:?}"
        );
        let out = collapse_whitespace(input);
        assert!(
            matches!(out, Cow::Owned(_)),
            "expected Cow::Owned for {input:?}"
        );
        assert_eq!(out.as_ref(), want, "input={input:?}");
        assert_eq!(collapse_whitespace_owned(input.to_owned()), want);
        // Idempotent and borrows on second pass.
        let again = collapse_whitespace(out.as_ref());
        assert!(
            matches!(again, Cow::Borrowed(_)),
            "not idempotent for {input:?} -> {out:?}"
        );
        assert_eq!(again.as_ref(), want);
    }
}

#[test]
fn handles_unicode_whitespace_and_preserves_non_breaking_spaces() {
    let cases = [
        // Unicode line and paragraph breaks collapse to ASCII space.
        ("a\u{0085}b", "a b"),
        ("a\u{2028}b", "a b"),
        ("a\u{2029}b", "a b"),
        ("\u{2028}only\u{2029}", "only"),
        // Breaking Unicode spaces collapse to ASCII space.
        ("a\u{1680}b", "a b"),
        ("a\u{2000}\u{2001}\u{2002}\u{2003}b", "a b"),
        ("a\u{2004}\u{2005}\u{2006}b", "a b"),
        ("a\u{2008}\u{2009}\u{200A}b", "a b"),
        ("a\u{205F}b", "a b"),
        ("\u{3000}hello\u{3000}\u{3000}world\u{3000}", "hello world"),
        // Non-breaking and figure spaces are preserved verbatim.
        (
            "  10\u{202F}000\u{00A0}€ \n next  ",
            "10\u{202F}000\u{00A0}€ next",
        ),
        ("  \u{00A0}  ", "\u{00A0}"),
        ("a\u{00A0}\u{00A0}b", "a\u{00A0}\u{00A0}b"),
        ("a   \u{00A0}\t\nb", "a \u{00A0} b"),
        ("1\u{2007}234\n5\u{2007}678", "1\u{2007}234 5\u{2007}678"),
        // Zero-width format controls are preserved.
        ("  a\u{200B}b  \t  c\u{FEFF}d  ", "a\u{200B}b c\u{FEFF}d"),
    ];
    for (input, want) in cases {
        let out = collapse_whitespace(input);
        assert_eq!(out.as_ref(), want, "input={input:?}");
        assert_eq!(
            is_whitespace_collapsed(input),
            input == want,
            "predicate mismatch for {input:?}"
        );
        assert!(matches!(
            collapse_whitespace(out.as_ref()),
            Cow::Borrowed(_)
        ));
    }
}

#[test]
fn preserves_combining_marks_and_space_bases() {
    let cases = [
        // Decomposed base + combining marks stay intact across whitespace collapse.
        (
            "  cafe\u{0301}\r\n  cre\u{0300}me  ",
            "cafe\u{0301} cre\u{0300}me",
        ),
        (
            "a\u{0301}\u{0327}   b\u{0308}",
            "a\u{0301}\u{0327} b\u{0308}",
        ),
        // Leading non-control space directly preceding a combining mark retains one ' ' base.
        ("   \u{0301}accent", " \u{0301}accent"),
        ("\u{2003}\u{0301}accent", " \u{0301}accent"),
        ("\t \u{0301}accent", " \u{0301}accent"),
        ("   \u{20DD}  ", " \u{20DD}"),
        ("   \u{093E}  ", " \u{093E}"),
        // Control / line-break chars are NOT grapheme bases under UAX #29 GB4.
        ("\n\u{0301}accent", "\u{0301}accent"),
        ("\r\n\u{0301}accent", "\u{0301}accent"),
        ("\t\u{0301}accent", "\u{0301}accent"),
        (" \t\u{0301}accent", "\u{0301}accent"),
        ("\u{0085}\u{0301}accent", "\u{0301}accent"),
        ("\u{2028}\u{0301}accent", "\u{0301}accent"),
        ("\u{2029}\u{0301}accent", "\u{0301}accent"),
        // Interior run before a combining mark always emits one space so it never attaches to 'o'.
        ("foo   \u{0301}bar", "foo \u{0301}bar"),
        ("foo\n\u{0301}bar", "foo \u{0301}bar"),
        // Lone space followed by space + combining mark is NOT already collapsed.
        ("  \u{0301}", " \u{0301}"),
        // Space + combining mark + trailing space drops only trailing space.
        (" \u{0301} ", " \u{0301}"),
    ];
    for (input, want) in cases {
        let out = collapse_whitespace(input);
        assert_eq!(out.as_ref(), want, "input={input:?}");
        assert_eq!(
            is_whitespace_collapsed(input),
            input == want,
            "predicate mismatch for {input:?}"
        );
        assert_eq!(collapse_alloc(input), want, "alloc mismatch for {input:?}");
        assert!(matches!(
            collapse_whitespace(out.as_ref()),
            Cow::Borrowed(_)
        ));
    }
}
