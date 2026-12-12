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

fn elem_info<S: 'static>(rt: &Runtime<S>, key: &str) -> crate::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
}

fn key_node_id<S: 'static>(rt: &Runtime<S>, key: &str) -> rune_motion::NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key}"))
        .id
}

#[test]
fn first_touch_with_hover_none_tree_rebuild_draws_press_visuals_on_frame_one() {
    use crate::runtime::motion::props::{P_PRESS_OX, P_PRESS_OY, P_PRESS_SCALE};

    const DT: f64 = 1.0 / 60.0;

    #[derive(Default)]
    struct S {
        clicks: u32,
    }

    fn touch_view(_: &S, cx: &mut crate::Cx<S>) -> El {
        let hover_none = cx.hover_none();
        let mut root = col().size(240.0, 120.0).child(
            el().key("btn")
                .size(100.0, 40.0)
                .fill(crate::Color::BLACK)
                .press(crate::Color::WHITE.alpha(0.5))
                .press_scale(0.95)
                .press_offset(2.0, 4.0)
                .on_press(|s: &mut S| s.clicks += 1),
        );
        if hover_none {
            root = root.child(el().key("touch-bar").size(100.0, 20.0));
        } else {
            root = root.child(el().key("hover-hint").size(100.0, 20.0));
        }
        root
    }

    fn steady_view(_: &S, _: &mut crate::Cx<S>) -> El {
        col().size(240.0, 120.0).child(
            el().key("btn")
                .size(100.0, 40.0)
                .fill(crate::Color::BLACK)
                .press(crate::Color::WHITE.alpha(0.5))
                .press_scale(0.95)
                .press_offset(2.0, 4.0)
                .on_press(|s: &mut S| s.clicks += 1),
        )
    }

    let mut touch_rt = Runtime::new(S::default(), touch_view, (240.0, 120.0), Env::new(true, 1.0));
    let mut mouse_rt = Runtime::new(S::default(), steady_view, (240.0, 120.0), Env::new(true, 1.0));
    touch_rt.frame(0.0);
    mouse_rt.frame(0.0);
    let commits0 = touch_rt.stats.commits;

    touch_rt.touch(1, crate::TouchPhase::Started, 50.0, 20.0, 0.0);
    mouse_rt.pointer_move(50.0, 20.0);
    mouse_rt.pointer_down(50.0, 20.0);

    for frame in 0..4 {
        touch_rt.frame(DT);
        mouse_rt.frame(DT);

        let ti = elem_info(&touch_rt, "btn");
        let mi = elem_info(&mouse_rt, "btn");
        let tid = key_node_id(&touch_rt, "btn");
        let mid = key_node_id(&mouse_rt, "btn");

        if frame == 0 {
            assert!(touch_rt.stats.commits > commits0, "first touch must rebuild the Cx::hover_none view");
            assert!(ti.rect[2] < 100.0, "frame 1 touch press must scale down, got w={}", ti.rect[2]);
            assert!(ti.press > 0.0, "frame 1 touch press must advance P_PRESS, got {}", ti.press);
            assert!(touch_rt.scene.get(tid, P_PRESS_OX).unwrap_or(0.0) > 0.0, "frame 1 P_PRESS_OX must advance");
            assert!(touch_rt.scene.get(tid, P_PRESS_OY).unwrap_or(0.0) > 0.0, "frame 1 P_PRESS_OY must advance");
        }
        assert!(
            (ti.rect[2] - mi.rect[2]).abs() < 1e-4,
            "frame {frame}: touch width {} must match steady mouse width {}",
            ti.rect[2],
            mi.rect[2],
        );
        assert!(
            (ti.rect[0] - mi.rect[0]).abs() < 1e-4 && (ti.rect[1] - mi.rect[1]).abs() < 1e-4,
            "frame {frame}: touch origin {:?} must match steady mouse origin {:?}",
            &ti.rect[..2],
            &mi.rect[..2],
        );
        assert!(
            (ti.press - mi.press).abs() < 1e-4,
            "frame {frame}: touch P_PRESS {} must match mouse {}",
            ti.press,
            mi.press,
        );
        for (label, prop, rest) in [
            ("P_PRESS_SCALE", P_PRESS_SCALE, 1.0),
            ("P_PRESS_OX", P_PRESS_OX, 0.0),
            ("P_PRESS_OY", P_PRESS_OY, 0.0),
        ] {
            let tv = touch_rt.scene.get(tid, prop).unwrap_or(rest);
            let mv = mouse_rt.scene.get(mid, prop).unwrap_or(rest);
            assert!((tv - mv).abs() < 1e-4, "frame {frame} {label}: touch {tv} != mouse {mv}");
        }
    }
}

