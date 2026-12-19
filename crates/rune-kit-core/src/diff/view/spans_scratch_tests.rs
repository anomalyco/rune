use std::panic::{AssertUnwindSafe, catch_unwind};

use rune::{Color, Cx, Env, Runtime, Span, TextHighlight, col};

use super::*;

#[test]
fn tabbed_shifts_parity_across_tabs_wraps_and_repeated_calls() {
    let raw = "a\tb.c(d)é/f";
    for _ in 0..3 {
        let (shown, spans, hl, pads) = tabbed(
            raw,
            vec![Span::new(2, 3), Span::new(11, 12)],
            vec![
                TextHighlight::new(0..2, Color::WHITE),
                TextHighlight::new(2..4, Color::WHITE),
                TextHighlight::new(8..10, Color::WHITE),
            ],
            true,
        );
        assert_eq!(shown, "a\t  b.\u{200B}c(\u{200B}d)é/\u{200B}f");
        assert_eq!(pads, vec![2..4, 6..9, 11..14, 19..22]);
        assert_eq!(&shown[spans[0].start as usize..spans[0].end as usize], "b");
        assert_eq!(&shown[spans[1].start as usize..spans[1].end as usize], "f");
        assert_eq!(&shown[hl[0].range()], "a\t  ");
        assert_eq!(&shown[hl[1].range()], "b.");
        assert_eq!(&shown[hl[2].range()], "é");

        let (plain, plain_spans, plain_hl, plain_pads) =
            tabbed("plain", vec![Span::new(1, 4)], vec![TextHighlight::new(0..5, Color::WHITE)], true);
        assert!(matches!(plain, Cow::Borrowed("plain")));
        assert_eq!((plain_spans[0].start, plain_spans[0].end), (1, 4));
        assert_eq!(plain_hl[0].range(), 0..5);
        assert!(plain_pads.is_empty());

        let (trailing, tr_spans, _, tr_pads) = tabbed("a. ", vec![Span::new(0, 2)], Vec::new(), true);
        assert_eq!(trailing, "a. ");
        assert_eq!((tr_spans[0].start, tr_spans[0].end), (0, 2));
        assert!(tr_pads.is_empty());
    }
}

#[test]
fn tabbed_shifts_scratch_reuses_bounds_and_releases_on_hooks() {
    let huge = format!("{}a", "a.".repeat(TABBED_SHIFTS_SCRATCH_MAX_CAP + 200));
    let (_, _, _, pads) = tabbed(&huge, Vec::new(), Vec::new(), true);
    assert_eq!(pads.len(), TABBED_SHIFTS_SCRATCH_MAX_CAP + 200);

    let (cap, ptr) = TABBED_SHIFTS_SCRATCH.with_borrow(|buf| {
        assert!(buf.is_empty());
        assert!(
            buf.capacity() > 0 && buf.capacity() <= TABBED_SHIFTS_SCRATCH_MAX_CAP,
            "unexpected retained shifts capacity: {}",
            buf.capacity(),
        );
        (buf.capacity(), buf.as_ptr())
    });

    let (shown, _, _, _) = tabbed("a\tb.c", Vec::new(), Vec::new(), true);
    assert_eq!(shown, "a\t  b.\u{200B}c");
    TABBED_SHIFTS_SCRATCH.with_borrow(|buf| {
        assert!(buf.is_empty());
        assert_eq!(buf.capacity(), cap);
        assert_eq!(buf.as_ptr(), ptr);
    });

    clear_tabbed_shifts_scratch();
    TABBED_SHIFTS_SCRATCH.with_borrow(|buf| assert_eq!(buf.capacity(), 0, "direct clear"));

    let mut rt_a = Runtime::new((), |_: &(), _: &mut Cx<()>| col(), (100.0, 100.0), Env::new(true, 1.0));
    let mut rt_b = Runtime::new((), |_: &(), _: &mut Cx<()>| col(), (100.0, 100.0), Env::new(true, 1.0));
    rt_a.frame(0.0);
    rt_b.frame(0.0);

    drop(tabbed("a\tb", Vec::new(), Vec::new(), false));
    TABBED_SHIFTS_SCRATCH.with_borrow(|buf| assert!(buf.capacity() > 0));
    rt_b.rest();
    TABBED_SHIFTS_SCRATCH.with_borrow(|buf| assert_eq!(buf.capacity(), 0, "thread trim hook"));

    drop(tabbed("a\tb", Vec::new(), Vec::new(), false));
    TABBED_SHIFTS_SCRATCH.with_borrow(|buf| assert!(buf.capacity() > 0));
    rt_a.rest();
    TABBED_SHIFTS_SCRATCH.with_borrow(|buf| assert_eq!(buf.capacity(), 0, "thread rest hook"));
}

#[test]
fn tabbed_shifts_scratch_handles_reentrancy_and_unwind() {
    TABBED_SHIFTS_SCRATCH.with(|cell| {
        let _held = cell.borrow_mut();
        clear_tabbed_shifts_scratch();
        let (shown, spans, hl, pads) = tabbed(
            "a\tb.c",
            vec![Span::new(2, 3)],
            vec![TextHighlight::new(0..2, Color::WHITE), TextHighlight::new(2..4, Color::WHITE)],
            true,
        );
        assert_eq!(shown, "a\t  b.\u{200B}c");
        assert_eq!((spans[0].start, spans[0].end), (4, 5));
        assert_eq!(hl[0].range(), 0..4);
        assert_eq!(hl[1].range(), 4..6);
        assert_eq!(pads, vec![2..4, 6..9]);
    });

    let unwound = catch_unwind(AssertUnwindSafe(|| {
        with_tabbed_shifts_scratch(|shifts| {
            shifts.resize(
                TABBED_SHIFTS_SCRATCH_MAX_CAP + 128,
                Shift { raw_after: 1, prev_total: 0, total: 1, include_at_end: true },
            );
            panic!("simulated unwind");
        });
    }));
    assert!(unwound.is_err());
    TABBED_SHIFTS_SCRATCH.with_borrow(|buf| {
        assert!(buf.is_empty());
        assert!(buf.capacity() <= TABBED_SHIFTS_SCRATCH_MAX_CAP);
    });
}
