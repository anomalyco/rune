//! Exhaustive equivalence and large-selection regression tests for linear-time `TextEdit::has_mark`
//! and `range_has_mark` across heading-containing documents (#9650).

use super::*;

fn reference_range_has_bold(edit: &TextEdit, start: usize, end: usize) -> bool {
    if start >= end {
        return false;
    }
    let blocks = edit.blocks();
    let marks = edit.marks();
    let first = edit.line_of_byte(start);
    let last = edit.line_of_byte(end.saturating_sub(1));
    for idx in first..=last {
        if blocks
            .get(idx)
            .copied()
            .unwrap_or(Block::Paragraph)
            .is_heading()
        {
            continue;
        }
        let lr = edit.line_range(idx);
        let (sub_s, sub_e) = (lr.start.max(start), lr.end.min(end));
        if sub_s < sub_e
            && !marks
                .iter()
                .any(|m| m.mark == Mark::Bold && m.start <= sub_s && sub_e <= m.end)
        {
            return false;
        }
    }
    edit.allows_mark(&Mark::Bold)
}

fn assert_matches_reference_all_pairs(mut edit: TextEdit, label: &str) {
    let queries = [
        Mark::Bold,
        Mark::Italic,
        Mark::Underline,
        Mark::Strike,
        Mark::Code,
        Mark::Link(String::new()),
        Mark::Link("https://a.test".to_owned()),
        Mark::Color(String::new()),
        Mark::Color("#FF0000".to_owned()),
    ];
    let len = edit.text.len();
    for anchor in 0..=len {
        for focus in 0..=len {
            edit.set_selection(anchor, focus);
            let (a, b) = edit.range();
            let active = edit.active_marks();
            if a < b {
                assert_eq!(
                    edit.has_mark(&Mark::Bold),
                    reference_range_has_bold(&edit, a, b),
                    "{label}: bold mismatch at ({anchor}, {focus}) clamped ({a}, {b})"
                );
            }
            for q in &queries {
                let want = active.iter().any(|m| TextEdit::mark_matches(m, q));
                assert_eq!(
                    edit.has_mark(q),
                    want,
                    "{label}: has_mark({q:?}) mismatch at ({anchor}, {focus}) clamped ({a}, {b})"
                );
            }
        }
    }
}

#[test]
fn has_mark_matches_reference_across_boundaries_crlf_utf8_blocks_and_directions() {
    // 1. Heading + single bold body + trailing LF.
    let mut e1 = TextEdit::new("Title\nbold1\nbold2\n").rich();
    e1.set_blocks(vec![Block::Heading(1)]);
    e1.set_marks(vec![MarkRange::new(6..18, Mark::Bold)]);
    assert_matches_reference_all_pairs(e1, "single-bold-trailing-lf");

    // 2. Heading + per-line bold excluding LF + blank LF lines + overlapping marks.
    let mut e2 = TextEdit::new("H1\naa\n\nbb\n").rich().allow_color(true);
    e2.set_blocks(vec![Block::Heading(1)]);
    e2.set_marks(vec![
        MarkRange::new(3..5, Mark::Bold),
        MarkRange::new(7..9, Mark::Bold),
        MarkRange::new(0..9, Mark::Italic),
        MarkRange::new(3..7, Mark::Color("#ff0000".to_owned())),
        MarkRange::new(0..5, Mark::Link("https://a.test".to_owned())),
    ]);
    assert_matches_reference_all_pairs(e2, "per-line-blank-lf-overlapping");

    // 3. CRLF: CR is treated as text before LF (matches `line_range`).
    let crlf_text = "T\r\n\r\nb\r\n";
    for (tag, marks) in [
        ("crlf-no-cr-bold", vec![MarkRange::new(5..6, Mark::Bold)]),
        (
            "crlf-cr-bold",
            vec![
                MarkRange::new(3..4, Mark::Bold),
                MarkRange::new(5..7, Mark::Bold),
            ],
        ),
        ("crlf-span-all", vec![MarkRange::new(3..8, Mark::Bold)]),
    ] {
        let mut e = TextEdit::new(crlf_text).rich();
        e.set_blocks(vec![Block::Heading(1)]);
        e.set_marks(marks);
        assert_matches_reference_all_pairs(e, tag);
    }

    // 4. Multi-byte UTF-8 including mid-codepoint selection clamping in both directions.
    let mut e4 = TextEdit::new("標\n日語\n普通\n😀").rich();
    let s1 = "標\n".len();
    let s2 = "標\n日語\n".len();
    let s3 = "標\n日語\n普通\n".len();
    let end4 = e4.text.len();
    e4.set_blocks(vec![
        Block::Heading(2),
        Block::Paragraph,
        Block::Quote,
        Block::Heading(1),
    ]);
    e4.set_marks(vec![
        MarkRange::new(s1..s2 - 1, Mark::Bold),
        MarkRange::new(s2..s3 - 1, Mark::Bold),
        MarkRange::new(0..end4, Mark::Strike),
    ]);
    assert_matches_reference_all_pairs(e4, "multibyte-utf8");

    // 5. Multiple headings, code block (non-empty and empty), rule, and trailing heading.
    let mut e5 = TextEdit::new("H\ncd\n\n\nB\nH2").rich();
    e5.set_blocks(vec![
        Block::Heading(1),
        Block::Code,
        Block::Code,
        Block::Rule,
        Block::Paragraph,
        Block::Heading(3),
    ]);
    e5.set_marks(vec![
        MarkRange::new(7..8, Mark::Bold),
        MarkRange::new(0..11, Mark::Underline),
    ]);
    assert_matches_reference_all_pairs(e5, "headings-code-rule");

    // 6. Heading-only doc and bold disallowed via allow_marks.
    let mut e6 = TextEdit::new("H1\nH2").rich();
    e6.set_blocks(vec![Block::Heading(1), Block::Heading(2)]);
    assert_matches_reference_all_pairs(e6.clone(), "headings-only");

    let e7 = e6.allow_marks([Mark::Italic]);
    assert_matches_reference_all_pairs(e7, "bold-disallowed");

    // 7. Heading at end with no bold marks (LF-only selection still matches reference).
    let mut e8 = TextEdit::new("a\n\nb\nH").rich();
    e8.set_blocks(vec![
        Block::Paragraph,
        Block::Paragraph,
        Block::Paragraph,
        Block::Heading(1),
    ]);
    assert_matches_reference_all_pairs(e8, "heading-at-end-no-bold");
}

