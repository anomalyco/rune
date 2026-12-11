use std::borrow::Cow;
use std::fmt::Write as _;
use std::ops::Range;

use super::{
    CodeLayoutOptions, CodeLayoutSnapshot, FoldByteMap, FoldMap, FoldRange, map_display_to_source_byte,
    map_source_to_display_byte, source_line_starts,
};
use crate::Kit;

fn char_boundaries(s: &str) -> Vec<usize> {
    let mut out: Vec<usize> = s.char_indices().map(|(i, _)| i).collect();
    out.push(s.len());
    out
}

fn assert_exhaustive_parity(source: &str, line_starts: Option<&[usize]>, map: &FoldMap) {
    let byte_map = map.byte_map(source, line_starts);
    let concealed = map.concealed_byte_ranges(source, line_starts);
    let display = map.display_text(source, line_starts);

    assert_eq!(byte_map.source_len(), source.len());
    assert_eq!(byte_map.display_len(), display.len());
    assert_eq!(byte_map.hidden_byte_count() + byte_map.display_len(), source.len());
    assert_eq!(byte_map.span_count(), concealed.len());
    assert_eq!(byte_map.is_empty(), concealed.is_empty());
    assert_eq!(byte_map.concealed_ranges().collect::<Vec<Range<usize>>>(), concealed);
    assert_eq!(byte_map.display_text(source), display);

    let from_slice = FoldByteMap::from_concealed(source, &concealed);
    assert_eq!(from_slice, byte_map);

    let mut source_offsets = char_boundaries(source);
    source_offsets.push(source.len().saturating_add(1));
    source_offsets.push(source.len().saturating_add(64));
    source_offsets.push(usize::MAX);
    for byte in source_offsets {
        let expected_map = map.source_to_display_byte(source, line_starts, byte);
        let expected_linear = map_source_to_display_byte(&concealed, byte.min(source.len()));
        let actual = byte_map.source_to_display_byte(byte);
        assert_eq!(actual, expected_map, "source_to_display_byte mismatch at byte {byte}");
        assert_eq!(actual, expected_linear, "linear source_to_display_byte mismatch at byte {byte}");
    }

    let mut display_offsets = char_boundaries(&display);
    display_offsets.push(display.len().saturating_add(1));
    display_offsets.push(display.len().saturating_add(64));
    display_offsets.push(usize::MAX);
    for disp_byte in display_offsets {
        let expected_map = map.display_to_source_byte(source, line_starts, disp_byte);
        let expected_linear = map_display_to_source_byte(&concealed, disp_byte, source.len());
        let actual = byte_map.display_to_source_byte(disp_byte);
        assert_eq!(actual, expected_map, "display_to_source_byte mismatch at display byte {disp_byte}");
        assert_eq!(actual, expected_linear, "linear display_to_source_byte mismatch at display byte {disp_byte}");
    }
}

#[test]
fn fold_byte_map_matches_fold_map_with_zero_and_expanded_folds() {
    let empty_map = FoldMap::empty(0);
    let empty_bm = empty_map.byte_map("", None);
    assert!(empty_bm.is_empty());
    assert_eq!(empty_bm.source_len(), 0);
    assert_eq!(empty_bm.display_len(), 0);
    assert_eq!(empty_bm.hidden_byte_count(), 0);
    assert!(matches!(empty_bm.display_text(""), Cow::Borrowed("")));
    assert_exhaustive_parity("", None, &empty_map);

    let src = "alpha\nbeta\ngamma\ndelta";
    let no_folds = FoldMap::empty(4);
    assert!(matches!(no_folds.byte_map(src, None).display_text(src), Cow::Borrowed(_)));
    assert_exhaustive_parity(src, None, &no_folds);

    let expanded_only = FoldMap::new(4, &[FoldRange::expanded(0, 2), FoldRange::expanded(2, 3)]);
    let expanded_bm = expanded_only.byte_map(src, None);
    assert!(expanded_bm.is_empty());
    assert!(matches!(expanded_bm.display_text(src), Cow::Borrowed(_)));
    assert_exhaustive_parity(src, None, &expanded_only);
}

