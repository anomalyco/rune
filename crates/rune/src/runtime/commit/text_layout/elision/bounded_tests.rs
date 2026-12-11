use super::*;

#[test]
fn hard_break_prefix_end_stops_after_max_lines_breaks_including_crlf_and_unicode() {
    let lf = "line0\nline1\nline2\nline3\nline4";
    assert_eq!(hard_break_prefix_end(lf, 3, lf.len()), Some("line0\nline1\nline2\nl".len()));
    assert_eq!(hard_break_prefix_end("only\ntwo", 3, 100), None);
    assert_eq!(hard_break_prefix_end("a\nb\nc\n", 3, 100), None);

    let crlf = "a\r\nb\r\nc\r\n\r\nrest";
    // Break 3 ends right before the fourth CRLF; advancing one grapheme keeps `\r\n` whole.
    assert_eq!(hard_break_prefix_end(crlf, 3, crlf.len()), Some("a\r\nb\r\nc\r\n\r\n".len()));

    let combining = "a\nb\nc\ne\u{0301}rest";
    assert_eq!(hard_break_prefix_end(combining, 3, combining.len()), Some("a\nb\nc\ne\u{0301}".len()));

    let ls = "a\u{2028}b\u{2028}c\u{2028}d";
    assert_eq!(hard_break_prefix_end(ls, 3, ls.len()), Some(ls.len()));
}

#[test]
fn hard_break_suffix_start_stops_after_trailing_breaks() {
    let text = "a\nb\nc\nd\ne";
    // With lines = 2, scanning backwards crosses \n before e (1), before d (2), before c (3 > 2).
    assert_eq!(hard_break_suffix_start(text, 2, 0), Some("a\nb\n".len()));
    assert_eq!(hard_break_suffix_start("one\ntwo", 3, 0), None);

    let crlf = "a\r\nb\r\nc\r\nd\r\ne";
    assert_eq!(hard_break_suffix_start(crlf, 2, 0), Some("a\r\nb\r\n".len()));
}

#[test]
fn grapheme_boundary_snapping_never_splits_combining_zwj_flags_or_crlf() {
    let s = "e\u{0301} 👩‍👩‍👧‍👦 🇯🇵 a\r\nb";
    let fam_start = s.find("👩‍👩‍👧‍👦").unwrap();
    let fam_end = fam_start + "👩‍👩‍👧‍👦".len();
    let flag_start = s.find("🇯🇵").unwrap();
    let flag_end = flag_start + "🇯🇵".len();
    let cr_pos = s.find('\r').unwrap();

    // Combining mark after 'e' (byte 1 is between 'e' and '\u{0301}').
    assert_eq!(ceil_grapheme_boundary(s, 1), "e\u{0301}".len());
    assert_eq!(floor_grapheme_boundary(s, 1), 0);

    // Interior of ZWJ family emoji.
    for mid in (fam_start + 1)..fam_end {
        assert_eq!(ceil_grapheme_boundary(s, mid), fam_end, "ceil mid={mid}");
        assert_eq!(floor_grapheme_boundary(s, mid), fam_start, "floor mid={mid}");
    }

    // Interior of regional indicator flag pair.
    for mid in (flag_start + 1)..flag_end {
        assert_eq!(ceil_grapheme_boundary(s, mid), flag_end, "ceil flag mid={mid}");
        assert_eq!(floor_grapheme_boundary(s, mid), flag_start, "floor flag mid={mid}");
    }

    // CRLF pair.
    assert_eq!(ceil_grapheme_boundary(s, cr_pos + 1), cr_pos + 2);
    assert_eq!(floor_grapheme_boundary(s, cr_pos + 1), cr_pos);
}

#[test]
fn snap_prefix_and_suffix_keep_no_wrap_ranges_whole() {
    let s = "alpha superlongtoken omega";
    let tok_start = s.find("superlongtoken").unwrap();
    let tok_end = tok_start + "superlongtoken".len();
    let mut spec = TextSpec::new(s.into());
    spec.cold.no_wrap_ranges.push((tok_start as u32, tok_end as u32));

    assert_eq!(snap_prefix_end(s, tok_start + 5, &spec), tok_end);
    assert_eq!(snap_suffix_start(s, tok_start + 5, &spec), tok_start);
}

#[test]
fn find_tail_grapheme_offset_stays_bounded_on_huge_string() {
    let mut huge = "a".repeat(256 * 1024);
    huge.push_str("👩‍👩‍👧‍👦_e\u{0301}.xlsx");
    let spec = TextSpec::new(huge.as_str().into());

    reset_clamp_probe_stats();
    // Last 8 graphemes: `👩‍👩‍👧‍👦`, `_`, `e\u{0301}`, `.`, `x`, `l`, `s`, `x`.
    let off = find_tail_grapheme_offset(&huge, 8, &spec, &[]).expect("offset found");
    assert_eq!(&huge[off..], "👩‍👩‍👧‍👦_e\u{0301}.xlsx");
    let (_, max_cut_bytes) = clamp_probe_stats();
    assert!(
        max_cut_bytes < 1024,
        "tail offset lookup must segment only a tiny suffix, saw {max_cut_bytes} bytes"
    );

    assert_eq!(find_tail_grapheme_offset("abc", 3, &spec, &[]), None);
    assert_eq!(find_tail_grapheme_offset("abc", 10, &spec, &[]), None);
}

#[test]
fn unbreakable_tail_detects_ascii_identifiers_and_rejects_breaks() {
    assert!(is_unbreakable_tail("abc123", "def_456", false));
    assert!(!is_unbreakable_tail("abc123", "def_456", true));
    assert!(!is_unbreakable_tail("abc ", "def", false));
    assert!(!is_unbreakable_tail("abc", "def ghi", false));
    assert!(!is_unbreakable_tail("abc", "def-ghi", false));
    assert!(!is_unbreakable_tail("abc", "漢字", false));
}
