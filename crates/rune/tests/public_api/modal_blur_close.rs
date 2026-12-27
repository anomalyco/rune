use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, Tx, col, el, text_input};

fn button(key: &str) -> El {
    el().key(key)
        .label(key)
        .size(40.0, 30.0)
        .focusable(true)
        .role("button")
}

fn focused<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused)
        .and_then(|e| e.key)
}

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(0.0);
}

#[test]
fn tx_blur_in_press_closing_modal_leaves_nothing_focused() {
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        col()
            .size(300.0, 300.0)
            .child(button("opener").on_press(|open: &mut bool| *open = true))
            .children(open.then(|| {
                col()
                    .key("sheet")
                    .role("dialog")
                    .label("Sheet")
                    .size(150.0, 100.0)
                    .modal(true, |open: &mut bool| *open = false)
                    .child(button("done").on_press(|open: &mut bool, tx: &mut Tx| {
                        *open = false;
                        tx.blur();
                    }))
            }))
    }

    let mut rt = Runtime::new(false, view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press(&mut rt, Key::Tab);
    assert_eq!(focused(&rt).as_deref(), Some("opener"));
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(focused(&rt).as_deref(), Some("done"));

    press(&mut rt, Key::Text(" ".into()));
    assert!(!rt.state);
    assert_eq!(focused(&rt), None);

    rt.frame(0.016);
    assert_eq!(focused(&rt), None);
}

#[test]
fn closing_modal_without_blur_still_returns_focus_to_opener() {
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        col()
            .size(300.0, 300.0)
            .child(button("opener").on_press(|open: &mut bool| *open = true))
            .children(open.then(|| {
                col()
                    .key("sheet")
                    .role("dialog")
                    .label("Sheet")
                    .size(150.0, 100.0)
                    .modal(true, |open: &mut bool| *open = false)
                    .child(button("done").on_press(|open: &mut bool| *open = false))
            }))
    }

    let mut rt = Runtime::new(false, view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press(&mut rt, Key::Tab);
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(focused(&rt).as_deref(), Some("done"));

    press(&mut rt, Key::Text(" ".into()));
    assert!(!rt.state);
    assert_eq!(focused(&rt).as_deref(), Some("opener"));
}

#[test]
fn tx_blur_closing_modal_holds_when_on_focus_change_mutates_state() {
    #[derive(Default)]
    struct State {
        open: bool,
        blurs: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(300.0, 300.0)
            .child(button("opener").on_press(|s: &mut State| s.open = true))
            .children(s.open.then(|| {
                col()
                    .key("sheet")
                    .role("dialog")
                    .label("Sheet")
                    .size(150.0, 100.0)
                    .modal(true, |s: &mut State| s.open = false)
                    .child(
                        button("done")
                            .on_focus_change(|s: &mut State, has_focus, _| {
                                if !has_focus {
                                    s.blurs += 1;
                                }
                            })
                            .on_press(|s: &mut State, tx: &mut Tx| {
                                s.open = false;
                                tx.blur();
                            }),
                    )
            }))
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press(&mut rt, Key::Tab);
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(focused(&rt).as_deref(), Some("done"));

    press(&mut rt, Key::Text(" ".into()));
    assert!(!rt.state.open);
    assert_eq!(rt.state.blurs, 1);
    assert_eq!(focused(&rt), None);
}

#[test]
fn tx_blur_in_text_input_on_submit_closing_modal_leaves_nothing_focused() {
    struct State {
        open: bool,
        input: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(300.0, 300.0)
            .child(button("opener").on_press(|s: &mut State| s.open = true))
            .children(s.open.then(|| {
                col()
                    .key("sheet")
                    .role("dialog")
                    .label("Sheet")
                    .size(180.0, 100.0)
                    .modal(true, |s: &mut State| s.open = false)
                    .child(
                        text_input(&s.input, TextStyle::new(14.0, 400.0))
                            .key("field")
                            .label("Field")
                            .size(140.0, 28.0)
                            .single_line()
                            .on_edit(|s: &mut State| &mut s.input)
                            .on_submit(|s: &mut State, tx| {
                                s.open = false;
                                tx.blur();
                            }),
                    )
            }))
    }

    let mut rt = Runtime::new(
        State {
            open: false,
            input: TextEdit::new(""),
        },
        view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    press(&mut rt, Key::Tab);
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(focused(&rt).as_deref(), Some("field"));

    press(&mut rt, Key::Enter);
    assert!(!rt.state.open);
    assert_eq!(focused(&rt), None);
}
