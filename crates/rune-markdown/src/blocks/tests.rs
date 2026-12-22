//! Unit tests for inline-first [`SpanLines`], flattened table cell storage, and
//! cell-free `root_table_rows` scanning.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::mem;
use core::ops::Range;

use crate::event::{Alignment, BlockQuoteKind, Event, HeadingLevel, Tag, TagEnd};
use crate::options::Options;
use crate::util::{find_line_ending, find_unescape_trigger, is_blank_slice, unescape_and_decode};
use crate::MAX_NESTING_DEPTH;

use super::table::{MAX_TABLE_COLUMNS, TableCellSlice, split_table_row_into};
use super::tree::{NodeKind, SpanLine, SpanLines, TableNode, TableRow};
use super::{parse, root_table_rows, scan_blocks, split_lines};

fn sl(start: usize, end: usize) -> SpanLine {
    SpanLine {
        start,
        end,
        nl_end: end + 1,
    }
}

#[test]
fn span_lines_transitions_and_slice_access() {
    let mut lines = SpanLines::default();
    assert!(matches!(lines, SpanLines::Empty));
    assert!(lines.is_empty());
    assert_eq!(lines.len(), 0);
    assert!(lines.as_slice().is_empty());
    assert!(lines.as_mut_slice().is_empty());
    assert_eq!(lines.first(), None);
    assert_eq!(lines.last(), None);
    assert_eq!(lines.pop(), None);
    lines.drain_prefix(0);
    lines.drain_prefix(3);
    assert!(matches!(lines, SpanLines::Empty));

    // 0 -> 1 stays inline without heap allocation.
    lines.push(sl(0, 4));
    assert!(matches!(lines, SpanLines::One(_)));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines.as_slice(), &[sl(0, 4)]);
    lines.as_mut_slice()[0].start = 1;
    assert_eq!(lines[0], sl(1, 4));
    *lines.last_mut().expect("single line") = sl(1, 5);
    assert_eq!(lines.first(), Some(&sl(1, 5)));

    // 1 -> 2 -> 3 promotes to `Many`.
    lines.push(sl(6, 10));
    assert!(matches!(lines, SpanLines::Many(_)));
    lines.push(sl(11, 15));
    assert_eq!(lines.len(), 3);
    assert_eq!(lines.as_slice(), &[sl(1, 5), sl(6, 10), sl(11, 15)]);
    assert_eq!(&lines[1..], &[sl(6, 10), sl(11, 15)]);
    *lines.last_mut().expect("third line") = sl(11, 16);
    assert_eq!(lines.last(), Some(&sl(11, 16)));

    // `pop` shrinks back down to `Empty`.
    assert_eq!(lines.pop(), Some(sl(11, 16)));
    assert_eq!(lines.pop(), Some(sl(6, 10)));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines.pop(), Some(sl(1, 5)));
    assert!(matches!(lines, SpanLines::Empty));
    assert_eq!(lines.pop(), None);
}

#[test]
fn span_lines_pop_and_drain_prefix() {
    let mut one = SpanLines::One(sl(2, 8));
    one.drain_prefix(0);
    assert_eq!(one.as_slice(), &[sl(2, 8)]);
    one.drain_prefix(1);
    assert!(matches!(one, SpanLines::Empty));

    let mut one_pop = SpanLines::One(sl(3, 9));
    assert_eq!(one_pop.pop(), Some(sl(3, 9)));
    assert!(matches!(one_pop, SpanLines::Empty));

    let mut many = SpanLines::Empty;
    many.push(sl(0, 1));
    many.push(sl(2, 3));
    many.push(sl(4, 5));
    many.drain_prefix(0);
    assert_eq!(many.len(), 3);
    many.drain_prefix(2);
    assert_eq!(many.as_slice(), &[sl(4, 5)]);
    many.drain_prefix(10);
    assert!(matches!(many, SpanLines::Empty));
}

