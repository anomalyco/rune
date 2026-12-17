use rune::a11y::Action;
use rune::{Cx, El, Env, HelpLook, Key, KeyEvent, Mods, Runtime, col, el, text};
use rune_kit::{Button, Dialog, IconButton, Kit, Popover, WindowTitlebar, root};

#[derive(Default)]
struct State {
    window_return: bool,
    btn_presses: usize,
    icon_presses: usize,
    non_focusable_presses: usize,
    header_actions: Vec<&'static str>,
    dialog_open: bool,
    dialog_close_disabled: bool,
    dialog_closes: usize,
    dialog_defaults: usize,
    popover_open: bool,
    popover_closes: usize,
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    if s.window_return {
        cx.press_on_return();
    }
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let titlebar = WindowTitlebar::from_insets(cx.chrome_insets())
        .trailing(
            IconButton::new(k.glyph.close)
                .label("Minimize")
                .on_press(|s: &mut State| s.header_actions.push("header-minimize"))
                .build(&k)
                .key("header-minimize"),
        )
        .trailing(
            IconButton::new(k.glyph.close)
                .label("Maximize")
                .on_press(|s: &mut State| s.header_actions.push("header-maximize"))
                .build(&k)
                .key("header-maximize"),
        )
        .trailing(
            IconButton::new(k.glyph.close)
                .label("Close")
                .on_press(|s: &mut State| s.header_actions.push("header-close"))
                .build(&k)
                .key("header-close"),
        )
        .build(&k);

    let pop_trigger = Button::new("Details")
        .on_press(|s: &mut State| s.popover_open = true)
        .build(&k)
        .key("popover-trigger");
    let pop = Popover::new("details")
        .title("Details")
        .trigger(pop_trigger)
        .open(s.popover_open)
        .on_close(|s: &mut State| {
            s.popover_open = false;
            s.popover_closes += 1;
        })
        .child(text("Popover body"))
        .build(&k, &mut layer);

    let body = col().w_full().h_full().gap(8.0)
        .child(titlebar)
        .child(Button::new("Save").on_press(|s: &mut State| s.btn_presses += 1).build(&k).key("kit-btn"))
        .child(IconButton::new(k.glyph.close).label("Dismiss").on_press(|s: &mut State| s.icon_presses += 1).build(&k).key("kit-icon"))
        .child(
            el().key("non-focusable").role("button").label("Click only").size(80.0, 24.0)
                .on_press(|s: &mut State| s.non_focusable_presses += 1),
        )
        .child(pop);

    Dialog::new("confirm", "Confirm")
        .open(s.dialog_open)
        .close_disabled(s.dialog_close_disabled)
        .on_close(|s: &mut State| {
            s.dialog_open = false;
            s.dialog_closes += 1;
        })
        .child(el().key("dialog-note").size(100.0, 20.0).focusable(true))
        .child(
            Button::new("Confirm")
                .on_press(|s: &mut State| s.dialog_defaults += 1)
                .build(&k)
                .key("dialog-ok")
                .default_button(),
        )
        .build(&k, &mut layer);

    root(body, layer)
}

fn send_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    for _ in 0..5 {
        rt.frame(0.016);
    }
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

