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

use crate::el;

fn key_ev(key: crate::Key) -> KeyEvent {
    KeyEvent { key, mods: Mods::default() }
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).expect("element present");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

#[derive(Default)]
struct ModalPtt {
    modal_open: bool,
    second_modal: bool,
    replace_modal: bool,
    show_ptt: bool,
    ptt_handles: bool,
    modal_handles: bool,
    root_handles: bool,
    log: Vec<(&'static str, crate::Key)>,
}

fn modal_ptt_view(s: &ModalPtt, _: &mut crate::Cx<ModalPtt>) -> El {
    let mut root = el().key("root").w_full().h_full();
    if s.root_handles {
        root = root.on_key_up(|s: &mut ModalPtt, ev, _| {
            s.log.push(("root", ev.key.clone()));
            true
        });
    }
    if s.show_ptt {
        let mut ptt = el().key("ptt").size(40.0, 40.0).focusable(true);
        if s.ptt_handles {
            ptt = ptt.on_key_up(|s: &mut ModalPtt, ev, _| {
                s.log.push(("ptt", ev.key.clone()));
                true
            });
        }
        root = root.child(ptt);
    }
    if s.modal_open && !s.replace_modal {
        let mut inner = el().key("modal_btn").size(20.0, 20.0).focusable(true);
        if s.modal_handles {
            inner = inner.on_key_up(|s: &mut ModalPtt, ev, _| {
                s.log.push(("modal", ev.key.clone()));
                true
            });
        }
        root = root.child(
            el().key("modal1")
                .absolute(50.0, 50.0)
                .size(40.0, 40.0)
                .modal(true, |_: &mut ModalPtt| {})
                .child(inner),
        );
    }
    if s.second_modal || s.replace_modal {
        root = root.child(
            el().key("modal2")
                .absolute(60.0, 60.0)
                .size(30.0, 30.0)
                .modal(true, |_: &mut ModalPtt| {})
                .child(el().key("modal2_btn").size(15.0, 15.0).focusable(true)),
        );
    }
    root
}

#[test]
fn unfocused_key_pressed_before_modal_delivers_release_to_root() {
    let mut rt = Runtime::new(
        ModalPtt { root_handles: true, ..Default::default() },
        modal_ptt_view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().active_modal().is_none());
    // Press F9 while no modal is open and nothing is focused (issue #4348 repro).
    rt.key(key_ev(crate::Key::Function(9)));
    rt.frame(0.0);
    // Open a modal without its own on_key_up handler.
    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.0);
    assert!(rt.core().active_modal().is_some(), "modal must be active");
    assert!(rt.find("modal1").is_some());
    // Release F9: window root must still observe it.
    assert!(rt.key_up(key_ev(crate::Key::Function(9))));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec![("root", crate::Key::Function(9))]);
}

#[test]
fn focused_key_pressed_before_modal_delivers_release_to_press_target_first() {
    let mut rt = Runtime::new(
        ModalPtt { show_ptt: true, ptt_handles: true, modal_handles: true, root_handles: true, ..Default::default() },
        modal_ptt_view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    click_key(&mut rt, "ptt");
    rt.key(key_ev(crate::Key::Function(9)));
    rt.frame(0.0);

    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.0);
    assert!(rt.core().active_modal().is_some());
    click_key(&mut rt, "modal_btn");

    assert!(rt.key_up(key_ev(crate::Key::Function(9))));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec![("ptt", crate::Key::Function(9))]);
}

#[test]
fn key_pressed_after_modal_opens_does_not_leak_outside_modal_scope() {
    let mut rt = Runtime::new(
        ModalPtt { modal_open: true, show_ptt: true, ptt_handles: true, root_handles: true, ..Default::default() },
        modal_ptt_view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().active_modal().is_some());

    // Press and release with focus resting on the modal itself.
    rt.key(key_ev(crate::Key::Function(9)));
    rt.frame(0.0);
    rt.key_up(key_ev(crate::Key::Function(9)));
    rt.frame(0.0);
    assert!(rt.state.log.is_empty(), "modal-scoped release must not leak to root or ptt");

    // Press and release with focus on a child inside the modal.
    click_key(&mut rt, "modal_btn");
    rt.key(key_ev(crate::Key::Text("x".into())));
    rt.frame(0.0);
    rt.key_up(key_ev(crate::Key::Text("x".into())));
    rt.frame(0.0);
    assert!(rt.state.log.is_empty(), "in-modal child release must not leak to root or ptt");
}

