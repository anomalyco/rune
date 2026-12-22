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

fn assert_bounds_invariant(shown: &str, src: &Source) {
    assert_eq!(src.bounds.first().copied(), Some((0, 0)), "bounds must start at (0, 0)");
    assert_eq!(
        src.bounds.last().copied(),
        Some((src.text.len() as u32, shown.len() as u32)),
        "bounds must end at (source.len(), shown.len())",
    );
    for &(s, d) in &src.bounds {
        assert!(src.text.is_char_boundary(s as usize), "source bound {s} off char boundary");
        assert!(shown.is_char_boundary(d as usize), "shown bound {d} off char boundary");
    }
    for w in src.bounds.windows(2) {
        assert!(w[0].0 < w[1].0, "source bounds must strictly increase: {w:?}");
        assert!(w[0].1 <= w[1].1, "shown bounds must be non-decreasing: {w:?}");
    }
    for w in src.bounds.windows(3) {
        assert!(w[0].1 < w[2].1, "at most two bounds entries may share a shown byte: {w:?}");
    }
    let any_zero = src.bounds.windows(2).any(|w| w[0].1 == w[1].1 && w[0].0 < w[1].0);
    assert_eq!(src.has_concealed(), any_zero, "has_concealed mismatch for {shown:?}");
}

#[test]
fn hard_line_break_predicates_match_all_seven_scalars_and_reject_neighbors() {
    let breaks = ['\n', '\x0B', '\x0C', '\r', '\u{0085}', '\u{2028}', '\u{2029}'];
    for c in breaks {
        assert!(Source::is_hard_line_break(c), "expected break: {c:?}");
        let s = c.to_string();
        assert!(Source::contains_hard_line_break(&s), "expected match: {s:?}");
        let wrapped = format!("pre\u{00A0}…\u{2066}{c}\u{2069}post");
        assert!(Source::contains_hard_line_break(&wrapped), "expected match after false-positive lead bytes: {wrapped:?}");
    }
    assert!(Source::contains_hard_line_break("\r\n"));

    let non_breaks = [
        '\t', ' ', '\x09', '\x0E', '\u{0084}', '\u{0086}', '\u{00A0}', '\u{2026}',
        '\u{2027}', '\u{202A}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', 'a', 'é',
    ];
    for c in non_breaks {
        assert!(!Source::is_hard_line_break(c), "unexpected break: {c:?}");
        assert!(!Source::contains_hard_line_break(&c.to_string()), "unexpected match: {c:?}");
    }
    for s in ["", "plain ASCII", "café \u{00A0} … \u{2066}hi\u{2069}", "\u{00A0}\u{00A1}\u{2026}\u{2067}"] {
        assert!(!Source::contains_hard_line_break(s), "unexpected match for {s:?}");
    }
}

#[test]
fn contains_hard_line_break_bytes_swar_matches_reference_for_all_bytes_and_lanes() {
    fn reference(bytes: &[u8]) -> bool {
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\n'..=b'\r' => return true,
                0xC2 if i + 1 < bytes.len() && bytes[i + 1] == 0x85 => return true,
                0xE2 if i + 2 < bytes.len()
                    && bytes[i + 1] == 0x80
                    && matches!(bytes[i + 2], 0xA8 | 0xA9) =>
                {
                    return true;
                }
                _ => i += 1,
            }
        }
        false
    }

    assert!(!Source::contains_hard_line_break_bytes(b""));
    // Check every single byte 0x00..=0xFF at every offset 0..len across lengths 1..=20
    // with minimum (0x20), middle (b'a'), and maximum (0x7F) printable-ASCII fills so
    // any cross-lane borrow bug (including 0x20 adjacent to 0x1F) would surface.
    for fill in [0x20u8, b'a', 0x7Fu8] {
        for len in 1..=20usize {
            let mut buf = vec![fill; len];
            assert!(!Source::contains_hard_line_break_bytes(&buf));
            for pos in 0..len {
                for b in 0u8..=255 {
                    buf[pos] = b;
                    assert_eq!(
                        Source::contains_hard_line_break_bytes(&buf),
                        reference(&buf),
                        "fill={fill:#04x} len={len} pos={pos} byte={b:#04x}"
                    );
                }
                buf[pos] = fill;
            }
        }
    }
    // Check 0x1F next to 0x20 and 0x00 next to 0x20 followed by a break in the same/next word.
    for prefix in [
        [0x1Fu8, 0x20],
        [0x20, 0x1F],
        [0x00, 0x20],
        [0x7F, 0x80],
        [0x09, 0x20],
        [0x0E, 0x20],
    ] {
        for pad in 0..=16usize {
            let mut buf = vec![0x20u8; pad];
            buf.extend_from_slice(&prefix);
            buf.extend(std::iter::repeat_n(0x20u8, 8));
            assert!(!Source::contains_hard_line_break_bytes(&buf), "prefix={prefix:?} pad={pad}");
            buf.push(b'\n');
            assert!(Source::contains_hard_line_break_bytes(&buf), "prefix={prefix:?} pad={pad}");
        }
    }
    // Check multi-byte break sequences and near-misses across every alignment/chunk boundary.
    let seqs: &[(&[u8], bool)] = &[
        (b"\xC2\x85", true),
        (b"\xE2\x80\xA8", true),
        (b"\xE2\x80\xA9", true),
        (b"\xC2\x84", false),
        (b"\xC2\x86", false),
        (b"\xE2\x80\xA7", false),
        (b"\xE2\x80\xAA", false),
        (b"\xE2\x81\xA8", false),
        (b"\xC2", false),
        (b"\xE2", false),
        (b"\xE2\x80", false),
    ];
    for &(seq, expected) in seqs {
        for lead in 0..=16usize {
            for trail in 0..=9usize {
                let mut buf = vec![b'x'; lead];
                buf.extend_from_slice(seq);
                buf.extend(std::iter::repeat_n(b'y', trail));
                assert_eq!(
                    Source::contains_hard_line_break_bytes(&buf),
                    expected,
                    "seq={seq:02x?} lead={lead} trail={trail}"
                );
            }
        }
    }
}

