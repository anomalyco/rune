//! Equivalence, inheritance, and scan-count regression tests for collapsed-caret formatting reads
//! and mark inheritance (#9720).

use super::*;

fn reference_inherited_marks_at(edit: &TextEdit, pos: usize) -> Vec<Mark> {
    if edit.marks.is_empty() {
        return Vec::new();
    }
    let line_idx = edit.line_of_byte(pos);
    if matches!(edit.blocks.get(line_idx), Block::Code | Block::Rule)
        || pos <= edit.line_range(line_idx).start
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    for m in edit.marks.as_slice() {
        if m.start < pos
            && pos <= m.end
            && !m.mark.is_pill()
            && !out
                .iter()
                .any(|existing: &Mark| existing.same_kind(&m.mark))
        {
            out.push(m.mark.clone());
        }
    }
    out
}

fn reference_active_marks(edit: &TextEdit) -> Vec<Mark> {
    let (a, b) = edit.range();
    assert_eq!(a, b);
    let blk = edit.blocks.get(edit.line_of_byte(a));
    if matches!(blk, Block::Code | Block::Rule) {
        return Vec::new();
    }
    let heading_bold = blk.is_heading() && edit.allows_mark(&Mark::Bold);
    if let Some(p) = edit.typing.at((edit.anchor, edit.focus)) {
        if heading_bold && !p.contains(&Mark::Bold) {
            let mut out = Vec::with_capacity(p.len() + 1);
            out.push(Mark::Bold);
            out.extend_from_slice(p);
            return out;
        }
        return p.to_vec();
    }
    let mut out = reference_inherited_marks_at(edit, a);
    if heading_bold && !out.contains(&Mark::Bold) {
        out.push(Mark::Bold);
        out.rotate_right(1);
    }
    out
}

fn reference_active_mark_str(edit: &TextEdit, extract: fn(&Mark) -> Option<&str>) -> Option<&str> {
    let (a, b) = edit.range();
    assert_eq!(a, b);
    let line_idx = edit.line_of_byte(a);
    if matches!(edit.blocks.get(line_idx), Block::Code | Block::Rule) {
        return None;
    }
    if let Some(p) = edit.typing.at((edit.anchor, edit.focus)) {
        return p.iter().find_map(extract);
    }
    if a <= edit.line_range(line_idx).start {
        return None;
    }
    edit.marks.as_slice().iter().find_map(|m| {
        if m.start < a && a <= m.end {
            extract(&m.mark)
        } else {
            None
        }
    })
}

fn query_set() -> Vec<Mark> {
    vec![
        Mark::Bold,
        Mark::Italic,
        Mark::Underline,
        Mark::Strike,
        Mark::Code,
        Mark::Link(String::new()),
        Mark::Link("https://a.test".to_owned()),
        Mark::Link("https://b.test".to_owned()),
        Mark::Color(String::new()),
        Mark::Color("#FF0000".to_owned()),
        Mark::Color("#00ff00".to_owned()),
        Mark::Pill("p1".to_owned()),
    ]
}

fn assert_caret_matches_reference(edit: &mut TextEdit, label: &str) {
    let queries = query_set();
    let len = edit.text.len();
    for pos in 0..=len + 2 {
        assert_eq!(
            edit.inherited_marks_at(pos),
            reference_inherited_marks_at(edit, pos),
            "{label}: inherited_marks_at({pos})"
        );
        edit.anchor = pos;
        edit.focus = pos;
        let want_active = reference_active_marks(edit);
        assert_eq!(
            edit.active_marks(),
            want_active,
            "{label}: active_marks({pos})"
        );
        for q in &queries {
            let want_has = want_active.iter().any(|m| TextEdit::mark_matches(m, q));
            assert_eq!(
                edit.has_mark(q),
                want_has,
                "{label}: has_mark({q:?}) at {pos}"
            );
        }
        assert_eq!(
            edit.active_link(),
            reference_active_mark_str(edit, Mark::link_url),
            "{label}: active_link({pos})"
        );
        assert_eq!(
            edit.active_color(),
            reference_active_mark_str(edit, Mark::color_hex),
            "{label}: active_color({pos})"
        );
    }
}

