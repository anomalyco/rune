use super::*;
use crate::{Env, Ime, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode as Code, TextEdit, TextStyle, col, text_input};

fn focus(path: &str) -> impl FnOnce() -> Option<String> + '_ { move || Some(path.to_owned()) }

fn text_key(s: &str) -> Key { Key::Text(s.into()) }

#[test]
fn a_release_goes_to_where_its_key_went_down_until_the_last_key_is_up() {
    let mut k = KeyReleases::default();
    let ka = text_key("a");
    let kb = text_key("b");
    k.down(false, false, false, Some(Code::KeyA), Some(&ka), focus("a"));
    k.down(false, false, true, Some(Code::KeyA), Some(&ka), focus("b"));
    k.down(false, false, false, Some(Code::KeyB), Some(&kb), focus("b"));
    assert!(!k.eat(false, Some(Code::KeyA), Some(&ka)));
    assert_eq!(k.route(Some(Code::KeyA), Some(&ka)), Some("a".into()), "repeat does not overwrite press focus");
    assert!(!k.eat(false, Some(Code::KeyB), Some(&kb)));
    assert_eq!(k.route(Some(Code::KeyB), Some(&kb)), Some("b".into()));
    assert_eq!(k.route(Some(Code::KeyA), Some(&ka)), None, "both keys are up: nothing is held");
}

#[test]
fn ime_consumed_and_unheld_releases_during_composition_are_eaten() {
    let mut k = KeyReleases::default();
    k.down(true, true, false, Some(Code::Enter), Some(&Key::Enter), focus("a"));
    k.down(true, true, false, Some(Code::Escape), Some(&Key::Escape), focus("a"));
    assert!(k.eat(true, Some(Code::Enter), Some(&Key::Enter)));
    assert!(k.eat(true, Some(Code::Escape), Some(&Key::Escape)));
    // Unheld key whose key-down was swallowed by the platform IME during active preedit.
    let kn = text_key("n");
    assert!(k.eat(true, Some(Code::KeyN), Some(&kn)));
    assert_eq!(k.route(Some(Code::Enter), Some(&Key::Enter)), None, "IME keys hold nothing");
}

#[test]
fn the_key_that_ends_a_composition_comes_back_up_unheard_once() {
    let mut k = KeyReleases::default();
    // Return goes down while composing and commits it.
    k.down(true, true, false, Some(Code::Enter), Some(&Key::Enter), focus("a"));
    k.ime_took_key();
    assert!(k.eat(false, Some(Code::Enter), Some(&Key::Enter)), "its release is the input method's");
    assert!(!k.eat(false, Some(Code::Enter), Some(&Key::Enter)), "the next one isn't");
    // A commit with no tracked key-down still takes one unheld release, and no more.
    k.ime_took_key();
    let space = text_key(" ");
    assert!(k.eat(false, Some(Code::Space), Some(&space)));
    assert!(!k.eat(false, Some(Code::Space), Some(&space)));
}

#[test]
fn a_key_outside_the_composition_drops_what_it_would_have_eaten() {
    let mut k = KeyReleases::default();
    let ka = text_key("a");
    k.down(true, true, false, Some(Code::Escape), Some(&Key::Escape), focus("a"));
    k.ime_took_key();
    k.down(false, false, false, Some(Code::KeyA), Some(&ka), focus("a"));
    assert!(!k.eat(false, Some(Code::KeyA), Some(&ka)));
    assert_eq!(k.route(Some(Code::KeyA), Some(&ka)), Some("a".into()));
    assert!(!k.eat(false, Some(Code::Escape), Some(&Key::Escape)), "stale IME key cleared by normal press");
}

#[test]
fn unrouted_physical_release_cleans_up_matched_key_without_dropping_other_held_keys() {
    let mut k = KeyReleases::default();
    k.down(false, false, false, Some(Code::F9), Some(&Key::Function(9)), focus("ptt"));
    k.down(true, true, false, Some(Code::KeyA), None, focus("field"));
    k.release_unrouted(true, Some(Code::KeyA), None);
    let ka = text_key("a");
    assert!(!k.eat(false, Some(Code::KeyA), Some(&ka)), "already released unrouted IME key");
    assert!(!k.eat(true, Some(Code::F9), Some(&Key::Function(9))), "unrelated held key stays tracked");
    assert_eq!(k.route(Some(Code::F9), Some(&Key::Function(9))), Some("ptt".into()));
}