#[test]
fn has_mark_bold_heading_plus_4096_lines_single_and_per_line_marks() {
    let n = 4_096usize;
    let row = "abcdefg abcdefg abcdefg abcdefg\n";
    let text = format!("Title\n{}", row.repeat(n));
    let len = text.len();
    assert!(len > 128 * 1024);

    // 1. Single bold mark covering the entire body (`6..len`).
    let mut edit = TextEdit::new(text.clone()).rich();
    edit.set_blocks(vec![Block::Heading(1)]);
    edit.set_marks(vec![MarkRange::new(6..len, Mark::Bold)]);
    edit.set_selection(0, len);
    assert!(edit.has_mark(&Mark::Bold));
    assert!(!edit.has_mark(&Mark::Italic));
    assert!(!edit.has_mark(&Mark::Underline));
    assert!(!edit.has_mark(&Mark::Strike));
    assert!(!edit.has_mark(&Mark::Code));
    assert_eq!(edit.active_marks(), vec![Mark::Bold]);

    // Reverse selection and partial last-line gap.
    edit.set_selection(len, 0);
    assert!(edit.has_mark(&Mark::Bold));
    edit.set_marks(vec![MarkRange::new(6..len - 2, Mark::Bold)]);
    edit.set_selection(0, len);
    assert!(!edit.has_mark(&Mark::Bold));
    edit.set_selection(0, len - 2);
    assert!(edit.has_mark(&Mark::Bold));

    // 2. One separate bold mark per line excluding LF, interleaved with italic and a mid heading.
    let mut blocks = vec![Block::Paragraph; n + 1];
    blocks[0] = Block::Heading(1);
    blocks[2_048] = Block::Heading(2);
    let mut marks = Vec::with_capacity(n * 2);
    let mut offset = 6usize;
    for i in 1..=n {
        let line_end = offset + row.len() - 1;
        marks.push(MarkRange::new(offset..line_end, Mark::Italic));
        if i != 2_048 {
            marks.push(MarkRange::new(offset..line_end, Mark::Bold));
        }
        offset += row.len();
    }
    let mut per_line = TextEdit::new(text).rich();
    per_line.set_blocks(blocks);
    per_line.set_marks(marks.clone());
    per_line.set_selection(0, len);
    assert!(per_line.has_mark(&Mark::Bold));
    assert!(!per_line.has_mark(&Mark::Italic));

    // Drop bold on the final line only -> returns false.
    let last_bold = marks
        .iter()
        .rposition(|m| m.mark == Mark::Bold)
        .expect("last bold");
    marks.remove(last_bold);
    per_line.set_marks(marks);
    assert!(!per_line.has_mark(&Mark::Bold));
    per_line.set_selection(0, len - row.len());
    assert!(per_line.has_mark(&Mark::Bold));
}

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn reference_normalize_marks(
    text: &str,
    blocks: &[Block],
    marks: &[MarkRange],
    allowed: u16,
) -> Vec<MarkRange> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut strip_all = vec![false; len];
    let mut strip_bold = vec![false; len];
    let mut line_start = 0;
    let mut line_idx = 0;
    while line_start < len {
        let blk = blocks.get(line_idx).copied().unwrap_or(Block::Paragraph);
        let nl = text[line_start..].find('\n');
        let line_end = nl.map_or(len, |rel| line_start + rel + 1);
        if matches!(blk, Block::Code | Block::Rule) {
            strip_all[line_start..line_end].fill(true);
            strip_bold[line_start..line_end].fill(true);
        } else if blk.is_heading() {
            strip_bold[line_start..line_end].fill(true);
        }
        let Some(rel) = nl else { break };
        line_start += rel + 1;
        line_idx += 1;
    }

    let mut canvas: [Vec<Option<Mark>>; 8] = std::array::from_fn(|_| vec![None; len]);
    let mut pills: Vec<MarkRange> = Vec::new();
    for m in marks {
        let k = m.mark.kind_order();
        if allowed & (1 << k) == 0 {
            continue;
        }
        let start = text.floor_char_boundary(m.start);
        let end = text.floor_char_boundary(m.end);
        if start >= end || end > len {
            continue;
        }
        let mark = match &m.mark {
            Mark::Link(url) if !html::is_safe_href(url) => continue,
            Mark::Color(raw) => {
                let Some(norm) = html::normalize_hex(raw) else { continue };
                Mark::Color(norm)
            }
            other => other.clone(),
        };
        if k == 6 {
            let mut i = start;
            while i < end {
                while i < end && strip_all[i] {
                    i += 1;
                }
                let seg_start = i;
                while i < end && !strip_all[i] {
                    i += 1;
                }
                if seg_start < i {
                    pills.push(MarkRange { start: seg_start, end: i, mark: mark.clone() });
                }
            }
            continue;
        }
        let excluded = if mark == Mark::Bold { &strip_bold } else { &strip_all };
        for i in start..end {
            if !excluded[i] {
                canvas[k as usize][i] = Some(mark.clone());
            }
        }
    }

    let mut out = Vec::new();
    for (k, lane) in canvas.into_iter().enumerate() {
        if k == 6 {
            continue;
        }
        let mut i = 0;
        while i < len {
            let Some(ref mark) = lane[i] else {
                i += 1;
                continue;
            };
            let seg_start = i;
            i += 1;
            while i < len && lane[i].as_ref() == Some(mark) {
                i += 1;
            }
            out.push(MarkRange { start: seg_start, end: i, mark: mark.clone() });
        }
    }

    pills.sort_by_key(|m| (m.start, m.end));
    let mut pill_end = 0;
    for p in pills {
        if p.start >= pill_end && !bytes[p.start..p.end].contains(&b'\n') {
            pill_end = p.end;
            out.push(p);
        }
    }
    out.sort_by_key(|m| (m.start, m.end, m.mark.kind_order()));
    out
}

