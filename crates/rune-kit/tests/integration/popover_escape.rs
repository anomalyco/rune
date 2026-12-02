use rune::{Cx, El, Env, Key, KeyEvent, Runtime};
use rune_kit::{Button, Kit, Popover, root};

#[derive(Default)]
struct State { open: bool }

fn view(s: &State, _: &mut Cx<State>) -> El {
    let k = escaping();
    let mut layer = Vec::new();
    let trigger = Button::new("Open").on_press(|s: &mut State| s.open = true).build(&k).key("open");
    let body = Popover::new("details").trigger(trigger).open(s.open)
        .on_close(|s: &mut State| s.open = false)
        .child(Button::new("Close").on_press(|s: &mut State| s.open = false).build(&k).key("close"))
        .build(&k, &mut layer);
    root(body, layer)
}

/// A kit whose popovers close on Escape (`Kit::popover_escape`).
fn escaping() -> Kit {
    let mut k = Kit::neutral(true);
    k.popover_escape = true;
    k
}

fn focused(rt: &Runtime<State>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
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
    // Opened from the keyboard with focus moved inside: back on the trigger after Escape.
    rt.update(|_, tx| tx.focus("open", true));
    rt.frame(0.0);
    press(&mut rt, Key::Text(" ".into()));
    assert!(rt.state.open);
    rt.update(|_, tx| tx.focus("close", true));
    rt.frame(0.0);
    assert_eq!(focused(&rt).as_deref(), Some("close"));
    press(&mut rt, Key::Escape);
    assert!(!rt.state.open, "Escape closes a popover with focus inside");
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    assert_eq!(focused(&rt).as_deref(), Some("open"));
}

#[derive(Default)]
struct Note { open: bool, note: rune::TextEdit, closed: Vec<String> }

fn note_view(s: &Note, _: &mut Cx<Note>) -> El {
    let k = escaping();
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

#[derive(Default)]
struct Search { open: bool, query: rune::TextEdit, cleared: usize }

fn search_view(s: &Search, _: &mut Cx<Search>) -> El {
    let k = escaping();
    let mut layer = Vec::new();
    // The field's own Escape (clearing a search) comes before the popover's.
    let field = rune::text_input(&s.query, rune::TextStyle::new(14.0, 400.0)).key("query").size(160.0, 24.0)
        .on_edit(|s: &mut Search| &mut s.query)
        .on_input_key(|s: &mut Search, ev: &KeyEvent, _: &mut rune::Tx| {
            if ev.key != Key::Escape || s.cleared > 0 { return false; }
            s.cleared += 1;
            true
        });
    let body = Popover::new("search-pop").open(s.open)
        .trigger(Button::new("Search").on_press(|s: &mut Search| s.open = true).build(&k).key("search-button"))
        .on_close(|s: &mut Search| s.open = false)
        .child(field)
        .build(&k, &mut layer);
    root(body, layer)
}

#[test]
fn escape_a_focused_field_takes_itself_stays_in_the_popover() {
    let mut rt = Runtime::new(Search { open: true, ..Search::default() }, search_view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("query", true));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Default::default() });
    rt.frame(0.0);
    assert_eq!((rt.state.cleared, rt.state.open), (1, true), "the field took Escape; the popover stays");
    rt.key(KeyEvent { key: Key::Escape, mods: Default::default() });
    rt.frame(0.0);
    assert!(!rt.state.open, "the next Escape the field passes on closes it");
}

#[derive(Default)]
struct Modal { modal: bool, inside: bool, behind: bool }

fn modal_view(s: &Modal, _: &mut Cx<Modal>) -> El {
    let mut page = rune::col().size(400.0, 400.0);
    if s.behind {
        page = page.child(rune::col().key("behind").role("dialog").size(60.0, 60.0).on_escape(|s: &mut Modal, _: &mut rune::Tx| s.behind = false));
    }
    if s.modal {
        let mut dialog = rune::col().key("dialog").size(200.0, 200.0).modal(false, |s: &mut Modal| s.modal = false)
            .child(rune::el().key("in-dialog").focusable(true).size(20.0, 20.0));
        if s.inside {
            dialog = dialog.child(rune::col().key("inside").role("dialog").size(60.0, 60.0).on_escape(|s: &mut Modal, _: &mut rune::Tx| s.inside = false));
        }
        page = page.child(dialog);
    }
    page
}