#[test]
fn single_line_blocks_stay_inline_and_multiline_promote() {
    let src = "# Heading\n\n[link](https://example.com)\n\n<div>hi</div>\n\nline one\nline two\n\n<div>\nbody\n</div>\n";
    let mut bp = scan_blocks(src, Options::empty(), MAX_NESTING_DEPTH, true);
    bp.finish_all();

    let mut child = bp.arena[0].first_child;
    let mut seen = Vec::new();
    while let Some(id) = child {
        match &bp.arena[id].kind {
            NodeKind::Heading { lines, .. } => seen.push(("h", matches!(lines, SpanLines::One(_)))),
            NodeKind::Paragraph { lines } => seen.push(("p", matches!(lines, SpanLines::One(_)))),
            NodeKind::HtmlBlock { lines, .. } => {
                seen.push(("html", matches!(lines, SpanLines::One(_))));
            }
            NodeKind::Removed => {}
            _ => panic!("unexpected node kind"),
        }
        child = bp.arena[id].next_sibling;
    }
    assert_eq!(
        seen,
        vec![("h", true), ("p", true), ("html", true), ("p", false), ("html", false)]
    );
}

#[test]
fn split_table_row_into_caps_columns_and_matches_count_only() {
    let row = "| a | b | c | d |";
    let mut cells = Vec::new();
    let count = split_table_row_into(row, 0, row.len(), 2, Some(&mut cells));
    assert_eq!(count, 3);
    assert_eq!(
        cells,
        vec![
            TableCellSlice {
                raw_start: 1,
                raw_end: 4,
                start: 2,
                end: 3,
                has_escaped_pipe: false,
            },
            TableCellSlice {
                raw_start: 5,
                raw_end: 8,
                start: 6,
                end: 7,
                has_escaped_pipe: false,
            },
        ]
    );
    assert_eq!(split_table_row_into(row, 0, row.len(), 2, None), 3);

    // Exact count, escaped pipe, and no trailing pipe.
    let esc = "x \\| y | z  ";
    cells.clear();
    assert_eq!(split_table_row_into(esc, 0, esc.len(), 2, Some(&mut cells)), 2);
    assert_eq!(cells.len(), 2);
    assert!(cells[0].has_escaped_pipe);
    assert_eq!(&esc[cells[0].start..cells[0].end], "x \\| y");
    assert_eq!(cells[1].raw_start..cells[1].raw_end, 8..esc.len());
    assert_eq!(&esc[cells[1].start..cells[1].end], "z");

    // Zero cap pushes nothing and reports overflow (`1`).
    cells.clear();
    assert_eq!(split_table_row_into(row, 0, row.len(), 0, Some(&mut cells)), 1);
    assert!(cells.is_empty());

    // `max_cols` above `MAX_TABLE_COLUMNS` still caps cleanly without overflow.
    assert_eq!(split_table_row_into("a", 0, 1, MAX_TABLE_COLUMNS + 10, None), 1);
}

