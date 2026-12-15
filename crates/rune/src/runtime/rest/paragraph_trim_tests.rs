//! End-to-end headless `Runtime` tests verifying idle-rest trimming of oversized
//! `Vec<Paragraph>` buffers across single-field and multi-field notes.

use std::rc::Rc;

use crate::text::{ParagraphLayout, TextLayout};
use crate::{Cx, El, Env, Runtime, ScrollSpec, TextEdit, TextStyle, col, row, text_input};

const INTER: &[u8] = include_bytes!("../../../assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../assets/IBMPlexMono-Regular.ttf");

const IDLE_TRIM_FLOOR: usize = 4_096;

fn make_large_note_with_heading(heading: &str, paragraphs: usize) -> String {
    assert!(paragraphs >= 10);
    let mut s = String::with_capacity(paragraphs + heading.len() + 64);
    s.push_str(heading);
    s.push_str("\nSecond line\nThird line");
    for _ in 3..paragraphs - 1 {
        s.push('\n');
    }
    s.push_str("\nTail line");
    s
}

fn make_large_note(paragraphs: usize) -> String {
    make_large_note_with_heading("Title line", paragraphs)
}

fn delete_middle_paragraphs(edit: &mut TextEdit, keep_head: usize, remove_count: usize) {
    let start = edit.line_range(keep_head).start;
    let end = edit.line_range(keep_head + remove_count).start;
    edit.set_selection(start, end);
    edit.insert("");
}

fn field_layout<S: 'static>(rt: &Runtime<S>, key: &str) -> (Rc<ParagraphLayout>, u64) {
    let node = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.named(key))
        .unwrap_or_else(|| panic!("missing field node `{key}`"));
    let Some(TextLayout::Paragraphs(p)) = node.text_layout() else {
        panic!("expected TextLayout::Paragraphs on `{key}`");
    };
    (Rc::clone(p), node.text_epoch())
}