#[test]
fn overlapping_in_modal_key_stays_confined_while_pre_modal_key_reaches_origin() {
    let mut rt = Runtime::new(
        ModalPtt { show_ptt: true, ptt_handles: true, root_handles: true, ..Default::default() },
        modal_ptt_view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    click_key(&mut rt, "ptt");
    rt.key(key_ev(crate::Key::Function(9)));
    rt.frame(0.0);

    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.0);
    assert!(rt.core().active_modal().is_some());
    click_key(&mut rt, "modal_btn");

    // New key pressed inside the modal must NOT leak out.
    rt.key(key_ev(crate::Key::Text("x".into())));
    rt.frame(0.0);
    rt.key_up(key_ev(crate::Key::Text("x".into())));
    rt.frame(0.0);
    assert!(rt.state.log.is_empty(), "in-modal key must stay inside modal");

    // Original pre-modal F9 release still reaches ptt.
    rt.key_up(key_ev(crate::Key::Function(9)));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec![("ptt", crate::Key::Function(9))]);
}

#[test]
fn normal_modal_key_up_dispatch_inside_modal_scope_is_unchanged() {
    let mut rt = Runtime::new(
        ModalPtt { modal_open: true, modal_handles: true, root_handles: true, ..Default::default() },
        modal_ptt_view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().active_modal().is_some());
    click_key(&mut rt, "modal_btn");
    rt.key(key_ev(crate::Key::Enter));
    rt.frame(0.0);
    rt.key_up(key_ev(crate::Key::Enter));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec![("modal", crate::Key::Enter)]);
}

