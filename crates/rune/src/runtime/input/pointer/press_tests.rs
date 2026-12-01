use crate::el::{Drag, El, Phase, col, el, row, text, text_input};
use crate::runtime::{Env, Runtime};

#[derive(Default)]
struct DragAndButton {
    drags: Vec<(Phase, bool, f32, f32, u32)>,
    taps: u32,
}

fn drag_and_button_view(_: &DragAndButton, _: &mut crate::Cx<DragAndButton>) -> El {
    row().size(200.0, 40.0)
        .child(el().key("slider").size(100.0, 40.0).on_drag(|s: &mut DragAndButton, d: &mut Drag, _| {
            s.drags.push((d.phase, d.cancelled(), d.x, d.dx, d.clicks));
        }))
        .child(el().key("button").size(100.0, 40.0).on_press(|s: &mut DragAndButton| s.taps += 1))
}

#[test]
fn a_second_primary_press_ends_the_drag_the_first_one_held() {
    let mut rt = Runtime::new(DragAndButton::default(), drag_and_button_view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(10.0, 10.0);
    rt.pointer_down(10.0, 10.0);
    rt.pointer_move(40.0, 10.0);
    rt.pointer_move(150.0, 10.0);
    rt.pointer_down(150.0, 10.0); // no release came first
    rt.pointer_up(150.0, 10.0);
    rt.pointer_up(150.0, 10.0);
    rt.frame(0.0);
    let phases: Vec<_> = rt.state.drags.iter().map(|d| (d.0, d.1)).collect();
    assert_eq!(phases, [(Phase::Down, false), (Phase::Move, false), (Phase::Move, false), (Phase::Up, true)], "{:?}", rt.state.drags);
    assert_eq!(rt.state.taps, 1);
}

#[test]
fn a_second_primary_press_without_prior_move_cancels_the_drag_at_its_last_position() {
    let mut rt = Runtime::new(DragAndButton::default(), drag_and_button_view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(10.0, 10.0);
    rt.pointer_down(10.0, 10.0);
    rt.pointer_move(40.0, 10.0);
    // Second press arrives directly at the button without an intervening move.
    rt.pointer_down(150.0, 10.0);
    rt.pointer_up(150.0, 10.0);
    rt.frame(0.0);
    assert_eq!(rt.state.drags.last(), Some(&(Phase::Up, true, 40.0, 30.0, 1)), "{:?}", rt.state.drags);
    assert_eq!(rt.state.taps, 1);
}

#[test]
fn a_second_primary_press_on_the_same_drag_element_cancels_the_first_and_starts_a_new_drag() {
    let mut rt = Runtime::new(DragAndButton::default(), drag_and_button_view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(10.0, 10.0);
    rt.pointer_down(10.0, 10.0);
    rt.pointer_move(40.0, 10.0);
    rt.pointer_down(60.0, 10.0);
    rt.pointer_move(80.0, 10.0);
    rt.pointer_up(80.0, 10.0);
    rt.frame(0.0);
    assert_eq!(
        rt.state.drags,
        [
            (Phase::Down, false, 10.0, 0.0, 1),
            (Phase::Move, false, 40.0, 30.0, 1),
            (Phase::Up, true, 40.0, 30.0, 1),
            (Phase::Down, false, 60.0, 0.0, 1),
            (Phase::Move, false, 80.0, 20.0, 1),
            (Phase::Up, false, 80.0, 20.0, 1),
        ]
    );
}

#[test]
fn a_second_primary_press_on_empty_space_ends_a_held_drag_and_drops_a_plain_press() {
    let mut rt = Runtime::new(DragAndButton::default(), drag_and_button_view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Held drag replaced by a second primary press on empty space below the row.
    rt.pointer_move(10.0, 10.0);
    rt.pointer_down(10.0, 10.0);
    rt.pointer_move(40.0, 10.0);
    rt.pointer_down(40.0, 80.0);
    assert!(!rt.pressing(), "empty space press drops the previous held drag");
    rt.pointer_up(10.0, 10.0);
    rt.frame(0.0);
    let phases: Vec<_> = rt.state.drags.iter().map(|d| (d.0, d.1)).collect();
    assert_eq!(phases, [(Phase::Down, false), (Phase::Move, false), (Phase::Up, true)]);

    // 2. Held plain button press replaced by a second primary press on empty space.
    rt.pointer_move(150.0, 10.0);
    rt.pointer_down(150.0, 10.0);
    assert!(rt.pressing());
    rt.pointer_down(150.0, 80.0);
    assert!(!rt.pressing(), "empty space press drops the previous held button press");
    rt.pointer_move(150.0, 10.0);
    rt.pointer_up(150.0, 10.0);
    rt.frame(0.0);
    assert_eq!(rt.state.taps, 0, "dropped press must not fire on_press when releasing back over the button");
}

#[test]
fn a_second_primary_press_on_another_button_replaces_a_non_dragging_press() {
    #[derive(Default)]
    struct TwoButtons { a: u32, b: u32 }
    fn view(_: &TwoButtons, _: &mut crate::Cx<TwoButtons>) -> El {
        row().size(200.0, 40.0)
            .child(el().key("a").size(100.0, 40.0).on_press(|s: &mut TwoButtons| s.a += 1))
            .child(el().key("b").size(100.0, 40.0).on_press(|s: &mut TwoButtons| s.b += 1))
    }
    let mut rt = Runtime::new(TwoButtons::default(), view, (200.0, 40.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_move(150.0, 20.0);
    rt.pointer_down(150.0, 20.0);
    rt.pointer_up(150.0, 20.0);
    rt.frame(0.0);
    assert_eq!((rt.state.a, rt.state.b), (0, 1));
    assert!(!rt.pressing());
}

#[test]
fn a_second_primary_press_while_text_input_is_held_clears_input_click_capture() {
    struct InputAndButton { edit: crate::TextEdit, taps: u32 }
    fn view(s: &InputAndButton, _: &mut crate::Cx<InputAndButton>) -> El {
        col().size(200.0, 100.0)
            .child(text_input(&s.edit, crate::TextStyle::new(14.0, 400.0)).key("field").label("field").size(200.0, 40.0).on_edit(|s: &mut InputAndButton| &mut s.edit))
            .child(el().key("btn").size(200.0, 40.0).on_press(|s: &mut InputAndButton| s.taps += 1))
    }
    let mut rt = Runtime::new(InputAndButton { edit: crate::TextEdit::new("hello world"), taps: 0 }, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Hold a mouse press inside the text input, then tap the button with touch without a mouse release.
    rt.pointer_move(20.0, 20.0);
    rt.pointer_down(20.0, 20.0);
    assert!(rt.core().edit.input_click.captured());
    rt.touch(1, crate::TouchPhase::Started, 20.0, 60.0, 0.01);
    assert!(!rt.core().edit.input_click.captured(), "touch press replacing a held input press clears input_click capture");
    rt.touch(1, crate::TouchPhase::Ended, 20.0, 60.0, 0.02);
    rt.frame(0.03);
    assert_eq!(rt.state.taps, 1, "button tap must not be swallowed by stale input_click capture");
}

#[test]
fn a_second_primary_press_ends_a_held_selection_drag() {
    #[derive(Default)]
    struct SelAndButton { taps: u32 }
    fn view(_: &SelAndButton, _: &mut crate::Cx<SelAndButton>) -> El {
        col().size(200.0, 100.0)
            .child(text("selectable words here").key("copy").size(200.0, 40.0).selectable(true))
            .child(el().key("btn").size(200.0, 40.0).on_press(|s: &mut SelAndButton| s.taps += 1))
    }
    let mut rt = Runtime::new(SelAndButton::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_move(5.0, 10.0);
    rt.pointer_down(5.0, 10.0);
    rt.pointer_move(80.0, 10.0);
    assert!(rt.core().edit.selectable.phase.dragging());

    // A touch tap arrives on the button without a mouse release.
    rt.touch(1, crate::TouchPhase::Started, 20.0, 60.0, 0.01);
    assert!(!rt.core().edit.selectable.phase.dragging(), "second primary press ends the previous selection drag");
    rt.touch(1, crate::TouchPhase::Ended, 20.0, 60.0, 0.02);
    rt.frame(0.03);
    assert_eq!(rt.state.taps, 1);
}