#[test]
fn idle_rest_trims_single_field_oversized_paragraphs_without_paint_keep_drift() {
    struct SingleState {
        edit: TextEdit,
    }

    fn view(s: &SingleState, _: &mut Cx<SingleState>) -> El {
        col()
            .key("scroll")
            .size(400.0, 260.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                text_input(&s.edit, TextStyle::new(13.0, 400.0).mono().lh(18.0))
                    .key("note")
                    .w(360.0)
                    .wrap()
                    .on_edit(|s: &mut SingleState| &mut s.edit),
            )
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::new(
        SingleState { edit: TextEdit::new(make_large_note(20_001)) },
        view,
        (400.0, 260.0),
        Env::new(true, 2.0),
    );
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let (pl_large, _) = field_layout(&rt, "note");
    assert_eq!(pl_large.paragraphs.len(), 20_001);
    assert!(pl_large.paragraphs.capacity() >= 20_001);
    drop(pl_large);

    // Delete 19,000 paragraphs down to 1,001, leaving an oversized spare `Vec<Paragraph>`.
    rt.update(|s, _| delete_middle_paragraphs(&mut s.edit, 500, 19_000));
    rt.frame(1.0 / 60.0);

    let (pl_before, epoch_before) = field_layout(&rt, "note");
    let cap_before = pl_before.paragraphs.capacity();
    let ptr_before = Rc::as_ptr(&pl_before);
    let vec_rc_before = Rc::as_ptr(&pl_before.paragraphs);
    let id_before = pl_before.id();
    assert_eq!(pl_before.paragraphs.len(), 1_001);
    assert!(cap_before >= 20_001, "expected oversized cap before rest (got {cap_before})");
    drop(pl_before);

    // Periodic active `trim_unused()` must not touch oversized mounted paragraph storage.
    rt.core_mut().trim_unused();
    let (pl_active, _) = field_layout(&rt, "note");
    assert_eq!(pl_active.paragraphs.capacity(), cap_before);
    drop(pl_active);

    // Idle `rest()` shrinks the oversized buffer in place while preserving identities and epochs.
    rt.rest();
    let (pl_after, epoch_after) = field_layout(&rt, "note");
    assert_eq!(pl_after.paragraphs.len(), 1_001);
    assert_eq!(pl_after.paragraphs.capacity(), IDLE_TRIM_FLOOR);
    assert_eq!(Rc::as_ptr(&pl_after), ptr_before);
    assert_eq!(Rc::as_ptr(&pl_after.paragraphs), vec_rc_before);
    assert_eq!(pl_after.id(), id_before);
    assert_eq!(epoch_after, epoch_before);
    assert_eq!(pl_after.idle_trim_target(), None);
    drop(pl_after);

    // Second `rest()` is idempotent and subsequent repaint has zero PaintKeep drift.
    rt.rest();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // Follow-up edit on the trimmed layout works cleanly in place.
    rt.update(|s, _| {
        s.edit.set_caret(0);
        s.edit.insert("Edited ");
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(rt.state.edit.text.starts_with("Edited Title line"));

    // Undo the follow-up edit, then undo the large deletion back to 20,001 paragraphs.
    rt.update(|s, _| s.edit.undo());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(rt.state.edit.text.starts_with("Title line"));

    rt.update(|s, _| s.edit.undo());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    let (pl_restored, _) = field_layout(&rt, "note");
    assert_eq!(pl_restored.paragraphs.len(), 20_001);
}

#[test]
fn idle_rest_trims_all_eligible_fields_in_multi_field_view_and_keeps_small_fields_intact() {
    struct MultiState {
        left: TextEdit,
        right: TextEdit,
        small: TextEdit,
    }

    fn view(s: &MultiState, _: &mut Cx<MultiState>) -> El {
        row()
            .key("root")
            .size(720.0, 260.0)
            .child(
                col()
                    .key("left_scroll")
                    .size(240.0, 260.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        text_input(&s.left, TextStyle::new(13.0, 400.0).mono().lh(18.0))
                            .key("left_note")
                            .w(220.0)
                            .wrap()
                            .on_edit(|s: &mut MultiState| &mut s.left),
                    ),
            )
            .child(
                col()
                    .key("right_scroll")
                    .size(240.0, 260.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        text_input(&s.right, TextStyle::new(13.0, 400.0).mono().lh(18.0))
                            .key("right_note")
                            .w(220.0)
                            .wrap()
                            .on_edit(|s: &mut MultiState| &mut s.right),
                    ),
            )
            .child(
                col()
                    .key("small_scroll")
                    .size(240.0, 260.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        text_input(&s.small, TextStyle::new(13.0, 400.0).mono().lh(18.0))
                            .key("small_note")
                            .w(220.0)
                            .wrap()
                            .on_edit(|s: &mut MultiState| &mut s.small),
                    ),
            )
    }

    let _fonts = crate::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::new(
        MultiState {
            left: TextEdit::new(make_large_note_with_heading("Alpha field", 20_001)),
            right: TextEdit::new(make_large_note_with_heading("Beta field", 22_001)),
            small: TextEdit::new("Short note\nLine two\nLine three"),
        },
        view,
        (720.0, 260.0),
        Env::new(true, 2.0),
    );
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    rt.update(|s, _| {
        delete_middle_paragraphs(&mut s.left, 500, 19_000);
        delete_middle_paragraphs(&mut s.right, 500, 21_000);
    });
    rt.frame(1.0 / 60.0);

    let (left_before, left_epoch) = field_layout(&rt, "left_note");
    let (right_before, right_epoch) = field_layout(&rt, "right_note");
    let (small_before, small_epoch) = field_layout(&rt, "small_note");
    assert!(
        !Rc::ptr_eq(&left_before, &right_before),
        "distinct multi-field notes must not share one cached ParagraphLayout before rest"
    );
    let left_ptr_before = Rc::as_ptr(&left_before);
    let right_ptr_before = Rc::as_ptr(&right_before);
    let left_cap_before = left_before.paragraphs.capacity();
    let right_cap_before = right_before.paragraphs.capacity();
    let small_cap_before = small_before.paragraphs.capacity();
    assert!(left_cap_before >= 20_001 && right_cap_before >= 22_001);
    drop((left_before, right_before, small_before));

    rt.core_mut().trim_unused();
    {
        let (l, _) = field_layout(&rt, "left_note");
        let (r, _) = field_layout(&rt, "right_note");
        assert_eq!(l.paragraphs.capacity(), left_cap_before);
        assert_eq!(r.paragraphs.capacity(), right_cap_before);
    }

    rt.rest();
    {
        let (l, le) = field_layout(&rt, "left_note");
        let (r, re) = field_layout(&rt, "right_note");
        let (sm, se) = field_layout(&rt, "small_note");
        assert!(
            !Rc::ptr_eq(&l, &r),
            "distinct multi-field notes must keep distinct ParagraphLayout Rcs after rest"
        );
        assert_eq!(Rc::as_ptr(&l), left_ptr_before);
        assert_eq!(Rc::as_ptr(&r), right_ptr_before);
        assert_eq!((l.paragraphs.len(), l.paragraphs.capacity(), le), (1_001, IDLE_TRIM_FLOOR, left_epoch));
        assert_eq!((r.paragraphs.len(), r.paragraphs.capacity(), re), (1_001, IDLE_TRIM_FLOOR, right_epoch));
        assert_eq!((sm.paragraphs.len(), sm.paragraphs.capacity(), se), (3, small_cap_before, small_epoch));
    }

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // Follow-up edit and undo on both trimmed fields work cleanly.
    rt.update(|s, _| {
        s.left.set_caret(0);
        s.left.insert("A ");
        s.right.set_caret(0);
        s.right.insert("B ");
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    rt.update(|s, _| {
        s.left.undo();
        s.right.undo();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
}
