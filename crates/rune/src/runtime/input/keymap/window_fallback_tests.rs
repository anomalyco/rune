//! Clean-room unit tests for opt-in [`ActionScope::WindowFallback`] keymap dispatch across active
//! modals while preserving default focus-local modal isolation, modal-first consumption, text
//! entry, IME composition, multi-stroke sequences, and single-window boundaries (`#5882`).

use std::time::Duration;

use super::*;
use crate::{
    ActionScope, Cx, El, Env, Ime, Key, KeyBinding, KeyEvent, KeyPlatform, KeyPredicate,
    KeySequence, Keymap, Mods, TextEdit, TextStyle, col, el, text_input,
};

fn ctrl(c: char) -> KeyEvent {
    KeyEvent {
        key: Key::Command(c),
        mods: Mods { ctrl: true, ..Mods::default() },
    }
}

fn cmd(c: char) -> KeyEvent {
    KeyEvent {
        key: Key::Command(c),
        mods: Mods { cmd: true, ..Mods::default() },
    }
}

fn plain(c: char) -> KeyEvent {
    KeyEvent {
        key: Key::Text(c.to_string()),
        mods: Mods::default(),
    }
}

fn esc() -> KeyEvent {
    KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    }
}

#[test]
fn modal_text_field_allows_window_fallback_while_blocking_focus_local_root() {
    #[derive(Default)]
    struct S {
        open: bool,
        edit: TextEdit,
        fired: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(320.0, 220.0)
            .key_context("Workspace")
            .on_action_id("app.settings", |s: &mut S, _| {
                s.fired.push("app.settings");
                true
            })
            .on_action_id("app.workspace_settings", |s: &mut S, _| {
                s.fired.push("app.workspace_settings");
                true
            })
            .on_action_id("app.local_uncond", |s: &mut S, _| {
                s.fired.push("app.local_uncond");
                true
            })
            .on_action_id("app.local_ws", |s: &mut S, _| {
                s.fired.push("app.local_ws");
                true
            })
            .child(el().key("bg").size(80.0, 30.0).focusable(true).autofocus())
            .children(s.open.then(|| {
                col()
                    .key("drawer")
                    .size(260.0, 160.0)
                    .key_context("Modal")
                    .modal(true, |s: &mut S| s.open = false)
                    .child(
                        text_input(&s.edit, TextStyle::new(14.0, 400.0))
                            .key("drawer_input")
                            .size(220.0, 32.0)
                            .autofocus()
                            .on_edit(|s: &mut S| &mut s.edit),
                    )
            }))
    }

    let km = Keymap::new()
        .with_binding(
            KeyBinding::new(KeySequence::new("mod+comma"), "app.settings")
                .scope(ActionScope::WindowFallback),
        )
        .with_binding(
            KeyBinding::new(KeySequence::new("mod+."), "app.workspace_settings")
                .when(KeyPredicate::new("Workspace"))
                .scope(ActionScope::WindowFallback),
        )
        .bind("mod+p", "app.local_uncond")
        .bind_when("mod+o", "Workspace", "app.local_ws");

    let mut rt = Runtime::new(S { open: true, ..Default::default() }, view, (320.0, 220.0), Env::new(true, 1.0))
        .with_keymap(km);
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    // Ordinary modal isolation remains intact for context and FocusLocal queries.
    assert!(rt.active_key_context().has_tag("Modal"));
    assert!(!rt.active_key_context().has_tag("Workspace"));
    assert!(!rt.is_action_available("app.local_ws"));

    // Opt-in WindowFallback bindings reach the window root across the active modal (both
    // unconditional and Workspace-guarded), dispatched once each.
    rt.key(ctrl(','));
    rt.key(ctrl('.'));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["app.settings", "app.workspace_settings"]);

    // Default FocusLocal root bindings (both unconditional and Workspace-guarded) stay blocked.
    rt.state.fired.clear();
    rt.key(ctrl('p'));
    rt.key(ctrl('o'));
    rt.frame(0.0);
    assert!(
        rt.state.fired.is_empty(),
        "FocusLocal root bindings must remain blocked while modal has focus"
    );

    // Closing the modal restores FocusLocal root actions while WindowFallback keeps working.
    rt.update(|s, _| s.open = false);
    rt.frame(0.0);
    rt.key(ctrl('p'));
    rt.key(ctrl('o'));
    rt.key(ctrl(','));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["app.local_uncond", "app.local_ws", "app.settings"]);
}

