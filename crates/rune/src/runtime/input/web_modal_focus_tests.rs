use crate::{
    Cx, El, ElementInfo, Env, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, col, el,
    text_input,
};

fn button(key: &str) -> El {
    el().key(key)
        .size(120.0, 28.0)
        .role("button")
        .label(key)
        .focusable(true)
}

fn field<S: 'static>(key: &str, edit: &TextEdit, access: fn(&mut S) -> &mut TextEdit) -> El {
    text_input(edit, TextStyle::new(14.0, 400.0))
        .single_line()
        .key(key)
        .size(200.0, 28.0)
        .select_all_on_focus(true)
        .on_edit(access)
}

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    for _ in 0..10 {
        rt.frame(0.016);
    }
}

fn shift_tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } });
    for _ in 0..10 {
        rt.frame(0.016);
    }
}

fn click<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).unwrap_or_else(|| panic!("element {key:?} not found"));
    rt.pointer_move(x, y);
    rt.frame(0.016);
    rt.pointer_down(x, y);
    rt.frame(0.016);
    rt.pointer_up(x, y);
    for _ in 0..10 {
        rt.frame(0.016);
    }
}

fn elem<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("element {key:?} missing"))
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

#[test]
fn disabling_clicked_button_with_trailing_control_keeps_focus_on_modal_and_preserves_tab_anchor() {
    struct S {
        top: TextEdit,
        disabled: bool,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.web_focus();
        col().key("root").size(400.0, 300.0).child(
            col().key("dlg")
                .size(280.0, 200.0)
                .gap(8.0)
                .role("dialog")
                .modal(true, |_: &mut S| {})
                .child(field("top-input", &s.top, |s: &mut S| &mut s.top))
                .child(
                    button("try-again")
                        .disabled(s.disabled)
                        .on_press(|s: &mut S| s.disabled = true),
                )
                .child(button("next-toggle").on_press(|_: &mut S| {})),
        )
    }

    let setup = || {
        let mut rt = Runtime::new(
            S { top: TextEdit::new("hello world"), disabled: false },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.016);
        assert!(rt.state.top.focused);
        rt.update(|s, _| s.top.set_caret(3));
        rt.frame(0.016);
        click(&mut rt, "try-again");
        assert!(rt.state.disabled);
        assert!(!rt.state.top.focused, "top-input must not be refocused");
        assert_eq!(rt.state.top.selected(), "");
        assert_eq!((rt.state.top.anchor, rt.state.top.focus), (3, 3));
        assert_eq!(focused_key(&rt).as_deref(), Some("dlg"));
        assert!(!elem(&rt, "dlg").focus_visible);
        assert_eq!(rt.core().default_ring_owner(), None);
        rt
    };

    let mut rt_fwd = setup();
    press(&mut rt_fwd, Key::Tab);
    assert_eq!(focused_key(&rt_fwd).as_deref(), Some("next-toggle"));

    let mut rt_back = setup();
    shift_tab(&mut rt_back);
    assert_eq!(focused_key(&rt_back).as_deref(), Some("top-input"));
}

#[test]
fn disabling_last_clicked_button_keeps_focus_on_modal_and_wraps_on_tab() {
    struct S {
        top: TextEdit,
        disabled: bool,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.web_focus();
        col().key("root").size(400.0, 300.0).child(
            col().key("dlg")
                .size(280.0, 160.0)
                .gap(8.0)
                .role("dialog")
                .modal(true, |_: &mut S| {})
                .child(field("top-input", &s.top, |s: &mut S| &mut s.top))
                .child(
                    button("save")
                        .disabled(s.disabled)
                        .on_press(|s: &mut S| s.disabled = true),
                ),
        )
    }

    let mut rt = Runtime::new(
        S { top: TextEdit::new("draft"), disabled: false },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.016);
    rt.update(|s, _| s.top.set_caret(2));
    rt.frame(0.016);

    click(&mut rt, "save");
    assert!(rt.state.disabled);
    assert!(!rt.state.top.focused);
    assert_eq!((rt.state.top.anchor, rt.state.top.focus), (2, 2));
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg"));
    assert_eq!(rt.core().default_ring_owner(), None);

    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-input"));
}

