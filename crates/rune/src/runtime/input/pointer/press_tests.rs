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

#[test]
fn window_drag_with_preserve_focus_on_press_keeps_text_input_focus_and_selection() {
    struct State {
        prompt: crate::TextEdit,
        focus_events: Vec<bool>,
    }
    fn view(s: &State, _: &mut crate::Cx<State>) -> El {
        col().key("frame").size(300.0, 200.0).padding(20.0)
            .window_drag()
            .preserve_focus_on_press(true)
            .child(
                text_input(&s.prompt, crate::TextStyle::new(14.0, 400.0))
                    .key("prompt")
                    .label("Prompt")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.prompt)
                    .on_focus_change(|s: &mut State, focused, _| s.focus_events.push(focused)),
            )
            .child(text("Drag frame").key("title").size(120.0, 24.0))
            .child(el().key("focus-child").size(60.0, 30.0).focusable(true))
    }

    let focused_key = |rt: &Runtime<State>| rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
    let drag_step = crate::runtime::input::titlebar::DRAG_THRESHOLD;

    for defer in [false, true] {
        let mut rt = Runtime::new(
            State { prompt: crate::TextEdit::new("hello"), focus_events: Vec::new() },
            view,
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame.set_test_clock(crate::ManualClock::new(60.0));
        rt.double_click_interval = 0.3;
        rt.core_mut().set_defer_titlebar_drag(defer);
        rt.frame(0.0);

        rt.update(|_, tx| tx.focus("prompt", false));
        rt.frame(0.0);
        rt.state.prompt.anchor = 1;
        rt.state.prompt.focus = 4;
        rt.state.focus_events.clear();
        assert_eq!(focused_key(&rt).as_deref(), Some("prompt"));
        assert!(rt.state.prompt.focused);

        // Press and drag the surrounding .window_drag().preserve_focus_on_press(true) frame.
        rt.pointer_move(260.0, 160.0);
        rt.pointer_down(260.0, 160.0);
        if defer {
            assert_eq!(rt.take_titlebar_action(), None, "defer=true holds drag until threshold");
            rt.pointer_move(260.0 + drag_step, 160.0);
        }
        assert_eq!(rt.take_titlebar_action(), Some(crate::runtime::TitlebarAction::Drag), "defer={defer}: window drag still starts");
        rt.pointer_up(260.0 + drag_step, 160.0);
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("prompt"), "defer={defer}: focus stays on prompt after window drag");
        assert!(rt.state.prompt.focused, "defer={defer}: prompt TextEdit stays focused");
        assert_eq!((rt.state.prompt.anchor, rt.state.prompt.focus), (1, 4), "defer={defer}: selection stays intact");
        assert!(rt.state.focus_events.is_empty(), "defer={defer}: no blur/refocus churn: {:?}", rt.state.focus_events);

        // Stationary double-click emits DoubleClick and preserves focus and selection.
        rt.frame.test_clock_mut().unwrap().seek(1.0);
        rt.pointer_move(260.0, 120.0);
        rt.pointer_down(260.0, 120.0);
        let _ = rt.take_titlebar_action();
        rt.pointer_up(260.0, 120.0);
        rt.frame.test_clock_mut().unwrap().seek(1.1);
        rt.pointer_down(260.0, 120.0);
        assert_eq!(rt.take_titlebar_action(), Some(crate::runtime::TitlebarAction::DoubleClick), "defer={defer}: double-click still works");
        rt.pointer_up(260.0, 120.0);
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("prompt"), "defer={defer}: double-click keeps focus");
        assert_eq!((rt.state.prompt.anchor, rt.state.prompt.focus), (1, 4));
        assert!(rt.state.focus_events.is_empty(), "defer={defer}: double-click fired no focus change");

        // Pressing a bare decorative child inside the preserved drag container also drags and preserves focus.
        rt.frame.test_clock_mut().unwrap().seek(2.0);
        let (tx, ty) = rt.find("title").unwrap();
        rt.pointer_move(tx, ty);
        rt.pointer_down(tx, ty);
        if defer {
            rt.pointer_move(tx + drag_step, ty);
        }
        assert_eq!(rt.take_titlebar_action(), Some(crate::runtime::TitlebarAction::Drag), "defer={defer}: bare child drags");
        rt.pointer_up(tx + drag_step, ty);
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("prompt"), "defer={defer}: bare child preserves focus");
        assert_eq!((rt.state.prompt.anchor, rt.state.prompt.focus), (1, 4));

        // Subsequent typing still goes into the preserved selection in the focused text field.
        rt.key(crate::KeyEvent { key: crate::Key::Text("X".into()), mods: crate::Mods::default() });
        rt.frame(0.0);
        assert_eq!(rt.state.prompt.text, "hXo", "defer={defer}: typing replaces preserved selection");

        // An explicitly focusable descendant inside the drag region still takes focus without dragging.
        let (fx, fy) = rt.find("focus-child").unwrap();
        rt.pointer_move(fx, fy);
        rt.pointer_down(fx, fy);
        assert_eq!(rt.take_titlebar_action(), None, "defer={defer}: focusable child does not drag");
        rt.pointer_up(fx, fy);
        rt.frame(0.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("focus-child"), "defer={defer}: focusable child takes focus");
        assert!(!rt.state.prompt.focused);
        assert_eq!(rt.state.focus_events, vec![false]);
    }
}