#[test]
fn modal_local_binding_and_handlers_consume_first_at_most_once() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        modal_takes_local: bool,
        input_takes_key: bool,
        modal_takes_shared: bool,
        fired: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(320.0, 220.0)
            .key_context("Workspace")
            .on_action_id("app.settings", |s: &mut S, _| {
                s.fired.push("root.settings");
                true
            })
            .on_action_id("app.shared", |s: &mut S, _| {
                s.fired.push("root.shared");
                true
            })
            .on_action_id("app.unbound_in_modal", |s: &mut S, _| {
                s.fired.push("root.unbound_in_modal");
                true
            })
            .child(
                col()
                    .key("modal")
                    .size(260.0, 160.0)
                    .key_context("Modal")
                    .modal(true, |_: &mut S| {})
                    .on_action_id("modal.settings", |s: &mut S, _| {
                        s.fired.push("modal.settings");
                        s.modal_takes_local
                    })
                    .on_action_id("app.shared", |s: &mut S, _| {
                        s.fired.push("modal.shared");
                        s.modal_takes_shared
                    })
                    .child(
                        text_input(&s.edit, TextStyle::new(14.0, 400.0))
                            .key("field")
                            .size(220.0, 32.0)
                            .autofocus()
                            .on_edit(|s: &mut S| &mut s.edit)
                            .on_input_key(|s: &mut S, ev, _| {
                                if s.input_takes_key && ev.key == Key::Command(',') && ev.mods.ctrl {
                                    s.fired.push("input.key");
                                    true
                                } else {
                                    false
                                }
                            }),
                    ),
            )
    }

    let km = Keymap::new()
        .bind_when("ctrl+comma", "Modal", "modal.settings")
        .with_binding(
            KeyBinding::new(KeySequence::new("ctrl+comma"), "app.settings")
                .scope(ActionScope::WindowFallback),
        )
        .with_binding(
            KeyBinding::new(KeySequence::new("ctrl+;"), "app.shared")
                .scope(ActionScope::WindowFallback),
        )
        .with_binding(
            KeyBinding::new(KeySequence::new("ctrl+/"), "app.unbound_in_modal")
                .scope(ActionScope::WindowFallback),
        )
        .unbind_when("ctrl+/", "Modal");

    let mut rt = Runtime::new(
        S {
            modal_takes_local: true,
            input_takes_key: false,
            modal_takes_shared: true,
            ..Default::default()
        },
        view,
        (320.0, 220.0),
        Env::new(true, 1.0),
    )
    .with_keymap(km);
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    // 1. Modal FocusLocal binding shadows WindowFallback on the same chord (at-most-once).
    rt.key(ctrl(','));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["modal.settings"]);

    // 2. When modal FocusLocal declines, focused input's on_input_key gets next refusal.
    rt.state.fired.clear();
    rt.state.modal_takes_local = false;
    rt.state.input_takes_key = true;
    rt.key(ctrl(','));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["modal.settings", "input.key"]);

    // 3. When both modal FocusLocal and on_input_key decline, WindowFallback fires on root once.
    rt.state.fired.clear();
    rt.state.input_takes_key = false;
    rt.key(ctrl(','));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["modal.settings", "root.settings"]);

    // 4. Shared action ID bubbles innermost-to-root: modal consumes first, root never fires.
    rt.state.fired.clear();
    rt.key(ctrl(';'));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["modal.shared"]);

    // 5. Explicit higher-precedence unbind in Modal suppresses WindowFallback cleanly.
    rt.state.fired.clear();
    rt.key(ctrl('/'));
    rt.frame(0.0);
    assert!(rt.state.fired.is_empty());
}