#[test]
fn physical_code_matches_held_and_ime_keys_across_logical_case_changes() {
    let mut k = KeyReleases::default();
    let lower = text_key("a");
    let upper = text_key("A");
    k.down(false, false, false, Some(Code::KeyA), Some(&lower), focus("field"));
    k.ime_took_key();
    // Shift pressed mid-hold changes logical key from "a" to "A", physical code still matches.
    assert!(!k.eat(true, Some(Code::KeyA), Some(&upper)));
    assert_eq!(k.route(Some(Code::KeyA), Some(&upper)), Some("field".into()));
}

#[test]
fn physical_only_press_outside_composition_does_not_register_as_held_non_ime_key() {
    let mut k = KeyReleases::default();
    // Simulates Win32 VK_PROCESSKEY (no logical key) arriving right before Ime::Preedit("n").
    k.down(false, false, false, Some(Code::KeyN), None, focus("field"));
    k.ime_took_key();
    let kn = text_key("n");
    assert!(k.eat(true, Some(Code::KeyN), Some(&kn)), "composition-starting VK_PROCESSKEY release is eaten");
}

#[test]
fn losing_the_window_forgets_everything() {
    let mut k = KeyReleases::default();
    let ka = text_key("a");
    k.down(false, false, false, Some(Code::KeyA), Some(&ka), focus("a"));
    k.ime_took_key();
    k.lost();
    assert!(!k.eat(false, Some(Code::KeyA), Some(&ka)));
    assert_eq!(k.route(Some(Code::KeyA), Some(&ka)), None);
}

#[test]
fn clearing_ime_eat_releases_suppression_without_dropping_held_focus() {
    let mut k = KeyReleases::default();
    let ka = text_key("a");
    k.down(false, false, false, Some(Code::KeyA), Some(&ka), focus("a"));
    k.down(true, true, false, Some(Code::Enter), Some(&Key::Enter), focus("a"));
    k.ime_took_key();
    k.clear_ime_eat();
    assert!(!k.eat(false, Some(Code::Enter), Some(&Key::Enter)));
    assert!(!k.eat(false, Some(Code::KeyA), Some(&ka)));
    assert_eq!(k.route(Some(Code::KeyA), Some(&ka)), Some("a".into()));
}

#[derive(Default)]
struct ImeApp {
    edit: TextEdit,
    downs: Vec<Key>,
    ups: Vec<Key>,
    ancestor_ups: Vec<Key>,
    swallow_physical_release: bool,
}

fn ime_view(s: &ImeApp, _: &mut crate::Cx<ImeApp>) -> El {
    col()
        .key("root")
        .size(240.0, 80.0)
        .on_key_up(|s: &mut ImeApp, ev, _| {
            s.ancestor_ups.push(ev.key.clone());
            true
        })
        .child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("field")
                .label("Field")
                .size(200.0, 40.0)
                .on_edit(|s: &mut ImeApp| &mut s.edit)
                .on_physical_input(|s: &mut ImeApp, ev, _| {
                    s.swallow_physical_release && matches!(ev, PhysicalInput::Key { pressed: false, .. })
                })
                .on_input_key(|s: &mut ImeApp, ev, _| {
                    s.downs.push(ev.key.clone());
                    matches!(ev.key, Key::Function(_) | Key::PageDown)
                })
                .on_key_up(|s: &mut ImeApp, ev, _| {
                    s.ups.push(ev.key.clone());
                    false // bubble to ancestor too so both focused and ancestor handlers are checked
                }),
        )
}