#[test]
fn caret_reads_and_inheritance_match_reference_across_boundaries_blocks_and_utf8() {
    // 1. Empty document.
    let mut empty = TextEdit::new("").rich().allow_color(true);
    assert_caret_matches_reference(&mut empty, "empty");

    // 2. Adjacent links/colors, overlapping styles, and pill.
    let mut rich = TextEdit::new("ab cd ef gh").rich().allow_color(true);
    rich.set_marks(vec![
        MarkRange::new(0..2, Mark::Bold),
        MarkRange::new(1..5, Mark::Italic),
        MarkRange::new(3..5, Mark::Link("https://a.test".to_owned())),
        MarkRange::new(5..8, Mark::Link("https://b.test".to_owned())),
        MarkRange::new(3..6, Mark::Color("#ff0000".to_owned())),
        MarkRange::new(6..9, Mark::Color("#00ff00".to_owned())),
        MarkRange::new(9..11, Mark::Pill("p1".to_owned())),
    ]);
    assert_caret_matches_reference(&mut rich, "adjacent-overlapping-pill");

    // 3. Multi-line UTF-8, CRLF, blank line, trailing LF, and mark spanning LF.
    let mut multi = TextEdit::new("éa\r\n中😀\n\nz\n").rich().allow_color(true);
    let mlen = multi.text.len();
    multi.set_marks(vec![
        MarkRange::new(0..mlen, Mark::Bold),
        MarkRange::new(3..mlen - 1, Mark::Link("https://a.test".to_owned())),
    ]);
    assert_caret_matches_reference(&mut multi, "utf8-crlf-blank");

    // 4. All block types (Heading, Rule, Code, Quote, Bullet, Paragraph) + armed pending styles.
    let mut blocked = TextEdit::new("H1\n\ncd\nqt\nbu\npp\n")
        .rich()
        .allow_color(true);
    blocked.set_blocks(vec![
        Block::Heading(1),
        Block::Rule,
        Block::Code,
        Block::Quote,
        Block::Bullet(0),
        Block::Paragraph,
    ]);
    blocked.set_marks(vec![
        MarkRange::new(0..2, Mark::Italic),
        MarkRange::new(7..15, Mark::Underline),
        MarkRange::new(10..15, Mark::Color("#ff0000".to_owned())),
    ]);
    assert_caret_matches_reference(&mut blocked, "all-blocks-inherited");
    let blen = blocked.text.len();
    for pos in 0..=blen {
        blocked.anchor = pos;
        blocked.focus = pos;
        blocked.typing = Typing::Armed {
            at: (pos, pos),
            marks: vec![
                Mark::Strike,
                Mark::Link("https://a.test".to_owned()),
                Mark::Color("#00ff00".to_owned()),
            ],
        };
        let want_active = reference_active_marks(&blocked);
        assert_eq!(
            blocked.active_marks(),
            want_active,
            "pending active_marks({pos})"
        );
        assert_eq!(
            blocked.has_mark(&Mark::Bold),
            want_active.iter().any(|m| *m == Mark::Bold),
            "pending bold({pos})"
        );
        assert_eq!(
            blocked.has_mark(&Mark::Strike),
            want_active.iter().any(|m| *m == Mark::Strike),
            "pending strike({pos})"
        );
        assert_eq!(
            blocked.active_link(),
            reference_active_mark_str(&blocked, Mark::link_url),
            "pending link({pos})"
        );
        assert_eq!(
            blocked.active_color(),
            reference_active_mark_str(&blocked, Mark::color_hex),
            "pending color({pos})"
        );
    }

    // 5. Heading when Bold is disallowed.
    let mut no_bold = TextEdit::new("Title\nbody")
        .rich()
        .allow_marks([Mark::Italic]);
    no_bold.set_blocks(vec![Block::Heading(1)]);
    assert_caret_matches_reference(&mut no_bold, "heading-no-bold");

    // 6. Direct text shrink with reversed raw selection clamping to same byte.
    blocked.typing = Typing::Inherited;
    blocked.text = "hi".to_owned();
    blocked.anchor = 12;
    blocked.focus = 8;
    assert_eq!(blocked.range(), (2, 2));
    assert_eq!(blocked.active_marks(), reference_active_marks(&blocked));
    assert_eq!(
        blocked.active_link(),
        reference_active_mark_str(&blocked, Mark::link_url)
    );
    assert_caret_matches_reference(&mut blocked, "direct-text-shrink");

    // 7. Empty span stored in sorted mark slice never matches.
    let mut empty_span = TextEdit::new("abcd").rich();
    empty_span.marks = SharedSlice::from_vec(vec![
        MarkRange::new(1..4, Mark::Italic),
        MarkRange::new(2..2, Mark::Bold),
    ]);
    assert_caret_matches_reference(&mut empty_span, "empty-span");
}