#[test]
fn project_with_collapses_hard_breaks_and_preserves_bounds() {
    let runs = ["\n", "\r\n", "\r", "\x0B", "\x0C", "\u{0085}", "\u{2028}", "\u{2029}", "\r\n\u{0085}\u{2028}"];
    for run in runs {
        let authored = format!("a{run}b");
        let len = authored.len() as u32;
        let (shown, src) = Source::project_with(authored.clone(), None, &[], &[], &[], true);
        assert_eq!(shown, "a b", "run={run:?}");
        assert!(!src.has_concealed(), "run={run:?}");
        assert_bounds_invariant(&shown, &src);
        assert_eq!(src.source_range(0, 3), Some((0, len)));
        assert_eq!(src.source_range(0, 1), Some((0, 1)));
        assert_eq!(src.source_range(2, 3), Some((len - 1, len)));
        assert_eq!(src.source_range(1, 2), Some((1, len - 1)));
    }

    // Default `project` / `collapse_hard_breaks = false` keeps hard breaks unchanged.
    let (kept, src) = Source::project("a\nb".into(), None, &[], &[], &[]);
    assert_eq!(kept, "a\nb");
    assert_bounds_invariant(&kept, &src);

    // Leading, trailing, and both.
    let (shown, src) = Source::project_with("\nhello".into(), None, &[], &[], &[], true);
    assert_eq!(shown, "hello");
    assert!(src.has_concealed());
    assert_bounds_invariant(&shown, &src);
    assert_eq!(src.source_range(0, 5), Some((0, 6)));
    assert_eq!(src.inner_source_range(0, 5), Some((1, 6)));

    let (shown, src) = Source::project_with("hello\r\n".into(), None, &[], &[], &[], true);
    assert_eq!(shown, "hello");
    assert!(src.has_concealed());
    assert_bounds_invariant(&shown, &src);
    assert_eq!(src.source_range(0, 5), Some((0, 7)));
    assert_eq!(src.inner_source_range(0, 5), Some((0, 5)));

    let (shown, src) = Source::project_with("\n\na\n\nb\r\n".into(), None, &[], &[], &[], true);
    assert_eq!(shown, "a b");
    assert!(src.has_concealed());
    assert_bounds_invariant(&shown, &src);
    assert_eq!(src.source_range(0, 3), Some((0, 8)));

    // All-break and empty strings.
    for all in ["\r\n", "\n\x0B\x0C\u{0085}\u{2028}\u{2029}"] {
        let (shown, src) = Source::project_with(all.into(), None, &[], &[], &[], true);
        assert_eq!(shown, "", "all={all:?}");
        assert!(src.has_concealed());
        assert_bounds_invariant(&shown, &src);
        assert_eq!(src.source_range(0, 0), Some((0, all.len() as u32)));
    }
    let (shown, src) = Source::project_with(String::new(), None, &[], &[], &[], true);
    assert_eq!(shown, "");
    assert!(!src.has_concealed());
    assert_bounds_invariant(&shown, &src);

    // Bidi isolate marks are ordinary characters (not concealed), so interior breaks still become `" "`.
    let (shown, src) = Source::project_with("a\u{2066}\nb\u{2069}".into(), None, &[], &[], &[], true);
    assert_eq!(shown, "a\u{2066} b\u{2069}");
    assert!(!src.has_concealed());
    assert_bounds_invariant(&shown, &src);

    // No-break string with whole-element casing takes the fast `Source::new` path.
    let (shown, src) = Source::project_with("hello".into(), Some(TextCase::Uppercase), &[], &[], &[], true);
    assert_eq!(shown, "HELLO");
    assert!(!src.has_concealed());
    assert_bounds_invariant(&shown, &src);
}

