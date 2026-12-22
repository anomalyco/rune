//! Parity and negative tests for cached alias patching, streaming `CompactDoc` packing,
//! zero-scratch `doc_tokens_in_lines`, and carry-free SWAR UTF-16 / EOL scans.

use std::ops::Range;

use crate::rt::{ALIAS_TABLE_LEN, disable_embedded_aliases_in_table};
use crate::{Lang, Token, Utf16Cursor, find_eol, push_non_eol_runs};

use super::super::edit::PlainDoc;
use super::super::query::decode_line_tokens;
use super::super::{HighlightSession, LineEnding, LineStatus, SessionConfig, StepBudget};
use super::{MAX_PACKED_OFFSET, pack_line_tokens};

const EXPECTED_DISABLED: [(u8, &[u8]); 6] = [
    (9u8, b"adoc"), (9u8, b"asciidoc"), (80u8, b"imba"),
    (105u8, b"marko"), (143u8, b"rst"), (143u8, b"restructuredtext"),
];

fn encode_wide(records: &[(u32, u32)]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(records.len() * 8);
    for &(end, ty) in records {
        bytes.extend_from_slice(&end.to_le_bytes());
        bytes.extend_from_slice(&ty.to_le_bytes());
    }
    bytes
}

fn encode_narrow(records: &[(u32, u8)]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(records.len() * 4);
    for &(end, ty) in records {
        assert!((end as usize) <= MAX_PACKED_OFFSET);
        bytes.extend_from_slice(&((u32::from(ty) << 24) | end).to_le_bytes());
    }
    bytes
}

fn reference_pack(line_text: &str, utf16_len: usize, tok_bytes: &[u8], wide: bool) -> Vec<u32> {
    let mut scratch: Vec<(Range<usize>, Token)> = Vec::new();
    decode_line_tokens(&mut scratch, line_text, utf16_len, tok_bytes, wide);
    let mut out = Vec::new();
    let mut cursor = 0usize;
    for (range, tok) in scratch {
        if range.start > cursor { out.push(range.start as u32); }
        out.push(((tok.index() as u32) << 24) | (range.end as u32));
        cursor = range.end;
    }
    out
}

fn scalar_utf16_byte_at(src: &str, target: usize) -> (usize, usize) {
    let (mut byte, mut unit) = (0usize, 0usize);
    if target == 0 { return (0, 0); }
    for c in src.chars() {
        unit += c.len_utf16();
        byte += c.len_utf8();
        if unit >= target { break; }
    }
    (byte, unit)
}

fn scalar_plain_lines(src: &str) -> Vec<(usize, usize, LineEnding)> {
    let bytes = src.as_bytes();
    let (mut out, mut start, mut i) = (Vec::new(), 0usize, 0usize);
    while i < bytes.len() {
        match bytes[i] {
            b'\n' => { out.push((start, i, LineEnding::Lf)); i += 1; start = i; }
            b'\r' if bytes.get(i + 1).copied() == Some(b'\n') => {
                out.push((start, i, LineEnding::Crlf)); i += 2; start = i;
            }
            b'\r' => { out.push((start, i, LineEnding::Cr)); i += 1; start = i; }
            _ => i += 1,
        }
    }
    out.push((start, bytes.len(), LineEnding::None));
    out
}

fn scalar_non_eol_runs(src: &str, range: Range<usize>, token: Token) -> Vec<(Range<usize>, Token)> {
    let (mut out, mut seg) = (Vec::new(), range.start);
    for (rel, &b) in src.as_bytes()[range.clone()].iter().enumerate() {
        if b == b'\n' || b == b'\r' {
            let pos = range.start + rel;
            if pos > seg { out.push((seg..pos, token)); }
            seg = pos + 1;
        }
    }
    if range.end > seg { out.push((seg..range.end, token)); }
    out
}

fn build_synthetic_alias_table(entries: &[(u8, &[u8])]) -> (Vec<u8>, Vec<(usize, u8)>) {
    let header_len = 40usize;
    let payload: usize = entries.iter().map(|&(_, tag)| tag.len() + 1).sum();
    assert!(header_len + payload <= ALIAS_TABLE_LEN);
    let mut table = vec![0u8; ALIAS_TABLE_LEN];
    let mut placed = Vec::new();
    let mut cur = header_len;
    table[0..2].copy_from_slice(&(cur as u16).to_le_bytes());
    // Pad inside bucket 0 (stride 1, lang_id = 0 PLAIN) so every bucket remains aligned.
    cur += ALIAS_TABLE_LEN - header_len - payload;
    table[2..4].copy_from_slice(&(cur as u16).to_le_bytes());
    for len in 1usize..19usize {
        for &(id, tag) in entries {
            if tag.len() == len {
                placed.push((cur, id));
                table[cur] = id;
                table[cur + 1..cur + 1 + len].copy_from_slice(tag);
                cur += 1 + len;
            }
        }
        let slot = (len + 1) * 2;
        table[slot..slot + 2].copy_from_slice(&(cur as u16).to_le_bytes());
    }
    assert_eq!(cur, ALIAS_TABLE_LEN);
    (table, placed)
}

