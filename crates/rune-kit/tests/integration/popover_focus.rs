use rune::{Cx, El, Env, Key, KeyEvent, Runtime};
use rune_kit::{Button, Kit, Popover, root};

#[derive(Default)]
struct State { open: bool }

fn view(s: &State, cx: &mut Cx<State>) -> El {
    cx.focus_into_popovers();
    plain_view(s)
}

fn plain_view(s: &State) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let trigger = Button::new("Open").on_press(|s: &mut State| s.open = true).build(&k).key("open");
    let body = Popover::new("details").trigger(trigger).open(s.open)
        .on_close(|s: &mut State| s.open = false)
        .child(Button::new("Close").on_press(|s: &mut State| s.open = false).build(&k).key("close"))
        .build(&k, &mut layer);
    root(body, layer)
}

fn focused(rt: &Runtime<State>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

#[test]
fn popover_close_restores_its_trigger_before_exit_finishes() {
    let mut rt = Runtime::new(State::default(), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Space on the trigger opens it, and focus goes in (its content is last in the Tab order).
    for key in [Key::Tab, Key::Text(" ".into())] {
        rt.key(KeyEvent { key, mods: Default::default() }); rt.frame(0.0);
    }
    assert_eq!(focused(&rt).as_deref(), Some("close"));
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Default::default() }); rt.frame(0.0);
    assert!(!rt.state.open);
    assert_eq!(rt.elements().into_iter().find(|e| e.focused).unwrap().key.as_deref(), Some("open"));
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.elements().into_iter().find(|e| e.focused).unwrap().key.as_deref(), Some("open"));
}

#[test]
fn popover_a_click_opens_leaves_focus_where_the_click_put_it() {
    let mut rt = Runtime::new(State::default(), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("open")).unwrap().rect;
    rt.pointer_down(r[0] + 5.0, r[1] + 5.0);
    rt.pointer_up(r[0] + 5.0, r[1] + 5.0);
    rt.frame(0.0);
    assert!(rt.state.open);
    assert_ne!(focused(&rt).as_deref(), Some("close"));
}

fn default_view(s: &State, _: &mut Cx<State>) -> El {
    plain_view(s)
}

/// Without `Cx::focus_into_popovers`, Space on the trigger opens the popover and focus stays
/// on the trigger, as it always did.
#[test]
fn by_default_a_popover_the_keys_open_leaves_focus_on_its_trigger() {
    let mut rt = Runtime::new(State::default(), default_view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for key in [Key::Tab, Key::Text(" ".into())] {
        rt.key(KeyEvent { key, mods: Default::default() }); rt.frame(0.0);
    }
    assert!(rt.state.open);
    assert_eq!(focused(&rt).as_deref(), Some("open"));
}