#[test]
fn modal_text_typing_and_ime_composition_are_never_stolen_by_window_fallback() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        fired: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(320.0, 220.0)
            .key_context("Workspace")
            .on_action_id("app.alpha", |s: &mut S, _| {
                s.fired.push("alpha");
                true
            })
            .on_action_id("app.go_settings", |s: &mut S, _| {
                s.fired.push("go_settings");
                true
            })
            .on_action_id("app.select_all", |s: &mut S, _| {
                s.fired.push("select_all");
                true
            })
            .on_action_id("app.settings", |s: &mut S, _| {
                s.fired.push("settings");
                true
            })
            .child(
                col()
                    .key("modal")
                    .size(260.0, 160.0)
                    .key_context("Modal")
                    .modal(true, |_: &mut S| {})
                    .child(
                        text_input(&s.edit, TextStyle::new(14.0, 400.0))
                            .key("field")
                            .size(220.0, 32.0)
                            .autofocus()
                            .on_edit(|s: &mut S| &mut s.edit),
                    ),
            )
    }

    let km = Keymap::new()
        .with_binding(KeyBinding::new(KeySequence::new("a"), "app.alpha").scope(ActionScope::WindowFallback))
        .with_binding(KeyBinding::new(KeySequence::new("g s"), "app.go_settings").scope(ActionScope::WindowFallback))
        .with_binding(KeyBinding::new(KeySequence::new("ctrl+a"), "app.select_all").scope(ActionScope::WindowFallback))
        .with_binding(KeyBinding::new(KeySequence::new("ctrl+comma"), "app.settings").scope(ActionScope::WindowFallback));

    let mut rt = Runtime::new(S::default(), view, (320.0, 220.0), Env::new(true, 1.0)).with_keymap(km);
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    // Plain typing keys (including bare single-key and multi-stroke WindowFallback prefixes) go to
    // the focused text field without firing or entering a pending chord sequence.
    rt.key(plain('a'));
    rt.key(plain('g'));
    rt.key(plain('s'));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "ags");
    assert!(rt.state.fired.is_empty());
    assert!(rt.pending_key_sequence().is_none());

    // Text-field editing chords (Ctrl+A select all) stay with TextEdit, never stolen by fallback.
    rt.key(ctrl('a'));
    rt.frame(0.0);
    assert!(rt.state.fired.is_empty());
    assert_eq!(rt.state.edit.selected(), "ags");

    // Active IME composition suppresses WindowFallback shortcuts until composition ends.
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    rt.key(ctrl(','));
    rt.frame(0.0);
    assert!(rt.state.fired.is_empty(), "WindowFallback must not fire during IME composition");

    rt.ime(Ime::Commit("か".into()));
    rt.frame(0.0);
    rt.key(ctrl(','));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["settings"]);
}