#[test]
fn unmounting_clicked_button_keeps_focus_trapped_on_modal_and_escape_restores_opener() {
    struct S {
        open: bool,
        show_btn: bool,
        top: TextEdit,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.web_focus();
        let mut root = col().key("root").size(400.0, 300.0).gap(8.0).child(
            button("opener").on_press(|s: &mut S| s.open = true),
        );
        if s.open {
            let mut dlg = col()
                .key("dlg")
                .size(280.0, 200.0)
                .gap(8.0)
                .role("dialog")
                .modal(true, |s: &mut S| s.open = false)
                .child(field("top-input", &s.top, |s: &mut S| &mut s.top));
            if s.show_btn {
                dlg = dlg.child(button("remove-me").on_press(|s: &mut S| s.show_btn = false));
            }
            dlg = dlg.child(button("done").on_press(|_: &mut S| {}));
            root = root.child(dlg);
        }
        root
    }

    let mut rt = Runtime::new(
        S { open: false, show_btn: true, top: TextEdit::new("keep") },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.016);
    click(&mut rt, "opener");
    assert!(rt.state.open && rt.state.top.focused);
    rt.update(|s, _| s.top.set_caret(1));
    rt.frame(0.016);

    click(&mut rt, "remove-me");
    assert!(!rt.state.show_btn);
    assert!(!rt.state.top.focused);
    assert_eq!((rt.state.top.anchor, rt.state.top.focus), (1, 1));
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg"));
    assert_eq!(rt.core().default_ring_owner(), None);

    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-input"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("done"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-input"));

    press(&mut rt, Key::Escape);
    assert!(!rt.state.open);
    assert_eq!(focused_key(&rt).as_deref(), Some("opener"));
}