#[test]
fn cx_press_on_return_activates_kit_buttons_dialog_and_popover_close() {
    let mut rt = Runtime::new(State::default(), view, (480.0, 360.0), Env::new(true, 1.0));
    rt.frame(0.016);

    // Default off: kit Button and IconButton ignore Return and activate on Space.
    rt.update(|_, tx| tx.focus("kit-btn", true));
    rt.frame(0.016);
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.btn_presses, 0);
    send_key(&mut rt, Key::Text(" ".into()));
    assert_eq!(rt.state.btn_presses, 1);

    rt.update(|_, tx| tx.focus("kit-icon", true));
    rt.frame(0.016);
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.icon_presses, 0);

    // Default off: Dialog internal close IconButton ignores Return, closes on Space.
    rt.update(|s, _| s.dialog_open = true);
    for _ in 0..5 { rt.frame(0.016); }
    rt.update(|_, tx| tx.focus("close", true));
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("close"));
    send_key(&mut rt, Key::Enter);
    assert!(rt.state.dialog_open, "without Cx::press_on_return, Return routes to default_button");
    assert_eq!(rt.state.dialog_defaults, 1);
    assert_eq!(rt.state.dialog_closes, 0);
    send_key(&mut rt, Key::Text(" ".into()));
    assert!(!rt.state.dialog_open);
    assert_eq!(rt.state.dialog_closes, 1);

    // Enable window-wide Cx::press_on_return() without Cx::web_focus().
    rt.update(|s, _| s.window_return = true);
    for _ in 0..5 { rt.frame(0.016); }

    // Kit Button, IconButton, and WindowTitlebar caption buttons activate on Return.
    rt.update(|_, tx| tx.focus("kit-btn", true));
    rt.frame(0.016);
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.btn_presses, 2);

    rt.update(|_, tx| tx.focus("kit-icon", true));
    rt.frame(0.016);
    send_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.icon_presses, 1);

    for key in ["header-minimize", "header-maximize", "header-close"] {
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.016);
        send_key(&mut rt, Key::Enter);
    }
    assert_eq!(rt.state.header_actions, ["header-minimize", "header-maximize", "header-close"]);

    // Non-focusable on_press element stays unfocusable (not converted into a web_focus Tab stop).
    rt.update(|_, tx| tx.focus("non-focusable", true));
    rt.frame(0.016);
    assert_ne!(focused_key(&rt).as_deref(), Some("non-focusable"));

    // Dialog internal close IconButton activates on Return and preempts dialog's default_button.
    rt.update(|s, _| s.dialog_open = true);
    for _ in 0..5 { rt.frame(0.016); }
    rt.update(|_, tx| tx.focus("dialog-note", true));
    rt.frame(0.016);
    send_key(&mut rt, Key::Enter);
    assert!(rt.state.dialog_open, "Return on non-pressable focused control still fires default_button");
    assert_eq!(rt.state.dialog_defaults, 2);

    rt.update(|_, tx| tx.focus("close", true));
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("close"));
    send_key(&mut rt, Key::Enter);
    assert!(!rt.state.dialog_open, "Dialog internal close button closes on Return under Cx::press_on_return");
    assert_eq!(rt.state.dialog_closes, 2);
    assert_eq!(rt.state.dialog_defaults, 2, "focused close button preempted dialog default_button");

    // Disabled Dialog close button remains unfocusable and does not close on Return.
    rt.update(|s, _| { s.dialog_open = true; s.dialog_close_disabled = true; });
    for _ in 0..5 { rt.frame(0.016); }
    rt.update(|_, tx| tx.focus("close", true));
    rt.frame(0.016);
    assert_ne!(focused_key(&rt).as_deref(), Some("close"));
    rt.update(|s, _| { s.dialog_open = false; s.dialog_close_disabled = false; });
    for _ in 0..5 { rt.frame(0.016); }

    // Popover internal close IconButton activates on Return and restores focus to trigger.
    rt.update(|s, _| s.popover_open = true);
    for _ in 0..5 { rt.frame(0.016); }
    rt.update(|_, tx| tx.focus("close", true));
    rt.frame(0.016);
    assert_eq!(focused_key(&rt).as_deref(), Some("close"));
    send_key(&mut rt, Key::Enter);
    assert!(!rt.state.popover_open, "Popover internal close button closes on Return under Cx::press_on_return");
    assert_eq!(rt.state.popover_closes, 1);
    assert_eq!(focused_key(&rt).as_deref(), Some("popover-trigger"));
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn builder_press_on_return_and_aria_disabled_on_button_and_icon_button() {
    #[derive(Default)]
    struct App {
        default_presses: usize,
        btn_default: usize,
        btn_return: usize,
        btn_return_off: usize,
        icon_default: usize,
        icon_return: usize,
        blocked: usize,
    }

    fn view(_: &App, cx: &mut Cx<App>) -> El {
        cx.help_look(HelpLook::system(true).delay(0.1).on_focus(true));
        let k = Kit::neutral(true);
        col()
            .w_full()
            .h_full()
            .padding(16.0)
            .gap(8.0)
            .child(
                Button::new("Default")
                    .on_press(|s: &mut App| s.btn_default += 1)
                    .build(&k)
                    .key("btn-default"),
            )
            .child(
                Button::new("Return")
                    .press_on_return(true)
                    .on_press(|s: &mut App| s.btn_return += 1)
                    .build(&k)
                    .key("btn-return"),
            )
            .child(
                Button::new("Return off")
                    .press_on_return(true)
                    .press_on_return(false)
                    .on_press(|s: &mut App| s.btn_return_off += 1)
                    .build(&k)
                    .key("btn-return-off"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .label("Copy default")
                    .on_press(|s: &mut App| s.icon_default += 1)
                    .build(&k)
                    .key("icon-default"),
            )
            .child(
                IconButton::new(k.glyph.copy)
                    .label("Copy return")
                    .press_on_return(true)
                    .on_press(|s: &mut App| s.icon_return += 1)
                    .build(&k)
                    .key("icon-return"),
            )
            .child(
                Button::new("Save")
                    .help("Sync in progress")
                    .aria_disabled(true)
                    .press_on_return(true)
                    .on_press(|s: &mut App| s.blocked += 1)
                    .build(&k)
                    .key("btn-aria-disabled"),
            )
            .child(
                IconButton::new(k.glyph.close)
                    .label("Close")
                    .help("Locked while running")
                    .aria_disabled(true)
                    .press_on_return(true)
                    .on_press(|s: &mut App| s.blocked += 1)
                    .build(&k)
                    .key("icon-aria-disabled"),
            )
            .child(
                Button::new("Disabled")
                    .disabled(true)
                    .press_on_return(true)
                    .on_press(|s: &mut App| s.blocked += 1)
                    .build(&k)
                    .key("btn-disabled"),
            )
            .child(
                IconButton::new(k.glyph.close)
                    .label("Disabled icon")
                    .disabled(true)
                    .press_on_return(true)
                    .on_press(|s: &mut App| s.blocked += 1)
                    .build(&k)
                    .key("icon-disabled"),
            )
            .child(
                Button::new("Confirm")
                    .on_press(|s: &mut App| s.default_presses += 1)
                    .build(&k)
                    .key("window-default")
                    .default_button(),
            )
    }

    let mut rt = Runtime::new(App::default(), view, (420.0, 480.0), Env::new(true, 1.0));
    rt.frame(0.016);

    // Without Cx::press_on_return, default and press_on_return(false) buttons route Enter to default_button.
    for key in ["btn-default", "btn-return-off", "icon-default"] {
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.016);
        send_key(&mut rt, Key::Enter);
    }
    assert_eq!((rt.state.btn_default, rt.state.btn_return_off, rt.state.icon_default), (0, 0, 0));
    assert_eq!(rt.state.default_presses, 3);

    // press_on_return(true) on Button and IconButton activates on Enter and preempts default_button.
    for key in ["btn-return", "icon-return"] {
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.016);
        send_key(&mut rt, Key::Enter);
    }
    assert_eq!((rt.state.btn_return, rt.state.icon_return), (1, 1));
    assert_eq!(rt.state.default_presses, 3, "press_on_return(true) preempts default_button");

    // Tab reaches aria_disabled Button and IconButton (exposing tooltips) and skips disabled(true) ones.
    let mut visited = Vec::new();
    for _ in 0..8 {
        send_key(&mut rt, Key::Tab);
        visited.push(focused_key(&rt).unwrap_or_default());
    }
    assert!(visited.iter().any(|k| k == "btn-aria-disabled"), "Tab visits aria_disabled Button: {visited:?}");
    assert!(visited.iter().any(|k| k == "icon-aria-disabled"), "Tab visits aria_disabled IconButton: {visited:?}");
    assert!(!visited.iter().any(|k| k == "btn-disabled"), "Tab skips disabled Button: {visited:?}");
    assert!(!visited.iter().any(|k| k == "icon-disabled"), "Tab skips disabled IconButton: {visited:?}");

    // Focusing aria_disabled buttons opens their help tooltip and ignores Space, Enter, click, and a11y click.
    for (key, tip) in [
        ("btn-aria-disabled", "Sync in progress"),
        ("icon-aria-disabled", "Locked while running"),
    ] {
        rt.pointer_move(0.0, 0.0);
        rt.update(move |_, tx| tx.focus(key, true));
        rt.frame(0.016);
        assert_eq!(focused_key(&rt).as_deref(), Some(key));
        assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some(tip));
        send_key(&mut rt, Key::Text(" ".into()));
        send_key(&mut rt, Key::Enter);
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.016);
        assert!(!rt.accessibility_action(key, Action::Click, None));
        let tree = rt.accessibility_json();
        let node = find_a11y(&tree, key).unwrap();
        let states: Vec<&str> = node["states"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_str())
            .collect();
        assert!(states.contains(&"disabled"), "{key} missing disabled state: {node}");
    }
    assert_eq!(rt.state.blocked, 0);
}