#[test]
fn flattened_table_storage_handles_empty_short_exact_and_wide_rows() {
    let empty_src = "A | B\n- | -\n";
    let bp_empty = scan_blocks(empty_src, Options::ENABLE_TABLES, MAX_NESTING_DEPTH, true);
    let empty_id = bp_empty.arena[0].first_child.expect("table node");
    let NodeKind::Table(empty_table) = &bp_empty.arena[empty_id].kind else {
        panic!("expected table");
    };
    assert_eq!(empty_table.header_end, 2);
    assert_eq!(empty_table.cells.len(), 2);
    assert!(empty_table.rows.is_empty());

    let src = "A | B | C\n- | - | -\n| 1 |\n| 1 | 2 | 3 |\n| 1 | 2 | 3 | 4 | 5 |\n";
    let bp = scan_blocks(src, Options::ENABLE_TABLES, MAX_NESTING_DEPTH, true);
    let id = bp.arena[0].first_child.expect("table node");
    let NodeKind::Table(table) = &bp.arena[id].kind else {
        panic!("expected table");
    };
    assert_eq!(table.header_end, 3);
    assert_eq!(table.rows.len(), 3);
    assert_eq!(table.rows[0].cell_end, 4);
    assert_eq!(table.rows[1].cell_end, 7);
    assert_eq!(table.rows[2].cell_end, 10);
    assert_eq!(table.cells.len(), 10);

    let cell_texts = |r: Range<usize>| -> Vec<&str> {
        table.cells[r].iter().map(|c| &src[c.start..c.end]).collect()
    };
    assert_eq!(cell_texts(0..3), vec!["A", "B", "C"]);
    assert_eq!(cell_texts(3..4), vec!["1"]);
    assert_eq!(cell_texts(4..7), vec!["1", "2", "3"]);
    assert_eq!(cell_texts(7..10), vec!["1", "2", "3"]);

    // Verify third cell of the over-wide row ends at its terminating `|`.
    let wide_third = table.cells[9];
    assert_eq!(&src[wide_third.raw_start..wide_third.raw_end], " 3 ");
    assert_eq!(src.as_bytes()[wide_third.raw_end], b'|');

    // Verify `collect_cells = false` allocates zero cell slices and preserves exact row ranges.
    let bp_nocell = scan_blocks(src, Options::ENABLE_TABLES, MAX_NESTING_DEPTH, false);
    let id_nc = bp_nocell.arena[0].first_child.expect("table node");
    let NodeKind::Table(table_nc) = &bp_nocell.arena[id_nc].kind else {
        panic!("expected table");
    };
    assert_eq!(table_nc.header_end, 0);
    assert!(table_nc.cells.is_empty());
    assert_eq!(table_nc.cells.capacity(), 0);
    assert!(table_nc.rows.iter().all(|r| r.cell_end == 0));
    let ranges_full: Vec<_> = table.rows.iter().map(|r| r.range.clone()).collect();
    let ranges_nc: Vec<_> = table_nc.rows.iter().map(|r| r.range.clone()).collect();
    assert_eq!(ranges_full, ranges_nc);
    assert_eq!(root_table_rows(src, Options::ENABLE_TABLES, MAX_NESTING_DEPTH), ranges_full);
}

#[test]
fn table_padding_and_event_offsets_match_spec() {
    let src = "A | B\n:-- | --:\n1\n2 | 3 | 4\n";
    let (padded, _) = parse(src, Options::ENABLE_TABLES, MAX_NESTING_DEPTH);
    assert_eq!(
        padded,
        vec![
            (Event::Start(Tag::Table(vec![Alignment::Left, Alignment::Right])), 0..28),
            (Event::Start(Tag::TableHead), 0..5),
            (Event::Start(Tag::TableCell), 0..2),
            (Event::Text(Cow::Borrowed("A")), 0..1),
            (Event::End(TagEnd::TableCell), 0..2),
            (Event::Start(Tag::TableCell), 3..5),
            (Event::Text(Cow::Borrowed("B")), 4..5),
            (Event::End(TagEnd::TableCell), 3..5),
            (Event::End(TagEnd::TableHead), 0..5),
            (Event::Start(Tag::TableRow), 16..17),
            (Event::Start(Tag::TableCell), 16..17),
            (Event::Text(Cow::Borrowed("1")), 16..17),
            (Event::End(TagEnd::TableCell), 16..17),
            (Event::Start(Tag::TableCell), 17..17),
            (Event::End(TagEnd::TableCell), 17..17),
            (Event::End(TagEnd::TableRow), 16..17),
            (Event::Start(Tag::TableRow), 18..27),
            (Event::Start(Tag::TableCell), 18..20),
            (Event::Text(Cow::Borrowed("2")), 18..19),
            (Event::End(TagEnd::TableCell), 18..20),
            (Event::Start(Tag::TableCell), 21..24),
            (Event::Text(Cow::Borrowed("3")), 22..23),
            (Event::End(TagEnd::TableCell), 21..24),
            (Event::End(TagEnd::TableRow), 18..27),
            (Event::End(TagEnd::Table), 0..28),
        ]
    );

    let (unpadded, _) = parse(
        src,
        Options::ENABLE_TABLES | Options::NO_TABLE_CELL_PADDING,
        MAX_NESTING_DEPTH,
    );
    let cell_starts = unpadded
        .iter()
        .filter(|(ev, _)| matches!(ev, Event::Start(Tag::TableCell)))
        .count();
    assert_eq!(cell_starts, 5);
}