#[test]
fn fold_byte_map_matches_fold_map_across_adjacent_nested_overlapping_and_boundary_cases() {
    // Single middle fold.
    let four = "line0\nline1\nline2\nline3";
    assert_exhaustive_parity(four, None, &FoldMap::new(4, &[FoldRange::collapsed(0, 2)]));

    // Trailing fold to EOF (without and with trailing newline).
    assert_exhaustive_parity(four, None, &FoldMap::new(4, &[FoldRange::collapsed(1, 3)]));
    let trailing_nl = "line0\nline1\nline2\nline3\n";
    assert_exhaustive_parity(trailing_nl, None, &FoldMap::new(5, &[FoldRange::collapsed(1, 4)]));

    // Adjacent collapsed folds back-to-back.
    assert_exhaustive_parity(
        four,
        None,
        &FoldMap::new(4, &[FoldRange::collapsed(0, 1), FoldRange::collapsed(2, 3)]),
    );
    let six = "l0\nl1\nl2\nl3\nl4\nl5";
    assert_exhaustive_parity(
        six,
        None,
        &FoldMap::new(
            6,
            &[
                FoldRange::collapsed(0, 1),
                FoldRange::collapsed(2, 3),
                FoldRange::collapsed(4, 5),
            ],
        ),
    );

    // Nested folds: outer expanded + inner collapsed, then outer collapsed + inner collapsed.
    let nested_src = "0\n1\n2\n3\n4\n5\n6\n7\n8\n9";
    let mut nested = FoldMap::new(
        10,
        &[
            FoldRange::expanded(1, 8),
            FoldRange::collapsed(2, 4),
            FoldRange::collapsed(5, 7),
        ],
    );
    assert_exhaustive_parity(nested_src, None, &nested);
    assert!(nested.set_collapsed(1, true));
    assert_exhaustive_parity(nested_src, None, &nested);

    // Overlapping collapsed ranges merge cleanly.
    let overlap = FoldMap::new(10, &[FoldRange::collapsed(1, 5), FoldRange::collapsed(3, 8)]);
    assert_exhaustive_parity(nested_src, None, &overlap);

    // Empty header line at byte 0.
    let empty_hdr = "\nline1\nline2\nline3";
    assert_exhaustive_parity(empty_hdr, None, &FoldMap::new(4, &[FoldRange::collapsed(0, 2)]));

    // Mixed CRLF / LF line endings.
    let crlf = "aa\r\nbb\r\ncc\ndd\r\nee";
    assert_exhaustive_parity(
        crlf,
        None,
        &FoldMap::new(5, &[FoldRange::collapsed(0, 1), FoldRange::collapsed(3, 4)]),
    );

    // Multibyte UTF-8 / CJK / emoji boundaries.
    let unicode = "你好\n世界🚀\n中\n完成\n🦀";
    assert_exhaustive_parity(
        unicode,
        None,
        &FoldMap::new(5, &[FoldRange::collapsed(0, 1), FoldRange::collapsed(2, 3)]),
    );

    // Rebased parent-file line_starts sub-slice.
    let chunk = "a\nb\nc\nd\n";
    let rebased_starts = [1000usize, 1002, 1004, 1006, 1008];
    assert_exhaustive_parity(
        chunk,
        Some(&rebased_starts),
        &FoldMap::new(5, &[FoldRange::collapsed(0, 1), FoldRange::collapsed(2, 3)]),
    );
}

#[test]
fn fold_byte_map_from_concealed_normalizes_unsorted_overlapping_and_clamped_ranges() {
    let source = "0123456789abcdefghij";
    let raw = [12..18, 2..6, 4..10, 10..12, 5..5, 25..30, 19..99];
    let normalized: [Range<usize>; 2] = [2..18, 19..20];
    let byte_map = FoldByteMap::from_concealed(source, &raw);
    assert_eq!(byte_map.concealed_ranges().collect::<Vec<_>>(), normalized);
    assert_eq!(byte_map.hidden_byte_count(), 17);
    assert_eq!(byte_map.display_len(), 3);
    let display = byte_map.display_text(source);
    assert_eq!(display, "01i");
    assert_eq!(display.len(), byte_map.display_len());

    for b in 0..=25 {
        assert_eq!(byte_map.source_to_display_byte(b), map_source_to_display_byte(&normalized, b.min(20)));
        assert_eq!(byte_map.display_to_source_byte(b), map_display_to_source_byte(&normalized, b, 20));
    }
}

