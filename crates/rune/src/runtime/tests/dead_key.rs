use super::*;
use crate::{Chord, Ime, Key, KeyEvent, KeyPlatform, Mods, PhysicalKeyCode, TextEdit, TextStyle, text_input};

#[derive(Default)]
struct State {
    field: TextEdit,
    caret: bool,
    hits: usize,
    ime_log: Vec<Ime>,
}

fn field_view(s: &State, _: &mut Cx<State>) -> El {
    col().size(300.0, 200.0).children([
        text_input(&s.field, TextStyle::new(14.0, 400.0))
            .key("field")
            .size(200.0, 30.0)
            .on_edit(|s: &mut State| &mut s.field),
        el()
            .key("page")
            .size(300.0, 100.0)
            .children(s.caret.then(|| el().key("caret").absolute(40.0, 20.0).size(2.0, 18.0).ime_cursor())),
    ])
}

fn alt_mods() -> Mods {
    Mods { alt: true, ..Mods::default() }
}

fn preedit(s: &str) -> Ime {
    Ime::Preedit(s.to_owned(), Some((0, s.len())), Vec::new())
}

#[test]
fn claimed_option_dead_key_runs_handler_once_drops_preedit_and_requests_ime_reset() {
    let mut rt = Runtime::new(State::default(), field_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_key_platform(KeyPlatform::Mac);
    rt.on_key = Some(|s, ev, tx| {
        if Chord::parse("alt+n").is_ok_and(|c| c.matches_tx(ev, tx)) {
            s.hits += 1;
            return true;
        }
        false
    });
    rt.frame(0.0);
    let (x, y) = rt.find("field").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.core_mut().edit.ime_reset = false;

    rt.dead_key(
        KeyEvent { key: Key::Dead('˜'), mods: alt_mods() },
        PhysicalKeyCode::KeyN,
        Some('n'),
        preedit("˜"),
    );
    rt.frame(0.0);

    assert_eq!(rt.state.hits, 1);
    assert_eq!(rt.state.field.text, "");
    assert_eq!(rt.focused_preedit(), None);
    assert!(rt.core().edit.ime_reset, "claiming a dead key must request an IME reset");

    // Next key types normally.
    rt.key(KeyEvent::from(Key::Text("a".into())));
    rt.frame(0.0);
    assert_eq!(rt.state.field.text, "a");
}

#[test]
fn unclaimed_option_dead_key_composes_in_text_input() {
    let mut rt = Runtime::new(State::default(), field_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_key_platform(KeyPlatform::Mac);
    rt.on_key = Some(|s, ev, tx| {
        if Chord::parse("alt+n").is_ok_and(|c| c.matches_tx(ev, tx)) {
            s.hits += 1;
            return true;
        }
        false
    });
    rt.frame(0.0);
    let (x, y) = rt.find("field").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.core_mut().edit.ime_reset = false;

    rt.dead_key(
        KeyEvent { key: Key::Dead('´'), mods: alt_mods() },
        PhysicalKeyCode::KeyE,
        Some('e'),
        preedit("´"),
    );
    rt.frame(0.0);

    assert_eq!(rt.state.hits, 0);
    assert!(!rt.core().edit.ime_reset);
    assert_eq!(rt.focused_preedit().map(|(s, _)| s), Some("´"));

    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.ime(Ime::Commit("é".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.field.text, "é");
    assert_eq!(rt.focused_preedit(), None);
}

#[test]
fn unclaimed_option_dead_key_composes_in_ime_cursor_element() {
    let mut rt = Runtime::new(State { caret: true, ..Default::default() }, field_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_key_platform(KeyPlatform::Mac);
    rt.hooks.on_ime = Some(|s, ev, _| {
        s.ime_log.push(ev.clone());
        true
    });
    rt.on_key = Some(|s, ev, tx| {
        if Chord::parse("alt+n").is_ok_and(|c| c.matches_tx(ev, tx)) {
            s.hits += 1;
            return true;
        }
        false
    });
    rt.frame(0.0);
    rt.core_mut().edit.ime_reset = false;

    rt.dead_key(
        KeyEvent { key: Key::Dead('´'), mods: alt_mods() },
        PhysicalKeyCode::KeyE,
        Some('e'),
        preedit("´"),
    );
    rt.frame(0.0);

    assert_eq!(rt.state.hits, 0);
    assert!(!rt.core().edit.ime_reset);
    assert_eq!(rt.state.ime_log, vec![preedit("´")]);

    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.ime(Ime::Commit("é".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.ime_log.last(), Some(&Ime::Commit("é".into())));
}

#[test]
fn dead_key_while_already_composing_stays_with_input_method() {
    let mut rt = Runtime::new(State::default(), field_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_key_platform(KeyPlatform::Mac);
    rt.on_key = Some(|s, ev, tx| {
        if Chord::parse("alt+n").is_ok_and(|c| c.matches_tx(ev, tx)) {
            s.hits += 1;
            return true;
        }
        false
    });
    rt.frame(0.0);
    let (x, y) = rt.find("field").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);

    rt.ime(preedit("´"));
    rt.frame(0.0);
    rt.core_mut().edit.ime_reset = false;

    rt.dead_key(
        KeyEvent { key: Key::Dead('˜'), mods: alt_mods() },
        PhysicalKeyCode::KeyN,
        Some('n'),
        preedit("˜"),
    );
    rt.frame(0.0);

    assert_eq!(rt.state.hits, 0);
    assert!(!rt.core().edit.ime_reset);
    assert_eq!(rt.focused_preedit().map(|(s, _)| s), Some("˜"));
}

#[test]
fn chord_matches_dead_key_by_unmodified_base_character() {
    let ev = KeyEvent { key: Key::Dead('´'), mods: alt_mods() };
    let alt_e = Chord::parse("alt+e").unwrap();
    let alt_n = Chord::parse("alt+n").unwrap();
    assert!(alt_e.matches_with(&ev, Some('e'), Some(PhysicalKeyCode::KeyE), None, KeyPlatform::Mac));
    assert!(!alt_n.matches_with(&ev, Some('e'), Some(PhysicalKeyCode::KeyE), None, KeyPlatform::Mac));
    assert!(!alt_e.matches_on(&ev, KeyPlatform::Mac));

    // Backtick dead key matches `alt+` ` by base character, and tilde dead key on N does not match `alt+~`.
    let tilde = KeyEvent { key: Key::Dead('~'), mods: alt_mods() };
    assert!(alt_n.matches_with(&tilde, Some('n'), Some(PhysicalKeyCode::KeyN), None, KeyPlatform::Mac));
    assert!(!Chord::parse("alt+~").unwrap().matches_with(&tilde, Some('n'), Some(PhysicalKeyCode::KeyN), None, KeyPlatform::Mac));
}