#[test]
fn window_fallback_multi_stroke_sequence_completes_cancels_mismatches_and_yields_to_local_chord() {
    #[derive(Default)]
    struct S {
        open: bool,
        edit: TextEdit,
        fired: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(320.0, 220.0)
            .key_context("Workspace")
            .on_action_id("app.settings_chord", |s: &mut S, _| {
                s.fired.push("app.settings_chord");
                true
            })
            .on_action_id("app.j_fallback", |s: &mut S, _| {
                s.fired.push("app.j_fallback");
                true
            })
            .children(s.open.then(|| {
                col()
                    .key("modal")
                    .size(260.0, 160.0)
                    .key_context("Modal")
                    .modal(true, |s: &mut S| s.open = false)
                    .on_action_id("modal.j_local", |s: &mut S, _| {
                        s.fired.push("modal.j_local");
                        true
                    })
                    .child(
                        text_input(&s.edit, TextStyle::new(14.0, 400.0))
                            .key("field")
                            .size(220.0, 32.0)
                            .autofocus()
                            .on_edit(|s: &mut S| &mut s.edit),
                    )
            }))
    }

    let km = Keymap::new()
        .chord_timeout(Duration::from_millis(500))
        .with_binding(
            KeyBinding::new(KeySequence::new("ctrl+k s"), "app.settings_chord")
                .when(KeyPredicate::new("Workspace"))
                .scope(ActionScope::WindowFallback),
        )
        .bind_when("ctrl+j m", "Modal", "modal.j_local")
        .with_binding(
            KeyBinding::new(KeySequence::new("ctrl+j s"), "app.j_fallback")
                .scope(ActionScope::WindowFallback),
        );

    let mut rt = Runtime::new(S { open: true, ..Default::default() }, view, (320.0, 220.0), Env::new(true, 1.0))
        .with_keymap(km);
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    // 1. Multi-stroke WindowFallback chord completes cleanly (even with bare letter second stroke).
    rt.key(ctrl('k'));
    rt.frame(0.0);
    assert_eq!(rt.pending_key_sequence().unwrap().to_string(), "ctrl+k");
    assert_eq!(rt.wake_deadline(), Some(0.5));
    assert!(rt.state.fired.is_empty());

    rt.key(plain('s'));
    rt.frame(0.2);
    assert_eq!(rt.state.fired, vec!["app.settings_chord"]);
    assert!(rt.pending_key_sequence().is_none());
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(rt.state.edit.text, "", "completed chord stroke must not leak into text field");

    // 2. Mismatch after WindowFallback prefix flushes cleanly and routes the mismatched key to text.
    rt.state.fired.clear();
    rt.key(ctrl('k'));
    rt.frame(0.0);
    rt.key(plain('x'));
    rt.frame(0.1);
    assert!(rt.state.fired.is_empty());
    assert!(rt.pending_key_sequence().is_none());
    assert_eq!(rt.state.edit.text, "x");

    // 3. Local multi-stroke sequence takes priority over WindowFallback sharing the same prefix.
    rt.key(ctrl('j'));
    rt.frame(0.0);
    assert_eq!(rt.pending_key_sequence().unwrap().to_string(), "ctrl+j");
    rt.key(plain('m'));
    rt.frame(0.1);
    assert_eq!(rt.state.fired, vec!["modal.j_local"]);

    rt.state.fired.clear();
    rt.key(ctrl('j'));
    rt.frame(0.0);
    rt.key(plain('s'));
    rt.frame(0.1);
    assert!(rt.state.fired.is_empty(), "active modal sequence must not fall back to WindowFallback");
    assert_eq!(rt.state.edit.text, "xs");

    // 4. Timeout on a pending WindowFallback prefix with a shorter exact WindowFallback binding
    // dispatches the shorter WindowFallback action on the logical clock.
    rt.set_keymap(
        Keymap::new()
            .chord_timeout(Duration::from_millis(400))
            .with_binding(
                KeyBinding::new(KeySequence::new("ctrl+k"), "app.j_fallback")
                    .scope(ActionScope::WindowFallback),
            )
            .with_binding(
                KeyBinding::new(KeySequence::new("ctrl+k s"), "app.settings_chord")
                    .scope(ActionScope::WindowFallback),
            ),
    );
    rt.state.fired.clear();
    rt.key(ctrl('k'));
    rt.frame(0.0);
    assert!(rt.pending_key_sequence().is_some());
    rt.frame(0.5);
    assert!(rt.pending_key_sequence().is_none());
    assert_eq!(rt.state.fired, vec!["app.j_fallback"]);

    // 5. Escape cancels a pending WindowFallback sequence first without dismissing the modal;
    // the next Escape dismisses the modal normally.
    rt.key(ctrl('k'));
    rt.frame(0.0);
    assert!(rt.pending_key_sequence().is_some());
    rt.key(esc());
    rt.frame(0.0);
    assert!(rt.pending_key_sequence().is_none());
    assert!(rt.state.open, "first Escape must only cancel the pending chord");

    rt.key(esc());
    rt.frame(0.0);
    assert!(!rt.state.open, "second Escape must dismiss the modal");
}