fn assert_scratch_clean_and_capped(stats: &normalize::MarkNormScratchStats, max_cap: usize) {
    assert_eq!(stats.work_len, 0);
    assert_eq!(stats.aux_len, 0);
    assert_eq!(stats.strip_all_len, 0);
    assert_eq!(stats.strip_bold_len, 0);
    assert_eq!(stats.events_len, 0);
    assert_eq!(stats.active_len, 0);
    assert_eq!(stats.heap_len, 0);
    assert!(stats.work_cap <= max_cap);
    assert!(stats.aux_cap <= max_cap);
    assert!(stats.strip_all_cap <= max_cap);
    assert!(stats.strip_bold_cap <= max_cap);
    assert!(stats.events_cap <= max_cap * 2);
    assert!(stats.active_cap <= max_cap);
    assert!(stats.heap_cap <= max_cap);
}

#[test]
fn normalize_marks_fuzz_matches_byte_oracle() {
    let chunks = ["a", "bc", "é", "標", "😀", "\n", "\r\n", " "];
    let block_kinds = [
        Block::Paragraph,
        Block::Paragraph,
        Block::Code,
        Block::Rule,
        Block::Heading(1),
        Block::Heading(2),
        Block::Quote,
        Block::Bullet(0),
    ];
    let urls = ["https://a.test", "https://b.test", "https://c.test", "", "javascript:void(0)"];
    let colors = ["#ff0000", "#F00", " #0aB ", "#00aa11", "#12345", "red", ""];
    let pills = ["p1", "p2", "p3"];
    let mut seed = 0x51a7_9c03_d4e2_7711u64;

    rune_core::rest_hooks::run_thread_rest_hooks();
    for case in 0..400usize {
        let piece_count = (xorshift64(&mut seed) as usize) % 18;
        let mut text = String::new();
        for _ in 0..piece_count {
            text.push_str(chunks[(xorshift64(&mut seed) as usize) % chunks.len()]);
        }
        let line_count = 1 + text.bytes().filter(|&b| b == b'\n').count();
        let blocks: Vec<Block> = (0..line_count)
            .map(|_| block_kinds[(xorshift64(&mut seed) as usize) % block_kinds.len()])
            .collect();
        let allowed = match case % 4 {
            0 => 0xffu16,
            1 => TextEdit::DEFAULT_ALLOWED_MARKS,
            2 => 0x00u16,
            _ => (xorshift64(&mut seed) as u16) & 0xff,
        };
        let mark_count = (xorshift64(&mut seed) as usize) % 36;
        let span = text.len() + 4;
        let mut marks = Vec::with_capacity(mark_count);
        for _ in 0..mark_count {
            let start = (xorshift64(&mut seed) as usize) % span;
            let end = (xorshift64(&mut seed) as usize) % span;
            let mark = match (xorshift64(&mut seed) as usize) % 8 {
                0 => Mark::Bold,
                1 => Mark::Italic,
                2 => Mark::Underline,
                3 => Mark::Strike,
                4 => Mark::Code,
                5 => Mark::Link(urls[(xorshift64(&mut seed) as usize) % urls.len()].to_owned()),
                6 => Mark::Pill(pills[(xorshift64(&mut seed) as usize) % pills.len()].to_owned()),
                _ => {
                    Mark::Color(colors[(xorshift64(&mut seed) as usize) % colors.len()].to_owned())
                }
            };
            marks.push(MarkRange { start, end, mark });
        }

        let want = reference_normalize_marks(&text, &blocks, &marks, allowed);
        let mut edit = TextEdit::new(text.clone()).rich();
        edit.allowed_marks = Some(allowed);
        edit.blocks.set_dense(&blocks);
        edit.marks = SharedSlice::from_vec(marks);
        edit.normalize_marks();
        assert_eq!(edit.marks(), want.as_slice(), "case {case} text={text:?}");

        let canon = edit.marks.clone();
        edit.normalize_marks();
        assert!(edit.marks.ptr_eq(&canon), "case {case}: not idempotent");
        if let Some(stats) = normalize::mark_norm_scratch_stats() {
            assert_scratch_clean_and_capped(&stats, normalize::MAX_RETAINED_CAP);
        }
    }
    rune_core::rest_hooks::run_thread_rest_hooks();
}

