//! Edge-case and alignment tests for SWAR HTML/table scanners and the packed `TYPE6_TAGS` pool.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::blocks::table::{
    MAX_TABLE_COLUMNS, TableCellSlice, parse_delimiter_row, split_table_row_into,
};
use crate::event::Alignment;

use super::{
    MAX_TYPE6_LEN, TYPE6_BUCKET_LEN, TYPE6_BUCKET_OFF, TYPE6_POOL, TYPE6_POOL_LEN, TYPE6_TAGS,
    TagScan, contains_type1_close, find_byte, find_bytes, find_quote_close, is_type6_tag,
    matches_end, scan_open_tag_cached,
};

/// FNV-1a 64-bit digest of all 62 `(tag, 0x00)` entries in `TYPE6_TAGS`.
const EXPECTED_TYPE6_FNV1A: u64 = 0x6284_2C3A_1935_03D1;
const FNV_OFFSET_BASIS: u64 = 0xCBF2_9CE4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01B3;

#[test]
fn find_byte_and_find_bytes_alignments_and_edge_cases() {
    assert_eq!(find_byte(b"", b'x'), None);
    assert_eq!(find_bytes(b"", b""), None);
    assert_eq!(find_bytes(b"abc", b""), None);
    assert_eq!(find_bytes(b"", b"a"), None);
    assert_eq!(find_bytes(b"ab", b"abc"), None);
    assert_eq!(find_bytes(b"xx--x", b"-->"), None);
    assert_eq!(find_bytes(b"aaaa", b"aaa"), Some(0));
    assert_eq!(find_bytes(b"baaaa", b"aaa"), Some(1));
    assert_eq!(find_bytes(b"aabaaa", b"aaa"), Some(3));
    assert_eq!(find_bytes(b"--x-->", b"-->"), Some(3));
    assert_eq!(find_bytes(b"]]x]]>", b"]]>"), Some(3));
    assert_eq!(find_bytes(b"---------->", b"-->"), Some(8));
    assert_eq!(find_bytes(&[0x00, 0x80, 0xFF, b'>', 0x7F, 0xFE, 0x01, 0x02], b">"), Some(3));

    for needle in [
        b"x".as_slice(),
        b"?>",
        b"-->",
        b"]]>",
        b"</script>",
    ] {
        let lead = needle[0];
        for offset in 0..32 {
            let mut buf = vec![b'a'; offset + needle.len() + 7];
            if needle.len() > 1 && offset >= 3 {
                buf[offset - 3] = lead;
                buf[offset - 2] = lead;
                buf[offset - 1] = b'z';
            }
            buf[offset..offset + needle.len()].copy_from_slice(needle);
            assert_eq!(find_bytes(&buf, needle), Some(offset));
            assert_eq!(find_bytes(&buf[..offset + needle.len()], needle), Some(offset));
            buf[offset + needle.len() - 1] = b'!';
            assert_eq!(find_bytes(&buf, needle), None);
        }
        assert_eq!(find_bytes(needle, needle), Some(0));
    }

    for offset in 0..32 {
        let mut buf = vec![0x80u8; offset + 9];
        buf[offset] = 0x00;
        assert_eq!(find_byte(&buf, 0x00), Some(offset));
        buf[offset] = 0xFF;
        assert_eq!(find_byte(&buf, 0xFF), Some(offset));
        assert_eq!(find_byte(&buf, 0x00), None);
    }

    assert!(matches_end(2, "<!-- hi -->"));
    assert!(matches_end(3, "ok ?>"));
    assert!(matches_end(4, "<!DOCTYPE html>"));
    assert!(matches_end(5, "data ]]>"));
    assert!(!matches_end(4, "<!DOCTYPE html"));
    assert!(!matches_end(6, "-->"));
}

