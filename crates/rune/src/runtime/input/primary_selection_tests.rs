use crate::{ClipboardContent, Cx, El, Env, PointerButton, Runtime, ScrollSpec, TextEdit, TextStyle, col, el, row, text_input};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing element {key}")).rect
}

fn path_of<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing element {key}")).path
}

fn linux_middle_click<S: 'static>(rt: &mut Runtime<S>, x: f32, y: f32) {
    {
        let (core, mut app) = rt.split_mut();
        core.button_down_with_primary(&mut app, x, y, PointerButton::Middle, true);
    }
    rt.button_up(x, y, PointerButton::Middle);
    rt.frame(1.0 / 60.0);
}

/// What another app asking for the primary selection now gets: the text built from what the
/// runtime claimed since the last call, or `None` when it claimed nothing (or there's no text).
fn primary_text<S: 'static>(rt: &mut Runtime<S>) -> Option<String> {
    if !std::mem::take(&mut rt.core_mut().edit.primary.claim) { return None; }
    rt.core_mut().edit.primary.wanted = true;
    let (core, mut app) = rt.split_mut();
    core.serve_primary(&mut app);
    core.edit.primary.served.take().filter(|t| !t.is_empty())
}

#[test]
fn middle_click_on_textbox_wrapper_padding_focuses_queues_paste_and_stops_ancestors() {
    struct State {
        a: TextEdit,
        b: TextEdit,
        middle_presses: usize,
        button_presses: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().gap(12.0).padding(8.0)
            .child(
                row().key("middle-ancestor").w_full().padding(4.0)
                    .on_middle_press(|s: &mut State| s.middle_presses += 1)
                    .child(
                        row().key("box-a").role("textbox").w(260.0).h(44.0).px(20.0).py(10.0)
                            .child(text_input(&s.a, style()).single_line().key("input-a").w(180.0).on_edit(|s: &mut State| &mut s.a)),
                    ),
            )
            .child(
                row().key("button-ancestor").w_full().padding(4.0)
                    .pointer_buttons([PointerButton::Middle])
                    .on_press(|s: &mut State| s.button_presses += 1)
                    .child(
                        row().key("box-b").role("textbox").w(260.0).h(44.0).px(20.0).py(10.0)
                            .child(text_input(&s.b, style()).single_line().key("input-b").w(180.0).on_edit(|s: &mut State| &mut s.b)),
                    ),
            )
    }

    let mut rt = Runtime::new(
        State { a: TextEdit::new("hello"), b: TextEdit::new("world"), middle_presses: 0, button_presses: 0 },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Middle-clicking the left padding of box-a focuses input-a at start, queues paste, and blocks on_middle_press.
    let box_a = rect_of(&rt, "box-a");
    let input_a_path = path_of(&rt, "input-a");
    linux_middle_click(&mut rt, box_a[0] + 4.0, box_a[1] + box_a[3] * 0.5);
    assert!(rt.state.a.focused, "middle-clicking wrapper left padding must focus inner input");
    assert_eq!(rt.state.a.range(), (0, 0), "left padding places caret at start");
    assert_eq!(rt.state.middle_presses, 0, "ancestor on_middle_press must not fire");
    let queued = rt.core_mut().edit.primary.paste.take();
    assert_eq!(queued.as_deref(), Some(input_a_path.as_str()), "primary paste must target the resolved inner input");

    // Delivering the queued primary selection pastes at the caret placed by the middle click.
    rt.paste_result(queued, ClipboardContent::new("say "));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.a.text, "say hello");

    // Middle-clicking the right padding of box-b focuses input-b at end and blocks pointer_buttons([Middle]).
    let box_b = rect_of(&rt, "box-b");
    let input_b_path = path_of(&rt, "input-b");
    linux_middle_click(&mut rt, box_b[0] + box_b[2] - 4.0, box_b[1] + box_b[3] * 0.5);
    assert!(rt.state.b.focused, "middle-clicking wrapper right padding must focus inner input");
    assert_eq!(rt.state.b.range(), (5, 5), "right padding places caret at end");
    assert_eq!(rt.state.button_presses, 0, "ancestor pointer_buttons([Middle]) handler must not fire");
    assert_eq!(rt.core_mut().edit.primary.paste.take().as_deref(), Some(input_b_path.as_str()));
}