#[test]
fn mouse_press_with_commit_in_same_frame_draws_pressed_on_frame_one() {
    use crate::runtime::motion::props::{P_PRESS_OX, P_PRESS_OY};

    const DT: f64 = 1.0 / 60.0;

    // 1. `poll` adds a sibling on the same frame as `pointer_down`.
    {
        #[derive(Default)]
        struct S {
            arm_poll: bool,
            show_extra: bool,
        }
        fn view(s: &S, _: &mut crate::Cx<S>) -> El {
            let mut root = col().size(240.0, 120.0).child(
                el().key("btn")
                    .size(100.0, 40.0)
                    .fill(crate::Color::BLACK)
                    .press(crate::Color::WHITE.alpha(0.5))
                    .press_scale(0.95)
                    .press_offset(2.0, 4.0)
                    .on_press(|_: &mut S| {}),
            );
            if s.show_extra {
                root = root.child(el().key("extra").size(100.0, 20.0));
            }
            root
        }
        let mut rt = Runtime::new(S::default(), view, (240.0, 120.0), Env::new(true, 1.0));
        rt.poll = Some(|s, _, _| {
            if s.arm_poll {
                s.arm_poll = false;
                s.show_extra = true;
                true
            } else {
                false
            }
        });
        rt.frame(0.0);
        let commits0 = rt.stats.commits;
        rt.state.arm_poll = true;
        rt.pointer_move(50.0, 20.0);
        rt.pointer_down(50.0, 20.0);
        rt.frame(DT);

        let info = elem_info(&rt, "btn");
        let id = key_node_id(&rt, "btn");
        assert!(rt.stats.commits > commits0, "poll must commit on the press frame");
        assert!(info.rect[2] < 100.0, "poll commit press must scale on frame 1, got w={}", info.rect[2]);
        assert!(info.press > 0.0, "poll commit press must tint on frame 1, got {}", info.press);
        assert!(rt.scene.get(id, P_PRESS_OX).unwrap_or(0.0) > 0.0);
        assert!(rt.scene.get(id, P_PRESS_OY).unwrap_or(0.0) > 0.0);
    }

    // 2. `press_on_down` adds a sibling on the press frame.
    {
        #[derive(Default)]
        struct S {
            show_extra: bool,
        }
        fn view(s: &S, _: &mut crate::Cx<S>) -> El {
            let mut root = col().size(240.0, 120.0).child(
                el().key("btn")
                    .size(100.0, 40.0)
                    .fill(crate::Color::BLACK)
                    .press(crate::Color::WHITE.alpha(0.5))
                    .press_scale(0.95)
                    .press_on_down()
                    .on_press(|s: &mut S| s.show_extra = true),
            );
            if s.show_extra {
                root = root.child(el().key("extra").size(100.0, 20.0));
            }
            root
        }
        let mut rt = Runtime::new(S::default(), view, (240.0, 120.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.pointer_move(50.0, 20.0);
        rt.pointer_down(50.0, 20.0);
        rt.frame(DT);

        assert!(rt.state.show_extra, "press_on_down must mutate state on the press frame");
        let info = elem_info(&rt, "btn");
        assert!(info.rect[2] < 100.0, "press_on_down commit must scale on frame 1, got w={}", info.rect[2]);
        assert!(info.press > 0.0, "press_on_down commit must tint on frame 1, got {}", info.press);
    }

    // 3. `on_pressing_change(true)` shifts unkeyed siblings (`rebind_press_path`) and mounts press
    //    visuals on the button for the first time during that commit.
    {
        #[derive(Default)]
        struct S {
            insert_banner: bool,
        }
        fn view(s: &S, _: &mut crate::Cx<S>) -> El {
            let mut root = col().size(240.0, 160.0);
            if s.insert_banner {
                root = root.child(el().h(30.0));
            }
            let mut btn = el()
                .key("btn")
                .size(100.0, 40.0)
                .fill(crate::Color::BLACK)
                .on_press(|_: &mut S| {})
                .on_pressing_change(|s: &mut S, pressing, _| {
                    if pressing {
                        s.insert_banner = true;
                    }
                });
            if s.insert_banner {
                btn = btn.press(crate::Color::WHITE.alpha(0.5)).press_scale(0.95).press_offset(2.0, 4.0);
            }
            root.child(col().child(btn))
        }
        let mut rt = Runtime::new(S::default(), view, (240.0, 160.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let old_path = elem_info(&rt, "btn").path;
        let (bx, by) = rt.find("btn").unwrap();
        rt.pointer_move(bx, by);
        rt.pointer_down(bx, by);
        rt.frame(DT);

        let info = elem_info(&rt, "btn");
        let id = key_node_id(&rt, "btn");
        assert_ne!(info.path, old_path, "unkeyed sibling insertion must shift the held button path");
        assert!(info.rect[2] < 100.0, "rebound press must scale on frame 1, got w={}", info.rect[2]);
        assert!(info.press > 0.0, "rebound press must tint on frame 1, got {}", info.press);
        assert!(rt.scene.get(id, P_PRESS_OX).unwrap_or(0.0) > 0.0);
        assert!(rt.scene.get(id, P_PRESS_OY).unwrap_or(0.0) > 0.0);
    }

    // 4. Secondary press with a same-frame `poll` tree commit snapshots pre-commit containment.
    {
        #[derive(Default)]
        struct S {
            arm_poll: bool,
            show_extra: bool,
        }
        fn view(s: &S, _: &mut crate::Cx<S>) -> El {
            let mut root = col().size(240.0, 120.0).child(
                el().key("btn")
                    .size(100.0, 40.0)
                    .fill(crate::Color::BLACK)
                    .press(crate::Color::WHITE.alpha(0.5))
                    .press_scale(0.95)
                    .on_secondary_press(|_: &mut S, _, _| {}),
            );
            if s.show_extra {
                root = root.child(el().key("extra").size(100.0, 20.0));
            }
            root
        }
        let mut rt = Runtime::new(S::default(), view, (240.0, 120.0), Env::new(true, 1.0));
        rt.poll = Some(|s, _, _| {
            if s.arm_poll {
                s.arm_poll = false;
                s.show_extra = true;
                true
            } else {
                false
            }
        });
        rt.frame(0.0);
        rt.state.arm_poll = true;
        rt.pointer_move(50.0, 20.0);
        rt.secondary_down(50.0, 20.0);
        rt.frame(DT);

        let info = elem_info(&rt, "btn");
        assert!(rt.state.show_extra);
        assert!(info.rect[2] < 100.0, "secondary press commit must scale on frame 1, got w={}", info.rect[2]);
        assert!(info.press > 0.0, "secondary press commit must tint on frame 1, got {}", info.press);
    }
}

#[test]
fn press_release_with_on_press_commit_begins_springing_back_on_release_frame() {
    use crate::runtime::motion::props::{P_PRESS_OX, P_PRESS_OY};

    const DT: f64 = 1.0 / 60.0;

    struct S {
        mutate_tree: bool,
        toggled: bool,
    }

    fn view(s: &S, _: &mut crate::Cx<S>) -> El {
        let mut root = col().size(240.0, 120.0).child(
            el().key("btn")
                .size(100.0, 40.0)
                .fill(crate::Color::BLACK)
                .press(crate::Color::WHITE.alpha(0.5))
                .press_scale(0.95)
                .press_offset(2.0, 4.0)
                .on_press(|s: &mut S| s.toggled = !s.toggled),
        );
        if s.mutate_tree && s.toggled {
            root = root.child(el().key("result").size(100.0, 20.0));
        }
        root
    }

    for touch in [false, true] {
        let mut mut_rt = Runtime::new(S { mutate_tree: true, toggled: false }, view, (240.0, 120.0), Env::new(true, 1.0));
        let mut steady_rt = Runtime::new(S { mutate_tree: false, toggled: false }, view, (240.0, 120.0), Env::new(true, 1.0));
        mut_rt.frame(0.0);
        steady_rt.frame(0.0);

        if touch {
            mut_rt.touch(1, crate::TouchPhase::Started, 50.0, 20.0, 0.0);
            steady_rt.touch(1, crate::TouchPhase::Started, 50.0, 20.0, 0.0);
        } else {
            mut_rt.pointer_move(50.0, 20.0);
            mut_rt.pointer_down(50.0, 20.0);
            steady_rt.pointer_move(50.0, 20.0);
            steady_rt.pointer_down(50.0, 20.0);
        }

        // Hold for 10 frames (~167 ms): INSTANT press settles while staying well below the 500 ms long-press delay.
        for _ in 0..10 {
            mut_rt.frame(DT);
            steady_rt.frame(DT);
        }
        let down_info = elem_info(&mut_rt, "btn");
        let down_id = key_node_id(&mut_rt, "btn");
        let down_ox = mut_rt.scene.get(down_id, P_PRESS_OX).unwrap_or(0.0);
        let down_oy = mut_rt.scene.get(down_id, P_PRESS_OY).unwrap_or(0.0);
        assert!(down_info.rect[2] < 95.5, "touch={touch}: press should be settled near 95pt, got {}", down_info.rect[2]);
        assert!(down_info.press > 0.99, "touch={touch}: P_PRESS should be settled near 1.0, got {}", down_info.press);

        let commits_before_up = mut_rt.stats.commits;
        if touch {
            mut_rt.touch(1, crate::TouchPhase::Ended, 50.0, 20.0, 0.16);
            steady_rt.touch(1, crate::TouchPhase::Ended, 50.0, 20.0, 0.16);
        } else {
            mut_rt.pointer_up(50.0, 20.0);
            steady_rt.pointer_up(50.0, 20.0);
        }
        mut_rt.frame(DT);
        steady_rt.frame(DT);

        let up_info = elem_info(&mut_rt, "btn");
        let steady_info = elem_info(&steady_rt, "btn");
        let up_id = key_node_id(&mut_rt, "btn");
        let steady_id = key_node_id(&steady_rt, "btn");
        let up_ox = mut_rt.scene.get(up_id, P_PRESS_OX).unwrap_or(0.0);
        let up_oy = mut_rt.scene.get(up_id, P_PRESS_OY).unwrap_or(0.0);
        let steady_ox = steady_rt.scene.get(steady_id, P_PRESS_OX).unwrap_or(0.0);
        let steady_oy = steady_rt.scene.get(steady_id, P_PRESS_OY).unwrap_or(0.0);

        assert!(mut_rt.state.toggled, "touch={touch}: on_press must fire on release");
        assert!(mut_rt.stats.commits > commits_before_up, "touch={touch}: release commit must run");
        assert!(
            up_info.rect[2] > down_info.rect[2] + 0.1,
            "touch={touch}: release frame must spring width back from {} (got {})",
            down_info.rect[2],
            up_info.rect[2],
        );
        assert!(
            up_info.press < down_info.press - 0.01,
            "touch={touch}: release frame must ease P_PRESS back from {} (got {})",
            down_info.press,
            up_info.press,
        );
        assert!(up_ox < down_ox - 0.05 && up_oy < down_oy - 0.1, "touch={touch}: release frame must spring press_offset back");
        assert!(
            (up_info.rect[2] - steady_info.rect[2]).abs() < 1e-4,
            "touch={touch}: release width {} must match steady release {}",
            up_info.rect[2],
            steady_info.rect[2],
        );
        assert!(
            (up_info.press - steady_info.press).abs() < 1e-4,
            "touch={touch}: release P_PRESS {} must match steady release {}",
            up_info.press,
            steady_info.press,
        );
        assert!(
            (up_ox - steady_ox).abs() < 1e-4 && (up_oy - steady_oy).abs() < 1e-4,
            "touch={touch}: release press_offset ({up_ox}, {up_oy}) must match steady ({steady_ox}, {steady_oy})",
        );
        assert!(mut_rt.animating, "touch={touch}: release spring must keep animating");
    }
}

#[test]
fn disabling_pressed_control_during_commit_releases_press_visuals_on_same_frame() {
    use crate::runtime::motion::props::{P_PRESS, P_PRESS_OX, P_PRESS_OY, P_PRESS_SCALE};

    const DT: f64 = 1.0 / 60.0;

    #[derive(Default)]
    struct S {
        disabled: bool,
    }

    fn view(s: &S, _: &mut crate::Cx<S>) -> El {
        let mut root = col().size(240.0, 120.0).child(
            el().key("btn")
                .size(100.0, 40.0)
                .fill(crate::Color::BLACK)
                .press(crate::Color::WHITE.alpha(0.5))
                .press_scale(0.95)
                .press_offset(2.0, 4.0)
                .disabled(s.disabled)
                .on_press(|_: &mut S| {}),
        );
        if s.disabled {
            root = root.child(el().key("disabled-badge").size(100.0, 20.0));
        }
        root
    }

    let mut rt = Runtime::new(S::default(), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_move(50.0, 20.0);
    rt.pointer_down(50.0, 20.0);
    for _ in 0..10 {
        rt.frame(DT);
    }

    let down_info = elem_info(&rt, "btn");
    let id = key_node_id(&rt, "btn");
    let down_ox = rt.scene.get(id, P_PRESS_OX).unwrap_or(0.0);
    let down_oy = rt.scene.get(id, P_PRESS_OY).unwrap_or(0.0);
    assert!(down_info.rect[2] < 95.5, "press should settle near 95pt, got {}", down_info.rect[2]);
    assert!(down_info.press > 0.99, "P_PRESS should settle near 1.0, got {}", down_info.press);

    // Disable the held button during a tree-mutating commit without releasing the pointer button.
    let commits_before = rt.stats.commits;
    rt.update(|s, _| s.disabled = true);
    rt.frame(DT);

    let after_info = elem_info(&rt, "btn");
    let after_ox = rt.scene.get(id, P_PRESS_OX).unwrap_or(0.0);
    let after_oy = rt.scene.get(id, P_PRESS_OY).unwrap_or(0.0);
    assert!(rt.stats.commits > commits_before, "disabling commit must run");
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(0.0), "disabled button retargets P_PRESS to 0");
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE), Some(1.0), "disabled button retargets P_PRESS_SCALE to 1");
    assert_eq!(rt.scene.store().target(id, P_PRESS_OX), Some(0.0), "disabled button retargets P_PRESS_OX to 0");
    assert_eq!(rt.scene.store().target(id, P_PRESS_OY), Some(0.0), "disabled button retargets P_PRESS_OY to 0");
    assert!(
        after_info.rect[2] > down_info.rect[2] + 0.1,
        "disable frame must begin springing width back from {} (got {})",
        down_info.rect[2],
        after_info.rect[2],
    );
    assert!(
        after_info.press < down_info.press - 0.01,
        "disable frame must begin easing P_PRESS back from {} (got {})",
        down_info.press,
        after_info.press,
    );
    assert!(after_ox < down_ox - 0.05 && after_oy < down_oy - 0.1, "disable frame must spring press_offset back");

    // Staying held on subsequent steady frames must settle at rest, not re-press.
    for _ in 0..40 {
        rt.frame(DT);
    }
    let rest_info = elem_info(&rt, "btn");
    assert!(rest_info.press < 1e-3, "disabled button must rest unpressed, got {}", rest_info.press);
    assert!((rest_info.rect[2] - 100.0).abs() < 0.05, "disabled button width must rest at 100pt, got {}", rest_info.rect[2]);
    assert!(rt.scene.get(id, P_PRESS_OX).unwrap_or(0.0).abs() < 1e-2);
    assert!(rt.scene.get(id, P_PRESS_OY).unwrap_or(0.0).abs() < 1e-2);
}