#[test]
fn project_with_composes_hard_breaks_with_conceal_replacements_and_case() {
    // Runs adjacent only to concealed / empty-replacement boundaries are leading or trailing.
    let (shown, src) = Source::project_with("x\nb".into(), None, &[], &[(0, 1)], &[], true);
    assert_eq!(shown, "b");
    assert!(src.has_concealed());
    assert_bounds_invariant(&shown, &src);
    assert_eq!(src.source_range(0, 1), Some((0, 3)));
    assert_eq!(src.inner_source_range(0, 1), Some((2, 3)));

    let (shown, src) = Source::project_with("a\nx".into(), None, &[], &[(2, 3)], &[], true);
    assert_eq!(shown, "a");
    assert!(src.has_concealed());
    assert_bounds_invariant(&shown, &src);
    assert_eq!(src.source_range(0, 1), Some((0, 3)));
    assert_eq!(src.inner_source_range(0, 1), Some((0, 1)));

    let (shown, src) = Source::project_with("x\ny".into(), None, &[], &[(0, 1), (2, 3)], &[], true);
    assert_eq!(shown, "");
    assert!(src.has_concealed());
    assert_bounds_invariant(&shown, &src);
    assert_eq!(src.source_range(0, 0), Some((0, 3)));

    // Two break runs separated by an empty replacement collapse to a single space, not two.
    let (shown, src) = Source::project_with(
        "a\n\nx\nb".into(),
        None,
        &[],
        &[],
        &[(3, 4, String::new())],
        true,
    );
    assert_eq!(shown, "a b");
    assert!(src.has_concealed());
    assert_bounds_invariant(&shown, &src);
    assert_eq!(src.source_range(0, 1), Some((0, 1)));
    assert_eq!(src.source_range(2, 3), Some((5, 6)));
    assert_eq!(src.source_range(0, 3), Some((0, 6)));

    let (shown, src) = Source::project_with(
        "ax\ny\nb".into(),
        None,
        &[],
        &[(1, 2)],
        &[(3, 4, String::new())],
        true,
    );
    assert_eq!(shown, "a b");
    assert!(src.has_concealed());
    assert_bounds_invariant(&shown, &src);
    assert_eq!(src.source_range(0, 1), Some((0, 1)));
    assert_eq!(src.source_range(2, 3), Some((5, 6)));

    // User replacements and conceal retain precedence over hard breaks.
    let (shown, src) = Source::project_with("a\nb".into(), None, &[], &[], &[(1, 2, " / ".into())], true);
    assert_eq!(shown, "a / b");
    assert!(!src.has_concealed());
    assert_bounds_invariant(&shown, &src);

    let (shown, src) = Source::project_with("a\nb".into(), None, &[], &[(1, 2)], &[], true);
    assert_eq!(shown, "ab");
    assert!(src.has_concealed());
    assert_bounds_invariant(&shown, &src);

    // Non-empty replacements count as visible content.
    let (shown, src) = Source::project_with("x\nb".into(), None, &[], &[], &[(0, 1, "X".into())], true);
    assert_eq!(shown, "X b");
    assert_bounds_invariant(&shown, &src);

    let (shown, src) = Source::project_with("\nx".into(), None, &[], &[], &[(1, 2, "X".into())], true);
    assert_eq!(shown, "X");
    assert!(src.has_concealed());
    assert_bounds_invariant(&shown, &src);

    // Whole-element and per-range casing compose cleanly with expanding Unicode scalars.
    let (shown, src) = Source::project_with(
        "straße\n\nworld".into(),
        Some(TextCase::Uppercase),
        &[],
        &[],
        &[],
        true,
    );
    assert_eq!(shown, "STRASSE WORLD");
    assert_bounds_invariant(&shown, &src);
    assert_eq!(src.source_range(0, shown.len() as u32), Some((0, "straße\n\nworld".len() as u32)));

    let (shown, src) = Source::project_with(
        "hi\nbye".into(),
        None,
        &[(0, 6, TextCase::Uppercase)],
        &[],
        &[],
        true,
    );
    assert_eq!(shown, "HI BYE");
    assert_bounds_invariant(&shown, &src);
}