#[test]
fn middle_click_on_textbox_wrapper_padding_does_not_start_autoscroll() {
    struct State { edit: TextEdit }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().key("scroller").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false })
            .child(
                col().w_full().h(1000.0).padding(12.0)
                    .child(
                        row().key("box").role("textbox").w(240.0).h(44.0).px(20.0).py(10.0)
                            .child(text_input(&s.edit, style()).single_line().key("input").w(160.0).on_edit(|s: &mut State| &mut s.edit)),
                    ),
            )
    }

    let mut rt = Runtime::new(State { edit: TextEdit::new("notes") }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let scroller_id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("scroller")).unwrap().id;
    let box_r = rect_of(&rt, "box");
    let input_path = path_of(&rt, "input");

    {
        let (core, mut app) = rt.split_mut();
        core.button_down_with_primary(&mut app, box_r[0] + 4.0, box_r[1] + 4.0, PointerButton::Middle, true);
    }
    rt.pointer_move(box_r[0] + 4.0, box_r[1] + 120.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.button_up(box_r[0] + 4.0, box_r[1] + 120.0, PointerButton::Middle);
    rt.frame(1.0 / 60.0);

    assert!(rt.core().autoscroll_cursor().is_none(), "middle-clicking wrapper padding must not start autoscroll");
    assert_eq!(rt.scroll.scrolls[&scroller_id].offset, 0.0, "scroll viewport must stay at 0");
    assert!(rt.state.edit.focused);
    assert_eq!(rt.core_mut().edit.primary.paste.take().as_deref(), Some(input_path.as_str()));
}

#[test]
fn secure_textbox_wrapper_never_takes_or_gives_primary_selection() {
    struct State {
        masked: TextEdit,
        revealed: TextEdit,
        wrapped_secure: TextEdit,
        plain: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().gap(8.0).padding(8.0)
            .child(
                row().key("masked-box").role("textbox").w(240.0).h(40.0).px(16.0).py(8.0)
                    .child(text_input(&s.masked, style()).single_line().key("masked").w(160.0).on_edit(|s: &mut State| &mut s.masked)),
            )
            .child(
                row().key("revealed-box").role("textbox").w(240.0).h(40.0).px(16.0).py(8.0)
                    .child(text_input(&s.revealed, style()).single_line().key("revealed").w(160.0).on_edit(|s: &mut State| &mut s.revealed)),
            )
            .child(
                row().key("secure-wrap").role("textbox").secure().w(240.0).h(40.0).px(16.0).py(8.0)
                    .child(text_input(&s.wrapped_secure, style()).single_line().key("wrapped").w(160.0).on_edit(|s: &mut State| &mut s.wrapped_secure)),
            )
            .child(
                row().key("plain-box").role("textbox").w(240.0).h(40.0).px(16.0).py(8.0)
                    .child(text_input(&s.plain, style()).single_line().key("plain").w(160.0).on_edit(|s: &mut State| &mut s.plain)),
            )
    }

    let mut rt = Runtime::new(
        State {
            masked: TextEdit::new("hunter2").secure(),
            revealed: TextEdit::new("topsecret").secure().revealed(true),
            wrapped_secure: TextEdit::new("wrappedpw"),
            plain: TextEdit::new("public"),
        },
        view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // None of the secure wrappers accept primary paste on padding or input middle-click.
    for (box_key, inp_key) in [("masked-box", "masked"), ("revealed-box", "revealed"), ("secure-wrap", "wrapped")] {
        let br = rect_of(&rt, box_key);
        let ir = rect_of(&rt, inp_key);
        for (x, y) in [(br[0] + 4.0, br[1] + 4.0), (ir[0] + 10.0, ir[1] + ir[3] * 0.5)] {
            linux_middle_click(&mut rt, x, y);
            assert!(rt.core().edit.primary.paste.is_none(), "{box_key} must never queue primary paste");
        }
    }
    assert!(!rt.state.masked.focused && !rt.state.revealed.focused && !rt.state.wrapped_secure.focused);

    // Selecting text inside any secure field never publishes it to the primary selection.
    let note_release = |rt: &mut Runtime<State>| {
        rt.core_mut().primary_released();
        let (core, mut app) = rt.split_mut();
        core.note_primary_selection(&mut app);
    };
    for (box_key, select_fn) in [
        ("masked-box", (|s: &mut State| s.masked.set_selection(0, s.masked.text.len())) as fn(&mut State)),
        ("revealed-box", |s: &mut State| s.revealed.set_selection(0, s.revealed.text.len())),
        ("secure-wrap", |s: &mut State| s.wrapped_secure.set_selection(0, s.wrapped_secure.text.len())),
    ] {
        let br = rect_of(&rt, box_key);
        rt.pointer_down(br[0] + 4.0, br[1] + 4.0);
        rt.pointer_up(br[0] + 4.0, br[1] + 4.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| select_fn(s));
        rt.frame(1.0 / 60.0);
        note_release(&mut rt);
        assert!(!rt.core().edit.primary.claim, "{box_key} must never write to primary selection");
    }

    // By contrast, selecting in the plain field writes to primary selection, and middle-clicking its padding queues paste.
    let pr = rect_of(&rt, "plain-box");
    rt.pointer_down(pr[0] + 4.0, pr[1] + 4.0);
    rt.pointer_up(pr[0] + 4.0, pr[1] + 4.0);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.plain.set_selection(0, s.plain.text.len()));
    rt.frame(1.0 / 60.0);
    note_release(&mut rt);
    assert_eq!(primary_text(&mut rt).as_deref(), Some("public"));
    linux_middle_click(&mut rt, pr[0] + 4.0, pr[1] + 4.0);
    assert_eq!(rt.core_mut().edit.primary.paste.take(), Some(path_of(&rt, "plain")));
}