#[test]
fn normalize_marks_edge_cases_later_wins_pill_ties_and_hex_color() {
    // Later Link/Color starting earlier than an earlier mark must overwrite the overlap.
    let mut edit = TextEdit::new("0123456789").rich().allow_color(true);
    edit.set_marks(vec![
        MarkRange::new(2..8, Mark::Link("https://old.test".to_owned())),
        MarkRange::new(0..5, Mark::Link("https://new.test".to_owned())),
        MarkRange::new(3..7, Mark::Color("#00ff00".to_owned())),
        MarkRange::new(1..6, Mark::Color(" #F0A ".to_owned())),
        MarkRange::new(0..10, Mark::Color("not-hex".to_owned())),
    ]);
    assert_eq!(
        edit.marks(),
        &[
            MarkRange::new(0..5, Mark::Link("https://new.test".to_owned())),
            MarkRange::new(1..6, Mark::Color("#ff00aa".to_owned())),
            MarkRange::new(5..8, Mark::Link("https://old.test".to_owned())),
            MarkRange::new(6..7, Mark::Color("#00ff00".to_owned())),
        ]
    );

    // Same-span Pill ties keep the first original entry even when input is unsorted; multiline
    // pills are dropped without blocking an overlapping single-line pill at the same offset.
    let mut pills = TextEdit::new("ab\ncd ef").rich();
    pills.set_marks(vec![
        MarkRange::new(6..8, Mark::Pill("tail".to_owned())),
        MarkRange::new(0..5, Mark::Pill("multiline".to_owned())),
        MarkRange::new(0..2, Mark::Pill("first".to_owned())),
        MarkRange::new(0..2, Mark::Pill("second".to_owned())),
        MarkRange::new(1..2, Mark::Pill("inner".to_owned())),
    ]);
    assert_eq!(
        pills.marks(),
        &[
            MarkRange::new(0..2, Mark::Pill("first".to_owned())),
            MarkRange::new(6..8, Mark::Pill("tail".to_owned())),
        ]
    );

    // Earlier Link split by a Code line is still overwritten by a later Link on both fragments.
    let mut split = TextEdit::new("aa\ncc\nbb").rich();
    split.blocks.set_dense(&[Block::Paragraph, Block::Code, Block::Paragraph]);
    split.marks = SharedSlice::from_vec(vec![
        MarkRange::new(0..8, Mark::Link("https://old.test".to_owned())),
        MarkRange::new(0..1, Mark::Link("https://new.test".to_owned())),
        MarkRange::new(6..7, Mark::Link("https://new.test".to_owned())),
    ]);
    split.normalize_marks();
    assert_eq!(
        split.marks(),
        &[
            MarkRange::new(0..1, Mark::Link("https://new.test".to_owned())),
            MarkRange::new(1..3, Mark::Link("https://old.test".to_owned())),
            MarkRange::new(6..7, Mark::Link("https://new.test".to_owned())),
            MarkRange::new(7..8, Mark::Link("https://old.test".to_owned())),
        ]
    );

    // Mid-codepoint offsets clamp downward via floor_char_boundary; Heading strips only Bold.
    let mut utf8 = TextEdit::new("H標\n😀x").rich();
    utf8.blocks.set_dense(&[Block::Heading(1), Block::Paragraph]);
    utf8.marks = SharedSlice::from_vec(vec![
        MarkRange::new(1..3, Mark::Italic), // both clamp into "標" (1..4) -> empty
        MarkRange::new(0..5, Mark::Bold),   // stripped on line 0 (0..5)
        MarkRange::new(0..5, Mark::Italic),
        MarkRange::new(6..10, Mark::Underline), // 6 clamps to 5 ("😀")
    ]);
    utf8.normalize_marks();
    assert_eq!(
        utf8.marks(),
        &[
            MarkRange::new(0..5, Mark::Italic),
            MarkRange::new(5..10, Mark::Underline),
        ]
    );
    rune_core::rest_hooks::run_thread_rest_hooks();
}

