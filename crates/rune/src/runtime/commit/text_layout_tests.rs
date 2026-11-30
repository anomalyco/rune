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
    let middle = Elision { head: 2, tail: 4 };
    let boxes = [run(0, 0), run(1, 1), run(2, 2), run(3, 3), run(4, 4), run(5, 5), run(6, 6)];
    let mapped = middle.inline_boxes(&boxes, 6);
    let pairs: Vec<(u32, u32)> = mapped.iter().map(|b| (b.child, b.at)).collect();
    assert_eq!(pairs, vec![(0, 0), (1, 1), (4, 5), (5, 6), (6, 7)]);

    // End cut "abcdef" (len 6) -> "abc…" (head = 3, tail = 6): boxes in 3..=6 are dropped.
    let end_cut = Elision { head: 3, tail: 6 };
    let mapped_end = end_cut.inline_boxes(&boxes, 6);
    let pairs_end: Vec<(u32, u32)> = mapped_end.iter().map(|b| (b.child, b.at)).collect();
    assert_eq!(pairs_end, vec![(0, 0), (1, 1), (2, 2)]);

    // Empty cut at the very end "abcdef" (len 6) -> "abcdef…" (head = 6, tail = 6):
    // end-of-text box at `content_len` stays at `Some(content_len)` before the ellipsis.
    let at_end = Elision { head: 6, tail: 6 };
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
    let e = Elision { head: 2, tail: 2 };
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
    let head_e = Elision { head: 0, tail: 0 };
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
