//! `App::on_key_capture` and `Tx::text_focused`: a window-wide keymap hears each key before what
//! has focus, and what it leaves goes on as before.
use super::*;
use crate::{Cx, El, Env, Key, KeyEvent, Mods, TextEdit, TextStyle, col, el, text_input};

#[derive(Default)]
struct Map {
    field: TextEdit,
    log: Vec<String>,
    modal: bool,
    dismissed: u32,
    /// The keymap leaves Escape too.
    pass_escape: bool,
}

fn view(s: &Map, _: &mut Cx<Map>) -> El {
    let field = text_input(&s.field, TextStyle::new(14.0, 400.0)).key("field").size(200.0, 30.0).on_edit(|s: &mut Map| &mut s.field);
    let button = el().key("button").size(40.0, 20.0).focusable(true).on_key(|s: &mut Map, ev: &KeyEvent, _: &mut Tx| {
        s.log.push(format!("button {:?}", ev.key));
        false
    });
    let root = col().size(300.0, 200.0).child(field).child(button);
    if !s.modal {
        return root;
    }
    root.child(col().key("modal").size(100.0, 60.0).modal(false, |s: &mut Map| s.dismissed += 1).child(el().key("inside").size(20.0, 20.0).focusable(true)))
}

/// Escape and Cmd/Ctrl+P are the keymap's; it leaves the rest.
fn capture(s: &mut Map, ev: &KeyEvent, tx: &mut Tx) -> bool {
    s.log.push(format!("capture {:?} {}", ev.key, if tx.text_focused() { "in text" } else { "outside text" }));
    (ev.key == Key::Escape && !s.pass_escape) || ev.key == Key::Command('p')
}

fn runtime(modal: bool) -> Runtime<Map> {
    let mut rt = Runtime::new(Map { modal, ..Map::default() }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.hooks.on_key_capture = Some(capture);
    rt.frame(0.0);
    rt
}

fn press(rt: &mut Runtime<Map>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn focused(rt: &Runtime<Map>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn click(rt: &mut Runtime<Map>, key: &str) {
    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

#[test]
fn a_focused_field_types_what_the_keymap_leaves_and_keeps_focus_on_the_escape_it_takes() {
    let mut rt = runtime(false);
    click(&mut rt, "field");
    assert_eq!(focused(&rt).as_deref(), Some("field"));
    press(&mut rt, Key::Text("a".into()), Mods::default());
    press(&mut rt, Key::Command('p'), Mods { cmd: true, ..Mods::default() });
    press(&mut rt, Key::Escape, Mods::default());
    assert_eq!(rt.state.field.text, "a", "the left key typed; the taken chord didn't");
    assert_eq!(rt.state.log, ["capture Text(\"a\") in text", "capture Command('p') in text", "capture Escape in text"]);
    assert_eq!(focused(&rt).as_deref(), Some("field"), "the field never saw the Escape that would blur it");
}

#[test]
fn the_keymap_hears_a_key_before_a_focused_controls_handler_which_still_gets_what_it_leaves() {
    let mut rt = runtime(false);
    click(&mut rt, "button");
    press(&mut rt, Key::Down, Mods::default());
    assert_eq!(rt.state.log, ["capture Down outside text", "button Down"]);
}

#[test]
fn the_keymap_hears_escape_inside_a_modal_before_the_modal_dismisses() {
    let mut rt = runtime(true);
    click(&mut rt, "inside");
    press(&mut rt, Key::Escape, Mods::default());
    assert_eq!(rt.state.dismissed, 0, "the keymap took it");
    rt.state.pass_escape = true;
    press(&mut rt, Key::Escape, Mods::default());
    assert_eq!(rt.state.dismissed, 1, "left, it dismisses the modal as before");
}

#[test]
fn on_escape_beats_unfocused_on_key_while_on_key_capture_still_wins() {
    #[derive(Default)]
    struct Surface {
        open: bool,
        capture_takes_escape: bool,
        log: Vec<&'static str>,
    }
    fn surface_view(s: &Surface, _: &mut Cx<Surface>) -> El {
        let mut root = col().size(200.0, 200.0).child(el().key("btn").size(40.0, 20.0).focusable(true));
        if s.open {
            root = root.child(
                col().key("surface").size(80.0, 40.0).on_escape(|s: &mut Surface, _: &mut Tx| {
                    s.log.push("on_escape");
                    s.open = false;
                }),
            );
        }
        root
    }
    let mut rt = Runtime::new(
        Surface { open: true, capture_takes_escape: true, log: Vec::new() },
        surface_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.hooks.on_key_capture = Some(|s, ev, _| {
        if ev.key == Key::Escape && s.capture_takes_escape {
            s.log.push("capture");
            return true;
        }
        false
    });
    rt.on_key = Some(|s, ev, _| {
        if ev.key == Key::Escape {
            s.log.push("on_key");
            return true;
        }
        false
    });
    rt.frame(0.0);
    assert!(!rt.has_focus());

    // on_key_capture still runs before El::on_escape.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.state.open);
    assert_eq!(rt.state.log, ["capture"]);

    // Once on_key_capture declines Escape, El::on_escape handles it before unfocused on_key
    // (including held-key repeats while open).
    rt.state.capture_takes_escape = false;
    rt.repeat_key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.state.open, "a held Escape repeat is swallowed without firing on_escape or on_key");
    assert_eq!(rt.state.log, ["capture"]);

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert!(!rt.state.open, "El::on_escape closes the surface before unfocused on_key");
    assert_eq!(rt.state.log, ["capture", "on_escape"]);

    // With no open on_escape surface, Escape reaches unfocused on_key.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.log, ["capture", "on_escape", "on_key"]);
}
