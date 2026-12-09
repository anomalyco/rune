//! Tests for starting text drag-selection from empty whitespace inside an `El::selection_group(true)`.

use crate::el::{Drag, El, Phase as DragPhase, ScrollSpec, col, el, text, text_input};
use crate::runtime::selectable::phase::Phase as SelPhase;
use crate::runtime::{Env, Runtime};
use crate::{Cx, DragItem, PointerButton, TextEdit, TextStyle, TouchPhase};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn is_focused<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .focused
}

#[test]
fn drag_from_horizontal_padding_and_outer_margins_selects_across_group() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("doc")
            .size(320.0, 220.0)
            .padding(24.0)
            .gap(20.0)
            .selection_group(true)
            .child(text("Alpha beta gamma").key("p1").font(style()).selectable(true))
            .child(text("Delta epsilon zeta").key("p2").font(style()).selectable(true))
    }

    let mut rt = Runtime::new((), view, (320.0, 220.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let doc = rect_of(&rt, "doc");
    let p1 = rect_of(&rt, "p1");
    let p2 = rect_of(&rt, "p2");
    assert!(p1[0] >= doc[0] + 20.0, "expected horizontal padding left of p1: {p1:?}");
    assert!(p1[0] + p1[2] <= doc[0] + doc[2] - 20.0, "expected horizontal padding right of p1: {p1:?}");

    // 1. Left padding next to p1: sub-slop move stays empty, dragging past slop across p1 -> p2 selects both.
    let left_x = doc[0] + 8.0;
    let p1_mid_y = p1[1] + p1[3] * 0.5;
    let p2_mid_y = p2[1] + p2[3] * 0.5;
    rt.pointer_down(left_x, p1_mid_y);
    assert_eq!(rt.selected_text(), None);
    assert!(!rt.core().edit.selectable.phase.dragging(), "must stay Armed within CLICK_SLOP");
    assert!(!rt.observe_pointer(left_x + 3.0, p1_mid_y), "sub-slop move must not start selection");
    assert_eq!(rt.selected_text(), None);

    assert!(rt.observe_pointer(p2[0] + p2[2] * 0.5, p2_mid_y), "dragging past slop must start selection");
    rt.pointer_up(p2[0] + p2[2] * 0.5, p2_mid_y);
    let sel = rt.selected_text().expect("expected cross-block selection from left padding");
    assert!(sel.starts_with("Alpha beta gamma\n"), "expected start at p1 byte 0, got {sel:?}");
    assert!(sel.len() > "Alpha beta gamma\n".len(), "expected selection into p2, got {sel:?}");
    assert!(!rt.core().selection_backward());

    // 2. Right padding next to p1: dragging left selects backward from end of p1.
    let right_x = doc[0] + doc[2] - 8.0;
    rt.pointer_down(right_x, p1_mid_y);
    assert_eq!(rt.selected_text(), None, "prior selection clears immediately on pointer down");
    rt.pointer_move(p1[0] + 4.0, p1_mid_y);
    rt.pointer_up(p1[0] + 4.0, p1_mid_y);
    let sel_right = rt.selected_text().expect("expected backward selection from right padding");
    assert!(sel_right.ends_with("gamma"), "expected anchor at end of p1, got {sel_right:?}");
    assert!(rt.core().selection_backward());

    // 3. Top margin above p1: dragging down across p1 into p2 selects from p1 start.
    let top_y = doc[1] + 6.0;
    rt.pointer_down(p1[0] + 40.0, top_y);
    rt.pointer_move(p2[0] + p2[2] + 8.0, p2_mid_y);
    rt.pointer_up(p2[0] + p2[2] + 8.0, p2_mid_y);
    assert_eq!(rt.selected_text().as_deref(), Some("Alpha beta gamma\nDelta epsilon zeta"));

    // 4. Bottom margin below p2: dragging up into p1 selects backward from end of p2.
    let bottom_y = p2[1] + p2[3] + 20.0;
    rt.pointer_down(p2[0] + 40.0, bottom_y);
    rt.pointer_move(p1[0] - 4.0, p1_mid_y);
    rt.pointer_up(p1[0] - 4.0, p1_mid_y);
    assert_eq!(rt.selected_text().as_deref(), Some("Alpha beta gamma\nDelta epsilon zeta"));
    assert!(rt.core().selection_backward());
}

#[test]
fn drag_from_vertical_gap_between_paragraphs_works_down_and_up() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("doc")
            .size(320.0, 200.0)
            .padding(20.0)
            .gap(24.0)
            .selection_group(true)
            .child(text("First block text").key("p1").font(style()).selectable(true))
            .child(text("Second block text").key("p2").font(style()).selectable(true))
    }

    let mut rt = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let p1 = rect_of(&rt, "p1");
    let p2 = rect_of(&rt, "p2");
    let gap_y = (p1[1] + p1[3] + p2[1]) * 0.5;
    let mid_x = p1[0] + 50.0;

    // Drag down from the gap into p2: selects from the start of p2 only (never includes p1).
    rt.pointer_down(mid_x, gap_y);
    rt.pointer_move(p2[0] + p2[2] + 8.0, p2[1] + p2[3] * 0.5);
    rt.pointer_up(p2[0] + p2[2] + 8.0, p2[1] + p2[3] * 0.5);
    assert_eq!(rt.selected_text().as_deref(), Some("Second block text"));
    assert!(!rt.core().selection_backward());

    // Drag up from the gap into p1: selects backward into p1 only (never includes p2).
    rt.pointer_down(mid_x, gap_y);
    rt.pointer_move(p1[0] - 4.0, p1[1] + p1[3] * 0.5);
    rt.pointer_up(p1[0] - 4.0, p1[1] + p1[3] * 0.5);
    assert_eq!(rt.selected_text().as_deref(), Some("First block text"));
    assert!(rt.core().selection_backward());
}

