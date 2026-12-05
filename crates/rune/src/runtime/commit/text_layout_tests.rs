use super::*;
use crate::text::{InlineBox, InlineBoxRun};

fn run(at: u32, child: u32) -> InlineBoxRun {
    InlineBoxRun { at, slot: InlineBox::new(12.0, 12.0), child }
}

/// Neighbouring cases that must not change: non-empty cuts (`head < tail`) and end-of-text empty
/// cuts (`head == tail == content_len`) map before-cut boxes unchanged, drop boxes inside the cut
/// (and trailing boxes cut with the tail), and place boxes at/after `tail` past the ellipsis.
#[test]
fn elision_inline_boxes_preserve_nonempty_and_end_of_text_cuts() {
    // "abcdef" (len 6) -> "ab…ef" (head = 2, tail = 4, after = 5, drawn len = 7).
    let middle = Elision::new(2, 4, Elision::ELLIPSIS.len());
    let boxes = [run(0, 0), run(1, 1), run(2, 2), run(3, 3), run(4, 4), run(5, 5), run(6, 6)];
    let mapped = middle.inline_boxes(&boxes, 6);
    let pairs: Vec<(u32, u32)> = mapped.iter().map(|b| (b.child, b.at)).collect();
    assert_eq!(pairs, vec![(0, 0), (1, 1), (4, 5), (5, 6), (6, 7)]);

    // End cut "abcdef" (len 6) -> "abc…" (head = 3, tail = 6): boxes in 3..=6 are dropped.
    let end_cut = Elision::new(3, 6, Elision::ELLIPSIS.len());
    let mapped_end = end_cut.inline_boxes(&boxes, 6);
    let pairs_end: Vec<(u32, u32)> = mapped_end.iter().map(|b| (b.child, b.at)).collect();
    assert_eq!(pairs_end, vec![(0, 0), (1, 1), (2, 2)]);

    // Empty cut at the very end "abcdef" (len 6) -> "abcdef…" (head = 6, tail = 6):
    // end-of-text box at `content_len` stays at `Some(content_len)` before the ellipsis.
    let at_end = Elision::new(6, 6, Elision::ELLIPSIS.len());
    let mapped_at_end = at_end.inline_boxes(&boxes, 6);
    let pairs_at_end: Vec<(u32, u32)> = mapped_at_end.iter().map(|b| (b.child, b.at)).collect();
    assert_eq!(pairs_at_end, vec![(0, 0), (1, 1), (2, 2), (3, 3), (4, 4), (5, 5), (6, 6)]);
}

