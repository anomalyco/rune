use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TouchPhase, col, el};

fn button(key: &str) -> El {
    el().key(key)
        .label(key)
        .size(30.0, 30.0)
        .focusable(true)
        .role("button")
}

fn sheet() -> El {
    col()
        .key("sheet")
        .role("dialog")
        .label("Sheet")
        .absolute(100.0, 100.0)
        .size(150.0, 100.0)
}

fn focused<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused)
        .and_then(|e| e.key)
}

#[test]
fn a_press_beside_the_autofocused_control_leaves_the_keyboard_there() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(300.0, 300.0)
            .child(
                sheet()
                    .modal(true, |_: &mut ()| ())
                    .child(button("close"))
                    .child(button("field").autofocus()),
            )
    }
    let mut rt = Runtime::new((), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("field"));

    rt.pointer_down(220.0, 180.0);
    rt.pointer_up(220.0, 180.0);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("field"));
}

#[test]
fn a_touch_tap_beside_the_autofocused_control_leaves_the_keyboard_there() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(300.0, 300.0)
            .child(
                sheet()
                    .modal(true, |_: &mut ()| ())
                    .child(button("close"))
                    .child(button("field").autofocus()),
            )
    }
    let mut rt = Runtime::new((), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("field"));

    rt.touch(1, TouchPhase::Started, 220.0, 180.0, 0.0);
    rt.touch(1, TouchPhase::Ended, 220.0, 180.0, 0.02);
    rt.frame(0.016);
    assert_eq!(focused(&rt).as_deref(), Some("field"));
}

#[test]
fn a_dialog_whose_only_button_was_disabled_focuses_it_again_once_enabled() {
    #[derive(Default)]
    struct Dialog {
        saving: bool,
        tick: u32,
        sheet_focus_events: usize,
    }
    fn view(s: &Dialog, _: &mut Cx<Dialog>) -> El {
        let _ = s.tick;
        col().key("root").size(300.0, 300.0).child(
            sheet()
                .modal(true, |_: &mut Dialog| ())
                .on_focus_change(|s: &mut Dialog, _, _| s.sheet_focus_events += 1)
                .child(
                    button("save")
                        .disabled(s.saving)
                        .on_press(|s: &mut Dialog| s.saving = true),
                ),
        )
    }
    let mut rt = Runtime::new(Dialog::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("save"));

    rt.key(KeyEvent {
        key: Key::Text(" ".into()),
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert!(rt.state.saving);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));
    let events_while_saving = rt.state.sheet_focus_events;

    // Unrelated commits while still disabled keep focus on the container without churn.
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));
    assert_eq!(rt.state.sheet_focus_events, events_while_saving);

    rt.update(|s, _| s.saving = false);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("save"));
}

#[test]
fn a_modal_that_opens_with_all_controls_disabled_focuses_one_once_enabled() {
    struct Dialog {
        loading: bool,
    }
    fn view(s: &Dialog, _: &mut Cx<Dialog>) -> El {
        col().key("root").size(300.0, 300.0).child(
            sheet()
                .modal(true, |_: &mut Dialog| ())
                .child(button("close").disabled(s.loading))
                .child(button("primary").autofocus().disabled(s.loading)),
        )
    }
    let mut rt = Runtime::new(
        Dialog { loading: true },
        view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));

    rt.update(|s, _| s.loading = false);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("primary"));
}

#[test]
fn a_scoped_modal_whose_only_button_was_disabled_focuses_it_again_once_enabled() {
    #[derive(Default)]
    struct State {
        saving: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("root")
            .size(400.0, 300.0)
            .child(button("outside"))
            .child(
                col()
                    .key("host")
                    .size(300.0, 200.0)
                    .child(
                        col()
                            .key("sheet")
                            .role("dialog")
                            .label("Sheet")
                            .size(150.0, 100.0)
                            .modal(true, |_: &mut State| ())
                            .modal_scope("host")
                            .child(
                                button("save")
                                    .disabled(s.saving)
                                    .on_press(|s: &mut State| s.saving = true),
                            ),
                    ),
            )
    }

    // Re-enabling while focus still sits on the scoped modal container moves focus to the button.
    let mut rt = Runtime::new(State::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("save"));
    rt.key(KeyEvent {
        key: Key::Text(" ".into()),
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert!(rt.state.saving);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));
    rt.update(|s, _| s.saving = false);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("save"));

    // If focus moved outside the host while disabled, re-enabling must not steal focus back.
    rt.key(KeyEvent {
        key: Key::Text(" ".into()),
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));
    let (ox, oy) = rt.find("outside").expect("outside button");
    rt.pointer_down(ox, oy);
    rt.pointer_up(ox, oy);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("outside"));
    rt.update(|s, _| s.saving = false);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("outside"));
}