fn assert_doc_tokens_parity(session: &mut HighlightSession, ranges: &[Range<usize>]) {
    let lc = session.line_count();
    for range in ranges {
        let start = range.start.min(lc);
        let end = range.end.min(lc).max(start);
        let (mut want, mut scratch) = (Vec::new(), Vec::new());
        for line in start..end {
            if session.line_tokens_into(line, &mut scratch) == Some(LineStatus::Ready) {
                let offset = session.line_byte_offset(line).unwrap();
                for (r, tok) in &scratch {
                    want.push((offset + r.start..offset + r.end, *tok));
                }
            }
        }
        assert_eq!(session.doc_tokens_in_lines(range.clone()), want, "range {range:?}");
    }
}

#[test]
fn utf16_cursor_swar_matches_scalar_across_alignments() {
    for prefix in 0usize..=24usize {
        for tail in ["", "z", "é", "中", "😀", "😀é中z", "abcdefgh", "éabcdefgh😀"] {
            let mut src = "a".repeat(prefix);
            src.push_str(tail);
            let total_u16: usize = src.chars().map(char::len_utf16).sum();
            let mut sweep = Utf16Cursor { src: &src, byte: 0, unit: 0 };
            for target in 0usize..=total_u16 + 3 {
                let mut cursor = Utf16Cursor { src: &src, byte: 0, unit: 0 };
                let (want_byte, want_unit) = scalar_utf16_byte_at(&src, target);
                assert_eq!(cursor.byte_at(target), want_byte, "p={prefix} t={tail:?} u={target}");
                assert_eq!((cursor.byte, cursor.unit), (want_byte, want_unit));
                assert_eq!(cursor.byte_at(target.saturating_sub(1)), want_byte);
                assert_eq!(sweep.byte_at(target), want_byte);
            }
        }
    }
}

#[test]
fn swar_eol_and_plain_line_splitting_match_scalar() {
    let tok = Token(17);
    let suffixes = ["", "\n", "\r", "\r\n", "\r\n\r\n", "\n\r\n\r", "\nx\r\ny\rz", "\r\né😀\n"];
    for prefix in 0usize..=24usize {
        for suffix in suffixes {
            let mut src = "x".repeat(prefix);
            src.push_str(suffix);
            let bytes = src.as_bytes();
            let want_first = bytes.iter().position(|&b| b == b'\n' || b == b'\r').unwrap_or(bytes.len());
            assert_eq!(find_eol(bytes), want_first, "p={prefix} s={suffix:?}");

            let mut got_runs = Vec::new();
            push_non_eol_runs(&mut got_runs, &src, 0..src.len(), tok);
            assert_eq!(got_runs, scalar_non_eol_runs(&src, 0..src.len(), tok));
            if prefix >= 3 {
                got_runs.clear();
                let sub = 3..src.len().saturating_sub(1).max(3);
                push_non_eol_runs(&mut got_runs, &src, sub.clone(), tok);
                assert_eq!(got_runs, scalar_non_eol_runs(&src, sub, tok));
            }
            let doc = PlainDoc::new(&src);
            let got_lines: Vec<_> = doc.lines.iter().map(|l| (l.start, l.end, l.ending)).collect();
            assert_eq!(got_lines, scalar_plain_lines(&src), "plain p={prefix} s={suffix:?}");
        }
    }
}