#[test]
fn inline_span_lines_preserve_heading_attrs_alerts_tasks_and_refdefs() {
    let opts = Options::ENABLE_HEADING_ATTRIBUTES
        | Options::ENABLE_GFM
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_TABLES
        | Options::TABLES_INTERRUPT_PARAGRAPH;

    let (empty, _) = parse("", opts, MAX_NESTING_DEPTH);
    assert!(empty.is_empty());

    let (h_only_attr, _) = parse("# {#only}\n", opts, MAX_NESTING_DEPTH);
    assert_eq!(h_only_attr.len(), 2);
    assert!(matches!(
        &h_only_attr[0].0,
        Event::Start(Tag::Heading {
            level: HeadingLevel::H1,
            id: Some(id),
            ..
        }) if id.as_ref() == "only"
    ));

    let (setext, _) = parse("Title\n{.cls}\n===\n", opts, MAX_NESTING_DEPTH);
    assert!(setext.iter().any(|(ev, _)| matches!(ev, Event::Text(t) if t.as_ref() == "Title")));
    assert!(!setext.iter().any(|(ev, _)| matches!(ev, Event::SoftBreak | Event::HardBreak)));

    let (alert, _) = parse("> [!NOTE]\n\n> [!TIP]\n> body\n", opts, MAX_NESTING_DEPTH);
    assert!(matches!(alert[0].0, Event::Start(Tag::BlockQuote(Some(BlockQuoteKind::Note)))));
    assert!(matches!(alert[1].0, Event::End(TagEnd::BlockQuote(Some(BlockQuoteKind::Note)))));
    assert!(matches!(alert[2].0, Event::Start(Tag::BlockQuote(Some(BlockQuoteKind::Tip)))));

    let (tasks, _) = parse("- [x] ok\n- [ ]\n  next\n", opts, MAX_NESTING_DEPTH);
    assert!(tasks.iter().any(|(ev, _)| matches!(ev, Event::TaskListMarker(true))));
    assert!(tasks.iter().any(|(ev, _)| matches!(ev, Event::TaskListMarker(false))));

    let interrupted = "[r]: https://example.com\nintro\nA | B\n- | -\n1 | 2\n";
    let (ev, defs) = parse(interrupted, opts, MAX_NESTING_DEPTH);
    assert!(defs.get("r").is_some());
    assert!(ev.iter().any(|(e, _)| matches!(e, Event::Text(t) if t.as_ref() == "intro")));
    assert_eq!(
        root_table_rows(interrupted, opts, MAX_NESTING_DEPTH),
        vec![interrupted.len() - 6..interrupted.len() - 1]
    );
}