#[test]
fn window_drag_inherits_ancestor_preserve_focus_and_keeps_text_selection() {
    struct State {
        prompt: crate::TextEdit,
    }
    fn view(s: &State, _: &mut crate::Cx<State>) -> El {
        col().size(300.0, 200.0)
            .child(
                text_input(&s.prompt, crate::TextStyle::new(14.0, 400.0))
                    .key("prompt")
                    .label("Prompt")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.prompt),
            )
            .child(text("selectable words here").key("copy").size(200.0, 32.0).selectable(true))
            .child(
                col().size(200.0, 40.0).preserve_focus_on_press(true)
                    .child(el().key("child-drag").size(200.0, 40.0).window_drag()),
            )
            .child(el().key("keep-sel-drag").size(200.0, 40.0).window_drag().keeps_text_selection())
    }

    let mut rt = Runtime::new(State { prompt: crate::TextEdit::new("draft") }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.double_click_interval = 0.3;
    rt.core_mut().set_defer_titlebar_drag(false);
    rt.frame(0.0);

    // Drag across selectable text; .window_drag().keeps_text_selection() preserves the static selection.
    let copy_y = rt.presented("copy").unwrap().0[1] + 10.0;
    rt.pointer_move(4.0, copy_y);
    rt.pointer_down(4.0, copy_y);
    rt.pointer_move(90.0, copy_y);
    rt.pointer_up(90.0, copy_y);
    rt.frame(0.0);
    let selected = rt.selected_text().expect("static text selected");
    assert!(!selected.is_empty());

    let (kx, ky) = rt.find("keep-sel-drag").unwrap();
    rt.pointer_move(kx, ky);
    rt.pointer_down(kx, ky);
    assert_eq!(rt.take_titlebar_action(), Some(crate::runtime::TitlebarAction::Drag));
    rt.pointer_up(kx, ky);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some(selected.as_str()), "keeps_text_selection drag region keeps selection");

    // Focusing prompt (which replaces static selection) and pressing .window_drag().keeps_text_selection() keeps focus.
    rt.update(|_, tx| tx.focus("prompt", false));
    rt.frame(0.0);
    assert!(rt.state.prompt.focused);

    rt.frame.test_clock_mut().unwrap().seek(1.0);
    rt.pointer_move(kx, ky);
    rt.pointer_down(kx, ky);
    assert_eq!(rt.take_titlebar_action(), Some(crate::runtime::TitlebarAction::Drag));
    rt.pointer_up(kx, ky);
    rt.frame(0.0);
    assert!(rt.state.prompt.focused, "keeps_text_selection drag region keeps prompt focused");

    // Ancestor preserve_focus_on_press(true) keeps focus when pressing a child .window_drag().
    rt.frame.test_clock_mut().unwrap().seek(2.0);
    let (cx, cy) = rt.find("child-drag").unwrap();
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    assert_eq!(rt.take_titlebar_action(), Some(crate::runtime::TitlebarAction::Drag));
    rt.pointer_up(cx, cy);
    rt.frame(0.0);
    assert!(rt.state.prompt.focused, "child window_drag inherits ancestor preserve_focus_on_press");
}