#[test]
fn pack_line_tokens_matches_reference_for_narrow_wide_and_gaps() {
    let bad_u8 = Token::COUNT as u8;
    let cases: &[(&str, &[(u32, u8)])] = &[
        ("", &[]),
        ("let x = 1;", &[(3, 17), (10, 0)]),
        ("   let   foo   ", &[(1, 0), (3, bad_u8), (6, 17), (7, 0), (8, 255), (9, 0), (12, 4), (15, 0)]),
        ("abcdef", &[(2, 17), (1, 4), (4, 0), (2, 17), (5, bad_u8), (99, 4), (0, 17)]),
        ("  é😀中  z  ", &[(2, 0), (3, 17), (4, 4), (6, 0), (7, bad_u8), (8, 24), (20, 0)]),
        ("const greeting = \"hello world 😀\";", &[(5, 17), (17, 0), (33, 4), (34, 0), (40, 255)]),
    ];
    for &(line, recs) in cases {
        let utf16_len: usize = line.chars().map(char::len_utf16).sum();
        let narrow = encode_narrow(recs);
        let wide = encode_wide(&recs.iter().map(|&(e, t)| (e, u32::from(t))).collect::<Vec<_>>());
        for (tok_bytes, is_wide) in [(narrow.as_slice(), false), (wide.as_slice(), true)] {
            let mut got = Vec::new();
            assert!(pack_line_tokens(&mut got, line, utf16_len, tok_bytes, is_wide));
            assert_eq!(got, reference_pack(line, utf16_len, tok_bytes, is_wide), "line={line:?} wide={is_wide}");
        }
    }
    let long = "a".repeat(70_000);
    let mut wide_long = encode_wide(&[(100, 0), (70_000, 4), (70_000, 999)]);
    wide_long.extend_from_slice(&[1u8, 2u8, 3u8]);
    let mut got_long = Vec::new();
    assert!(pack_line_tokens(&mut got_long, &long, long.len(), &wide_long, true));
    assert_eq!(got_long, vec![100u32, (4u32 << 24) | 70_000u32]);

    let over = "a".repeat(MAX_PACKED_OFFSET + 1);
    let mut got_over = Vec::new();
    assert!(!pack_line_tokens(&mut got_over, &over, over.len(), &[], false));
    assert!(got_over.is_empty());
}

#[test]
fn alias_table_validator_rejects_corrupted_without_mutation() {
    let mut entries = vec![(1u8, b"rs".as_slice())];
    entries.extend_from_slice(&EXPECTED_DISABLED);
    let (valid, placed) = build_synthetic_alias_table(&entries);
    let mut ok = valid.clone();
    assert!(disable_embedded_aliases_in_table(&mut ok));
    for (off, id) in placed.iter().copied() {
        assert_eq!(ok[off], if id == 1u8 { 1u8 } else { 0u8 });
    }
    let patched_snapshot = ok.clone();
    assert!(!disable_embedded_aliases_in_table(&mut ok));
    assert_eq!(ok, patched_snapshot);

    let rst_off = placed[1].0;
    let mut dup_entries = EXPECTED_DISABLED.to_vec();
    dup_entries.push((143u8, b"rst"));
    let mutations: [(&str, Vec<u8>); 9] = [
        ("truncated", valid[..ALIAS_TABLE_LEN - 1].to_vec()),
        ("bad first header", { let mut t = valid.clone(); t[0] = 0; t }),
        ("bad last header", { let mut t = valid.clone(); t[38] ^= 0xff; t }),
        ("decreasing bucket", { let mut t = valid.clone(); t[2] = 0; t[3] = 0; t }),
        ("unaligned bucket", {
            let mut t = valid.clone();
            let b1 = u16::from_le_bytes([t[4], t[5]]) + 1;
            t[4..6].copy_from_slice(&b1.to_le_bytes());
            t
        }),
        ("tampered tag", { let mut t = valid.clone(); t[rst_off + 3] = b'x'; t }),
        ("extra disabled id", { let mut t = valid.clone(); t[40] = 9; t }),
        ("missing entry", build_synthetic_alias_table(&EXPECTED_DISABLED[..5]).0),
        ("duplicate entry", build_synthetic_alias_table(&dup_entries).0),
    ];
    for (label, mut bad) in mutations {
        let before = bad.clone();
        assert!(!disable_embedded_aliases_in_table(&mut bad), "{label}");
        assert_eq!(bad, before, "{label}: must not mutate");
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn disable_embedded_aliases_wrapper_rejects_short_and_tampered() {
    use crate::rt::{ALIAS_TABLE_OFFSET, disable_embedded_aliases};

    assert!(!disable_embedded_aliases(&mut [0u8; 16]));
    let (table, _) = build_synthetic_alias_table(&EXPECTED_DISABLED);
    let mut mem = vec![0u8; ALIAS_TABLE_OFFSET + ALIAS_TABLE_LEN];
    mem[ALIAS_TABLE_OFFSET..].copy_from_slice(&table);
    assert!(disable_embedded_aliases(&mut mem));
    assert!(!disable_embedded_aliases(&mut mem));
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "generated"))]
#[test]
fn new_patched_cached_matches_full_scan_and_preserves_tamper_rejection() {
    use crate::Wasm;
    use crate::rt::disable_embedded_aliases;

    let patched_a = Wasm::new_patched();
    let patched_b = Wasm::new_patched();
    assert_eq!(patched_a.mem, patched_b.mem);
    let mut manual = Wasm::new();
    let mut tampered = manual.mem.clone();
    tampered[7016] = 9;
    let before = tampered.clone();
    assert!(!disable_embedded_aliases(&mut tampered));
    assert_eq!(tampered, before);
    assert!(disable_embedded_aliases(&mut manual.mem));
    assert_eq!(patched_a.mem, manual.mem);
}