#[test]
fn fold_byte_map_from_concealed_rounds_utf8_boundaries_matching_display_text() {
    // Sub-character concealed range `0..1` inside 2-byte `'é'` rounds to empty and is dropped.
    let src = "éx";
    let sub_char = FoldByteMap::from_concealed(src, &[0..1]);
    assert!(sub_char.is_empty());
    assert_eq!(sub_char.span_count(), 0);
    assert_eq!(sub_char.hidden_byte_count(), 0);
    assert_eq!(sub_char.display_len(), src.len());
    let sub_disp = sub_char.display_text(src);
    assert!(matches!(sub_disp, Cow::Borrowed("éx")));
    assert_eq!(sub_disp.len(), sub_char.display_len());
    for b in 0..=src.len() + 2 {
        assert_eq!(sub_char.source_to_display_byte(b), b.min(src.len()));
        assert_eq!(sub_char.display_to_source_byte(b), b.min(src.len()));
    }

    // Non-char-boundary start/end on `"éx"` (`'é'` = 0..2, `'x'` = 2..3).
    let hide_accent = FoldByteMap::from_concealed(src, &[1..2]);
    assert_eq!(hide_accent.concealed_ranges().collect::<Vec<_>>(), [0..2]);
    assert_eq!(hide_accent.display_text(src), "x");
    assert_eq!(hide_accent.display_len(), hide_accent.display_text(src).len());

    let hide_all = FoldByteMap::from_concealed(src, &[1..3]);
    assert_eq!(hide_all.concealed_ranges().collect::<Vec<_>>(), [0..3]);
    assert_eq!(hide_all.display_text(src), "");
    assert_eq!(hide_all.display_len(), hide_all.display_text(src).len());

    // Multibyte emoji + ASCII + accented char (`'🦀'` = 0..4, `'a'` = 4..5, `'é'` = 5..7).
    let multi = "🦀aé";
    let check_multi = |raw: &[Range<usize>], expected_spans: &[Range<usize>], expected_text: &str| {
        let bm = FoldByteMap::from_concealed(multi, raw);
        let disp = bm.display_text(multi);
        assert_eq!(bm.concealed_ranges().collect::<Vec<_>>(), expected_spans);
        assert_eq!(disp, expected_text);
        assert_eq!(disp.len(), bm.display_len());
        assert_eq!(bm.hidden_byte_count() + bm.display_len(), multi.len());
        for b in 0..=multi.len() + 2 {
            assert_eq!(bm.source_to_display_byte(b), map_source_to_display_byte(expected_spans, b.min(multi.len())));
            assert_eq!(bm.display_to_source_byte(b), map_display_to_source_byte(expected_spans, b, multi.len()));
        }
    };
    check_multi(&[1..3], &[], "🦀aé");
    check_multi(&[0..1, 2..6], &[0..5], "é");
    check_multi(&[1..5, 6..7], &[0..7], "");
    check_multi(&[6..99], &[5..7], "🦀a");
}