#[test]
fn nested_and_replaced_modals_respect_press_time_confinement() {
    // Nested: F9 pressed in modal1, modal2 opens on top -> release reaches modal1, not root.
    let mut rt = Runtime::new(
        ModalPtt { modal_open: true, modal_handles: true, root_handles: true, ..Default::default() },
        modal_ptt_view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    click_key(&mut rt, "modal_btn");
    rt.key(key_ev(crate::Key::Function(9)));
    rt.frame(0.0);

    rt.update(|s, _| s.second_modal = true);
    rt.frame(0.0);
    assert!(rt.find("modal2").is_some());
    rt.key_up(key_ev(crate::Key::Function(9)));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec![("modal", crate::Key::Function(9))]);

    // Replaced: modal1 closes while modal2 opens in its place -> release must NOT leak to root.
    let mut rt = Runtime::new(
        ModalPtt { modal_open: true, root_handles: true, ..Default::default() },
        modal_ptt_view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    click_key(&mut rt, "modal_btn");
    rt.key(key_ev(crate::Key::Function(9)));
    rt.frame(0.0);

    rt.update(|s, _| s.replace_modal = true);
    rt.frame(0.0);
    assert!(rt.find("modal1").is_none() && rt.find("modal2").is_some());
    rt.key_up(key_ev(crate::Key::Function(9)));
    rt.frame(0.0);
    assert!(rt.state.log.is_empty(), "replaced window modal must not leak release to root");
}

#[test]
fn unmounted_press_target_before_release_does_not_panic() {
    // Only the unmounted target had on_key_up: release is dropped cleanly without panic.
    let mut rt = Runtime::new(
        ModalPtt { show_ptt: true, ptt_handles: true, ..Default::default() },
        modal_ptt_view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    click_key(&mut rt, "ptt");
    rt.key(key_ev(crate::Key::Function(9)));
    rt.frame(0.0);

    rt.update(|s, _| {
        s.show_ptt = false;
        s.modal_open = true;
    });
    rt.frame(0.0);
    assert!(rt.find("ptt").is_none() && rt.find("modal1").is_some());
    assert!(!rt.route_key_up(&key_ev(crate::Key::Function(9)), &mut Tx::default()));
    rt.frame(0.0);
    assert!(rt.state.log.is_empty());

    // Target unmounts while surviving root ancestor owns on_key_up: root still receives F9.
    let mut rt = Runtime::new(
        ModalPtt { show_ptt: true, root_handles: true, ..Default::default() },
        modal_ptt_view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    click_key(&mut rt, "ptt");
    rt.key(key_ev(crate::Key::Function(9)));
    rt.frame(0.0);

    rt.update(|s, _| {
        s.show_ptt = false;
        s.modal_open = true;
    });
    rt.frame(0.0);
    assert!(rt.find("ptt").is_none() && rt.find("modal1").is_some());
    assert!(rt.key_up(key_ev(crate::Key::Function(9))));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec![("root", crate::Key::Function(9))]);
}

#[test]
fn physical_focus_lost_clears_pre_modal_pressed_keys() {
    let mut rt = Runtime::new(
        ModalPtt { show_ptt: true, ptt_handles: true, root_handles: true, ..Default::default() },
        modal_ptt_view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    click_key(&mut rt, "ptt");
    rt.key(key_ev(crate::Key::Function(9)));
    rt.frame(0.0);

    rt.physical_input(crate::PhysicalInput::FocusLost);
    rt.frame(0.0);
    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.0);
    assert!(rt.core().active_modal().is_some());
    rt.key_up(key_ev(crate::Key::Function(9)));
    rt.frame(0.0);
    assert!(rt.state.log.is_empty(), "FocusLost clears held pre-modal press origins");
}

#[test]
fn app_on_key_up_capture_observes_and_intercepts_across_modal_scope() {
    #[derive(Default)]
    struct Cap {
        modal_open: bool,
        consume: bool,
        live_only: bool,
        log: Vec<(&'static str, crate::Key, Option<String>)>,
    }

    fn cap_view(s: &Cap, _: &mut crate::Cx<Cap>) -> El {
        let mut root = el().key("root").w_full().h_full();
        if s.modal_open {
            root = root.child(
                el().key("sheet")
                    .size(60.0, 60.0)
                    .modal(true, |_: &mut Cap| {})
                    .child(
                        el().key("inside")
                            .size(20.0, 20.0)
                            .on_key_up(|s: &mut Cap, ev, tx| {
                                s.log.push(("modal", ev.key.clone(), tx.window_key().map(str::to_owned)));
                                true
                            }),
                    ),
            );
        }
        root
    }

    let spec = crate::AppSpec::new("Cap", (120.0, 120.0), Cap::default, cap_view);
    let mut rt = crate::App::new(spec)
        .on_key_up_capture(|s, ev, tx| {
            s.log.push(("capture", ev.key.clone(), tx.window_key().map(str::to_owned)));
            if s.live_only { tx.live_only(); }
            s.consume
        })
        .headless_runtime((120.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Even with zero El::on_key_up nodes mounted, on_key_up_capture opts into wants_key_up.
    assert!(rt.wants_key_up());

    // Capture sees F9 while modal is open and passes through when returning false.
    rt.update(|s, _| {
        s.modal_open = true;
        s.consume = false;
    });
    rt.frame(0.0);
    assert!(rt.core().active_modal().is_some());
    assert!(rt.key_up(key_ev(crate::Key::Function(9))));
    rt.frame(0.0);
    assert_eq!(
        rt.state.log,
        vec![
            ("capture", crate::Key::Function(9), Some("main".to_owned())),
            ("modal", crate::Key::Function(9), Some("main".to_owned())),
        ]
    );

    // Returning true consumes the release before modal elements, and honors Tx::live_only().
    rt.update(|s, _| {
        s.log.clear();
        s.consume = true;
        s.live_only = true;
    });
    rt.frame(0.0);
    let commits_before = rt.stats.commits;
    assert!(rt.key_up(key_ev(crate::Key::Function(9))));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec![("capture", crate::Key::Function(9), Some("main".to_owned()))]);
    assert_eq!(rt.stats.commits, commits_before, "live_only skips view rebuild");
}

#[test]
fn shared_window_on_key_up_capture_observes_release_under_modal() {
    #[derive(Default)]
    struct SharedCap {
        log: Vec<(crate::Key, Option<String>)>,
    }

    fn secondary_view(_: &SharedCap, _: &mut crate::Cx<SharedCap>) -> El {
        el().w_full().h_full().child(
            el().key("sheet").size(40.0, 40.0).modal(true, |_: &mut SharedCap| {}),
        )
    }

    let spec = crate::SharedWindowSpec::new("aux", "Aux", (100.0, 100.0), secondary_view)
        .on_key_up_capture(|s, ev, tx| {
            s.log.push((ev.key.clone(), tx.window_key().map(str::to_owned)));
            true
        });
    let shared = std::rc::Rc::new(crate::runtime::shared_state::SharedState::new(SharedCap::default()));
    let mut win = crate::runtime::shared_state::HostRuntime::Shared(
        crate::runtime::shared_state::shared_runtime_for_spec(
            &spec,
            std::rc::Rc::clone(&shared),
            (100.0, 100.0),
            Env::new(true, 1.0),
            std::sync::Arc::new(|| {}),
            None,
            false,
        ),
    );
    win.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    assert!(win.core().wants_key_up(), "SharedWindowSpec::on_key_up_capture opts into wants_key_up");
    assert!(win.core().active_modal().is_some());
    let mut queued = false;
    win.with_driver(&mut |core, app| { queued = core.key_up(app, key_ev(crate::Key::Function(9))); });
    assert!(queued);
    win.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    assert_eq!(shared.borrow().log, vec![(crate::Key::Function(9), Some("aux".to_owned()))]);
}

#[test]
fn physical_key_release_pairs_even_when_shift_changes_logical_key() {
    let mut rt = Runtime::new(
        ModalPtt { show_ptt: true, ptt_handles: true, root_handles: true, ..Default::default() },
        modal_ptt_view,
        (120.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    click_key(&mut rt, "ptt");
    let down = crate::PhysicalInput::Key {
        key: crate::PhysicalKeyCode::KeyA,
        mods: Mods::default(),
        pressed: true,
        repeat: false,
        text: Some("a".into()),
        consumed_mods: Mods::default(),
    };
    assert!(rt.physical_then(down, Some(key_ev(crate::Key::Text("a".into()))), None, None));
    rt.frame(0.0);

    rt.update(|s, _| s.modal_open = true);
    rt.frame(0.0);
    assert!(rt.core().active_modal().is_some());

    let shift = Mods { shift: true, ..Mods::default() };
    let up = crate::PhysicalInput::Key {
        key: crate::PhysicalKeyCode::KeyA,
        mods: shift,
        pressed: false,
        repeat: false,
        text: None,
        consumed_mods: Mods::default(),
    };
    assert!(rt.physical_then(up, Some(KeyEvent { key: crate::Key::Text("A".into()), mods: shift }), None, None));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec![("ptt", crate::Key::Text("A".into()))]);
}

#[derive(Default)]
struct SpaceReleaseApp {
    cx_default: bool, el_opt_in: bool, override_down: bool, disabled: bool, mounted: bool,
    pressed: Vec<&'static str>, pressing: Vec<bool>, escaped: usize, app_escaped: usize,
}

fn space_release_view(s: &SpaceReleaseApp, cx: &mut crate::Cx<SpaceReleaseApp>) -> El {
    if s.cx_default { cx.press_on_space_release(); }
    let mut root = col().size(200.0, 120.0).on_escape(|st: &mut SpaceReleaseApp, _| st.escaped += 1);
    if s.mounted {
        let mut a = el().key("a").role("button").size(80.0, 30.0).focusable(true).disabled(s.disabled)
            .press(crate::color::Color { r: 1.0, g: 0.0, b: 0.0, a: 0.25 })
            .press_scale(0.9).press_offset(2.0, 3.0)
            .on_pressing_change(|st: &mut SpaceReleaseApp, on, _| st.pressing.push(on))
            .on_press(|st: &mut SpaceReleaseApp| st.pressed.push("a"));
        if s.el_opt_in { a = a.press_on_space_release(); }
        if s.override_down { a = a.space_activates_on_release(false); }
        root = root.child(a);
    }
    root.child(el().key("b").role("button").size(80.0, 30.0).focusable(true).on_press(|st: &mut SpaceReleaseApp| st.pressed.push("b")))
}

fn space_ev() -> KeyEvent { key_ev(Key::Text(" ".into())) }

fn node_id_of<S: 'static>(rt: &Runtime<S>, key: &str) -> rune_motion::NodeId {
    rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap().id
}

#[test]
fn default_space_down_activation_is_unchanged_and_preserves_el_node_sizes() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain strictly 160 bytes");
    assert_eq!(std::mem::size_of::<Node>(), 136, "Node must remain strictly 136 bytes");
    assert!(el().cold.focus.is_empty(), "bare El must keep Cold<FocusSpec> empty");
    let mut rt = Runtime::new(SpaceReleaseApp { mounted: true, ..Default::default() }, space_release_view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("a", true));
    rt.frame(0.0);
    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["a"], "default Space fires on key-down");
    assert!(rt.state.pressing.is_empty() && !rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["a"], "Space key-up must not double-fire default Space-down");
}

#[test]
fn press_on_space_release_holds_press_tracks_ignores_repeats_and_fires_once_on_up() {
    use crate::runtime::motion::props::{P_PRESS, P_PRESS_OX, P_PRESS_OY, P_PRESS_SCALE};
    let mut rt = Runtime::new(SpaceReleaseApp { el_opt_in: true, mounted: true, ..Default::default() }, space_release_view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("a", true));
    rt.frame(0.0);
    let id = node_id_of(&rt, "a");
    assert!(!rt.wants_key_up());

    rt.key(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty(), "Space down must not fire on_press when opted in");
    assert_eq!(rt.state.pressing, [true]);
    assert!(rt.wants_key_up());
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(1.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE), Some(0.9));
    assert_eq!(rt.scene.store().target(id, P_PRESS_OX), Some(2.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_OY), Some(3.0));

    // Key repeats while held must not activate or re-fire on_pressing_change(true).
    rt.repeat_key(space_ev());
    rt.frame(0.0);
    rt.repeat_key(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty() && rt.state.pressing == [true]);
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(1.0));

    // Space key-up releases press tracks, delivers on_pressing_change(false), and fires once.
    assert!(rt.key_up(space_ev()));
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["a"]);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(0.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_SCALE), Some(1.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_OX), Some(0.0));
    assert_eq!(rt.scene.store().target(id, P_PRESS_OY), Some(0.0));
    assert!(!rt.wants_key_up());

    // Duplicate Space key-up after disarm does nothing.
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["a"]);
    assert_eq!(rt.state.pressing, [true, false]);
}