/// Regression test for `head == tail < content_len` (e.g. `cut(n)` under `Elide::Head` or
/// `Elide::Middle`): inserting `"…"` (3 UTF-8 bytes) at `head == tail` shifts every inline box
/// at or after `tail` by `ELLIPSIS.len()`, matching `Elision::drawn` and keeping every mapped
/// offset on a valid UTF-8 boundary of the drawn string.
#[test]
fn elision_inline_boxes_shift_after_empty_cut_before_content_end() {
    // Middle empty cut on "abcd" (len 4) -> "ab…cd" (head = 2, tail = 2, after = 5, drawn = 7).
    let content = "abcd";
    let drawn = format!("{}…{}", &content[..2], &content[2..]);
    assert_eq!(drawn, "ab…cd");
    let e = Elision::new(2, 2, Elision::ELLIPSIS.len());
    let boxes = [run(0, 0), run(1, 1), run(2, 2), run(3, 3), run(4, 4)];
    let mapped = e.inline_boxes(&boxes, content.len());
    let ats: Vec<usize> = mapped.iter().map(|b| b.at as usize).collect();
    assert_eq!(
        ats,
        vec![0, 1, 5, 6, 7],
        "boxes at/after tail must shift past 3-byte ellipsis, never landing mid-UTF-8 at byte 4"
    );
    for (orig, &m) in (0..=content.len()).zip(&ats) {
        assert!(drawn.is_char_boundary(m), "mapped offset {m} is not a char boundary in {drawn:?}");
        if orig != e.head {
            assert_eq!(m, e.drawn(orig, false), "orig {orig} disagrees with Elision::drawn");
        } else {
            assert_eq!(m, e.after(), "box at tail (< content_len) sits immediately after ellipsis");
        }
    }

    // Head empty cut on "abcd" (len 4) -> "…abcd" (head = 0, tail = 0, after = 3, drawn = 7).
    let head_e = Elision::new(0, 0, Elision::ELLIPSIS.len());
    let head_ats: Vec<usize> = head_e
        .inline_boxes(&boxes, content.len())
        .iter()
        .map(|b| b.at as usize)
        .collect();
    assert_eq!(head_ats, vec![3, 4, 5, 6, 7]);

    // End-to-end Parley layout on `drawn` with the remapped inline boxes must not panic on UTF-8
    // boundaries and must place all 5 inline boxes.
    let mut ts = TextSystem::default();
    let mut spec = TextSpec::new(content.to_owned());
    spec.cold.inline_boxes = boxes.to_vec();
    let input = spec.as_text_input(2.0, false);
    let mut span_buf = Vec::new();
    let mut inline_buf = Vec::new();
    e.spans_into(&spec.spans, &mut span_buf);
    e.inline_boxes_into(&spec.cold.inline_boxes, content.len(), &mut inline_buf);
    let laid = ts.layout_cut_inline(&input, &drawn, &span_buf, &inline_buf, 2.0, None, parley::Alignment::Start, true);
    let placed_boxes = laid
        .lines()
        .flat_map(|l| l.items())
        .filter(|it| matches!(it, parley::PositionedLayoutItem::InlineBox(_)))
        .count();
    assert_eq!(placed_boxes, 5);
}

fn pill(start: u32, end: u32) -> crate::text::PillChip {
    crate::text::PillChip {
        start,
        end,
        icon: None,
        icon_anim_rate: None, icon_playback: None,
        image: None,
        bg: None,
        fg: None,
        ring: None,
        radius: None,
        pad_x: None,
        margin_x: None,
        bare: None,
    }
}

#[test]
fn elision_pills_keep_whole_outer_pills_drop_cut_and_shift_tail() {
    // "aa BB cc DD ee FF" (len 17): pills at 3..5 ("BB"), 9..11 ("DD"), 15..17 ("FF").
    let pills = [pill(3, 5), pill(9, 11), pill(15, 17)];

    // Tail cut keeping 0..8 ("aa BB cc…"): keeps BB unchanged, drops DD and FF.
    let end_e = Elision::new(8, 17, Elision::ELLIPSIS.len());
    let mapped_end: Vec<(u32, u32)> = end_e.pills(&pills).iter().map(|p| (p.start, p.end)).collect();
    assert_eq!(mapped_end, vec![(3, 5)]);

    // Cut ending right inside BB (head = 4): straddling pill is dropped.
    let straddle = Elision::new(4, 17, Elision::ELLIPSIS.len());
    assert!(straddle.pills(&pills).is_empty());

    // Middle cut (head = 6, tail = 14, after = 9): "aa BB …FF" keeps BB at 3..5 and FF at 10..12.
    let mid = Elision::new(6, 14, Elision::ELLIPSIS.len());
    let mapped_mid: Vec<(u32, u32)> = mid.pills(&pills).iter().map(|p| (p.start, p.end)).collect();
    assert_eq!(mapped_mid, vec![(3, 5), (10, 12)]);

    // Head cut (head = 0, tail = 14, after = 3): "…FF" drops BB and DD, shifts FF to 4..6.
    let head = Elision::new(0, 14, Elision::ELLIPSIS.len());
    let mapped_head: Vec<(u32, u32)> = head.pills(&pills).iter().map(|p| (p.start, p.end)).collect();
    assert_eq!(mapped_head, vec![(4, 6)]);

    // Empty cut right between adjacent pills "$a$$b$" (0..3, 3..6) at head=3, tail=3 ("$a$…$b$").
    let adj = [pill(0, 3), pill(3, 6)];
    let between = Elision::new(3, 3, Elision::ELLIPSIS.len());
    let mapped_adj: Vec<(u32, u32)> = between.pills(&adj).iter().map(|p| (p.start, p.end)).collect();
    assert_eq!(mapped_adj, vec![(0, 3), (6, 9)]);
}