#[test]
fn single_char_insert_inherits_marks_at_correct_boundaries() {
    let mut e = TextEdit::new("a bcde\nfg").rich().allow_color(true);
    e.set_marks(vec![
        MarkRange::new(2..9, Mark::Bold),
        MarkRange::new(2..4, Mark::Color("#ff0000".to_owned())),
    ]);

    // At start of bold (byte 2): does not extend bold or color.
    let mut at_start = e.clone();
    at_start.set_selection(2, 2);
    at_start.insert("X");
    assert_eq!(
        at_start.marks(),
        &[
            MarkRange::new(3..5, Mark::Color("#ff0000".to_owned())),
            MarkRange::new(3..10, Mark::Bold),
        ]
    );

    // At trailing edge of color (byte 4): inherits both bold and color.
    let mut at_end = e.clone();
    at_end.set_selection(4, 4);
    at_end.insert("Y");
    assert_eq!(
        at_end.marks(),
        &[
            MarkRange::new(2..5, Mark::Color("#ff0000".to_owned())),
            MarkRange::new(2..10, Mark::Bold),
        ]
    );

    // At start of second line (byte 7, right after '\n'): does not inherit bold spanning '\n'.
    let mut at_nl = e.clone();
    at_nl.set_selection(7, 7);
    at_nl.insert("Z");
    assert_eq!(
        at_nl
            .marks()
            .iter()
            .filter(|m| m.mark == Mark::Bold)
            .cloned()
            .collect::<Vec<_>>(),
        vec![
            MarkRange::new(2..7, Mark::Bold),
            MarkRange::new(8..10, Mark::Bold),
        ]
    );

    // Armed pending style at line start still applies to inserted char.
    let mut armed = e;
    armed.set_selection(0, 0);
    armed.toggle_mark(Mark::Italic);
    armed.insert("W");
    assert_eq!(armed.marks()[0], MarkRange::new(0..1, Mark::Italic));
}