#[test]
fn cx_press_on_space_release_default_and_per_element_false_override() {
    let mut rt = Runtime::new(
        SpaceReleaseApp { cx_default: true, override_down: true, mounted: true, ..Default::default() },
        space_release_view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Button "b" inherits Cx::press_on_space_release().
    rt.update(|_, tx| tx.focus("b", true));
    rt.frame(0.0);
    rt.key(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty() && rt.wants_key_up());
    assert!(rt.key_up(space_ev()));
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["b"]);
    assert!(!rt.wants_key_up());

    // Button "a" overrides back to Space-down via space_activates_on_release(false).
    rt.update(|_, tx| tx.focus("a", true));
    rt.frame(0.0);
    rt.key(space_ev());
    rt.frame(0.0);
    assert_eq!(rt.state.pressed, ["b", "a"]);
    assert!(rt.state.pressing.is_empty() && !rt.wants_key_up());
}

#[test]
fn armed_space_cancels_without_firing_on_escape_focus_disable_unmount_and_window_blur() {
    use crate::runtime::motion::props::P_PRESS;
    let make = || {
        let mut rt = Runtime::new(SpaceReleaseApp { el_opt_in: true, mounted: true, ..Default::default() }, space_release_view, (200.0, 120.0), Env::new(true, 1.0));
        rt.on_key = Some(|s, ev, _| if ev.key == Key::Escape { s.app_escaped += 1; true } else { false });
        rt.window_focus(true);
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("a", true));
        rt.frame(0.0);
        rt.key(space_ev());
        rt.frame(0.0);
        assert!(rt.state.pressing == [true] && rt.wants_key_up());
        rt
    };

    // 1. Escape cancels armed Space, releases press tracks, and consumes Escape.
    let mut rt = make();
    let id = node_id_of(&rt, "a");
    rt.key(key_ev(Key::Escape));
    rt.frame(0.0);
    assert!(rt.core_mut().kbd.take_key_consumed(), "Escape must be consumed while Space is armed");
    assert_eq!((rt.state.escaped, rt.state.app_escaped), (0, 0));
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(0.0));
    assert!(!rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());

    // 2. Focus change cancels armed Space without firing on_press.
    let mut rt = make();
    let id = node_id_of(&rt, "a");
    rt.key(key_ev(Key::Tab));
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(0.0));
    assert!(!rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());

    // 3. Disabling the control cancels armed Space without firing on_press.
    let mut rt = make();
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert!(!rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());

    // 4. Unmounting the control cancels armed Space without firing on_press.
    let mut rt = make();
    rt.update(|s, _| s.mounted = false);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert!(!rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());

    // 5. Window blur (`window_focus(false)`) cancels armed Space without firing on_press.
    let mut rt = make();
    let id = node_id_of(&rt, "a");
    rt.window_focus(false);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.scene.store().target(id, P_PRESS), Some(0.0));
    assert!(!rt.wants_key_up());
    rt.key_up(space_ev());
    rt.frame(0.0);
    assert!(rt.state.pressed.is_empty());
}