fn focused_ime_runtime() -> Runtime<ImeApp> {
    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(ImeApp { edit, ..Default::default() }, ime_view, (240.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn phys_key(rt: &mut Runtime<ImeApp>, code: Code, key: Option<Key>, pressed: bool) {
    let ev = PhysicalInput::Key {
        key: code,
        mods: Mods::default(),
        pressed,
        repeat: false,
        text: None,
        consumed_mods: Default::default(),
    };
    let logical = key.map(|key| KeyEvent { key, mods: Mods::default() });
    rt.physical_then(ev, logical, None, None);
    rt.frame(0.0);
}

#[test]
fn held_f9_pressed_before_ime_preedit_delivers_key_up_during_active_preedit() {
    // Physical host path (e.g. desktop winit / web).
    let mut rt = focused_ime_runtime();
    phys_key(&mut rt, Code::F9, Some(Key::Function(9)), true);
    rt.ime(Ime::Preedit("ni".into(), Some((0, 2)), Vec::new()));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.preedit(), Some(("ni", Some((0, 2)))));

    phys_key(&mut rt, Code::F9, Some(Key::Function(9)), false);
    assert_eq!(rt.state.ups, [Key::Function(9)], "field on_key_up receives F9 release during preedit");
    assert_eq!(rt.state.ancestor_ups, [Key::Function(9)], "ancestor on_key_up receives F9 release during preedit");

    // Releasing the IME-composed key ('i', whose key-down was swallowed by the OS) is still eaten.
    phys_key(&mut rt, Code::KeyI, Some(text_key("i")), false);
    assert_eq!(rt.state.ups, [Key::Function(9)]);

    // Logical-only path (`Runtime::key` / `Runtime::key_up` fast path at rest).
    rt.state.ups.clear();
    rt.state.ancestor_ups.clear();
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Function(9), mods: Mods::default() });
    rt.frame(0.0);
    rt.ime(Ime::Preedit("ni".into(), Some((0, 2)), Vec::new()));
    rt.frame(0.0);
    assert!(rt.key_up(KeyEvent { key: Key::Function(9), mods: Mods::default() }));
    rt.frame(0.0);
    assert_eq!(rt.state.ups, [Key::Function(9)]);
    assert_eq!(rt.state.ancestor_ups, [Key::Function(9)]);
}