#[test]
fn large_offset_and_many_marks_avoid_byte_zero_scans() {
    let row = "abcdefg abcdefg abcdefg abcdefg\n";
    let n = 4_096usize;
    let text = row.repeat(n);
    let len = text.len();
    let at = len - 5;

    // 1. No block overrides + distant bold mark: zero block scans for reads, toggle, and insert.
    let mut plain = TextEdit::new(text.clone()).rich().allow_color(true);
    plain.set_marks(vec![MarkRange::new(32..36, Mark::Bold)]);
    plain.set_selection(at, at);
    reset_block_scan_counts();
    assert!(!plain.has_mark(&Mark::Bold));
    assert_eq!(plain.active_link(), None);
    assert_eq!(plain.active_color(), None);
    assert!(plain.active_marks().is_empty());
    assert!(plain.inherited_marks_at(at).is_empty());
    plain.insert("z");
    assert_eq!(block_scan_counts(), (0, 0));
    assert_eq!(plain.marks(), &[MarkRange::new(32..36, Mark::Bold)]);

    // 2. Heading on line 0 only: link/color skip scan; bold stops within first 255-byte chunk.
    let mut head0 = TextEdit::new(text.clone()).rich().allow_color(true);
    head0.set_blocks(vec![Block::Heading(1)]);
    head0.set_marks(vec![MarkRange::new(32..36, Mark::Bold)]);
    head0.set_selection(at, at);
    reset_block_scan_counts();
    assert_eq!(head0.active_link(), None);
    assert_eq!(head0.active_color(), None);
    assert!(!head0.has_mark(&Mark::Italic));
    assert_eq!(block_scan_counts(), (0, 0));
    assert!(!head0.has_mark(&Mark::Bold));
    let (calls, bytes) = block_scan_counts();
    assert_eq!(calls, 1);
    assert!(
        bytes <= 255,
        "expected early exit after line 0, scanned {bytes} bytes"
    );
    head0.set_selection(2, 2);
    assert!(head0.has_mark(&Mark::Bold));
    assert_eq!(head0.active_marks(), vec![Mark::Bold]);

    // 3. Heading on the final line: active_marks scans at most once; italic/link/color skip scan.
    let mut blocks = vec![Block::Paragraph; n + 1];
    blocks[n - 1] = Block::Heading(2);
    let mut head_end = TextEdit::new(text.clone()).rich().allow_color(true);
    head_end.set_blocks(blocks);
    head_end.set_marks(vec![MarkRange::new(32..36, Mark::Bold)]);
    head_end.set_selection(at, at);
    reset_block_scan_counts();
    assert!(!head_end.has_mark(&Mark::Italic));
    assert_eq!(head_end.active_link(), None);
    assert_eq!(head_end.active_color(), None);
    assert_eq!(block_scan_counts(), (0, 0));
    assert_eq!(head_end.active_marks(), vec![Mark::Bold]);
    assert_eq!(block_scan_counts().0, 1);

    // 4. Non-format-affecting block (Quote) never scans.
    let mut quote = TextEdit::new(text.clone()).rich().allow_color(true);
    let mut qblocks = vec![Block::Paragraph; n + 1];
    qblocks[n - 1] = Block::Quote;
    quote.set_blocks(qblocks);
    quote.set_marks(vec![MarkRange::new(32..36, Mark::Bold)]);
    quote.set_selection(at, at);
    reset_block_scan_counts();
    assert!(!quote.has_mark(&Mark::Bold));
    assert_eq!(quote.active_link(), None);
    assert_eq!(quote.active_color(), None);
    assert!(quote.active_marks().is_empty());
    assert_eq!(block_scan_counts(), (0, 0));

    // 5. Code block on the final line: line start skips scan; mid-line suppresses marks in 1 scan.
    let mut code = TextEdit::new(text.clone()).rich().allow_color(true);
    let mut cblocks = vec![Block::Paragraph; n + 1];
    cblocks[n - 1] = Block::Code;
    code.set_blocks(cblocks);
    code.set_marks(vec![MarkRange::new(32..36, Mark::Bold)]);
    let last_line_start = (n - 1) * row.len();
    code.set_selection(last_line_start, last_line_start);
    reset_block_scan_counts();
    assert!(code.active_marks().is_empty());
    assert_eq!(block_scan_counts(), (0, 0));
    code.set_selection(at, at);
    reset_block_scan_counts();
    assert!(code.active_marks().is_empty());
    assert_eq!(block_scan_counts().0, 1);

    // 6. Many marks (2,000): boundary queries match reference with zero block scans.
    let mut many = TextEdit::new(text).rich().allow_color(true);
    let mut marks = Vec::with_capacity(2_000);
    for i in 0..1_000usize {
        let base = i * row.len();
        marks.push(MarkRange::new(base..base + 5, Mark::Bold));
        marks.push(MarkRange::new(
            base + 3..base + 10,
            Mark::Link(format!("https://{i}.test")),
        ));
    }
    many.set_marks(marks);
    reset_block_scan_counts();
    for pos in [
        0,
        3,
        4,
        5,
        10,
        11,
        500 * row.len() + 4,
        999 * row.len() + 5,
        999 * row.len() + 10,
        at,
        len,
    ] {
        many.set_selection(pos, pos);
        assert_eq!(
            many.active_marks(),
            reference_active_marks(&many),
            "many({pos})"
        );
        assert_eq!(
            many.active_link(),
            reference_active_mark_str(&many, Mark::link_url),
            "many link({pos})"
        );
    }
    assert_eq!(block_scan_counts(), (0, 0));
}