#[test]
fn web_focus_empty_space_press_and_reenabled_button_leave_focus_on_modal_container() {
    #[derive(Default)]
    struct Dialog {
        saving: bool,
    }
    fn view(s: &Dialog, cx: &mut Cx<Dialog>) -> El {
        cx.web_focus();
        col().key("root").size(300.0, 300.0).child(
            sheet()
                .modal(true, |_: &mut Dialog| ())
                .child(button("close"))
                .child(
                    button("field")
                        .autofocus()
                        .disabled(s.saving)
                        .on_press(|s: &mut Dialog| s.saving = true),
                ),
        )
    }
    let mut rt = Runtime::new(Dialog::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("field"));

    // Empty-space press under Cx::web_focus keeps focus on the modal container (#10407).
    rt.pointer_down(220.0, 180.0);
    rt.pointer_up(220.0, 180.0);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));

    // Disabling and re-enabling under Cx::web_focus also keeps focus on the modal container.
    rt.update(|_, tx| tx.focus("field", true));
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("field"));
    rt.key(KeyEvent {
        key: Key::Text(" ".into()),
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert!(rt.state.saving);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));
    rt.update(|s, _| s.saving = false);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));
}

#[test]
fn a_modal_focused_on_purpose_by_the_app_keeps_focus() {
    #[derive(Default)]
    struct Dialog {
        open: bool,
        saving: bool,
        tick: u32,
    }
    fn view(s: &Dialog, _: &mut Cx<Dialog>) -> El {
        let _ = s.tick;
        let mut root = col().key("root").size(300.0, 300.0);
        if s.open {
            root = root.child(
                sheet()
                    .focusable(true)
                    .modal(true, |s: &mut Dialog| s.open = false)
                    .child(
                        button("save")
                            .disabled(s.saving)
                            .on_press(|s: &mut Dialog| s.saving = true),
                    ),
            );
        }
        root
    }

    // 1. App focuses the modal container when opening it; it keeps focus across commits.
    let mut rt = Runtime::new(Dialog::default(), view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.open = true;
        tx.focus("sheet", true);
    });
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));

    // 2. App focuses the modal container while already open (after fallback while button was disabled);
    //    re-enabling the button leaves focus on the modal container.
    rt.update(|s, _| {
        s.open = false;
        s.saving = false;
    });
    rt.frame(0.0);
    rt.update(|s, _| s.open = true);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("save"));
    rt.key(KeyEvent {
        key: Key::Text(" ".into()),
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert!(rt.state.saving);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));

    rt.update(|_, tx| tx.focus("sheet", true));
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));

    rt.update(|s, _| s.saving = false);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));
}

#[test]
fn nested_modal_return_preserves_outer_fallback_focus_but_not_explicit_focus() {
    struct State {
        saving: bool,
        inner: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().key("root").size(300.0, 300.0).child(
            sheet()
                .focusable(true)
                .modal(true, |_: &mut State| ())
                .child(button("save").disabled(s.saving)),
        );
        if s.inner {
            root = root.child(
                col()
                    .key("inner")
                    .role("dialog")
                    .label("Inner")
                    .absolute(110.0, 110.0)
                    .size(120.0, 80.0)
                    .modal(true, |s: &mut State| s.inner = false)
                    .child(button("ok")),
            );
        }
        root
    }

    // 1. Automatic fallback on the focusable outer container survives opening and closing a nested
    //    modal, so enabling the outer dialog's only button hands focus off to it.
    let mut rt = Runtime::new(
        State { saving: true, inner: false },
        view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));

    rt.update(|s, _| s.inner = true);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("ok"));

    rt.update(|s, _| s.inner = false);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));

    rt.update(|s, _| s.saving = false);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("save"));

    // 2. Explicit app focus on the outer container stays on the container after the nested modal
    //    closes and the button is enabled.
    let mut rt = Runtime::new(
        State { saving: true, inner: false },
        view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));

    rt.update(|_, tx| tx.focus("sheet", true));
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));

    rt.update(|s, _| s.inner = true);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("ok"));

    rt.update(|s, _| s.inner = false);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));

    rt.update(|s, _| s.saving = false);
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("sheet"));
}