#[test]
fn auto_doc_tokens_in_lines_matches_line_tokens_pending_and_ready() {
    let src = "fn alpha() { /* é😀 */ let x = 1; }\r\n\n// trailing\rlet very_long_line = \"0123456789abcdef\";\n";
    let cfg = SessionConfig::new().with_max_line_bytes(Some(36));
    let mut session = HighlightSession::with_config(Lang::AUTO, src, cfg);
    let lc = session.line_count();
    #[allow(clippy::reversed_empty_ranges)] // intentional inverted range
    let ranges = [0..0, 0..1, 1..3, 2..lc, 4..2, lc..lc + 2, 0..lc];
    assert_doc_tokens_parity(&mut session, &ranges);
    session.step(0..2, StepBudget::lines(2));
    assert_doc_tokens_parity(&mut session, &ranges);
    session.flush();
    assert_doc_tokens_parity(&mut session, &ranges);
    session.evict();
    assert!(session.doc_tokens_in_lines(0..lc).is_empty());
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn live_and_compact_doc_tokens_and_line_tokens_match_exactly() {
    let src = "   fn main() {\r\n    let msg = \"héllo 😀\"; // ok   \n\rlet skip_me = \"0123456789abcdefghijklmnopqrstuvwxyz\";\n    return;\n}\n";
    let cfg = SessionConfig::new().with_max_line_bytes(Some(48));
    let mut live = HighlightSession::with_config(Lang::from_name("rust").unwrap(), src, cfg);
    let lc = live.line_count();
    #[allow(clippy::reversed_empty_ranges)] // intentional inverted range
    let ranges = [0..0, 0..1, 0..2, 1..4, 2..lc, 5..2, lc..lc + 4, 0..lc];
    live.step(0..2, StepBudget::lines(2));
    assert_doc_tokens_parity(&mut live, &ranges);
    live.flush();
    assert_doc_tokens_parity(&mut live, &ranges);
    let live_doc_all: Vec<_> = ranges.iter().cloned().map(|r| live.doc_tokens_in_lines(r)).collect();
    let live_lines: Vec<_> = (0..lc).map(|i| live.line_tokens(i)).collect();
    let live_mem = live.memory_bytes();

    assert!(live.freeze_if_ready() && live.is_compact());
    assert!(live.memory_bytes() > src.len() && live.memory_bytes() < live_mem);
    for (r, want) in ranges.iter().zip(live_doc_all.iter()) {
        assert_eq!(live.doc_tokens_in_lines(r.clone()), *want, "compact range {r:?}");
    }
    for (i, want) in live_lines.iter().enumerate() {
        assert_eq!(live.line_tokens(i), *want, "compact line {i}");
    }
    // All-filtered ranges must stay empty with zero allocation (`reserve(0)` never allocates).
    let skipped = live.doc_tokens_in_lines(3..4);
    assert!(skipped.is_empty() && skipped.capacity() == 0);
    live.set_config(SessionConfig::new().with_max_line_bytes(Some(0)));
    let all_filtered = live.doc_tokens_in_lines(0..lc);
    assert!(all_filtered.is_empty() && all_filtered.capacity() == 0);
    live.set_config(SessionConfig::new().with_max_line_bytes(None));
    let unfiltered = live.doc_tokens_in_lines(0..lc);
    assert!(!unfiltered.is_empty() && !live.doc_tokens_in_lines(3..4).is_empty());
    live.set_config(SessionConfig::new().with_max_line_bytes(Some(MAX_PACKED_OFFSET)));
    assert_eq!(live.doc_tokens_in_lines(0..lc), unfiltered);
    live.set_config(SessionConfig::new().with_max_line_bytes(Some(usize::MAX)));
    assert_eq!(live.doc_tokens_in_lines(0..lc), unfiltered);
    let mut plain = HighlightSession::new(Lang::PLAIN, src);
    assert!(plain.doc_tokens_in_lines(0..plain.line_count()).is_empty());
}