#[test]
fn normalize_marks_tls_pool_bypass_reentrancy_unwind_and_hooks() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

    // Fresh thread proves empty and canonical paths never touch TLS or register hooks.
    std::thread::spawn(|| {
        let mut empty = TextEdit::new("hello").rich();
        empty.normalize_marks();
        assert!(!normalize::mark_norm_hooks_registered());
        assert!(normalize::mark_norm_scratch_stats().is_none());

        let mut canon = TextEdit::new("Title\nhello @u link").rich().allow_color(true);
        canon.blocks.set_dense(&[Block::Heading(1), Block::Paragraph]);
        canon.marks = SharedSlice::from_vec(vec![
            MarkRange::new(0..5, Mark::Italic),
            MarkRange::new(6..11, Mark::Bold),
            MarkRange::new(6..11, Mark::Color("#0a1b2c".to_owned())),
            MarkRange::new(12..14, Mark::Pill("u1".to_owned())),
            MarkRange::new(15..19, Mark::Link("https://a.test".to_owned())),
        ]);
        canon.normalize_marks();
        assert!(!normalize::mark_norm_hooks_registered());
        assert!(normalize::mark_norm_scratch_stats().is_none());
    })
    .join()
    .expect("canonical bypass thread");

    run_thread_rest_hooks();
    assert!(normalize::mark_norm_scratch_stats().is_none());

    // Oversized run grows all 7 scratch buffers past MAX_RETAINED_CAP, then trims and releases.
    let n = normalize::MAX_RETAINED_CAP + 40;
    let mut text = format!("{}\n", "x".repeat(n + 2));
    let mut blocks = vec![Block::Paragraph];
    for _ in 0..n {
        text.push_str("c\nh\n");
        blocks.push(Block::Code);
        blocks.push(Block::Heading(1));
    }
    let marks: Vec<MarkRange> = (0..n)
        .map(|i| {
            let url = if i % 2 == 0 { "https://a.test" } else { "https://b.test" };
            MarkRange::new(0..(i + 2), Mark::Link(url.to_owned()))
        })
        .collect();
    let mut big = TextEdit::new(text).rich();
    big.blocks.set_dense(&blocks);
    big.marks = SharedSlice::from_vec(marks);
    big.normalize_marks();
    assert!(normalize::mark_norm_hooks_registered());
    let stats = normalize::mark_norm_scratch_stats().expect("scratch parked");
    assert_scratch_clean_and_capped(&stats, normalize::MAX_RETAINED_CAP);
    assert!(stats.work_cap > normalize::ACTIVE_TRIM_CAP);
    assert!(stats.events_cap > normalize::ACTIVE_TRIM_CAP * 2);

    let epoch_before = normalize::mark_norm_rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(normalize::mark_norm_rest_epoch(), epoch_before.wrapping_add(1));
    let trimmed = normalize::mark_norm_scratch_stats().expect("trimmed scratch kept");
    assert_scratch_clean_and_capped(&trimmed, normalize::ACTIVE_TRIM_CAP);
    assert!(trimmed.work_cap > 0);

    run_thread_rest_hooks();
    assert_eq!(normalize::mark_norm_rest_epoch(), epoch_before.wrapping_add(2));
    assert!(normalize::mark_norm_scratch_stats().is_none());

    // All-filtered non-canonical input leaves no zero-capacity scratch parked in TLS.
    let mut filtered = TextEdit::new("abc").rich();
    filtered.marks = SharedSlice::from_vec(vec![
        MarkRange::new(0..2, Mark::Color("#ff0000".to_owned())),
        MarkRange::new(2..2, Mark::Bold),
    ]);
    filtered.normalize_marks();
    assert!(filtered.marks().is_empty());
    assert!(normalize::mark_norm_scratch_stats().is_none());

    // Re-entrant entry uses a fresh fallback; outer drop clears and releases outside TLS borrow.
    normalize::with_mark_norm_scratch(|outer| {
        assert!(normalize::mark_norm_scratch_stats().is_none());
        outer.work.push((0, MarkRange::new(0..1, Mark::Link("https://outer.test".to_owned()))));
        outer.aux.push((1, MarkRange::new(0..1, Mark::Pill("outer".to_owned()))));
        normalize::with_mark_norm_scratch(|inner| {
            assert!(inner.work.is_empty());
            assert!(inner.aux.is_empty());
            inner.work.push((0, MarkRange::new(0..1, Mark::Bold)));
        });
        let parked_inner = normalize::mark_norm_scratch_stats().expect("inner parked");
        assert_scratch_clean_and_capped(&parked_inner, normalize::MAX_RETAINED_CAP);
    });
    let after_reentry = normalize::mark_norm_scratch_stats().expect("slot still parked");
    assert_scratch_clean_and_capped(&after_reentry, normalize::MAX_RETAINED_CAP);

    // Rest hook firing while scratch is checked out bumps REST_EPOCH and discards it on drop.
    normalize::with_mark_norm_scratch(|scratch| {
        scratch.work.push((0, MarkRange::new(0..1, Mark::Bold)));
        run_thread_rest_hooks();
    });
    assert!(normalize::mark_norm_scratch_stats().is_none());

    // Unwinding inside a borrow still clears `work` and `aux` before returning to TLS.
    let panicked = catch_unwind(AssertUnwindSafe(|| {
        normalize::with_mark_norm_scratch(|scratch| {
            scratch.work.push((0, MarkRange::new(0..1, Mark::Link("https://drop.test".to_owned()))));
            scratch.aux.push((1, MarkRange::new(0..1, Mark::Pill("drop".to_owned()))));
            panic!("unwind scratch");
        });
    }))
    .is_err();
    assert!(panicked);
    let after_unwind = normalize::mark_norm_scratch_stats().expect("cleared scratch parked");
    assert_scratch_clean_and_capped(&after_unwind, normalize::MAX_RETAINED_CAP);

    run_thread_rest_hooks();
}