#[test]
fn bare_click_and_sub_slop_jitter_in_empty_space_clear_selection_and_preserve_scroll_focus() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroller")
            .size(320.0, 180.0)
            .scroll(ScrollSpec::default())
            .focusable(true)
            .child(
                col()
                    .key("doc")
                    .w_full()
                    .padding(24.0)
                    .gap(20.0)
                    .selection_group(true)
                    .child(text("Alpha beta").key("p1").font(style()).selectable(true))
                    .child(text("Gamma delta").key("p2").font(style()).selectable(true)),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let doc = rect_of(&rt, "doc");
    let p1 = rect_of(&rt, "p1");
    let p2 = rect_of(&rt, "p2");
    let p1_mid_y = p1[1] + p1[3] * 0.5;
    let p2_mid_y = p2[1] + p2[3] * 0.5;
    let gap_y = (p1[1] + p1[3] + p2[1]) * 0.5;

    // Create an initial selection directly on text.
    rt.pointer_down(p1[0] + 2.0, p1_mid_y);
    rt.pointer_move(p1[0] + p1[2] + 4.0, p1_mid_y);
    rt.pointer_up(p1[0] + p1[2] + 4.0, p1_mid_y);
    assert_eq!(rt.selected_text().as_deref(), Some("Alpha beta"));

    // Bare click in left padding clears selection cleanly with no 0-char phantom and focuses scroller.
    let pad_x = doc[0] + 8.0;
    rt.pointer_down(pad_x, p1_mid_y);
    assert_eq!(rt.selected_text(), None);
    assert_eq!(rt.text_selection(), None);
    rt.pointer_up(pad_x, p1_mid_y);
    rt.frame(0.1);
    assert_eq!(rt.selected_text(), None);
    assert_eq!(rt.text_selection(), None);
    assert!(matches!(rt.core().edit.selectable.phase, SelPhase::Empty));
    assert!(is_focused(&rt, "scroller"), "bare click in empty space still focuses scroll container");

    // Re-select, then click in vertical gap with sub-slop jitter (3 pt <= 4 pt): still clears to Empty.
    rt.pointer_down(p1[0] + 2.0, p1_mid_y);
    rt.pointer_move(p1[0] + p1[2] + 4.0, p1_mid_y);
    rt.pointer_up(p1[0] + p1[2] + 4.0, p1_mid_y);
    assert_eq!(rt.selected_text().as_deref(), Some("Alpha beta"));

    rt.pointer_down(p1[0] + 30.0, gap_y);
    rt.pointer_move(p1[0] + 33.0, gap_y + 2.0);
    rt.pointer_up(p1[0] + 33.0, gap_y + 2.0);
    rt.frame(0.2);
    assert_eq!(rt.selected_text(), None);
    assert_eq!(rt.text_selection(), None);
    assert!(matches!(rt.core().edit.selectable.phase, SelPhase::Empty));

    // Dragging past slop from empty space inside the focusable scroll container selects across blocks.
    rt.pointer_down(pad_x, p1_mid_y);
    rt.pointer_move(p2[0] + p2[2] + 8.0, p2_mid_y);
    rt.pointer_up(p2[0] + p2[2] + 8.0, p2_mid_y);
    assert_eq!(rt.selected_text().as_deref(), Some("Alpha beta\nGamma delta"));
}