#[test]
fn type6_packed_pool_invariants_and_lookup() {
    assert_eq!(TYPE6_TAGS.len(), 62);
    assert_eq!(MAX_TYPE6_LEN, 10);
    assert_eq!(TYPE6_POOL_LEN, 294);
    assert_eq!(TYPE6_BUCKET_OFF[0], 0);
    assert_eq!(TYPE6_BUCKET_LEN[0], 0);
    assert_eq!(TYPE6_BUCKET_LEN[9], 0);

    let mut hash = FNV_OFFSET_BASIS;
    let mut mixed = String::with_capacity(MAX_TYPE6_LEN);
    for &tag in TYPE6_TAGS {
        for &b in tag.as_bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        hash = hash.wrapping_mul(FNV_PRIME);

        assert!(is_type6_tag(tag));
        assert!(is_type6_tag(&tag.to_ascii_uppercase()));
        mixed.clear();
        for (idx, b) in tag.bytes().enumerate() {
            let ch = if (idx & 1) == 0 {
                b.to_ascii_uppercase()
            } else {
                b
            };
            mixed.push(ch as char);
        }
        assert!(is_type6_tag(&mixed));
    }
    assert_eq!(hash, EXPECTED_TYPE6_FNV1A);

    let mut cursor = 0usize;
    let mut total = 0usize;
    for tag_len in 1..=MAX_TYPE6_LEN {
        assert_eq!(usize::from(TYPE6_BUCKET_OFF[tag_len]), cursor);
        let count = usize::from(TYPE6_BUCKET_LEN[tag_len]);
        for i in 0..count {
            let entry = &TYPE6_POOL[cursor + i * tag_len..cursor + (i + 1) * tag_len];
            assert!(entry.iter().all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit()));
            if i > 0 {
                let prev = &TYPE6_POOL[cursor + (i - 1) * tag_len..cursor + i * tag_len];
                assert!(prev < entry);
            }
        }
        cursor += count * tag_len;
        total += count;
    }
    assert_eq!(total, TYPE6_TAGS.len());
    assert_eq!(cursor, TYPE6_POOL_LEN);

    for miss in [
        "",
        "a",
        "z",
        "h0",
        "h7",
        "pp",
        "di",
        "pre",
        "span",
        "divx",
        "tables",
        "script",
        "style",
        "textarea",
        "abcdefghi",
        "blockquot",
        "blockquotf",
        "figcaptio",
        "blockquote1",
        "blockquote12",
        "\u{00E9}",
        "p\u{00E9}",
        "d\u{00EF}",
    ] {
        assert!(!is_type6_tag(miss), "unexpected match for {miss}");
    }
}

#[test]
fn contains_type1_close_and_open_tag_quote_scan() {
    for short in [
        b"".as_slice(),
        b"<",
        b"</",
        b"</p",
        b"</pr",
        b"</pre",
        b"x</pre",
        b"abcdef<xxxx",
        b"</stylex>",
        b"</pre >",
    ] {
        assert!(!contains_type1_close(short));
    }
    assert!(contains_type1_close(b"</pre>"));
    assert!(contains_type1_close(b"x</pre>"));
    assert!(contains_type1_close(b"<</PRE>"));
    assert!(contains_type1_close(b"</pre </style>"));

    for tag in [b"</PrE>".as_slice(), b"</StYlE>", b"</sCrIpT>", b"</TeXtArEa>"] {
        for pad in 0..=16 {
            let mut buf = vec![b'a'; pad + tag.len() + 3];
            buf[pad..pad + tag.len()].copy_from_slice(tag);
            assert!(contains_type1_close(&buf));
        }
    }

    for quote in [b'"', b'\''] {
        for q_pos in 0..16 {
            for gt_pos in 0..16 {
                if q_pos == gt_pos {
                    continue;
                }
                let mut buf = [b'a'; 16];
                buf[q_pos] = quote;
                buf[gt_pos] = b'>';
                assert_eq!(find_quote_close(&buf, quote, false), Some((q_pos, gt_pos < q_pos)));
                assert_eq!(find_quote_close(&buf, quote, true), Some((q_pos, true)));
            }
        }
        assert_eq!(find_quote_close(&[b'a'; 13], quote, false), None);
        assert_eq!(find_quote_close(&[b'>'; 13], quote, false), None);
        assert_eq!(find_quote_close(&[b'a', quote, b'>', b'b'], quote, false), Some((1, false)));
        assert_eq!(find_quote_close(&[b'a', b'>', quote, b'b'], quote, false), Some((2, true)));
        let mut tail_gt = [b'a'; 13];
        tail_gt[9] = b'>';
        tail_gt[11] = quote;
        assert_eq!(find_quote_close(&tail_gt, quote, false), Some((11, true)));
        tail_gt[9] = quote;
        tail_gt[11] = b'>';
        assert_eq!(find_quote_close(&tail_gt, quote, false), Some((9, false)));
    }

    assert_eq!(scan_open_tag_cached(b"<a x=\">\">", false, false), TagScan::Matched(9));
    assert_eq!(
        scan_open_tag_cached(b"<a x=\"a>b\" ", false, false),
        TagScan::EofAngle { saw_gt_in_quote: true }
    );
    assert_eq!(
        scan_open_tag_cached(b"<a x=\"ab\" ", false, false),
        TagScan::EofAngle { saw_gt_in_quote: false }
    );
    assert_eq!(
        scan_open_tag_cached(b"<a x=\"a>b\" y=\"cd\" ", false, false),
        TagScan::EofAngle { saw_gt_in_quote: true }
    );
    assert_eq!(
        scan_open_tag_cached(b"<a x='abcdefgh>ij' ", false, false),
        TagScan::EofAngle { saw_gt_in_quote: true }
    );
    assert_eq!(scan_open_tag_cached(b"<a x=\"a>b", false, false), TagScan::EofDoubleQuote);
    assert_eq!(scan_open_tag_cached(b"<a x='a>b", false, false), TagScan::EofSingleQuote);
    assert_eq!(scan_open_tag_cached(b"<a x=\"a\">", false, true), TagScan::NoMatch);
    assert_eq!(scan_open_tag_cached(b"<a x='a'>", true, false), TagScan::NoMatch);
}