#[test]
fn unrelated_non_ime_key_pressed_during_preedit_delivers_key_up() {
    let mut rt = focused_ime_runtime();
    rt.ime(Ime::Preedit("ni".into(), Some((0, 2)), Vec::new()));
    rt.frame(0.0);

    // Press and release F9 and PageDown mid-composition (logical + physical paths).
    phys_key(&mut rt, Code::F9, Some(Key::Function(9)), true);
    phys_key(&mut rt, Code::F9, Some(Key::Function(9)), false);
    rt.key(KeyEvent { key: Key::PageDown, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.key_up(KeyEvent { key: Key::PageDown, mods: Mods::default() }));
    rt.frame(0.0);

    assert_eq!(rt.state.downs, [Key::Function(9), Key::PageDown]);
    assert_eq!(rt.state.ups, [Key::Function(9), Key::PageDown]);
    assert_eq!(rt.state.ancestor_ups, [Key::Function(9), Key::PageDown]);

    // Still-open composition keeps eating the unheld commit key release after commit.
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.ime(Ime::Commit("你".into()));
    rt.frame(0.0);
    phys_key(&mut rt, Code::Space, Some(text_key(" ")), false);
    assert_eq!(rt.state.edit.text, "你");
    assert_eq!(rt.state.ups, [Key::Function(9), Key::PageDown]);
}

#[test]
fn ime_consumed_keys_during_preedit_still_have_key_up_eaten_while_held_f9_delivers() {
    let mut rt = focused_ime_runtime();
    phys_key(&mut rt, Code::F9, Some(Key::Function(9)), true);
    rt.ime(Ime::Preedit("ni".into(), Some((0, 2)), Vec::new()));
    rt.frame(0.0);

    // Enter, Escape, and suppressed physical-only key (VK_PROCESSKEY) during preedit belong to IME.
    phys_key(&mut rt, Code::KeyN, None, true);
    phys_key(&mut rt, Code::Enter, Some(Key::Enter), true);
    phys_key(&mut rt, Code::Escape, Some(Key::Escape), true);
    assert_eq!(rt.state.downs, [Key::Function(9)], "Enter and Escape stay shielded from on_key");

    // Releasing F9 before the IME keys delivers F9 without consuming IME suppression.
    phys_key(&mut rt, Code::F9, Some(Key::Function(9)), false);
    assert_eq!(rt.state.ups, [Key::Function(9)]);

    // All three IME-consumed keys are suppressed on release (even after composition commits).
    rt.ime(Ime::Commit("你".into()));
    rt.frame(0.0);
    phys_key(&mut rt, Code::KeyN, Some(text_key("n")), false);
    phys_key(&mut rt, Code::Enter, Some(Key::Enter), false);
    phys_key(&mut rt, Code::Escape, Some(Key::Escape), false);
    assert_eq!(rt.state.ups, [Key::Function(9)]);
    assert_eq!(rt.state.edit.text, "你");
}

#[test]
fn preedit_cancel_commit_and_finish_reset_tracking_without_leaking_stale_eaten_keys() {
    let mut rt = focused_ime_runtime();

    // 1. Cancel with tracked Escape: Escape up is eaten once; next unrelated release is delivered.
    rt.ime(Ime::Preedit("ka".into(), Some((0, 2)), Vec::new()));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.frame(0.0);
    assert!(!rt.key_up(KeyEvent { key: Key::Escape, mods: Mods::default() }));
    assert!(rt.key_up(KeyEvent { key: Key::Function(9), mods: Mods::default() }));
    rt.frame(0.0);
    assert_eq!(rt.state.ups, [Key::Function(9)]);

    // 2. Commit with unkeyed Space while F9 is held: F9 delivers first, Space is eaten once,
    //    and subsequent release is delivered.
    rt.state.ups.clear();
    phys_key(&mut rt, Code::F9, Some(Key::Function(9)), true);
    rt.ime(Ime::Preedit("ni".into(), Some((0, 2)), Vec::new()));
    rt.frame(0.0);
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.ime(Ime::Commit("你".into()));
    rt.frame(0.0);
    phys_key(&mut rt, Code::F9, Some(Key::Function(9)), false);
    phys_key(&mut rt, Code::Space, Some(text_key(" ")), false);
    phys_key(&mut rt, Code::KeyX, Some(text_key("x")), false);
    assert_eq!(rt.state.ups, [Key::Function(9), text_key("x")]);

    // 3. Programmatic finish_composition clears pending IME suppression while keeping held F9.
    rt.state.ups.clear();
    phys_key(&mut rt, Code::F9, Some(Key::Function(9)), true);
    rt.ime(Ime::Preedit("hao".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    rt.finish_composition();
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "你hao");
    phys_key(&mut rt, Code::KeyO, Some(text_key("o")), false);
    phys_key(&mut rt, Code::F9, Some(Key::Function(9)), false);
    assert_eq!(rt.state.ups, [text_key("o"), Key::Function(9)]);

    // 4. Dropped Enter key-up after commit is cleared by the next normal key press outside IME.
    rt.state.ups.clear();
    rt.ime(Ime::Preedit("a".into(), Some((0, 1)), Vec::new()));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.0);
    rt.ime(Ime::Commit("あ".into()));
    rt.frame(0.0);
    rt.key(KeyEvent { key: text_key("z"), mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.key_up(KeyEvent { key: text_key("z"), mods: Mods::default() }));
    assert!(rt.key_up(KeyEvent { key: Key::Enter, mods: Mods::default() }));
    rt.frame(0.0);
    assert_eq!(rt.state.ups, [text_key("z"), Key::Enter]);
}

#[test]
fn physical_handler_consuming_release_clears_held_entry() {
    let mut rt = focused_ime_runtime();
    phys_key(&mut rt, Code::F9, Some(Key::Function(9)), true);
    rt.state.swallow_physical_release = true;
    phys_key(&mut rt, Code::F9, Some(Key::Function(9)), false);
    rt.state.swallow_physical_release = false;
    assert!(rt.state.ups.is_empty());

    // Subsequent unheld F9 release during preedit is treated as unheld IME release, not stale hold.
    rt.ime(Ime::Preedit("ni".into(), Some((0, 2)), Vec::new()));
    rt.frame(0.0);
    phys_key(&mut rt, Code::F9, Some(Key::Function(9)), false);
    assert!(rt.state.ups.is_empty());
}