#[test]
fn window_fallback_is_isolated_per_window_and_respects_mac_emacs_text_keys() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        fired: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(320.0, 220.0)
            .key_context("Workspace")
            .on_action_id("app.settings", |s: &mut S, _| {
                s.fired.push("settings");
                true
            })
            .on_action_id("app.kill_override", |s: &mut S, _| {
                s.fired.push("kill_override");
                true
            })
            .child(
                col()
                    .key("modal")
                    .size(260.0, 160.0)
                    .modal(true, |_: &mut S| {})
                    .child(
                        text_input(&s.edit, TextStyle::new(14.0, 400.0))
                            .key("field")
                            .size(220.0, 32.0)
                            .autofocus()
                            .on_edit(|s: &mut S| &mut s.edit),
                    ),
            )
    }

    let km_with_fallback = Keymap::new()
        .with_binding(
            KeyBinding::new(KeySequence::new("mod+comma"), "app.settings")
                .scope(ActionScope::WindowFallback),
        )
        .with_binding(
            KeyBinding::new(KeySequence::new("ctrl+k"), "app.kill_override")
                .scope(ActionScope::WindowFallback),
        );
    let km_local_only = Keymap::new().bind("mod+comma", "app.settings");

    let mut win_a = Runtime::new(
        S { edit: TextEdit::new("hello"), fired: Vec::new() },
        view,
        (320.0, 220.0),
        Env::new(true, 1.0),
    )
    .with_keymap(km_with_fallback);
    win_a.set_key_platform(KeyPlatform::Mac);
    win_a.frame(0.0);
    win_a.state.edit.set_caret(0);
    win_a.frame(0.0);

    let mut win_b = Runtime::new(S::default(), view, (320.0, 220.0), Env::new(true, 1.0))
        .with_keymap(km_local_only);
    win_b.set_key_platform(KeyPlatform::Mac);
    win_b.frame(0.0);

    // Window B (without WindowFallback) never fires its own or Window A's handler.
    win_b.key(cmd(','));
    win_b.frame(0.0);
    assert!(win_b.state.fired.is_empty());
    assert!(win_a.state.fired.is_empty());

    // On macOS, Cmd+, fires WindowFallback in Window A, while Ctrl+K stays Emacs kill-line in the
    // modal text field instead of firing WindowFallback.
    win_a.key(cmd(','));
    win_a.key(ctrl('k'));
    win_a.frame(0.0);
    assert_eq!(win_a.state.fired, vec!["settings"]);
    assert_eq!(win_a.state.edit.text, "", "Mac Ctrl+K must kill line in the modal text field");
    assert!(win_b.state.fired.is_empty());
}