#[test]
fn cut_bounds_keeps_pills_atomic_including_adjacent_and_whitespace() {
    let content = "so $e^x$   $y$ end";
    let pills = [pill(3, 8), pill(8, 11), pill(11, 14)];
    let bounds = cut_bounds(content, 0, content.len(), &pills);
    // No boundary may fall strictly inside 3..8, 8..11, or 11..14.
    for p in &pills {
        assert!(!bounds.iter().any(|&b| (p.start as usize) < b && b < (p.end as usize)), "split pill {p:?}: {bounds:?}");
        assert!(bounds.contains(&(p.start as usize)) && bounds.contains(&(p.end as usize)));
    }
    assert!(has_pill_overlap(&pills, 8, 11), "whitespace pill must not be treated as trimmable whitespace");
    assert!(!has_pill_overlap(&pills, 2, 3));
}
#[test]
fn elision_maps_custom_ellipsis_byte_lengths() {
    // 5-byte UTF-8 ellipsis (" ⋯ "): "abcdef" (len 6) -> "ab ⋯ ef" (head=2, tail=4, after=7, drawn=9).
    let wide_ell = " ⋯ ";
    assert_eq!(wide_ell.len(), 5);
    let e = Elision::new(2, 4, wide_ell.len());
    assert_eq!(e.after(), 7);
    assert_eq!(e.drawn_len(6), 9);
    assert_eq!(e.content(2), 2);
    assert_eq!(e.content(3), 4);
    assert_eq!(e.content(6), 4);
    assert_eq!(e.content(7), 4);
    assert_eq!(e.content(9), 6);
    assert_eq!(e.range(1, 3), (1, 7));
    assert_eq!(e.range(4, 6), (7, 9));
    assert_eq!(e.mark(1, 5, true), (1, 8));
    assert_eq!(e.mark(1, 3, true), (1, 2));
    assert_eq!(e.mark(1, 3, false), (1, 7));

    let drawn = format!("ab{wide_ell}ef");
    let boxes = [run(0, 0), run(2, 2), run(4, 4), run(6, 6)];
    let mapped: Vec<(u32, u32)> = e.inline_boxes(&boxes, 6).iter().map(|b| (b.child, b.at)).collect();
    assert_eq!(mapped, vec![(0, 0), (4, 7), (6, 9)]);
    for &(_, at) in &mapped {
        assert!(drawn.is_char_boundary(at as usize), "offset {at} splits UTF-8 in {drawn:?}");
    }

    let pills = [pill(0, 2), pill(2, 4), pill(4, 6)];
    let mapped_pills: Vec<(u32, u32)> = e.pills(&pills).iter().map(|p| (p.start, p.end)).collect();
    assert_eq!(mapped_pills, vec![(0, 2), (7, 9)]);

    // 0-byte empty ellipsis (""): "abcdef" -> "abef" (head=2, tail=4, after=2, drawn=4).
    let empty_e = Elision::new(2, 4, 0);
    assert_eq!(empty_e.after(), 2);
    assert_eq!(empty_e.drawn_len(6), 4);
    assert_eq!(empty_e.content(2), 2);
    assert_eq!(empty_e.content(3), 5);
    assert_eq!(empty_e.range(1, 5), (1, 3));
    assert_eq!(empty_e.mark(1, 3, false), (1, 2));
    assert_eq!(empty_e.mark(3, 5, false), (2, 3));
    let empty_boxes: Vec<(u32, u32)> = empty_e.inline_boxes(&boxes, 6).iter().map(|b| (b.child, b.at)).collect();
    assert_eq!(empty_boxes, vec![(0, 0), (4, 2), (6, 4)]);
}