#[test]
fn node_kind_and_span_lines_stay_compact() {
    assert!(mem::size_of::<SpanLines>() <= mem::size_of::<SpanLine>() + mem::align_of::<SpanLine>());
    assert_eq!(
        mem::size_of::<TableRow>(),
        mem::size_of::<Range<usize>>() + mem::size_of::<usize>()
    );
    assert!(mem::size_of::<NodeKind<'_>>() < mem::size_of::<TableNode>());
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(mem::size_of::<SpanLine>(), 24);
        assert_eq!(mem::size_of::<SpanLines>(), 32);
        assert!(mem::size_of::<NodeKind<'_>>() <= 72);
    }
}

#[test]
fn swar_line_ending_and_split_lines_cover_offsets_and_alignment() {
    assert_eq!(find_line_ending(b""), 0);
    for len in 0..=24 {
        let mut buf = vec![b'a'; len + 8];
        buf[len] = b'\n';
        for align in 0..8 {
            let slice = &buf[align..align + len];
            let expected = slice.iter().position(|&b| b == b'\n' || b == b'\r').unwrap_or(len);
            assert_eq!(find_line_ending(slice), expected);
        }
    }
    for align in 0..8 {
        for off in 0..=16 {
            for &nl in &[b'\n', b'\r'] {
                let mut buf = vec![b'x'; align + off + 1 + 10];
                buf[align + off] = nl;
                if off >= 2 {
                    buf[align] = 0xC2;
                    buf[align + 1] = 0xA0;
                }
                if off >= 3 {
                    buf[align + 2] = 0x00;
                }
                assert_eq!(find_line_ending(&buf[align..]), off);
            }
        }
    }
    for off in 0..=16 {
        let mut s = "a".repeat(off);
        s.push_str("\u{00A0}日🦀\r\nmid\rtail\r\n\n\r");
        let got: Vec<_> = split_lines(&s)
            .map(|l| (l.start, l.content_end, l.end))
            .collect();
        let bytes = s.as_bytes();
        let mut expected = Vec::new();
        let mut pos = 0;
        while pos < bytes.len() {
            let start = pos;
            while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                pos += 1;
            }
            let content_end = pos;
            if pos < bytes.len() {
                pos += if bytes[pos] == b'\r' && bytes.get(pos + 1) == Some(&b'\n') { 2 } else { 1 };
            }
            expected.push((start, content_end, pos));
        }
        assert_eq!(got, expected);
    }
}

#[test]
fn swar_blank_slice_and_unescape_cover_offsets_and_utf8() {
    for len in 0..=32 {
        assert!(is_blank_slice(&vec![b' '; len]));
        assert!(is_blank_slice(&vec![b'\t'; len]));
        let mixed: Vec<u8> = (0..len).map(|i| if i % 3 == 0 { b'\t' } else { b' ' }).collect();
        assert!(is_blank_slice(&mixed));
        for align in 0..len.min(8) {
            assert!(is_blank_slice(&mixed[align..]));
        }
    }
    for len in 1..=24 {
        for pos in 0..len {
            for &bad in &[b'a', 0x00, b'\n', b'\r', 0x0B, 0x0C, 0xC2, 0xA0, 0xFF] {
                let mut buf = vec![b' '; len];
                buf[pos] = bad;
                assert!(!is_blank_slice(&buf));
                if len >= 2 && pos != 0 {
                    buf[0] = b'\t';
                    assert!(!is_blank_slice(&buf));
                }
            }
        }
    }
    for off in 0..=16 {
        let mut clean = "a".repeat(off);
        clean.push_str("\u{00A0}é日🦀\r");
        assert_eq!(find_unescape_trigger(clean.as_bytes()), clean.len());
        assert!(matches!(unescape_and_decode(&clean), Cow::Borrowed(v) if v == clean.as_str()));

        for &trig in &[b'\\', b'&', 0x00] {
            let mut raw = vec![b'a'; off + 10];
            raw[off] = trig;
            assert_eq!(find_unescape_trigger(&raw), off);
        }

        for noop in ["\\a", "\\", "&nope;"] {
            let mut s = "a".repeat(off);
            s.push_str(noop);
            assert!(matches!(unescape_and_decode(&s), Cow::Borrowed(v) if v == s.as_str()));
        }

        let mut encoded = "a".repeat(off);
        encoded.push_str("\\*");
        encoded.push_str(&"b".repeat(off + 9));
        encoded.push_str("&amp;");
        encoded.push_str(&"c".repeat(off));
        encoded.push('\0');
        let mut expected = String::with_capacity(encoded.len());
        expected.push_str(&"a".repeat(off));
        expected.push('*');
        expected.push_str(&"b".repeat(off + 9));
        expected.push('&');
        expected.push_str(&"c".repeat(off));
        expected.push('\u{FFFD}');
        let decoded = unescape_and_decode(&encoded);
        assert!(matches!(decoded, Cow::Owned(_)));
        assert_eq!(decoded.as_ref(), expected.as_str());
    }
}