#[test]
fn clicking_plain_content_and_tx_blur_do_not_refocus_input_and_keep_tab_position() {
    struct S {
        top: TextEdit,
        tick: u32,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let _ = s.tick;
        cx.web_focus();
        col().key("root").size(400.0, 320.0).child(
            col().key("dlg")
                .size(280.0, 240.0)
                .gap(8.0)
                .role("dialog")
                .modal(true, |_: &mut S| {})
                .child(field("top-input", &s.top, |s: &mut S| &mut s.top))
                .child(button("middle").on_press(|_: &mut S| {}))
                .child(
                    el().key("plain")
                        .size(160.0, 28.0)
                        .on_press(|_: &mut S| {})
                        .focusable(false),
                )
                .child(button("after").on_press(|_: &mut S| {})),
        )
    }

    let mut rt = Runtime::new(
        S { top: TextEdit::new("value"), tick: 0 },
        view,
        (400.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-input"));

    // Clicking non-focusable content blurs top-input and advances Tab from that element.
    click(&mut rt, "plain");
    assert!(!rt.state.top.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg"));
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.016);
    assert!(!rt.state.top.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));

    // Explicit Tx::blur leaves top-input unfocused across subsequent commits.
    rt.update(|_, tx| tx.focus("top-input", true));
    rt.frame(0.016);
    assert!(rt.state.top.focused);
    rt.update(|_, tx| tx.blur());
    rt.frame(0.016);
    assert!(!rt.state.top.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg"));
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.016);
    assert!(!rt.state.top.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("dlg"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("middle"));
}

#[test]
fn scoped_modal_keeps_lost_focus_on_container_and_traps_tab_and_escape() {
    struct S {
        open: bool,
        disabled: bool,
        show_btn: bool,
        unmount_on_press: bool,
        top: TextEdit,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.web_focus();
        let mut host = col()
            .key("host")
            .size(320.0, 260.0)
            .gap(8.0)
            .child(button("host-bg").on_press(|_: &mut S| {}));
        if s.open {
            let mut dlg = col()
                .key("scoped-dlg")
                .size(280.0, 200.0)
                .gap(8.0)
                .role("dialog")
                .modal(true, |s: &mut S| s.open = false)
                .modal_scope("host")
                .child(field("top-input", &s.top, |s: &mut S| &mut s.top));
            if s.show_btn {
                dlg = dlg.child(button("action").disabled(s.disabled).on_press(|s: &mut S| {
                    if s.unmount_on_press {
                        s.show_btn = false;
                    } else {
                        s.disabled = true;
                    }
                }));
            }
            dlg = dlg.child(button("trailing").on_press(|_: &mut S| {}));
            host = host.child(dlg);
        }
        col().key("root")
            .size(400.0, 400.0)
            .gap(8.0)
            .child(button("outside").on_press(|_: &mut S| {}))
            .child(host)
    }

    // Disabling clicked button inside scoped modal.
    let mut rt = Runtime::new(
        S {
            open: true,
            disabled: false,
            show_btn: true,
            unmount_on_press: false,
            top: TextEdit::new("scoped"),
        },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.016);
    click(&mut rt, "action");
    assert!(rt.state.disabled);
    assert!(!rt.state.top.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("scoped-dlg"));
    assert_eq!(rt.core().default_ring_owner(), None);
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("trailing"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-input"));

    // Unmounting clicked button inside scoped modal keeps focus trapped and Escape dismisses it.
    let mut rt_unmount = Runtime::new(
        S {
            open: true,
            disabled: false,
            show_btn: true,
            unmount_on_press: true,
            top: TextEdit::new("scoped"),
        },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt_unmount.frame(0.016);
    click(&mut rt_unmount, "action");
    assert!(!rt_unmount.state.show_btn);
    assert!(!rt_unmount.state.top.focused);
    assert_eq!(focused_key(&rt_unmount).as_deref(), Some("scoped-dlg"));
    press(&mut rt_unmount, Key::Escape);
    assert!(!rt_unmount.state.open);
}

#[test]
fn newly_opened_web_focus_modal_still_autofocuses_input_with_select_all() {
    struct S {
        open: bool,
        use_autofocus: bool,
        first: TextEdit,
        second: TextEdit,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.web_focus();
        let mut root = col().key("root").size(400.0, 300.0).gap(8.0).child(
            button("opener").on_press(|s: &mut S| s.open = true),
        );
        if s.open {
            let mut second = field("second", &s.second, |s: &mut S| &mut s.second);
            if s.use_autofocus {
                second = second.autofocus();
            }
            root = root.child(
                col().key("dlg")
                    .size(280.0, 180.0)
                    .gap(8.0)
                    .role("dialog")
                    .modal(true, |s: &mut S| s.open = false)
                    .child(field("first", &s.first, |s: &mut S| &mut s.first))
                    .child(second),
            );
        }
        root
    }

    let mut first = TextEdit::new("hello");
    first.set_caret(0);
    let mut second = TextEdit::new("target");
    second.set_caret(0);
    let mut rt = Runtime::new(
        S { open: false, use_autofocus: false, first, second },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.016);
    click(&mut rt, "opener");
    assert!(rt.state.first.focused);
    assert_eq!(rt.state.first.selected(), "hello");

    press(&mut rt, Key::Escape);
    assert!(!rt.state.open);
    rt.update(|s, _| {
        s.use_autofocus = true;
        s.second.set_caret(0);
    });
    rt.frame(0.016);
    click(&mut rt, "opener");
    assert!(rt.state.second.focused);
    assert_eq!(rt.state.second.selected(), "target");
}

#[test]
fn scoped_modal_blur_keeps_focus_on_container_without_stealing_outside_blur() {
    struct S {
        open: bool,
        tick: u32,
        top: TextEdit,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        let _ = s.tick;
        cx.web_focus();
        let mut host = col()
            .key("host")
            .size(320.0, 280.0)
            .gap(8.0)
            .child(button("host-bg").on_press(|_: &mut S| {}));
        if s.open {
            host = host.child(
                col().key("scoped-dlg")
                    .size(280.0, 220.0)
                    .gap(8.0)
                    .role("dialog")
                    .modal(true, |s: &mut S| s.open = false)
                    .modal_scope("host")
                    .child(field("top-input", &s.top, |s: &mut S| &mut s.top))
                    .child(button("middle").on_press(|_: &mut S| {}))
                    .child(
                        el().key("plain-inside")
                            .size(160.0, 28.0)
                            .on_press(|_: &mut S| {})
                            .focusable(false),
                    )
                    .child(button("after").on_press(|_: &mut S| {})),
            );
        }
        col().key("root")
            .size(400.0, 400.0)
            .gap(8.0)
            .child(button("outside").on_press(|_: &mut S| {}))
            .child(
                el().key("plain-outside")
                    .size(160.0, 28.0)
                    .on_press(|_: &mut S| {})
                    .focusable(false),
            )
            .child(host)
    }

    let mut rt = Runtime::new(
        S { open: true, tick: 0, top: TextEdit::new("scoped") },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("top-input"));

    // Pointer blur on non-focusable content inside the scoped modal stays on its container.
    click(&mut rt, "plain-inside");
    assert!(!rt.state.top.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("scoped-dlg"));
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("scoped-dlg"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("after"));

    // Explicit Tx::blur inside the scoped modal stays on its container and traps Tab.
    rt.update(|_, tx| tx.focus("top-input", true));
    rt.frame(0.016);
    rt.update(|_, tx| tx.blur());
    rt.frame(0.016);
    assert!(!rt.state.top.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("scoped-dlg"));
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("scoped-dlg"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("middle"));

    // Pointer blur on non-focusable content outside the scoped modal's host does not rescue back in.
    click(&mut rt, "plain-outside");
    assert!(rt.state.open);
    assert_eq!(focused_key(&rt), None);

    // External host blur clears tab_start and does not rescue back into the scoped modal.
    rt.update(|_, tx| tx.focus("top-input", true));
    rt.frame(0.016);
    assert!(rt.core_mut().web_canvas_blur());
    rt.frame(0.016);
    assert_eq!(rt.core().kbd.focus.tab_start(), None);
    assert_eq!(focused_key(&rt), None);
}

#[test]
fn scoped_modal_anchored_overlay_keeps_lost_focus_on_modal() {
    use crate::{Align, Side};

    struct S {
        open: bool,
        disabled: bool,
        show_action: bool,
        unmount_on_press: bool,
        top: TextEdit,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.web_focus();
        let mut host = col()
            .key("host")
            .size(300.0, 240.0)
            .gap(8.0)
            .child(button("host-bg").on_press(|_: &mut S| {}));
        if s.open {
            host = host.child(
                col().key("scoped-dlg")
                    .size(260.0, 160.0)
                    .gap(8.0)
                    .role("dialog")
                    .modal(true, |s: &mut S| s.open = false)
                    .modal_scope("host")
                    .child(field("top-input", &s.top, |s: &mut S| &mut s.top))
                    .child(button("pop-trigger").on_press(|_: &mut S| {}))
                    .child(button("trailing").on_press(|_: &mut S| {})),
            );
        }
        let mut root = col()
            .key("root")
            .size(600.0, 400.0)
            .gap(8.0)
            .child(button("outside").on_press(|_: &mut S| {}))
            .child(host);
        if s.open {
            let mut pop = col()
                .key("pop")
                .size(160.0, 80.0)
                .gap(4.0)
                .anchored("pop-trigger", Side::Right, Align::Start, 160.0);
            if s.show_action {
                pop = pop.child(button("pop-action").disabled(s.disabled).on_press(|s: &mut S| {
                    if s.unmount_on_press {
                        s.show_action = false;
                    } else {
                        s.disabled = true;
                    }
                }));
            }
            pop = pop.child(button("pop-after").on_press(|_: &mut S| {}));
            root = root.child(pop);
        }
        root
    }

    // Disabling a button in a sibling overlay anchored to a scoped modal rescues onto the modal.
    let mut rt = Runtime::new(
        S {
            open: true,
            disabled: false,
            show_action: true,
            unmount_on_press: false,
            top: TextEdit::new("anchored"),
        },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    for _ in 0..3 {
        rt.frame(0.016);
    }
    click(&mut rt, "pop-action");
    assert!(rt.state.open && rt.state.disabled);
    assert!(!rt.state.top.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("scoped-dlg"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("pop-after"));

    // Unmounting that button while its anchored overlay remains mounted also rescues onto the modal.
    let mut rt_unmount = Runtime::new(
        S {
            open: true,
            disabled: false,
            show_action: true,
            unmount_on_press: true,
            top: TextEdit::new("anchored"),
        },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    for _ in 0..3 {
        rt_unmount.frame(0.016);
    }
    click(&mut rt_unmount, "pop-action");
    assert!(rt_unmount.state.open && !rt_unmount.state.show_action);
    assert!(!rt_unmount.state.top.focused);
    assert_eq!(focused_key(&rt_unmount).as_deref(), Some("scoped-dlg"));
}

#[test]
fn nested_scoped_modal_rescues_lost_focus_to_inner_modal_first() {
    struct S {
        disabled: bool,
        outer_input: TextEdit,
        inner_input: TextEdit,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.web_focus();
        let inner_host = col()
            .key("inner-host")
            .size(280.0, 200.0)
            .gap(8.0)
            .child(button("inner-bg").on_press(|_: &mut S| {}))
            .child(
                col().key("inner-dlg")
                    .size(240.0, 140.0)
                    .gap(8.0)
                    .role("dialog")
                    .modal(true, |_: &mut S| {})
                    .modal_scope("inner-host")
                    .child(field("inner-input", &s.inner_input, |s: &mut S| &mut s.inner_input))
                    .child(
                        button("inner-action")
                            .disabled(s.disabled)
                            .on_press(|s: &mut S| s.disabled = true),
                    )
                    .child(button("inner-trailing").on_press(|_: &mut S| {})),
            );
        let outer_host = col()
            .key("outer-host")
            .size(360.0, 340.0)
            .gap(8.0)
            .child(button("outer-bg").on_press(|_: &mut S| {}))
            .child(
                col().key("outer-dlg")
                    .size(320.0, 280.0)
                    .gap(8.0)
                    .role("dialog")
                    .modal(true, |_: &mut S| {})
                    .modal_scope("outer-host")
                    .child(field("outer-input", &s.outer_input, |s: &mut S| &mut s.outer_input))
                    .child(inner_host),
            );
        col().key("root").size(400.0, 400.0).child(outer_host)
    }

    let mut rt = Runtime::new(
        S {
            disabled: false,
            outer_input: TextEdit::new("outer"),
            inner_input: TextEdit::new("inner"),
        },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-input"));

    // Disabling a clicked button inside the inner scoped modal rescues onto inner-dlg, not outer-dlg.
    click(&mut rt, "inner-action");
    assert!(rt.state.disabled);
    assert!(!rt.state.outer_input.focused && !rt.state.inner_input.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-dlg"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-trailing"));
    press(&mut rt, Key::Tab);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-input"));

    // Explicit Tx::blur inside the inner scoped modal also rescues onto inner-dlg.
    rt.update(|_, tx| tx.blur());
    rt.frame(0.016);
    assert!(!rt.state.outer_input.focused && !rt.state.inner_input.focused);
    assert_eq!(focused_key(&rt).as_deref(), Some("inner-dlg"));
}

#[test]
fn modal_container_on_key_fires_on_initial_open_and_after_focus_lost() {
    #[derive(Default)]
    struct S {
        open: bool,
        disabled: bool,
        show_rm: bool,
        take_escape: bool,
        log: Vec<&'static str>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.web_focus();
        let mut root = col().key("root").size(400.0, 300.0);
        if s.open {
            let mut dlg = col()
                .key("dlg")
                .size(260.0, 180.0)
                .gap(8.0)
                .role("dialog")
                .modal(true, |s: &mut S| {
                    s.log.push("closed");
                    s.open = false;
                })
                .on_key(|s: &mut S, ev, _| match ev.key {
                    Key::Escape => {
                        s.log.push("dlg-esc");
                        s.take_escape
                    }
                    _ => false,
                })
                .child(button("act").disabled(s.disabled).on_press(|s: &mut S| s.disabled = true));
            if s.show_rm {
                dlg = dlg.child(button("rm").on_press(|s: &mut S| s.show_rm = false));
            }
            dlg = dlg.child(button("ok").on_press(|_: &mut S| {}));
            root = root.child(dlg);
        }
        root
    }
    let check_escape = |rt: &mut Runtime<S>, expected: &str, label: &str| {
        assert_eq!(focused_key(rt).as_deref(), Some(expected), "{label}");
        rt.update(|s, _| {
            s.take_escape = true;
            s.log.clear();
        });
        press(rt, Key::Escape);
        assert!(rt.state.open, "{label}: consumed Escape must block dismissal");
        assert_eq!(rt.state.log, ["dlg-esc"], "{label}");
        rt.update(|s, _| s.take_escape = false);
        press(rt, Key::Escape);
        assert!(!rt.state.open, "{label}: declined Escape must dismiss");
        assert_eq!(rt.state.log, ["dlg-esc", "dlg-esc", "closed"], "{label}");
    };
    let reopen = |rt: &mut Runtime<S>| {
        rt.update(|s, _| {
            s.open = true;
            s.disabled = false;
            s.show_rm = true;
            s.take_escape = true;
        });
        rt.frame(0.016);
    };

    let mut rt = Runtime::new(S::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    reopen(&mut rt);
    check_escape(&mut rt, "act", "initial button-only open");

    reopen(&mut rt);
    click(&mut rt, "act");
    check_escape(&mut rt, "dlg", "after disabling focused button");

    reopen(&mut rt);
    click(&mut rt, "rm");
    check_escape(&mut rt, "dlg", "after unmounting focused button");

    reopen(&mut rt);
    rt.update(|_, tx| tx.focus("ok", true));
    rt.frame(0.016);
    rt.update(|_, tx| tx.blur());
    rt.frame(0.016);
    check_escape(&mut rt, "dlg", "after Tx::blur");
}

#[test]
fn child_on_key_bubbles_to_modal_container_before_escape_modal() {
    struct S {
        open: bool,
        child_takes: bool,
        dlg_takes: bool,
        log: Vec<&'static str>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.web_focus();
        col().key("root").size(400.0, 300.0).children(s.open.then(|| {
            col().key("dlg")
                .size(240.0, 140.0)
                .role("dialog")
                .modal(true, |s: &mut S| {
                    s.log.push("closed");
                    s.open = false;
                })
                .on_key(|s: &mut S, ev, _| {
                    if ev.key == Key::Escape {
                        s.log.push("dlg");
                        return s.dlg_takes;
                    }
                    false
                })
                .child(button("child").on_key(|s: &mut S, ev, _| {
                    if ev.key == Key::Escape {
                        s.log.push("child");
                        return s.child_takes;
                    }
                    false
                }))
        }))
    }

    let mut rt = Runtime::new(
        S { open: true, child_takes: true, dlg_takes: true, log: Vec::new() },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.016);
    rt.update(|_, tx| tx.focus("child", true));
    rt.frame(0.016);

    press(&mut rt, Key::Escape);
    assert!(rt.state.open);
    assert_eq!(rt.state.log, ["child"]);

    rt.update(|s, _| {
        s.child_takes = false;
        s.log.clear();
    });
    press(&mut rt, Key::Escape);
    assert!(rt.state.open);
    assert_eq!(rt.state.log, ["child", "dlg"]);

    rt.update(|s, _| {
        s.dlg_takes = false;
        s.log.clear();
    });
    press(&mut rt, Key::Escape);
    assert!(!rt.state.open);
    assert_eq!(rt.state.log, ["child", "dlg", "closed"]);
}

#[test]
fn nested_modal_container_stops_element_keys_and_focus_local_keymap_at_boundary() {
    use crate::Keymap;

    struct S {
        scoped_exempt: bool,
        m1_open: bool,
        m2_open: bool,
        log: Vec<&'static str>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.web_focus();
        let mut root = col()
            .key("root")
            .size(500.0, 500.0)
            .on_key(|s: &mut S, _, _| { s.log.push("root-key"); false })
            .on_action_id("root.act", |s: &mut S, _| { s.log.push("root-act"); true });
        if s.scoped_exempt {
            root = root.child(col().key("pane").size(100.0, 100.0).child(button("bg")));
        }
        let m1 = s.m1_open.then(|| {
            let mut m2 = col()
                .key("m2")
                .size(200.0, 160.0)
                .role("dialog")
                .modal(true, |s: &mut S| { s.log.push("m2-closed"); s.m2_open = false; })
                .on_key(|s: &mut S, ev, _| {
                    if ev.key == Key::Enter { s.log.push("m2-enter"); }
                    if ev.key == Key::Escape { s.log.push("m2-esc"); }
                    false
                })
                .on_action_id("m2.act", |s: &mut S, _| { s.log.push("m2-act"); true });
            let mut m1 = col()
                .key("m1")
                .size(260.0, 220.0)
                .role("dialog")
                .modal(true, |s: &mut S| { s.log.push("m1-closed"); s.m1_open = false; })
                .on_key_preview(|s: &mut S, _, _| { s.log.push("m1-pre"); false })
                .on_key(|s: &mut S, _, _| { s.log.push("m1-key"); false })
                .on_action_id("m1.act", |s: &mut S, _| { s.log.push("m1-act"); true });
            if s.scoped_exempt {
                m1 = m1.modal_scope("pane");
                m2 = m2.modal_scope("pane");
            }
            m1.children(s.m2_open.then_some(m2))
        });
        if s.scoped_exempt {
            root.child(
                col().key("exempt")
                    .size(300.0, 300.0)
                    .modal_exempt(true)
                    .on_key(|s: &mut S, _, _| { s.log.push("exempt-key"); false })
                    .on_action_id("exempt.act", |s: &mut S, _| { s.log.push("exempt-act"); true })
                    .children(m1),
            )
        } else {
            root.children(m1)
        }
    }

    for scoped_exempt in [false, true] {
        let km = Keymap::new()
            .bind("ctrl+p", "root.act")
            .bind("ctrl+e", "exempt.act")
            .bind("ctrl+o", "m1.act")
            .bind("ctrl+k", "m2.act");
        let mut rt = Runtime::new(
            S { scoped_exempt, m1_open: true, m2_open: true, log: Vec::new() },
            view,
            (500.0, 500.0),
            Env::new(true, 1.0),
        )
        .with_keymap(km);
        rt.frame(0.016);
        assert_eq!(focused_key(&rt).as_deref(), Some("m2"), "scoped_exempt={scoped_exempt}");

        press(&mut rt, Key::Enter);
        for c in ['p', 'e', 'o', 'k'] {
            rt.key(KeyEvent { key: Key::Command(c), mods: Mods { ctrl: true, ..Mods::default() } });
            rt.frame(0.016);
        }
        assert_eq!(rt.state.log, ["m2-enter", "m2-act"], "scoped_exempt={scoped_exempt}");

        press(&mut rt, Key::Escape);
        assert!(!rt.state.m2_open && rt.state.m1_open, "scoped_exempt={scoped_exempt}");
        assert_eq!(
            rt.state.log,
            ["m2-enter", "m2-act", "m2-esc", "m2-closed"],
            "scoped_exempt={scoped_exempt}",
        );
    }
}

#[test]
fn disabled_modal_container_does_not_fire_on_key() {
    struct S {
        disable_ancestor: bool,
        hits: usize,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        cx.web_focus();
        let dlg = col()
            .key("dlg")
            .size(220.0, 120.0)
            .role("dialog")
            .disabled(!s.disable_ancestor)
            .modal(true, |_: &mut S| {})
            .on_key_preview(|s: &mut S, _, _| { s.hits += 1; true })
            .on_key(|s: &mut S, _, _| { s.hits += 1; true })
            .child(button("ok"));
        col().key("root")
            .size(400.0, 300.0)
            .child(col().key("wrap").size(300.0, 200.0).disabled(s.disable_ancestor).child(dlg))
    }

    for disable_ancestor in [false, true] {
        let mut rt = Runtime::new(
            S { disable_ancestor, hits: 0 },
            view,
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.016);
        assert_eq!(focused_key(&rt).as_deref(), Some("dlg"), "disable_ancestor={disable_ancestor}");
        press(&mut rt, Key::Enter);
        press(&mut rt, Key::Escape);
        assert_eq!(rt.state.hits, 0, "disable_ancestor={disable_ancestor}");
    }
}