#[test]
fn declining_modal_action_handler_is_not_reinvoked_during_window_fallback() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        fired: Vec<&'static str>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(320.0, 220.0)
            .key_context("Workspace")
            .on_action_id("app.shared", |s: &mut S, _| { s.fired.push("root.shared"); true })
            .on_action_id("app.other", |s: &mut S, _| { s.fired.push("root.other"); true })
            .child(
                col()
                    .key("modal")
                    .size(260.0, 160.0)
                    .key_context("Modal")
                    .modal(true, |_: &mut S| {})
                    .on_action_id("app.shared", |s: &mut S, _| { s.fired.push("modal.shared"); false })
                    .child(
                        text_input(&s.edit, TextStyle::new(14.0, 400.0))
                            .key("field")
                            .size(220.0, 32.0)
                            .autofocus()
                            .on_edit(|s: &mut S| &mut s.edit),
                    ),
            )
    }

    // 1. Same chord + action ID bound in both FocusLocal and WindowFallback: declining modal
    // handler runs once during FocusLocal and is skipped when WindowFallback bubbles to root.
    let km = Keymap::new()
        .bind_when("ctrl+comma", "Modal", "app.shared")
        .with_binding(KeyBinding::new(KeySequence::new("ctrl+comma"), "app.shared").scope(ActionScope::WindowFallback));
    let mut rt = Runtime::new(S::default(), view, (320.0, 220.0), Env::new(true, 1.0)).with_keymap(km);
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    rt.key(ctrl(','));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["modal.shared", "root.shared"]);

    // 2. Same chord + action ID also sharing a WindowFallback multi-stroke prefix: when the
    // prefix times out and flushes its exact WindowFallback match, modal handler still runs once.
    rt.set_keymap(
        Keymap::new()
            .chord_timeout(Duration::from_millis(400))
            .bind_when("ctrl+k", "Modal", "app.shared")
            .with_binding(KeyBinding::new(KeySequence::new("ctrl+k"), "app.shared").scope(ActionScope::WindowFallback))
            .with_binding(KeyBinding::new(KeySequence::new("ctrl+k s"), "app.other").scope(ActionScope::WindowFallback)),
    );
    rt.state.fired.clear();
    rt.key(ctrl('k'));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["modal.shared"]);
    assert!(rt.pending_key_sequence().is_some());
    rt.frame(0.5);
    assert!(rt.pending_key_sequence().is_none());
    assert_eq!(rt.state.fired, vec!["modal.shared", "root.shared"]);
}

