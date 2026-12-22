use rune::{Color, El};

use super::find_ground_special;
use super::super::row::RowLook;
use super::super::virtual_view::format_row_key_stack;
use super::super::{AnsiLog, AnsiLogView, AnsiPalette, format_row_key};
use crate::{FindHighlightColors, Kit};

fn scalar_ground_special(bytes: &[u8]) -> usize {
    for (idx, &b) in bytes.iter().enumerate() {
        if (b < 0x20 && b != b'\t') || b == 0x7F {
            return idx;
        }
    }
    bytes.len()
}

fn assert_log_eq(actual: &AnsiLog, expected: &AnsiLog, label: &str) {
    assert_eq!(actual.plain_text(), expected.plain_text(), "plain_text mismatch: {label}");
    assert_eq!(actual.line_count(), expected.line_count(), "line_count mismatch: {label}");
    assert_eq!(
        actual.has_trailing_newline(),
        expected.has_trailing_newline(),
        "trailing_newline mismatch: {label}"
    );
    for (idx, (a, e)) in actual.lines().zip(expected.lines()).enumerate() {
        assert_eq!(a.text(), e.text(), "line {idx} text mismatch: {label}");
        assert_eq!(a.runs(), e.runs(), "line {idx} runs mismatch: {label}");
        assert_eq!(a.links(), e.links(), "line {idx} links mismatch: {label}");
    }
}

fn row_highlights(built: &El) -> Vec<(u32, u32, Color)> {
    let text_el = &built.children[1].children[0];
    let spec = text_el.text.as_deref().expect("row text spec");
    spec.cold.highlights.iter().map(|h| (h.start, h.end, h.bg)).collect()
}

#[test]
fn find_ground_special_matches_scalar_across_all_bytes_and_lanes() {
    assert_eq!(find_ground_special(&[]), 0);

    for &filler in b"a\t \x80\x9b\xfe\xff" {
        let mut buf = [filler; 25];
        for len in 0..=25 {
            assert_eq!(find_ground_special(&buf[..len]), len, "filler={filler:#04x} len={len}");
        }
        for len in 1..=24 {
            for byte in 0u8..=u8::MAX {
                for pos in 0..len {
                    buf[pos] = byte;
                    let expected = scalar_ground_special(&buf[..len]);
                    assert_eq!(
                        find_ground_special(&buf[..len]),
                        expected,
                        "filler={filler:#04x} len={len} byte={byte:#04x} pos={pos}"
                    );
                    buf[pos] = filler;
                }
            }
        }
    }

    // Multiple specials inside one or across two 8-byte words always report the earliest lane.
    for (first, second) in [(0, 1), (0, 7), (1, 5), (6, 7), (7, 8), (8, 15), (10, 14), (15, 18)] {
        let mut buf = [b'x'; 20];
        buf[first] = 0x1B;
        buf[second] = 0x7F;
        assert_eq!(find_ground_special(&buf), first, "pair=({first}, {second})");
    }

    // Multi-byte UTF-8 including U+009B (0xC2 0x9B, C1 CSI) is not treated as special in Ground.
    let utf8_sample = "abcdefg\tcaf\u{00E9}\u{009B}hijklmnop\u{65E5}\u{672C}\u{8A9E}12345678";
    assert_eq!(find_ground_special(utf8_sample.as_bytes()), utf8_sample.len());
}

#[test]
fn stream_parser_swar_matches_single_shot_across_chunk_splits() {
    let sample = concat!(
        "0123456789abcdef\twith-tab-across-8-byte-lanes\r\n",
        "\x1b[1;32mPASS\x1b[0m caf\u{00E9} \u{009B} \u{65E5}\u{672C}\u{8A9E} ",
        "\x1b]8;;https://example.com\x07link\x1b]8;;\x07\n",
        "progress 10%\rprogress 100% done!\n",
        "ctrl\x00\x07\x08\x0b\x0c\x1fdel\x7f\tkept-tab-end\n",
        "plain trailing line without escapes spanning multiple 64-bit chunks 0123456789",
    );
    let expected = AnsiLog::parse(sample);
    let bytes = sample.as_bytes();

    for step in [1usize, 2, 3, 5, 7, 8, 9, 15, 16, 17, 31, 32] {
        let mut log = AnsiLog::new();
        for chunk in bytes.chunks(step) {
            log.push_bytes(chunk);
        }
        log.finish();
        assert_log_eq(&log, &expected, &format!("fixed chunk step={step}"));
    }

    for split in 0..=bytes.len() {
        let mut log = AnsiLog::new();
        log.push_bytes(&bytes[..split]);
        log.push_bytes(&bytes[split..]);
        log.finish();
        assert_log_eq(&log, &expected, &format!("two-way split={split}"));
    }
}