#[test]
fn fold_byte_map_matches_linear_reference_on_large_multi_thousand_line_buffer() {
    const LINE_COUNT: usize = 4_000;
    let mut source = String::with_capacity(LINE_COUNT * 24);
    for i in 0..LINE_COUNT {
        if i > 0 {
            source.push('\n');
        }
        write!(&mut source, "line_{i:04}").unwrap();
        if i % 3 == 0 {
            source.push_str("_extra_payload");
        }
    }

    let mut folds = Vec::new();
    let mut line = 0usize;
    while line + 6 < LINE_COUNT {
        // Mix adjacent, nested, expanded, and collapsed folds across the buffer.
        let collapsed = line % 14 != 0;
        folds.push(FoldRange::new(line, line + 4, collapsed));
        if line % 21 == 0 {
            folds.push(FoldRange::collapsed(line + 1, line + 3));
        }
        line += 5;
    }
    folds.push(FoldRange::collapsed(LINE_COUNT - 5, LINE_COUNT - 1));

    let starts = source_line_starts(&source);
    assert_eq!(starts.len(), LINE_COUNT);
    let fold_map = FoldMap::new(LINE_COUNT, &folds);
    let byte_map = fold_map.byte_map(&source, Some(&starts));
    let concealed = fold_map.concealed_byte_ranges(&source, Some(&starts));
    let display = byte_map.display_text(&source);

    assert!(byte_map.span_count() > 500);
    assert_eq!(byte_map.span_count(), concealed.len());
    assert_eq!(display, fold_map.display_text(&source, Some(&starts)));
    assert_eq!(byte_map.display_len(), display.len());

    // Exhaustively check start, interior, and end boundaries of every concealed span.
    for span in &concealed {
        for &src_off in &[
            span.start.saturating_sub(1),
            span.start,
            span.start + 1,
            span.start + (span.end - span.start) / 2,
            span.end - 1,
            span.end,
            (span.end + 1).min(source.len()),
        ] {
            let actual = byte_map.source_to_display_byte(src_off);
            let linear = map_source_to_display_byte(&concealed, src_off);
            assert_eq!(actual, linear);
            if src_off == span.start || src_off == span.end {
                let disp_off = actual;
                for &d in &[disp_off.saturating_sub(1), disp_off, disp_off + 1] {
                    assert_eq!(
                        byte_map.display_to_source_byte(d),
                        map_display_to_source_byte(&concealed, d, source.len())
                    );
                }
            }
        }
    }

    // Verify strided offsets across the full buffer plus direct FoldMap spot checks.
    for b in (0..=source.len()).step_by(97) {
        assert_eq!(byte_map.source_to_display_byte(b), map_source_to_display_byte(&concealed, b));
    }
    for d in (0..=display.len()).step_by(53) {
        assert_eq!(
            byte_map.display_to_source_byte(d),
            map_display_to_source_byte(&concealed, d, source.len())
        );
    }

    let spot_source = [0, 1, source.len() / 3, source.len() / 2, source.len() - 1, source.len()];
    for &b in &spot_source {
        assert_eq!(byte_map.source_to_display_byte(b), fold_map.source_to_display_byte(&source, Some(&starts), b));
    }
    let spot_display = [0, 1, display.len() / 3, display.len() / 2, display.len() - 1, display.len(), usize::MAX];
    for &d in &spot_display {
        assert_eq!(byte_map.display_to_source_byte(d), fold_map.display_to_source_byte(&source, Some(&starts), d));
    }
}

#[test]
fn code_layout_snapshot_reuses_fold_byte_map_for_byte_lookups() {
    let k = Kit::neutral(true);
    let source = "fn main() {\n    let a = 1;\n    let b = 2;\n}\nfn helper() {\n    let c = 3;\n}";
    let folds = [FoldRange::collapsed(0, 3), FoldRange::collapsed(4, 6)];
    let starts = source_line_starts(source);
    let fold_map = FoldMap::new(starts.len(), &folds);
    let expected = fold_map.byte_map(source, Some(&starts));

    for wrap_width in [None, Some(120.0)] {
        let mut opts = CodeLayoutOptions::new(k.ty.mono);
        opts.wrap_width = wrap_width;
        opts.line_starts = Some(&starts);
        let snap = CodeLayoutSnapshot::build(source, &folds, opts);

        assert_eq!(snap.byte_map(), &expected);
        assert_eq!(snap.source_len(), source.len());
        for b in 0..=source.len() + 4 {
            assert_eq!(snap.source_byte_to_display(b), expected.source_to_display_byte(b));
        }
        for d in 0..=expected.display_len() + 4 {
            assert_eq!(snap.display_byte_to_source(d), expected.display_to_source_byte(d));
        }
    }
}