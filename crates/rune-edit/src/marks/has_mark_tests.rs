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