#[test]
fn window_fallback_prefix_mismatch_and_timeout_do_not_replay_local_handlers() {
    #[derive(Default)]
    struct S {
        edit: TextEdit,
        input_ctrl_k: usize,
        layer_ctrl_k: usize,
        modal_on_key_ctrl_k: usize,
        app_ctrl_k: usize,
        fired: Vec<&'static str>,
    }

    fn is_ctrl_k(ev: &KeyEvent) -> bool { ev.key == Key::Command('k') && ev.mods.ctrl }

    fn app_key(s: &mut S, ev: &KeyEvent, _: &mut Tx) -> bool {
        if is_ctrl_k(ev) { s.app_ctrl_k += 1; true } else { false }
    }

    fn input_view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(320.0, 220.0)
            .key_context("Workspace")
            .on_action_id("app.chord", |s: &mut S, _| { s.fired.push("app.chord"); true })
            .on_action_id("app.deep", |s: &mut S, _| { s.fired.push("app.deep"); true })
            .child(
                col()
                    .key("modal")
                    .size(260.0, 160.0)
                    .key_context("Modal")
                    .modal(true, |_: &mut S| {})
                    .key_layer(|s: &mut S, ev, _| { if is_ctrl_k(ev) { s.layer_ctrl_k += 1; } false })
                    .child(
                        text_input(&s.edit, TextStyle::new(14.0, 400.0))
                            .key("field")
                            .size(220.0, 32.0)
                            .autofocus()
                            .on_edit(|s: &mut S| &mut s.edit)
                            .on_input_key(|s: &mut S, ev, _| { if is_ctrl_k(ev) { s.input_ctrl_k += 1; } false }),
                    ),
            )
    }

    fn elem_view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(320.0, 220.0)
            .key_context("Workspace")
            .on_action_id("app.chord", |s: &mut S, _| { s.fired.push("app.chord"); true })
            .child(
                col()
                    .key("modal")
                    .size(260.0, 160.0)
                    .key_context("Modal")
                    .modal(true, |_: &mut S| {})
                    .on_key(|s: &mut S, ev, _| { if is_ctrl_k(ev) { s.modal_on_key_ctrl_k += 1; } false })
                    .child(el().key("item").size(120.0, 32.0).focusable(true).autofocus()),
            )
    }

    let km = Keymap::new()
        .chord_timeout(Duration::from_millis(400))
        .with_binding(KeyBinding::new(KeySequence::new("ctrl+k s"), "app.chord").scope(ActionScope::WindowFallback))
        .with_binding(KeyBinding::new(KeySequence::new("ctrl+k g s"), "app.deep").scope(ActionScope::WindowFallback));

    let mut rt = Runtime::new(S::default(), input_view, (320.0, 220.0), Env::new(true, 1.0)).with_keymap(km.clone());
    rt.on_key = Some(app_key);
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    // 1. Mismatch after WindowFallback prefix: local input/key_layer handlers run once, post-fallback App::on_key once.
    rt.key(ctrl('k'));
    rt.frame(0.0);
    assert_eq!((rt.state.input_ctrl_k, rt.state.layer_ctrl_k, rt.state.app_ctrl_k), (1, 1, 0));
    rt.key(plain('x'));
    rt.frame(0.1);
    assert!(rt.pending_key_sequence().is_none());
    assert_eq!((rt.state.input_ctrl_k, rt.state.layer_ctrl_k, rt.state.app_ctrl_k), (1, 1, 1));
    assert_eq!(rt.state.edit.text, "x");

    // 2. Timeout after WindowFallback prefix: local handlers still run once, App::on_key once.
    (rt.state.input_ctrl_k, rt.state.layer_ctrl_k, rt.state.app_ctrl_k) = (0, 0, 0);
    rt.key(ctrl('k'));
    rt.frame(0.0);
    assert_eq!((rt.state.input_ctrl_k, rt.state.layer_ctrl_k, rt.state.app_ctrl_k), (1, 1, 0));
    rt.frame(0.5);
    assert!(rt.pending_key_sequence().is_none());
    assert_eq!((rt.state.input_ctrl_k, rt.state.layer_ctrl_k, rt.state.app_ctrl_k), (1, 1, 1));

    // 3. 3-stroke WindowFallback mismatch: stroke 0 skips local re-dispatch while continuation
    // stroke 1 ('g', buffered before local handlers ran) still replays into the text field.
    (rt.state.input_ctrl_k, rt.state.layer_ctrl_k, rt.state.app_ctrl_k) = (0, 0, 0);
    rt.key(ctrl('k'));
    rt.frame(0.0);
    rt.key(plain('g'));
    rt.frame(0.1);
    assert_eq!(rt.pending_key_sequence().unwrap().to_string(), "ctrl+k g");
    rt.key(plain('z'));
    rt.frame(0.1);
    assert!(rt.pending_key_sequence().is_none());
    assert_eq!((rt.state.input_ctrl_k, rt.state.layer_ctrl_k, rt.state.app_ctrl_k), (1, 1, 1));
    assert_eq!(rt.state.edit.text, "xgz");
    assert!(rt.state.fired.is_empty());

    // 4. Focused non-input element inside a modal with El::on_key: mismatch and timeout keep
    // modal El::on_key at one invocation per prefix keystroke.
    let mut elem_rt = Runtime::new(S::default(), elem_view, (320.0, 220.0), Env::new(true, 1.0)).with_keymap(km);
    elem_rt.on_key = Some(app_key);
    elem_rt.set_key_platform(KeyPlatform::Linux);
    elem_rt.frame(0.0);

    elem_rt.key(ctrl('k'));
    elem_rt.frame(0.0);
    assert_eq!((elem_rt.state.modal_on_key_ctrl_k, elem_rt.state.app_ctrl_k), (1, 0));
    elem_rt.key(plain('x'));
    elem_rt.frame(0.1);
    assert_eq!((elem_rt.state.modal_on_key_ctrl_k, elem_rt.state.app_ctrl_k), (1, 1));

    (elem_rt.state.modal_on_key_ctrl_k, elem_rt.state.app_ctrl_k) = (0, 0);
    elem_rt.key(ctrl('k'));
    elem_rt.frame(0.0);
    elem_rt.frame(0.5);
    assert_eq!((elem_rt.state.modal_on_key_ctrl_k, elem_rt.state.app_ctrl_k), (1, 1));
}
