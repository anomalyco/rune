use crate::{
    Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode, Runtime, TextEdit,
    TextStyle, Tx, col, el, text_input,
};

fn ev(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods::default() }
}

fn space() -> KeyEvent {
    ev(Key::Text(" ".into()))
}

fn focus_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let key = key.to_owned();
    rt.update(move |_, tx| tx.focus(&key, true));
    rt.frame(0.0);
}

#[test]
fn menu_item_and_focused_button_preserve_supplied_physical_key_and_none_without_one() {
    #[derive(Default)]
    struct State {
        menu: Vec<Option<PhysicalKeyCode>>,
        button: Vec<Option<PhysicalKeyCode>>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col()
            .size(300.0, 200.0)
            .child(
                col()
                    .key("menu")
                    .role("menu")
                    .focus_group()
                    .child(
                        el().key("item")
                            .role("menuitem")
                            .size(100.0, 24.0)
                            .focusable(true)
                            .on_press(|s: &mut State, tx: &mut Tx| s.menu.push(tx.physical_key())),
                    ),
            )
            .child(
                el().key("btn")
                    .role("button")
                    .size(100.0, 24.0)
                    .focusable(true)
                    .press_on_return()
                    .on_press(|s: &mut State, tx: &mut Tx| s.button.push(tx.physical_key())),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    focus_key(&mut rt, "item");
    rt.key_with(ev(Key::Enter), PhysicalKeyCode::NumpadEnter, None);
    rt.key_with(space(), PhysicalKeyCode::Space, Some(' '));
    rt.key(ev(Key::Enter));
    rt.frame(0.0);

    focus_key(&mut rt, "btn");
    rt.key_with(space(), PhysicalKeyCode::Space, Some(' '));
    rt.key_with(ev(Key::Enter), PhysicalKeyCode::Enter, None);
    rt.key(space());
    rt.frame(0.0);

    assert_eq!(
        rt.state.menu,
        [Some(PhysicalKeyCode::NumpadEnter), Some(PhysicalKeyCode::Space), None]
    );
    assert_eq!(
        rt.state.button,
        [Some(PhysicalKeyCode::Space), Some(PhysicalKeyCode::Enter), None]
    );
}

#[test]
fn default_button_direct_and_delegated_from_field_without_on_submit() {
    #[derive(Default)]
    struct State {
        edit: TextEdit,
        pressed: Vec<Option<PhysicalKeyCode>>,
        changes: Vec<Option<PhysicalKeyCode>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(300.0, 200.0)
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .single_line()
                    .size(160.0, 24.0)
                    .on_edit(|s: &mut State| &mut s.edit)
                    .on_input_change(|s: &mut State, tx| s.changes.push(tx.physical_key())),
            )
            .child(
                el().key("ok")
                    .role("button")
                    .size(80.0, 24.0)
                    .focusable(true)
                    .default_button()
                    .on_press(|s: &mut State, tx: &mut Tx| s.pressed.push(tx.physical_key())),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.key_with(ev(Key::Enter), PhysicalKeyCode::Enter, None);
    rt.key_with(ev(Key::Enter), PhysicalKeyCode::NumpadEnter, None);
    rt.key(ev(Key::Enter));
    rt.frame(0.0);

    focus_key(&mut rt, "field");
    rt.key_with(ev(Key::Text("a".into())), PhysicalKeyCode::KeyA, Some('a'));
    rt.key_with(ev(Key::Enter), PhysicalKeyCode::NumpadEnter, None);
    rt.key(ev(Key::Enter));
    rt.frame(0.0);

    assert_eq!(rt.state.changes, [None]);
    assert_eq!(
        rt.state.pressed,
        [
            Some(PhysicalKeyCode::Enter),
            Some(PhysicalKeyCode::NumpadEnter),
            None,
            Some(PhysicalKeyCode::NumpadEnter),
            None,
        ]
    );
}

#[test]
fn space_release_activation_exposes_physical_key_to_on_press_and_none_to_pressing_change() {
    #[derive(Default)]
    struct State {
        pressing: Vec<(bool, Option<PhysicalKeyCode>)>,
        pressed: Vec<Option<PhysicalKeyCode>>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 120.0).child(
            el().key("btn")
                .role("button")
                .size(80.0, 28.0)
                .focusable(true)
                .press_on_space_release()
                .on_pressing_change(|s: &mut State, on, tx| {
                    s.pressing.push((on, tx.physical_key()));
                })
                .on_press(|s: &mut State, tx: &mut Tx| s.pressed.push(tx.physical_key())),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    focus_key(&mut rt, "btn");

    // Physical Space press and release: on_press sees Space; on_pressing_change always sees None.
    rt.key_with(space(), PhysicalKeyCode::Space, Some(' '));
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());
    rt.physical_key_input(
        PhysicalInput::Key {
            key: PhysicalKeyCode::Space,
            mods: Mods::default(),
            pressed: false,
            repeat: false,
            text: None,
            consumed_mods: Default::default(),
        },
        space(),
        Some(' '),
    );
    rt.frame(0.0);

    // Logical Space press and release without a physical code reports None everywhere.
    rt.key(space());
    rt.frame(0.0);
    assert!(rt.key_up(space()));
    rt.frame(0.0);

    // Cancelling an armed Space hold with physical Escape reports None to on_pressing_change(false).
    rt.key_with(space(), PhysicalKeyCode::Space, Some(' '));
    rt.frame(0.0);
    rt.key_with(ev(Key::Escape), PhysicalKeyCode::Escape, None);
    rt.frame(0.0);

    assert_eq!(rt.state.pressed, [Some(PhysicalKeyCode::Space), None]);
    assert_eq!(
        rt.state.pressing,
        [
            (true, None),
            (false, None),
            (true, None),
            (false, None),
            (true, None),
            (false, None),
        ]
    );
}

#[test]
fn on_submit_single_and_multiline_forwards_physical_key_while_input_change_stays_none() {
    #[derive(Default)]
    struct State {
        single: TextEdit,
        multi: TextEdit,
        submits: Vec<(&'static str, Option<PhysicalKeyCode>)>,
        changes: Vec<Option<PhysicalKeyCode>>,
        selections: Vec<Option<PhysicalKeyCode>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(300.0, 200.0)
            .child(
                text_input(&s.single, style)
                    .key("single")
                    .single_line()
                    .size(180.0, 24.0)
                    .on_edit(|s: &mut State| &mut s.single)
                    .on_input_change(|s: &mut State, tx| s.changes.push(tx.physical_key()))
                    .on_input_selection(|s: &mut State, tx| s.selections.push(tx.physical_key()))
                    .on_submit(|s: &mut State, tx| s.submits.push(("single", tx.physical_key()))),
            )
            .child(
                text_input(&s.multi, style)
                    .key("multi")
                    .size(180.0, 60.0)
                    .on_edit(|s: &mut State| &mut s.multi)
                    .on_input_change(|s: &mut State, tx| s.changes.push(tx.physical_key()))
                    .on_input_selection(|s: &mut State, tx| s.selections.push(tx.physical_key()))
                    .on_submit(|s: &mut State, tx| s.submits.push(("multi", tx.physical_key()))),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    focus_key(&mut rt, "single");
    rt.key_with(ev(Key::Text("a".into())), PhysicalKeyCode::KeyA, Some('a'));
    rt.key_with(ev(Key::Enter), PhysicalKeyCode::Enter, None);
    rt.key_with(ev(Key::Enter), PhysicalKeyCode::NumpadEnter, None);
    rt.key(ev(Key::Enter));
    rt.frame(0.0);

    focus_key(&mut rt, "multi");
    rt.key_with(ev(Key::Text("b".into())), PhysicalKeyCode::KeyB, Some('b'));
    let shift = Mods { shift: true, ..Mods::default() };
    rt.key_with(KeyEvent { key: Key::Enter, mods: shift }, PhysicalKeyCode::Enter, None);
    rt.key_with(ev(Key::Enter), PhysicalKeyCode::NumpadEnter, None);
    rt.key(ev(Key::Enter));
    rt.frame(0.0);

    assert_eq!(rt.state.multi.text, "b\n");
    assert_eq!(rt.state.changes, [None, None, None]);
    assert!(!rt.state.selections.is_empty());
    assert!(rt.state.selections.iter().all(Option::is_none));
    assert_eq!(
        rt.state.submits,
        [
            ("single", Some(PhysicalKeyCode::Enter)),
            ("single", Some(PhysicalKeyCode::NumpadEnter)),
            ("single", None),
            ("multi", Some(PhysicalKeyCode::NumpadEnter)),
            ("multi", None),
        ]
    );
}

#[test]
fn same_frame_a11y_click_and_pointer_click_after_physical_key_see_none() {
    #[derive(Default)]
    struct State {
        presses: Vec<Option<PhysicalKeyCode>>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 120.0).child(
            el().key("btn")
                .role("button")
                .size(100.0, 32.0)
                .focusable(true)
                .press_on_return()
                .on_press(|s: &mut State, tx: &mut Tx| s.presses.push(tx.physical_key())),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    focus_key(&mut rt, "btn");

    let btn_path = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("btn"))
        .unwrap()
        .path
        .clone();
    let (x, y) = rt.find("btn").unwrap();

    rt.key_with(ev(Key::Enter), PhysicalKeyCode::Enter, None);
    rt.core_mut().queue_a11y_press(btn_path.to_string());
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);

    assert_eq!(rt.state.presses, [Some(PhysicalKeyCode::Enter), None, None]);
}

#[test]
fn combobox_and_roving_focus_follows_forward_physical_key_without_leaking_to_group_move() {
    #[derive(Default)]
    struct State {
        combo: Vec<Option<PhysicalKeyCode>>,
        tabs: Vec<(&'static str, Option<PhysicalKeyCode>)>,
        moves: Vec<Option<PhysicalKeyCode>>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col()
            .size(300.0, 200.0)
            .child(
                el().key("combo")
                    .role("combobox")
                    .size(100.0, 24.0)
                    .focusable(true)
                    .on_press(|s: &mut State, tx: &mut Tx| s.combo.push(tx.physical_key())),
            )
            .child(
                col()
                    .key("tabs")
                    .role("tablist")
                    .focus_group()
                    .focus_follows()
                    .on_focus_group_move(|s: &mut State, _, tx: &mut Tx| {
                        s.moves.push(tx.physical_key());
                    })
                    .child(
                        el().key("t0")
                            .role("tab")
                            .size(60.0, 24.0)
                            .focusable(true)
                            .on_press(|s: &mut State, tx: &mut Tx| {
                                s.tabs.push(("t0", tx.physical_key()));
                            }),
                    )
                    .child(
                        el().key("t1")
                            .role("tab")
                            .size(60.0, 24.0)
                            .focusable(true)
                            .on_press(|s: &mut State, tx: &mut Tx| {
                                s.tabs.push(("t1", tx.physical_key()));
                            }),
                    ),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    focus_key(&mut rt, "combo");
    let alt = Mods { alt: true, ..Mods::default() };
    rt.key_with(KeyEvent { key: Key::Down, mods: alt }, PhysicalKeyCode::ArrowDown, None);
    rt.key_with(ev(Key::Up), PhysicalKeyCode::ArrowUp, None);
    rt.key(ev(Key::Down));
    rt.frame(0.0);

    focus_key(&mut rt, "t0");
    rt.key_with(ev(Key::Right), PhysicalKeyCode::ArrowRight, None);
    rt.key_with(ev(Key::Left), PhysicalKeyCode::ArrowLeft, None);
    rt.key(ev(Key::Right));
    rt.frame(0.0);

    assert_eq!(
        rt.state.combo,
        [Some(PhysicalKeyCode::ArrowDown), Some(PhysicalKeyCode::ArrowUp), None]
    );
    assert_eq!(
        rt.state.tabs,
        [
            ("t1", Some(PhysicalKeyCode::ArrowRight)),
            ("t0", Some(PhysicalKeyCode::ArrowLeft)),
            ("t1", None),
        ]
    );
    assert_eq!(rt.state.moves, [None, None, None]);
}
