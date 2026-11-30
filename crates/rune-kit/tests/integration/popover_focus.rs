use rune::{Cx, El, Env, Key, KeyEvent, Runtime};
use rune_kit::{Button, Kit, Popover, root};

#[derive(Default)]
struct State { open: bool }

fn view(s: &State, _: &mut Cx<State>) -> El {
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

fn press(rt: &mut Runtime<State>, key: Key) {
    rt.key(KeyEvent { key, mods: Default::default() });
    rt.frame(0.0);
}

#[test]
fn escape_closes_a_popover_wherever_focus_is() {
    let mut rt = Runtime::new(State::default(), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Opened by a click: focus isn't in it, and Escape still closes it.
    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("open")).unwrap().rect;
    rt.pointer_down(r[0] + 5.0, r[1] + 5.0);
    rt.pointer_up(r[0] + 5.0, r[1] + 5.0);
    rt.frame(0.0);
    assert!(rt.state.open);
    press(&mut rt, Key::Escape);
    assert!(!rt.state.open, "Escape closes a popover a click opened");
    // Opened from the keyboard: focus in it, back on the trigger after Escape.
    rt.update(|_, tx| tx.focus("open", true));
    rt.frame(0.0);
    press(&mut rt, Key::Text(" ".into()));
    assert_eq!(focused(&rt).as_deref(), Some("close"));
    press(&mut rt, Key::Escape);
    assert!(!rt.state.open, "Escape closes a popover the keys opened");
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    assert_eq!(focused(&rt).as_deref(), Some("open"));
}

#[derive(Default)]
struct Note { open: bool, note: rune::TextEdit, closed: Vec<String> }

fn note_view(s: &Note, _: &mut Cx<Note>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let field = rune::text_input(&s.note, rune::TextStyle::new(14.0, 400.0)).key("note").size(160.0, 24.0).on_edit(|s: &mut Note| &mut s.note);
    let body = Popover::new("note-pop").open(s.open)
        .trigger(Button::new("Note").on_press(|s: &mut Note| s.open = true).build(&k).key("note-button"))
        .on_close(|s: &mut Note| { s.open = false; s.closed.push(s.note.text.clone()); })
        .child(field)
        .build(&k, &mut layer);
    root(body, layer)
}

#[test]
fn escape_in_a_popovers_field_closes_the_popover_at_once() {
    let mut rt = Runtime::new(Note { open: true, ..Note::default() }, note_view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("note", true));
    rt.frame(0.0);
    for c in ["h", "i"] {
        rt.key(KeyEvent { key: Key::Text(c.into()), mods: Default::default() });
        rt.frame(0.0);
    }
    rt.key(KeyEvent { key: Key::Escape, mods: Default::default() });
    rt.frame(0.0);
    assert!(!rt.state.open, "one Escape closes it, not only the field's focus");
    assert_eq!(rt.state.closed, ["hi"], "its close callback sees the text typed");
}