#[test]
fn escape_closes_a_surface_inside_an_open_modal_first_and_leaves_one_behind_it() {
    let mut rt = Runtime::new(Modal { modal: true, inside: true, behind: true }, modal_view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("in-dialog", true));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Default::default() });
    rt.frame(0.0);
    assert_eq!((rt.state.inside, rt.state.modal, rt.state.behind), (false, true, true), "the surface in the modal closes first");
    rt.key(KeyEvent { key: Key::Escape, mods: Default::default() });
    rt.frame(0.0);
    assert_eq!((rt.state.modal, rt.state.behind), (false, true), "then the modal; the surface behind it waits");
}

fn default_view(s: &State, _: &mut Cx<State>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let trigger = Button::new("Open").on_press(|s: &mut State| s.open = true).build(&k).key("open");
    let body = Popover::new("details").trigger(trigger).open(s.open)
        .on_close(|s: &mut State| s.open = false)
        .child(Button::new("Close").on_press(|s: &mut State| s.open = false).build(&k).key("close"))
        .build(&k, &mut layer);
    root(body, layer)
}

/// By default Escape leaves a popover open, as it always did.
#[test]
fn by_default_escape_leaves_a_popover_open() {
    let mut rt = Runtime::new(State { open: true }, default_view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press(&mut rt, Key::Escape);
    assert!(rt.state.open);
}

#[derive(Default)]
struct WindowKeys {
    open: bool,
    popover_escape: bool,
    window_escapes: usize,
    window_other: Vec<Key>,
}

fn window_keys_view(s: &WindowKeys, _: &mut Cx<WindowKeys>) -> El {
    let mut k = Kit::neutral(true);
    k.popover_escape = s.popover_escape;
    let mut layer = Vec::new();
    let trigger = Button::new("Open").on_press(|s: &mut WindowKeys| s.open = true).build(&k).key("open");
    let body = Popover::new("details").trigger(trigger).open(s.open)
        .on_close(|s: &mut WindowKeys| s.open = false)
        .child(Button::new("Close").on_press(|s: &mut WindowKeys| s.open = false).build(&k).key("close"))
        .build(&k, &mut layer);
    root(body, layer)
}

#[test]
fn escape_closes_a_popover_before_window_on_key_when_nothing_is_focused() {
    let mut rt = Runtime::new(
        WindowKeys { open: true, popover_escape: true, ..WindowKeys::default() },
        window_keys_view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(|s, ev, _| {
        if ev.key == Key::Escape {
            s.window_escapes += 1;
            true
        } else {
            s.window_other.push(ev.key.clone());
            true
        }
    });
    rt.frame(0.0);
    assert!(!rt.has_focus());

    // Non-Escape and modified Escape still reach window on_key first when nothing is focused.
    rt.key(KeyEvent { key: Key::Tab, mods: Default::default() });
    rt.frame(0.0);
    assert!(rt.state.open);
    assert!(!rt.has_focus(), "window on_key still runs before Tab traversal");
    assert_eq!(rt.state.window_other, [Key::Tab]);

    rt.key(KeyEvent { key: Key::Escape, mods: rune::Mods { shift: true, ..Default::default() } });
    rt.frame(0.0);
    assert!(rt.state.open, "modified Escape does not dismiss on_escape");
    assert_eq!(rt.state.window_escapes, 1);

    // Unmodified Escape closes the popover instead of going to window on_key.
    rt.key(KeyEvent { key: Key::Escape, mods: Default::default() });
    rt.frame(0.0);
    assert!(!rt.state.open, "unmodified Escape closes the popover with nothing focused");
    assert_eq!(rt.state.window_escapes, 1, "window on_key does not see the Escape that closed the popover");

    // Once closed, Escape reaches window on_key as usual.
    rt.key(KeyEvent { key: Key::Escape, mods: Default::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.window_escapes, 2);
}

#[test]
fn default_kit_still_sends_unfocused_escape_to_window_on_key() {
    let mut rt = Runtime::new(
        WindowKeys { open: true, popover_escape: false, ..WindowKeys::default() },
        window_keys_view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(|s, ev, _| {
        if ev.key == Key::Escape { s.window_escapes += 1; true } else { false }
    });
    rt.frame(0.0);
    assert!(!rt.has_focus());
    rt.key(KeyEvent { key: Key::Escape, mods: Default::default() });
    rt.frame(0.0);
    assert!(rt.state.open, "default Kit keeps popover_escape off");
    assert_eq!(rt.state.window_escapes, 1);
}