#[test]
fn readonly_and_disabled_textbox_wrappers_never_paste_or_focus() {
    struct State {
        ro_plain: TextEdit,
        ro_focusable: TextEdit,
        ro_flag_input: TextEdit,
        ro_flag_wrap: TextEdit,
        disabled_kit: TextEdit,
        disabled_input: TextEdit,
        disabled_wrap: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().gap(6.0).padding(6.0)
            .child(
                row().key("ro-plain").role("textbox").w(240.0).h(32.0).px(16.0).py(6.0)
                    .child(text_input(&s.ro_plain, style()).single_line().w(160.0)),
            )
            .child(
                row().key("ro-focusable").role("textbox").w(240.0).h(32.0).px(16.0).py(6.0)
                    .child(text_input(&s.ro_focusable, style()).single_line().focusable(true).w(160.0)),
            )
            .child(
                row().key("ro-flag-input").role("textbox").w(240.0).h(32.0).px(16.0).py(6.0)
                    .child(text_input(&s.ro_flag_input, style()).single_line().key("ro-flag-input-inner").read_only(true).w(160.0).on_edit(|s: &mut State| &mut s.ro_flag_input)),
            )
            .child(
                row().key("ro-flag-wrap").role("textbox").read_only(true).w(240.0).h(32.0).px(16.0).py(6.0)
                    .child(text_input(&s.ro_flag_wrap, style()).single_line().key("ro-flag-wrap-inner").w(160.0).on_edit(|s: &mut State| &mut s.ro_flag_wrap)),
            )
            .child(
                row().key("disabled-kit").role("textbox").w(240.0).h(32.0).px(16.0).py(6.0)
                    .child(text_input(&s.disabled_kit, style()).single_line().disabled(true).w(160.0)),
            )
            .child(
                row().key("disabled-input").role("textbox").w(240.0).h(32.0).px(16.0).py(6.0)
                    .child(text_input(&s.disabled_input, style()).single_line().key("disabled-input-inner").disabled(true).w(160.0).on_edit(|s: &mut State| &mut s.disabled_input)),
            )
            .child(
                row().key("disabled-wrap").role("textbox").disabled(true).w(240.0).h(32.0).px(16.0).py(6.0)
                    .child(text_input(&s.disabled_wrap, style()).single_line().key("disabled-wrap-inner").w(160.0).on_edit(|s: &mut State| &mut s.disabled_wrap)),
            )
    }

    let mut rt = Runtime::new(
        State {
            ro_plain: TextEdit::new("a"),
            ro_focusable: TextEdit::new("b"),
            ro_flag_input: TextEdit::new("c"),
            ro_flag_wrap: TextEdit::new("d"),
            disabled_kit: TextEdit::new("e"),
            disabled_input: TextEdit::new("f"),
            disabled_wrap: TextEdit::new("g"),
        },
        view,
        (300.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    for key in [
        "ro-plain",
        "ro-focusable",
        "ro-flag-input",
        "ro-flag-input-inner",
        "ro-flag-wrap",
        "ro-flag-wrap-inner",
        "disabled-kit",
        "disabled-input",
        "disabled-input-inner",
        "disabled-wrap",
        "disabled-wrap-inner",
    ] {
        let r = rect_of(&rt, key);
        linux_middle_click(&mut rt, r[0] + 4.0, r[1] + 4.0);
        assert!(rt.core().edit.primary.paste.is_none(), "{key} must not queue primary paste");
    }
    assert!(
        !rt.state.ro_plain.focused
            && !rt.state.ro_focusable.focused
            && !rt.state.ro_flag_input.focused
            && !rt.state.ro_flag_wrap.focused
            && !rt.state.disabled_kit.focused
            && !rt.state.disabled_input.focused
            && !rt.state.disabled_wrap.focused,
        "read-only and disabled fields must not focus on middle-click"
    );
}

#[test]
fn middle_click_on_nested_button_or_ambiguous_textbox_does_not_paste() {
    struct State {
        single: TextEdit,
        first: TextEdit,
        second: TextEdit,
        btn_middle: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().gap(12.0).padding(8.0)
            .child(
                row().key("with-btn").role("textbox").w(260.0).h(40.0).px(12.0).gap(8.0)
                    .child(text_input(&s.single, style()).single_line().key("single").w(160.0).on_edit(|s: &mut State| &mut s.single))
                    .child(
                        el().key("btn").role("button").hit().size(28.0, 28.0)
                            .on_middle_press(|s: &mut State| s.btn_middle += 1),
                    ),
            )
            .child(
                row().key("ambiguous").role("textbox").w(320.0).h(44.0).px(16.0).gap(8.0)
                    .child(text_input(&s.first, style()).single_line().key("first").w(100.0).on_edit(|s: &mut State| &mut s.first))
                    .child(text_input(&s.second, style()).single_line().key("second").w(100.0).on_edit(|s: &mut State| &mut s.second)),
            )
    }

    let mut rt = Runtime::new(
        State { single: TextEdit::new("one"), first: TextEdit::new("a"), second: TextEdit::new("b"), btn_middle: 0 },
        view,
        (360.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Middle-clicking a button inside a textbox wrapper reaches the button, not primary paste.
    let btn = rect_of(&rt, "btn");
    linux_middle_click(&mut rt, btn[0] + btn[2] * 0.5, btn[1] + btn[3] * 0.5);
    assert_eq!(rt.state.btn_middle, 1, "button inside textbox keeps its own middle press");
    assert!(!rt.state.single.focused);
    assert!(rt.core().edit.primary.paste.is_none());

    // Middle-clicking padding of a wrapper with two reachable editors pastes into neither.
    let amb = rect_of(&rt, "ambiguous");
    linux_middle_click(&mut rt, amb[0] + 4.0, amb[1] + 4.0);
    assert!(!rt.state.first.focused && !rt.state.second.focused);
    assert!(rt.core().edit.primary.paste.is_none());
}


fn key_ev(key: crate::Key, mods: crate::edit::Mods) -> crate::KeyEvent {
    crate::KeyEvent { key, mods }
}

fn run_note_primary<S: 'static>(rt: &mut Runtime<S>) {
    let (core, mut app) = rt.split_mut();
    core.note_primary_selection(&mut app);
}

#[test]
fn keyboard_shift_arrows_and_ctrl_a_in_inputs_and_readonly_publish_and_coalesce() {
    struct State {
        editable: TextEdit,
        read_only: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().gap(8.0).padding(8.0)
            .child(text_input(&s.editable, style()).single_line().key("ed").w(200.0).on_edit(|s: &mut State| &mut s.editable))
            .child(text_input(&s.read_only, style()).single_line().read_only(true).key("ro").w(200.0).on_edit(|s: &mut State| &mut s.read_only))
    }

    let mut rt = Runtime::new(
        State { editable: TextEdit::new("hello world"), read_only: TextEdit::new("readonly text") },
        view,
        (300.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Focus editable input at start.
    let ed_r = rect_of(&rt, "ed");
    rt.pointer_down(ed_r[0] + 1.0, ed_r[1] + ed_r[3] * 0.5);
    rt.pointer_up(ed_r[0] + 1.0, ed_r[1] + ed_r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert!(!rt.core().edit.primary.claim);

    // Multiple Shift+Right presses in one frame coalesce into a single primary-selection claim ("hel").
    let shift = crate::edit::Mods { shift: true, ..Default::default() };
    rt.key(key_ev(crate::Key::Right, shift));
    rt.key(key_ev(crate::Key::Right, shift));
    rt.key(key_ev(crate::Key::Right, shift));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert_eq!(primary_text(&mut rt).as_deref(), Some("hel"));

    // Collapsing selection with plain Right must NOT overwrite or clear primary selection.
    rt.key(key_ev(crate::Key::Right, crate::edit::Mods::default()));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert!(!rt.core().edit.primary.claim);

    // Ctrl+A selects all and publishes to primary selection.
    let cmd = crate::edit::Mods { cmd: true, ..Default::default() };
    rt.key(key_ev(crate::Key::Command('a'), cmd));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert_eq!(primary_text(&mut rt).as_deref(), Some("hello world"));

    // Pressing Ctrl+A again while still owning the same text deduplicates (no write).
    rt.key(key_ev(crate::Key::Command('a'), cmd));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert!(!rt.core().edit.primary.claim);

    // External app takes primary selection -> primary_selection_lost() clears written hash so
    // re-selecting identical text via Ctrl+A publishes it again.
    rt.core_mut().primary_selection_lost();
    rt.key(key_ev(crate::Key::Command('a'), cmd));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert_eq!(primary_text(&mut rt).as_deref(), Some("hello world"));

    // Read-only input: click to focus, Shift+Right and Ctrl+A also publish to primary selection.
    let ro_r = rect_of(&rt, "ro");
    rt.pointer_down(ro_r[0] + 1.0, ro_r[1] + ro_r[3] * 0.5);
    rt.pointer_up(ro_r[0] + 1.0, ro_r[1] + ro_r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert!(!rt.core().edit.primary.claim, "blur/focus click must not overwrite primary selection");

    rt.key(key_ev(crate::Key::Right, shift));
    rt.key(key_ev(crate::Key::Right, shift));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert_eq!(primary_text(&mut rt).as_deref(), Some("re"));

    rt.key(key_ev(crate::Key::Command('a'), cmd));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert_eq!(primary_text(&mut rt).as_deref(), Some("readonly text"));
}

#[test]
fn keyboard_selection_in_secure_field_never_writes_primary_selection() {
    struct State {
        secret: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().padding(8.0)
            .child(text_input(&s.secret, style()).single_line().secure().key("sec").w(200.0).on_edit(|s: &mut State| &mut s.secret))
    }

    let mut rt = Runtime::new(State { secret: TextEdit::new("hunter2") }, view, (260.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let sec_r = rect_of(&rt, "sec");
    rt.pointer_down(sec_r[0] + 1.0, sec_r[1] + sec_r[3] * 0.5);
    rt.pointer_up(sec_r[0] + 1.0, sec_r[1] + sec_r[3] * 0.5);
    rt.frame(1.0 / 60.0);

    let shift = crate::edit::Mods { shift: true, ..Default::default() };
    let cmd = crate::edit::Mods { cmd: true, ..Default::default() };
    rt.key(key_ev(crate::Key::Right, shift));
    rt.key(key_ev(crate::Key::Right, shift));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert!(!rt.core().edit.primary.claim);

    rt.key(key_ev(crate::Key::Command('a'), cmd));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert!(!rt.core().edit.primary.claim);
}

#[test]
fn keyboard_selection_in_caret_browsing_and_selectable_text_publishes_to_primary() {
    struct State;
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().gap(12.0).padding(8.0)
            .child(crate::text("caret doc").selectable(true).caret_browsing(true).key("cb"))
            .child(crate::text("plain selectable").selectable(true).key("plain"))
    }

    let mut rt = Runtime::new(State, view, (320.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Click caret-browsing host at start, then Shift+Right twice -> publishes "ca".
    let cb_r = rect_of(&rt, "cb");
    rt.pointer_down(cb_r[0] + 1.0, cb_r[1] + cb_r[3] * 0.5);
    rt.pointer_up(cb_r[0] + 1.0, cb_r[1] + cb_r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert!(!rt.core().edit.primary.claim);

    let shift = crate::edit::Mods { shift: true, ..Default::default() };
    let cmd = crate::edit::Mods { cmd: true, ..Default::default() };
    rt.key(key_ev(crate::Key::Right, shift));
    rt.key(key_ev(crate::Key::Right, shift));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert_eq!(primary_text(&mut rt).as_deref(), Some("ca"));

    // Ctrl+A in caret-browsing host publishes full text.
    rt.key(key_ev(crate::Key::Command('a'), cmd));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert_eq!(primary_text(&mut rt).as_deref(), Some("caret doc"));

    // Click plain selectable text to pick it, Ctrl+A selects all and publishes to primary.
    let pl_r = rect_of(&rt, "plain");
    rt.pointer_down(pl_r[0] + 1.0, pl_r[1] + pl_r[3] * 0.5);
    rt.pointer_up(pl_r[0] + 1.0, pl_r[1] + pl_r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert!(!rt.core().edit.primary.claim);

    rt.key(key_ev(crate::Key::Command('a'), cmd));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert_eq!(primary_text(&mut rt).as_deref(), Some("plain selectable"));

    // Plain Shift+Left shrinks the active selectable text selection and updates primary selection.
    rt.key(key_ev(crate::Key::Left, shift));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert_eq!(primary_text(&mut rt).as_deref(), Some("plain selectabl"));
}

#[cfg(target_os = "linux")]
#[test]
fn an_apps_own_selection_is_read_only_when_asked_for_and_not_the_clipboard() {
    struct Doc { picked: String, reads: std::rc::Rc<std::cell::Cell<usize>> }
    fn view(_: &Doc, _: &mut Cx<Doc>) -> El { el().w_full().h_full() }
    let reads = std::rc::Rc::new(std::cell::Cell::new(0));
    let mut rt = Runtime::new(Doc { picked: "page words".into(), reads: reads.clone() }, view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.offer_primary_selection(|doc: &Doc| { doc.reads.set(doc.reads.get() + 1); doc.picked.clone() }));
    rt.frame(1.0 / 60.0);
    assert!(rt.core().edit.primary.claim, "the selection is taken");
    assert_eq!(reads.get(), 0, "its text isn't read until something asks for it");
    assert!(rt.core().copy_request.is_none(), "the clipboard is left alone");

    // Asked for, the text is read from the app's state as it is then.
    rt.update(|doc, _| doc.picked = "more page words".into());
    assert_eq!(primary_text(&mut rt).as_deref(), Some("more page words"));
    assert_eq!(reads.get(), 1);

    // Empty text gives nothing.
    rt.update(|doc, tx| { doc.picked.clear(); tx.offer_primary_selection(|doc: &Doc| doc.picked.clone()); });
    rt.frame(1.0 / 60.0);
    assert_eq!(primary_text(&mut rt), None);
}

#[cfg(target_os = "linux")]
#[test]
fn the_click_ending_an_apps_selection_doesnt_take_the_primary_selection_back() {
    struct State { field: TextEdit }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full()
            .child(text_input(&s.field, style()).single_line().key("field").w(200.0).on_edit(|s: &mut State| &mut s.field))
            .child(el().key("canvas").w(200.0).h(40.0)
                .on_press(|_: &mut State, tx: &mut crate::Tx| tx.offer_primary_selection(|_: &State| "canvas words".to_string())))
    }
    let mut rt = Runtime::new(State { field: TextEdit::new("field words") }, view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let r = rect_of(&rt, "field");
    rt.pointer_down(r[0] + 4.0, r[1] + 4.0);
    rt.pointer_up(r[0] + 4.0, r[1] + 4.0);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.field.set_selection(0, 5));
    rt.core_mut().primary_released();
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert_eq!(primary_text(&mut rt).as_deref(), Some("field"));

    // The app offers its own selection from a press handler; the release that ends it leaves
    // the field's selection as it was, which doesn't claim again over the app's.
    let c = rect_of(&rt, "canvas");
    rt.pointer_down(c[0] + 10.0, c[1] + 10.0);
    rt.pointer_up(c[0] + 10.0, c[1] + 10.0);
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert_eq!(primary_text(&mut rt).as_deref(), Some("canvas words"));

    // A new selection in the field takes it back.
    rt.pointer_down(r[0] + 4.0, r[1] + 4.0);
    rt.pointer_up(r[0] + 4.0, r[1] + 4.0);
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.field.set_selection(0, 11));
    rt.core_mut().primary_released();
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert_eq!(primary_text(&mut rt).as_deref(), Some("field words"));
}

#[test]
fn a_request_names_its_claim_so_only_the_runtime_that_took_it_answers() {
    fn view(_: &(), _: &mut Cx<()>) -> El { el() }
    let mut rt = Runtime::new((), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.core_mut().edit.primary.source = Some(4);
    assert!(!rt.core_mut().primary_text_wanted(3), "another runtime's claim");
    assert!(!rt.core().edit.primary.wanted);
    assert!(rt.core_mut().primary_text_wanted(4));
    assert!(rt.core().edit.primary.wanted);
    // Losing the selection forgets the claim.
    rt.core_mut().primary_selection_lost();
    assert!(!rt.core_mut().primary_text_wanted(4));
}
/// What a peer asking for the primary selection gets now, whether or not anything was claimed
/// since the last call (the backend keeps the claim until another app takes it).
fn ask_primary<S: 'static>(rt: &mut Runtime<S>) -> Option<String> {
    rt.core_mut().edit.primary.claim = false;
    rt.core_mut().edit.primary.wanted = true;
    let (core, mut app) = rt.split_mut();
    core.serve_primary(&mut app);
    core.edit.primary.served.take().filter(|t| !t.is_empty())
}

struct Two { a: TextEdit, b: TextEdit }

fn two_fields(s: &Two, _: &mut Cx<Two>) -> El {
    col().w_full().h_full().gap(8.0).padding(8.0)
        .child(text_input(&s.a, style()).single_line().key("a").w(200.0).on_edit(|s: &mut Two| &mut s.a))
        .child(text_input(&s.b, style()).single_line().key("b").w(200.0).on_edit(|s: &mut Two| &mut s.b))
}

fn select_all_in<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = rect_of(rt, key);
    rt.pointer_down(r[0] + 1.0, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + 1.0, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    rt.key(key_ev(crate::Key::Command('a'), crate::edit::Mods { cmd: true, ..Default::default() }));
    rt.frame(1.0 / 60.0);
    run_note_primary(rt);
}

/// A selection collapsed (or left) before anyone pastes it still gives its text: collapsing or
/// blurring never clears the primary selection.
#[test]
fn a_selection_collapsed_before_anyone_asks_still_gives_its_text() {
    let mut rt = Runtime::new(Two { a: TextEdit::new("hello"), b: TextEdit::new("world") }, two_fields, (300.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    select_all_in(&mut rt, "a");
    assert!(rt.core().edit.primary.claim, "Ctrl+A claims the primary selection");
    rt.key(key_ev(crate::Key::Right, crate::edit::Mods::default()));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert_eq!(ask_primary(&mut rt).as_deref(), Some("hello"));
}

/// A middle click into another field pastes what was selected, though the click moved focus
/// (and the caret) before the text was asked for.
#[test]
fn a_middle_click_into_another_field_pastes_what_was_selected() {
    let mut rt = Runtime::new(Two { a: TextEdit::new("hello"), b: TextEdit::new("world") }, two_fields, (300.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    select_all_in(&mut rt, "a");
    let b = rect_of(&rt, "b");
    linux_middle_click(&mut rt, b[0] + 4.0, b[1] + b[3] * 0.5);
    assert!(rt.state.b.focused);
    assert_eq!(ask_primary(&mut rt).as_deref(), Some("hello"));
}

/// Selecting the same range again after the text changed offers the new text: the backend
/// keeps the text it was given once, so the runtime must claim again.
#[test]
fn reselecting_the_same_range_after_an_edit_claims_the_new_text() {
    let mut rt = Runtime::new(Two { a: TextEdit::new("hello"), b: TextEdit::new("world") }, two_fields, (300.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);
    select_all_in(&mut rt, "a");
    assert_eq!(primary_text(&mut rt).as_deref(), Some("hello"));
    rt.key(key_ev(crate::Key::Text("howdy".into()), crate::edit::Mods::default()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.a.text, "howdy");
    rt.key(key_ev(crate::Key::Command('a'), crate::edit::Mods { cmd: true, ..Default::default() }));
    rt.frame(1.0 / 60.0);
    run_note_primary(&mut rt);
    assert_eq!(primary_text(&mut rt).as_deref(), Some("howdy"));
}