#[test]
fn format_row_key_stack_matches_owned_format_across_boundaries() {
    let mut buf = [0xAAu8; 22];
    let cases = [
        0u64,
        1,
        9,
        10,
        11,
        99,
        100,
        999,
        1_000,
        u64::from(u32::MAX),
        9_999_999_999_999,
        10_000_000_000_000,
        u64::MAX - 1,
        u64::MAX,
    ];
    for seq in cases {
        buf.fill(0xAA);
        let stacked = format_row_key_stack(seq, &mut buf);
        assert_eq!(stacked, format_row_key(seq), "seq={seq}");
        assert_eq!(stacked, format!("l-{seq}"), "seq={seq}");
    }

    let log = AnsiLog::parse("a\nb\nc\n");
    for (idx, line) in log.lines().enumerate() {
        let stacked = format_row_key_stack(line.seq(), &mut buf);
        assert_eq!(log.row_key(idx).as_deref(), Some(stacked));
    }
}

#[test]
fn row_look_reuses_fold_scratch_clones_cleanly_and_handles_reentrancy() {
    let k = Kit::neutral(true);
    let colors = FindHighlightColors::from_kit(&k);
    let log = AnsiLog::parse(concat!(
        "Caf\u{00E9} and CAF\u{00C9}\n",
        "no match here\n",
        "long prefix with caf\u{00E9} in the middle and another cafe\n",
        "\n",
        "cafe\n",
    ));
    let look = RowLook::new(
        &k,
        k.ty.mono,
        600.0,
        None,
        AnsiPalette::neutral(true),
        true,
        false,
        false,
        Color::WHITE,
        None,
        true,
        None,
        48.0,
        8.0,
        Some("cafe".to_owned()),
        false,
        Some((0, 0)),
        colors,
    );

    let expected_rows: &[&[(u32, u32, Color)]] = &[
        &[(0, 5, colors.current_bg), (10, 15, colors.bg)],
        &[],
        &[(17, 22, colors.bg), (49, 53, colors.bg)],
        &[],
        &[(0, 4, colors.bg)],
    ];
    for pass in 0..2 {
        let mut remaining = None;
        for (idx, line) in log.lines().enumerate() {
            let built = look.build_row_with_budget(line, idx, Vec::new(), &mut remaining);
            assert_eq!(row_highlights(&built), expected_rows[idx], "pass={pass} idx={idx}");
        }
    }

    // Re-entrant build and clone while `fold_scratch` is mutably borrowed must not panic.
    let line0 = log.line(0).expect("line 0");
    let held = look.fold_scratch.borrow_mut();
    let mut remaining = None;
    let reentrant = look.build_row_with_budget(line0, 0, Vec::new(), &mut remaining);
    assert_eq!(row_highlights(&reentrant), expected_rows[0]);
    let cloned = look.clone();
    assert!(cloned.fold_scratch.try_borrow_mut().is_ok());
    let cloned_row = cloned.build_row_with_budget(line0, 0, Vec::new(), &mut remaining);
    assert_eq!(row_highlights(&cloned_row), expected_rows[0]);
    drop(held);

    // Oversized folded line (> 64 KiB) matches cleanly and resets retained scratch without affecting later rows.
    let mut huge = "a".repeat(70_000);
    huge.push_str(" caf\u{00E9}");
    let mut huge_log = AnsiLog::new();
    huge_log.push(&huge);
    huge_log.push("\n");
    huge_log.finish();
    let huge_row = look.build_row_with_budget(huge_log.line(0).expect("huge line"), 1, Vec::new(), &mut remaining);
    assert_eq!(row_highlights(&huge_row), [(70_001, 70_006, colors.bg)]);
    let after_huge = look.build_row_with_budget(log.line(4).expect("line 4"), 4, Vec::new(), &mut remaining);
    assert_eq!(row_highlights(&after_huge), expected_rows[4]);

    // Wrapped line-numbered `AnsiLogView` attaches stack-formatted keys and reuses `RowLook`.
    let view = AnsiLogView::new(&log)
        .line_numbers(true)
        .wrap(true)
        .plain()
        .internal_scroll(false)
        .search_query("cafe")
        .active_match(Some(0))
        .highlight_colors(colors)
        .build(&k);
    let rows = &view.children[0];
    assert_eq!(rows.key_ref(), Some("rows"));
    assert_eq!(rows.children.len(), 5);
    let mut buf = [0u8; 22];
    for (idx, child) in rows.children.iter().enumerate() {
        assert_eq!(child.key_ref(), Some(format_row_key_stack(idx as u64, &mut buf)));
        assert_eq!(row_highlights(child), expected_rows[idx], "view idx={idx}");
    }
}