#[test]
fn window_drag_without_preserve_focus_still_blurs_focused_text_input() {
    struct State {
        prompt: crate::TextEdit,
        focus_events: Vec<bool>,
    }
    fn view(s: &State, _: &mut crate::Cx<State>) -> El {
        col().size(300.0, 120.0)
            .child(el().key("plain-drag").size(300.0, 40.0).window_drag())
            .child(
                text_input(&s.prompt, crate::TextStyle::new(14.0, 400.0))
                    .key("prompt")
                    .label("Prompt")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.prompt)
                    .on_focus_change(|s: &mut State, focused, _| s.focus_events.push(focused)),
            )
    }

    let drag_step = crate::runtime::input::titlebar::DRAG_THRESHOLD;
    for defer in [false, true] {
        let mut rt = Runtime::new(
            State { prompt: crate::TextEdit::new("hello"), focus_events: Vec::new() },
            view,
            (300.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.core_mut().set_defer_titlebar_drag(defer);
        rt.frame(0.0);

        rt.update(|_, tx| tx.focus("prompt", false));
        rt.frame(0.0);
        rt.state.focus_events.clear();
        assert!(rt.state.prompt.focused);

        rt.pointer_move(150.0, 20.0);
        rt.pointer_down(150.0, 20.0);
        if defer {
            rt.pointer_move(150.0 + drag_step, 20.0);
        }
        assert_eq!(rt.take_titlebar_action(), Some(crate::runtime::TitlebarAction::Drag));
        rt.pointer_up(150.0 + drag_step, 20.0);
        rt.frame(0.0);
        assert!(!rt.state.prompt.focused, "defer={defer}: plain window_drag still blurs focused input");
        assert_eq!(rt.state.focus_events, vec![false], "defer={defer}: on_focus_change(false) fires");
    }
}

#[test]
fn touch_tap_and_drag_on_window_drag_respect_preserve_focus_on_press() {
    struct State {
        prompt: crate::TextEdit,
        focus_events: Vec<bool>,
    }
    fn view(s: &State, _: &mut crate::Cx<State>) -> El {
        col().size(300.0, 120.0)
            .child(
                row().size(300.0, 40.0)
                    .child(el().key("keep-drag").size(150.0, 40.0).window_drag().preserve_focus_on_press(true))
                    .child(el().key("plain-drag").size(150.0, 40.0).window_drag()),
            )
            .child(
                text_input(&s.prompt, crate::TextStyle::new(14.0, 400.0))
                    .key("prompt")
                    .label("Prompt")
                    .size(200.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.prompt)
                    .on_focus_change(|s: &mut State, focused, _| s.focus_events.push(focused)),
            )
    }

    let mut rt = Runtime::new(
        State { prompt: crate::TextEdit::new("hello"), focus_events: Vec::new() },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.double_click_interval = 0.3;
    rt.frame(0.0);

    rt.update(|_, tx| tx.focus("prompt", false));
    rt.frame(0.0);
    rt.state.focus_events.clear();
    assert!(rt.state.prompt.focused);

    // Touch tap within slop on preserved drag region keeps focus on down and tap-up.
    rt.touch(1, crate::TouchPhase::Started, 60.0, 20.0, 0.0);
    rt.frame(0.0);
    assert!(rt.state.prompt.focused);
    rt.touch(1, crate::TouchPhase::Ended, 62.0, 21.0, 0.03);
    rt.frame(0.0);
    assert!(rt.state.prompt.focused, "touch tap on preserve_focus_on_press window_drag keeps focus");
    assert!(rt.state.focus_events.is_empty());

    // Touch tap starting inside preserved drag region and drifting within slop across the edge keeps focus.
    rt.frame.test_clock_mut().unwrap().seek(1.0);
    rt.touch(2, crate::TouchPhase::Started, 148.0, 20.0, 1.0);
    rt.touch(2, crate::TouchPhase::Ended, 152.0, 20.0, 1.03);
    rt.frame(0.0);
    assert!(rt.state.prompt.focused, "touch tap decision uses drag origin");
    assert!(rt.state.focus_events.is_empty());

    // Touch drag past slop on preserved drag region starts window drag and keeps focus.
    rt.frame.test_clock_mut().unwrap().seek(2.0);
    rt.touch(3, crate::TouchPhase::Started, 60.0, 20.0, 2.0);
    rt.touch(3, crate::TouchPhase::Moved, 75.0, 20.0, 2.02);
    assert_eq!(rt.take_titlebar_action(), Some(crate::runtime::TitlebarAction::Drag));
    rt.touch(3, crate::TouchPhase::Ended, 75.0, 20.0, 2.04);
    rt.frame(0.0);
    assert!(rt.state.prompt.focused, "touch drag on preserve_focus_on_press window_drag keeps focus");
    assert!(rt.state.focus_events.is_empty());

    // Touch tap on plain window_drag still blurs on tap-up (and not on touch-down).
    rt.frame.test_clock_mut().unwrap().seek(3.0);
    rt.touch(4, crate::TouchPhase::Started, 220.0, 20.0, 3.0);
    rt.frame(0.0);
    assert!(rt.state.prompt.focused, "touch-down on plain window_drag defers blur until tap-up");
    rt.touch(4, crate::TouchPhase::Ended, 220.0, 20.0, 3.03);
    rt.frame(0.0);
    assert!(!rt.state.prompt.focused, "touch tap-up on plain window_drag blurs focused input");
    assert_eq!(rt.state.focus_events, vec![false]);
}
