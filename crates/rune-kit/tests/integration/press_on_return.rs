use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, text};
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

fn send_key(rt: &mut Runtime<State>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    for _ in 0..5 {
        rt.frame(0.016);
    }
}

fn focused_key(rt: &Runtime<State>) -> Option<String> {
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