#[test]
fn table_delimiter_and_row_split_edge_cases() {
    assert_eq!(parse_delimiter_row(""), None);
    assert_eq!(parse_delimiter_row("   \t "), None);
    assert_eq!(parse_delimiter_row("---"), None);
    assert_eq!(parse_delimiter_row("|"), None);
    assert_eq!(parse_delimiter_row("||"), None);
    assert_eq!(parse_delimiter_row(r"\| --- |"), None);
    assert_eq!(parse_delimiter_row(r"--- \|"), None);
    assert_eq!(parse_delimiter_row(r"| \| |"), None);
    assert_eq!(parse_delimiter_row(r"|\|"), None);
    assert_eq!(parse_delimiter_row(r"--- \| ---"), None);
    assert_eq!(parse_delimiter_row("| --- |"), Some(vec![Alignment::None]));
    assert_eq!(parse_delimiter_row("  | :---: |  "), Some(vec![Alignment::Center]));
    assert_eq!(parse_delimiter_row("|---"), Some(vec![Alignment::None]));
    assert_eq!(parse_delimiter_row("---|"), Some(vec![Alignment::None]));
    assert_eq!(
        parse_delimiter_row("--- | ---"),
        Some(vec![Alignment::None, Alignment::None])
    );
    assert_eq!(
        parse_delimiter_row(" :--- | :---: | ---: "),
        Some(vec![Alignment::Left, Alignment::Center, Alignment::Right])
    );

    let mut exact = String::with_capacity(MAX_TABLE_COLUMNS * 2 + 1);
    exact.push('|');
    for _ in 0..MAX_TABLE_COLUMNS {
        exact.push_str("-|");
    }
    assert_eq!(parse_delimiter_row(&exact), Some(vec![Alignment::None; MAX_TABLE_COLUMNS]));
    exact.push_str("-|");
    assert_eq!(parse_delimiter_row(&exact), None);

    assert_eq!(parse_delimiter_row(&"x".repeat(64)), None);

    let mut cells = Vec::new();
    assert_eq!(split_table_row_into("|", 0, 1, 4, Some(&mut cells)), 1);
    assert_eq!(cells.len(), 1);
    cells.clear();
    assert_eq!(split_table_row_into("||", 0, 2, 4, Some(&mut cells)), 1);
    assert_eq!(cells.len(), 1);

    cells.clear();
    let single_bs = r"| a \| b | c |";
    assert_eq!(split_table_row_into(single_bs, 0, single_bs.len(), 8, Some(&mut cells)), 2);
    assert!(cells[0].has_escaped_pipe);
    assert_eq!(&single_bs[cells[0].start..cells[0].end], r"a \| b");
    assert!(!cells[1].has_escaped_pipe);
    assert_eq!(&single_bs[cells[1].start..cells[1].end], "c");

    cells.clear();
    let double_bs = r"| a \\| b | c |";
    assert_eq!(split_table_row_into(double_bs, 0, double_bs.len(), 8, Some(&mut cells)), 2);
    assert_eq!(
        cells,
        vec![
            TableCellSlice {
                raw_start: 1,
                raw_end: 10,
                start: 2,
                end: 9,
                has_escaped_pipe: true,
            },
            TableCellSlice {
                raw_start: 11,
                raw_end: 14,
                start: 12,
                end: 13,
                has_escaped_pipe: false,
            },
        ]
    );

    cells.clear();
    let trail_esc = r"| a \|  ";
    assert_eq!(split_table_row_into(trail_esc, 0, trail_esc.len(), 4, Some(&mut cells)), 1);
    assert_eq!(cells[0].raw_start..cells[0].raw_end, 1..trail_esc.len());
    assert_eq!(&trail_esc[cells[0].start..cells[0].end], r"a \|");
    assert!(cells[0].has_escaped_pipe);

    for pad in 0..=20 {
        let mut row = String::from("  | ");
        for _ in 0..pad {
            row.push('x');
        }
        row.push_str(r" \| ");
        for _ in 0..pad {
            row.push('y');
        }
        row.push_str(" | tail |  ");
        cells.clear();
        assert_eq!(split_table_row_into(&row, 2, row.len() - 2, 4, Some(&mut cells)), 2);
        assert!(cells[0].has_escaped_pipe);
        assert_eq!(&row[cells[1].start..cells[1].end], "tail");
        assert!(!cells[1].has_escaped_pipe);
    }
    assert_eq!(split_table_row_into(r"| a \| b | c | d |", 0, 18, 2, None), 3);
    assert_eq!(split_table_row_into(r"| a \| b | c |", 0, 14, 2, None), 2);
}