#[test]
fn interactive_controls_drag_targets_keeps_selection_and_non_primary_are_excluded() {
    #[derive(Default)]
    struct State {
        btn_presses: u32,
        keep_presses: u32,
        drag_phases: Vec<DragPhase>,
        edit: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("doc")
            .size(340.0, 360.0)
            .padding(16.0)
            .gap(8.0)
            .selection_group(true)
            .child(text("Paragraph above").key("p1").font(style()).selectable(true))
            .child(
                el().key("btn")
                    .size(120.0, 28.0)
                    .on_press(|s: &mut State| s.btn_presses += 1)
                    .child(text("Action").font(style())),
            )
            .child(el().key("focus_ctrl").size(120.0, 24.0).focusable(true))
            .child(
                el().key("draggable")
                    .size(120.0, 24.0)
                    .on_drag(|s: &mut State, d: &mut Drag, _| s.drag_phases.push(d.phase)),
            )
            .child(
                el().key("drag_out")
                    .size(120.0, 24.0)
                    .drag_out(|_: &State| Some(DragItem::new().text("payload"))),
            )
            .child(
                el().key("keep_btn")
                    .size(120.0, 24.0)
                    .keeps_text_selection()
                    .on_press(|s: &mut State| s.keep_presses += 1),
            )
            .child(el().key("keep_cover").size(120.0, 24.0).hit().keeps_text_selection())
            .child(
                text_input(&s.edit, style())
                    .key("field")
                    .size(160.0, 28.0)
                    .on_edit(|s: &mut State| &mut s.edit),
            )
            .child(text("Paragraph below").key("p2").font(style()).selectable(true))
    }

    let mut rt = Runtime::new(
        State { edit: TextEdit::new("hello"), ..State::default() },
        view,
        (340.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let doc = rect_of(&rt, "doc");
    let p1 = rect_of(&rt, "p1");
    let p2 = rect_of(&rt, "p2");
    let btn = rect_of(&rt, "btn");
    let focus_ctrl = rect_of(&rt, "focus_ctrl");
    let draggable = rect_of(&rt, "draggable");
    let drag_out = rect_of(&rt, "drag_out");
    let keep_btn = rect_of(&rt, "keep_btn");
    let keep_cover = rect_of(&rt, "keep_cover");
    let field = rect_of(&rt, "field");
    let p2_end = (p2[0] + p2[2] + 8.0, p2[1] + p2[3] * 0.5);

    // 1. Button (`on_press`): click runs `on_press`, drag across group does NOT start text selection.
    rt.pointer_down(btn[0] + 10.0, btn[1] + 10.0);
    rt.pointer_up(btn[0] + 10.0, btn[1] + 10.0);
    rt.frame(0.1);
    assert_eq!(rt.state.btn_presses, 1);

    rt.pointer_down(btn[0] + 10.0, btn[1] + 10.0);
    rt.pointer_move(p2_end.0, p2_end.1);
    rt.pointer_up(p2_end.0, p2_end.1);
    rt.frame(0.2);
    assert_eq!(rt.selected_text(), None, "drag starting on on_press button must not select text");

    // 2. Focusable child: focuses and does NOT start text selection on drag.
    rt.pointer_down(focus_ctrl[0] + 10.0, focus_ctrl[1] + 10.0);
    rt.pointer_move(p2_end.0, p2_end.1);
    rt.pointer_up(p2_end.0, p2_end.1);
    rt.frame(0.3);
    assert!(is_focused(&rt, "focus_ctrl"));
    assert_eq!(rt.selected_text(), None, "drag starting on focusable child must not select text");

    // 3. `on_drag` child: runs drag handler and does NOT start text selection.
    rt.pointer_down(draggable[0] + 10.0, draggable[1] + 10.0);
    rt.pointer_move(p2_end.0, p2_end.1);
    rt.pointer_up(p2_end.0, p2_end.1);
    rt.frame(0.4);
    assert!(rt.state.drag_phases.contains(&DragPhase::Move));
    assert_eq!(rt.selected_text(), None, "drag starting on on_drag child must not select text");

    // 4. `drag_out` child: requests OS drag-out and does NOT start text selection.
    rt.pointer_down(drag_out[0] + 10.0, drag_out[1] + 10.0);
    rt.pointer_move(p2_end.0, p2_end.1);
    assert!(rt.core().pointer.drag_out_request.is_some());
    assert_eq!(rt.selected_text(), None, "drag starting on drag_out child must not select text");
    rt.pointer_up(p2_end.0, p2_end.1);
    rt.frame(0.5);

    // 5. `text_input` child: does NOT start group text selection on drag.
    rt.pointer_down(field[0] + 10.0, field[1] + 10.0);
    rt.pointer_move(p2_end.0, p2_end.1);
    rt.pointer_up(p2_end.0, p2_end.1);
    rt.frame(0.6);
    assert_eq!(rt.selected_text(), None, "drag starting in text_input must not select group text");

    // 6. `keeps_text_selection` button and `.hit()` cover preserve existing selection and never hijack drag.
    rt.pointer_down(p1[0] + 2.0, p1[1] + p1[3] * 0.5);
    rt.pointer_move(p1[0] + p1[2] + 4.0, p1[1] + p1[3] * 0.5);
    rt.pointer_up(p1[0] + p1[2] + 4.0, p1[1] + p1[3] * 0.5);
    assert_eq!(rt.selected_text().as_deref(), Some("Paragraph above"));

    rt.pointer_down(keep_btn[0] + 10.0, keep_btn[1] + 10.0);
    rt.pointer_up(keep_btn[0] + 10.0, keep_btn[1] + 10.0);
    rt.frame(0.7);
    assert_eq!(rt.state.keep_presses, 1);
    assert_eq!(rt.selected_text().as_deref(), Some("Paragraph above"));

    rt.pointer_down(keep_btn[0] + 10.0, keep_btn[1] + 10.0);
    rt.pointer_move(p2_end.0, p2_end.1);
    rt.pointer_up(p2_end.0, p2_end.1);
    rt.frame(0.8);
    assert_eq!(rt.selected_text().as_deref(), Some("Paragraph above"));

    rt.pointer_down(keep_cover[0] + 10.0, keep_cover[1] + 10.0);
    rt.pointer_move(p2_end.0, p2_end.1);
    rt.pointer_up(p2_end.0, p2_end.1);
    rt.frame(0.9);
    assert_eq!(rt.selected_text().as_deref(), Some("Paragraph above"));

    // 7. Non-primary buttons (secondary / middle) in empty space do NOT start text selection.
    rt.pointer_down(doc[0] + 4.0, p1[1] + p1[3] * 0.5);
    rt.pointer_up(doc[0] + 4.0, p1[1] + p1[3] * 0.5);
    assert_eq!(rt.selected_text(), None);

    rt.secondary_down(doc[0] + 4.0, p1[1] + p1[3] * 0.5);
    rt.pointer_move(p2_end.0, p2_end.1);
    rt.secondary_up(p2_end.0, p2_end.1);
    assert_eq!(rt.selected_text(), None);

    rt.button_down(doc[0] + 4.0, p1[1] + p1[3] * 0.5, PointerButton::Middle);
    rt.pointer_move(p2_end.0, p2_end.1);
    rt.button_up(p2_end.0, p2_end.1, PointerButton::Middle);
    assert_eq!(rt.selected_text(), None);
}

#[test]
fn touch_press_and_drag_in_empty_space_does_not_start_selection() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("doc")
            .size(320.0, 200.0)
            .padding(24.0)
            .gap(16.0)
            .selection_group(true)
            .child(text("Alpha beta").key("p1").font(style()).selectable(true))
            .child(text("Gamma delta").key("p2").font(style()).selectable(true))
    }

    let mut rt = Runtime::new((), view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let doc = rect_of(&rt, "doc");
    let p1 = rect_of(&rt, "p1");
    let p2 = rect_of(&rt, "p2");

    rt.touch(1, TouchPhase::Started, doc[0] + 8.0, p1[1] + p1[3] * 0.5, 0.0);
    rt.touch(1, TouchPhase::Moved, p2[0] + p2[2] * 0.5, p2[1] + p2[3] * 0.5, 0.02);
    rt.touch(1, TouchPhase::Ended, p2[0] + p2[2] * 0.5, p2[1] + p2[3] * 0.5, 0.04);
    rt.frame(0.1);

    assert_eq!(rt.selected_text(), None, "touch drag from empty space must not select text");
    assert!(!rt.core().edit.selectable.phase.drag_active());
}

#[test]
fn nested_selection_group_stays_scoped_to_innermost_group() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("outer")
            .size(340.0, 280.0)
            .padding(16.0)
            .gap(12.0)
            .selection_group(true)
            .child(text("Outer top").key("o1").font(style()).selectable(true))
            .child(
                col()
                    .key("inner")
                    .w_full()
                    .padding(16.0)
                    .gap(10.0)
                    .selection_group(true)
                    .child(text("Inner first").key("i1").font(style()).selectable(true))
                    .child(text("Inner second").key("i2").font(style()).selectable(true)),
            )
            .child(
                col()
                    .key("inner_empty")
                    .w_full()
                    .h(36.0)
                    .padding(8.0)
                    .selection_group(true)
                    .child(text("Not selectable").font(style())),
            )
            .child(text("Outer bottom").key("o2").font(style()).selectable(true))
    }

    let mut rt = Runtime::new((), view, (340.0, 280.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let inner = rect_of(&rt, "inner");
    let inner_empty = rect_of(&rt, "inner_empty");
    let i1 = rect_of(&rt, "i1");
    let o2 = rect_of(&rt, "o2");

    // Drag from inner's left padding all the way past Outer bottom: strictly scoped to inner.
    rt.pointer_down(inner[0] + 6.0, i1[1] + i1[3] * 0.5);
    rt.pointer_move(o2[0] + o2[2] + 8.0, o2[1] + o2[3] * 0.5);
    rt.pointer_up(o2[0] + o2[2] + 8.0, o2[1] + o2[3] * 0.5);
    assert_eq!(rt.selected_text().as_deref(), Some("Inner first\nInner second"));

    // Drag starting inside an empty nested selection_group must NOT fall through to outer.
    rt.pointer_down(inner_empty[0] + 6.0, inner_empty[1] + inner_empty[3] * 0.5);
    rt.pointer_move(o2[0] + o2[2] + 8.0, o2[1] + o2[3] * 0.5);
    rt.pointer_up(o2[0] + o2[2] + 8.0, o2[1] + o2[3] * 0.5);
    assert_eq!(rt.selected_text(), None);
    assert!(matches!(rt.core().edit.selectable.phase, SelPhase::Empty));
}

#[test]
fn empty_selection_group_degrades_cleanly_to_clearing_selection() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(320.0, 180.0)
            .padding(12.0)
            .gap(12.0)
            .child(text("Outside text").key("out").font(style()).selectable(true))
            .child(
                col()
                    .key("empty_group")
                    .w_full()
                    .h(80.0)
                    .padding(16.0)
                    .selection_group(true)
                    .child(text("Plain label").font(style())),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let out = rect_of(&rt, "out");
    let empty = rect_of(&rt, "empty_group");

    // Select outside text first.
    rt.pointer_down(out[0] + 2.0, out[1] + out[3] * 0.5);
    rt.pointer_move(out[0] + out[2] + 6.0, out[1] + out[3] * 0.5);
    rt.pointer_up(out[0] + out[2] + 6.0, out[1] + out[3] * 0.5);
    assert_eq!(rt.selected_text().as_deref(), Some("Outside text"));

    // Press and drag inside the empty selection_group: clears selection cleanly with no drag state.
    rt.pointer_down(empty[0] + 8.0, empty[1] + 20.0);
    assert_eq!(rt.selected_text(), None);
    assert!(!rt.core().edit.selectable.phase.drag_active());
    rt.pointer_move(empty[0] + 120.0, empty[1] + 40.0);
    rt.pointer_up(empty[0] + 120.0, empty[1] + 40.0);
    assert_eq!(rt.selected_text(), None);
    assert!(matches!(rt.core().edit.selectable.phase, SelPhase::Empty));
}