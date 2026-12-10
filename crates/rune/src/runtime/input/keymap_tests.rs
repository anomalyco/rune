//! End-to-end deterministic unit tests for the core Keymap engine (`#4408`).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use super::*;
use crate::{
    Action as KeyAction, ActionHandler, App, AppSpec, Cx, El, Env, Ime, Key, KeyBinding,
    KeyContext, KeyEvent, KeyPlatform, KeySequence, Keymap, Mods, PointerButton, TextEdit,
    TextStyle, Tx, TxHandler, WindowSpec, col, el, text_input,
};

struct SaveDoc;
impl KeyAction for SaveDoc {
    const ID: &'static str = "editor.save";
}

struct CommentLine;
impl KeyAction for CommentLine {
    const ID: &'static str = "editor.comment_line";
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent { key: Key::Command(c), mods: Mods { ctrl: true, ..Mods::default() } }
}

fn plain(c: char) -> KeyEvent {
    KeyEvent { key: Key::Text(c.to_string()), mods: Mods::default() }
}

fn esc() -> KeyEvent {
    KeyEvent { key: Key::Escape, mods: Mods::default() }
}

fn center<S: 'static>(rt: &Runtime<S>, key: &str) -> (f32, f32) {
    let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect;
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

fn click<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = center(rt, key);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

#[test]
fn el_node_and_tx_sizes_remain_within_budgets() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must stay 160 bytes");
        assert_eq!(std::mem::size_of::<Node>(), 144, "Node must stay 144 bytes");
    }
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx must stay <= 400 bytes, got {}",
        std::mem::size_of::<Tx>()
    );
}

#[test]
fn no_keymap_preserves_existing_on_key_and_avoids_tx_cold_allocation() {
    #[derive(Default)]
    struct S {
        keys: Vec<String>,
        cold_was_none: bool,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 100.0).child(
            el().key("box")
                .size(100.0, 40.0)
                .focusable(true)
                .on_key(|s: &mut S, ev, tx| {
                    s.cold_was_none = tx.cold().is_none();
                    s.keys.push(format!("{:?}", ev.key));
                    true
                }),
        )
    }
    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    click(&mut rt, "box");
    assert!(rt.keymap().is_none());
    assert!(rt.pending_key_sequence().is_none());
    assert_eq!(rt.wake_deadline(), None);

    rt.key(ctrl('k'));
    rt.frame(0.0);
    assert_eq!(rt.state.keys, vec!["Command('k')"]);
    assert!(rt.state.cold_was_none, "without keymap/contexts, Tx must not box TxCold");
}

#[test]
fn single_two_and_three_stroke_chords_and_comma_syntax() {
    #[derive(Default)]
    struct S {
        fired: Vec<&'static str>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(200.0, 100.0)
            .key_context("Editor")
            .on_action::<S, SaveDoc>(|s, _| {
                s.fired.push("save");
                true
            })
            .on_action_id("editor.save_all", |s: &mut S, _| {
                s.fired.push("save_all");
                true
            })
            .on_action::<S, CommentLine>(|s, _| {
                s.fired.push("comment");
                true
            })
            .child(el().key("leaf").size(100.0, 40.0).focusable(true).autofocus())
    }

    let km = Keymap::new()
        .bind_action_when::<SaveDoc>("ctrl+s", "Editor")
        .bind_when("Ctrl+K Ctrl+S", "Editor", "editor.save_all")
        .bind_action_when::<CommentLine>("g c c", "Editor")
        .chord_timeout(Duration::from_millis(500));

    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0)).with_keymap(km);
    rt.frame(0.0);

    // Single-stroke match.
    rt.key(ctrl('s'));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["save"]);
    assert!(rt.pending_key_sequence().is_none());

    // 2-stroke chord (case-insensitive space syntax).
    rt.key(ctrl('k'));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["save"]);
    assert_eq!(rt.pending_key_sequence().unwrap().to_string(), "ctrl+k");
    assert_eq!(rt.wake_deadline(), Some(0.5));

    rt.key(ctrl('s'));
    rt.frame(0.2);
    assert_eq!(rt.state.fired, vec!["save", "save_all"]);
    assert!(rt.pending_key_sequence().is_none());
    assert_eq!(rt.wake_deadline(), None);

    // 3-stroke chord: each prefix stroke refreshes the deadline.
    rt.key(plain('g'));
    rt.frame(0.0); // clock = 0.2 -> due = 0.7
    assert_eq!(rt.pending_key_sequence().unwrap().to_string(), "g");
    assert!((rt.wake_deadline().unwrap() - 0.7).abs() < 1e-9);

    rt.key(plain('c'));
    rt.frame(0.3); // clock = 0.5 -> due = 1.0
    assert_eq!(rt.pending_key_sequence().unwrap().to_string(), "g c");
    assert!((rt.wake_deadline().unwrap() - 1.0).abs() < 1e-9);

    rt.key(plain('c'));
    rt.frame(0.4); // clock = 0.9 < 1.0
    assert_eq!(rt.state.fired, vec!["save", "save_all", "comment"]);
    assert!(rt.pending_key_sequence().is_none());
    assert_eq!(rt.wake_deadline(), None);
}

#[test]
fn pending_chord_timeout_replays_when_scope_unchanged_and_virtual_clock_advances() {
    #[derive(Default)]
    struct S {
        raw_keys: Vec<Key>,
        saved: usize,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(200.0, 100.0)
            .key_context("Editor")
            .on_action_id("editor.save", |s: &mut S, _| {
                s.saved += 1;
                true
            })
            .child(
                el().key("leaf")
                    .size(100.0, 40.0)
                    .focusable(true)
                    .on_key(|s: &mut S, ev, _| {
                        s.raw_keys.push(ev.key.clone());
                        true
                    }),
            )
    }

    let km = Keymap::new()
        .bind_when("ctrl+k ctrl+s", "Editor", "editor.save")
        .chord_timeout(Duration::from_millis(600));
    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0)).with_keymap(km);
    rt.frame(0.0);
    click(&mut rt, "leaf");

    rt.key(ctrl('k'));
    rt.frame(0.0);
    assert!(rt.state.raw_keys.is_empty(), "prefix must stay buffered until timeout");
    assert!((rt.wake_deadline().unwrap() - 0.6).abs() < 1e-9);

    // Advance below threshold: still pending.
    rt.frame(0.4);
    assert!(rt.pending_key_sequence().is_some());
    assert!(rt.state.raw_keys.is_empty());

    // Advance past threshold: virtual clock expires chord and replays ctrl+k to on_key (skipping keymap).
    rt.frame(0.25);
    assert!(rt.pending_key_sequence().is_none());
    assert_eq!(rt.wake_deadline(), None);
    assert_eq!(rt.state.saved, 0);
    assert_eq!(rt.state.raw_keys, vec![Key::Command('k')]);
}

#[test]
fn pending_chord_timeout_cancels_without_replay_when_context_changes() {
    struct S {
        mode: &'static str,
        raw_keys: Vec<Key>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        el().key("ed")
            .size(100.0, 40.0)
            .focusable(true)
            .autofocus()
            .key_context("Editor")
            .key_context_kv("mode", s.mode)
            .on_key(|s: &mut S, ev, _| {
                s.raw_keys.push(ev.key.clone());
                true
            })
    }
    let km = Keymap::new()
        .bind_when("ctrl+k ctrl+s", "Editor && mode == normal", "editor.save")
        .chord_timeout(Duration::from_millis(400));
    let mut rt = Runtime::new(S { mode: "normal", raw_keys: Vec::new() }, view, (200.0, 100.0), Env::new(true, 1.0))
        .with_keymap(km);
    rt.frame(0.0);

    rt.key(ctrl('k'));
    rt.frame(0.0);
    assert!(rt.pending_key_sequence().is_some());

    // Change context before timeout fires: timeout must drop buffered key without replay.
    rt.update(|s, _| s.mode = "insert");
    rt.frame(0.1);
    rt.frame(0.5);
    assert!(rt.pending_key_sequence().is_none());
    assert!(rt.state.raw_keys.is_empty(), "changed context must cancel without replay");
}

#[test]
fn prefix_with_exact_match_dispatches_exact_on_timeout_and_longer_on_completion() {
    #[derive(Default)]
    struct S {
        log: Vec<&'static str>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("ed")
            .size(100.0, 40.0)
            .focusable(true)
            .autofocus()
            .key_context("Editor")
            .on_action_id("kill", |s: &mut S, _| {
                s.log.push("kill");
                true
            })
            .on_action_id("save", |s: &mut S, _| {
                s.log.push("save");
                true
            })
    }

    let km = Keymap::new()
        .bind_when("ctrl+k", "Editor", "kill")
        .bind_when("ctrl+k ctrl+s", "Editor", "save")
        .chord_timeout(Duration::from_millis(400));
    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0)).with_keymap(km);
    rt.frame(0.0);

    // Timeout dispatches the exact single-stroke binding `kill`.
    rt.key(ctrl('k'));
    rt.frame(0.0);
    assert!(rt.state.log.is_empty());
    rt.frame(0.5);
    assert_eq!(rt.state.log, vec!["kill"]);

    // Completing before timeout dispatches the longer binding `save`.
    rt.key(ctrl('k'));
    rt.frame(0.0);
    rt.key(ctrl('s'));
    rt.frame(0.1);
    assert_eq!(rt.state.log, vec!["kill", "save"]);
}

#[test]
fn unmatched_second_key_replays_prefix_and_routes_second_key_fresh() {
    #[derive(Default)]
    struct S {
        log: Vec<String>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("ed")
            .size(100.0, 40.0)
            .focusable(true)
            .key_context("Editor")
            .on_action_id("save", |s: &mut S, _| {
                s.log.push("action:save".into());
                true
            })
            .on_action_id("find", |s: &mut S, _| {
                s.log.push("action:find".into());
                true
            })
            .on_key(|s: &mut S, ev, _| {
                s.log.push(format!("key:{:?}", ev.key));
                true
            })
    }

    let km = Keymap::new()
        .bind_when("ctrl+k ctrl+s", "Editor", "save")
        .bind_when("ctrl+f", "Editor", "find");
    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0)).with_keymap(km);
    rt.frame(0.0);
    click(&mut rt, "ed");

    // Unmatched plain key: replays ctrl+k (skipping keymap) then delivers 'x' to on_key.
    rt.key(ctrl('k'));
    rt.frame(0.0);
    rt.key(plain('x'));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec!["key:Command('k')", "key:Text(\"x\")"]);
    assert!(rt.pending_key_sequence().is_none());

    // Unmatched second key that is itself a valid keymap binding: replays ctrl+k, then fires `find`.
    rt.state.log.clear();
    rt.key(ctrl('k'));
    rt.frame(0.0);
    rt.key(ctrl('f'));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec!["key:Command('k')", "action:find"]);
}

#[test]
fn escape_focus_change_pointer_press_modal_and_blur_cancel_without_replay() {
    #[derive(Default)]
    struct S {
        show_modal: bool,
        raw_keys: Vec<Key>,
        escaped_surface: usize,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(300.0, 200.0)
            .key_context("Editor")
            .on_escape(|s: &mut S, _| s.escaped_surface += 1)
            .child(
                el().key("a")
                    .size(100.0, 40.0)
                    .focusable(true)
                    .autofocus()
                    .on_key(|s: &mut S, ev, _| {
                        s.raw_keys.push(ev.key.clone());
                        true
                    }),
            )
            .child(el().key("b").size(100.0, 40.0).focusable(true))
            .children(s.show_modal.then(|| {
                el().key("dialog")
                    .size(120.0, 80.0)
                    .focusable(true)
                    .modal(true, |s: &mut S| s.show_modal = false)
            }))
    }

    let km = Keymap::new().bind_when("ctrl+k ctrl+s", "Editor", "save");
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0)).with_keymap(km);
    rt.frame(0.0);

    // 1. Escape cancels pending without replay and consumes Escape (does not trigger on_escape).
    rt.key(ctrl('k'));
    rt.frame(0.0);
    assert!(rt.pending_key_sequence().is_some());
    rt.key(esc());
    rt.frame(0.0);
    assert!(rt.pending_key_sequence().is_none());
    assert_eq!(rt.wake_deadline(), None);
    assert!(rt.state.raw_keys.is_empty());
    assert_eq!(rt.state.escaped_surface, 0);

    // 2. Pointer press cancels pending without replay (even on same already-focused element).
    rt.key(ctrl('k'));
    rt.frame(0.0);
    assert!(rt.pending_key_sequence().is_some());
    click(&mut rt, "a");
    assert!(rt.pending_key_sequence().is_none());
    assert!(rt.state.raw_keys.is_empty());

    // 2b. Middle mouse button press cancels pending without replay.
    rt.key(ctrl('k'));
    rt.frame(0.0);
    let (ax, ay) = center(&rt, "a");
    rt.button_down(ax, ay, PointerButton::Middle);
    rt.button_up(ax, ay, PointerButton::Middle);
    rt.frame(0.0);
    assert!(rt.pending_key_sequence().is_none());
    assert!(rt.state.raw_keys.is_empty());

    // 3. Programmatic focus change cancels pending without replay.
    rt.key(ctrl('k'));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("b", true));
    rt.frame(0.0);
    assert!(rt.pending_key_sequence().is_none());
    assert!(rt.state.raw_keys.is_empty());

    // 4. Modal open cancels pending without replay.
    click(&mut rt, "a");
    rt.key(ctrl('k'));
    rt.frame(0.0);
    rt.update(|s, _| s.show_modal = true);
    rt.frame(0.0);
    assert!(rt.pending_key_sequence().is_none());
    assert!(rt.state.raw_keys.is_empty());

    // 5. Window blur cancels pending without replay.
    rt.update(|s, _| s.show_modal = false);
    rt.frame(0.0);
    click(&mut rt, "a");
    rt.key(ctrl('k'));
    rt.frame(0.0);
    rt.window_focus(false);
    rt.frame(0.0);
    assert!(rt.pending_key_sequence().is_none());
    assert!(rt.state.raw_keys.is_empty());
}

#[test]
fn pipeline_precedence_capture_preview_keymap_on_key_input_key_text_edit() {
    struct S {
        edit: TextEdit,
        capture_takes: bool,
        preview_takes: bool,
        action_takes: bool,
        log: Vec<&'static str>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(300.0, 120.0)
            .key_context("Editor")
            .on_key_preview(|s: &mut S, _, _| {
                s.log.push("preview");
                s.preview_takes
            })
            .on_action_id("editor.fire", |s: &mut S, _| {
                s.log.push("keymap_action");
                s.action_takes
            })
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(260.0, 32.0)
                    .on_edit(|s: &mut S| &mut s.edit)
                    .on_input_key(|s: &mut S, _, _| {
                        s.log.push("input_key");
                        false
                    }),
            )
    }

    let mut edit = TextEdit::new("");
    edit.focused = true;
    let km = Keymap::new().bind_when("a", "Editor", "editor.fire");
    let mut rt = Runtime::new(
        S { edit, capture_takes: true, preview_takes: false, action_takes: true, log: Vec::new() },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    )
    .with_keymap(km);
    rt.hooks.on_key_capture = Some(|s, _, _| {
        s.log.push("capture");
        s.capture_takes
    });
    rt.frame(0.0);

    // 1. App::on_key_capture wins over preview & keymap.
    rt.key(plain('a'));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec!["capture"]);
    assert_eq!(rt.state.edit.text, "");

    // 2. El::on_key_preview wins over keymap.
    rt.state.log.clear();
    rt.state.capture_takes = false;
    rt.state.preview_takes = true;
    rt.key(plain('a'));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec!["capture", "preview"]);
    assert_eq!(rt.state.edit.text, "");

    // 3. Keymap wins over El::on_input_key and TextEdit typing.
    rt.state.log.clear();
    rt.state.preview_takes = false;
    rt.key(plain('a'));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec!["capture", "preview", "keymap_action"]);
    assert_eq!(rt.state.edit.text, "");

    // 4. Declined action falls through to El::on_input_key and TextEdit typing.
    rt.state.log.clear();
    rt.state.action_takes = false;
    rt.key(plain('a'));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec!["capture", "preview", "keymap_action", "input_key"]);
    assert_eq!(rt.state.edit.text, "a");

    // 5. Active IME composition skips keymap matching.
    rt.state.log.clear();
    rt.state.action_takes = true;
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    rt.key(plain('a'));
    rt.frame(0.0);
    assert!(!rt.state.log.contains(&"keymap_action"));
}

#[test]
fn context_shadowing_action_bubbling_disabled_nodes_and_erased_handlers() {
    #[derive(Default)]
    struct S {
        child_consumes: bool,
        child_disabled: bool,
        log: Vec<&'static str>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let tx_h = TxHandler::new(|s: &mut S, _| s.log.push("root-from-tx"));
        let erased = ActionHandler::from(tx_h);
        col()
            .size(300.0, 200.0)
            .key_context("Workspace")
            .key_context("Editor")
            .key_context_kv("mode", "insert")
            .on_action_id("cmd.run", |s: &mut S, _| {
                s.log.push("root");
                true
            })
            .on_action_handler("cmd.erased", erased)
            .child(
                col()
                    .key("pane")
                    .size(200.0, 120.0)
                    .key_context_kv("mode", "normal")
                    .on_action_id("cmd.run", |s: &mut S, _| {
                        s.log.push("pane");
                        false // decline -> bubble to root
                    })
                    .child(
                        el().key("leaf")
                            .size(100.0, 40.0)
                            .focusable(true)
                            .disabled(s.child_disabled)
                            .on_action_id("cmd.run", |s: &mut S, _| {
                                s.log.push("leaf");
                                s.child_consumes
                            }),
                    )
                    .child(
                        el().key("search")
                            .size(100.0, 40.0)
                            .focusable(true)
                            .unset_key_context("Editor")
                            .with_key_context(KeyContext::new().with_tag("Search")),
                    ),
            )
    }

    let km = Keymap::new()
        .bind_when("ctrl+r", "Editor && mode == normal", "cmd.run")
        .bind_when("ctrl+e", "Workspace", "cmd.erased");
    let mut rt = Runtime::new(S { child_consumes: true, ..Default::default() }, view, (300.0, 200.0), Env::new(true, 1.0))
        .with_keymap(km);
    rt.frame(0.0);
    click(&mut rt, "leaf");

    let ctx = rt.active_key_context();
    assert!(ctx.has_tag("Workspace"));
    assert!(ctx.has_tag("Editor"));
    assert_eq!(ctx.get("mode"), Some("normal"));
    assert!(rt.is_action_available("cmd.run"));
    assert!(rt.is_action_available("cmd.erased"));
    assert!(!rt.is_action_available("cmd.missing"));

    // Innermost consumes when returning true.
    rt.key(ctrl('r'));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec!["leaf"]);

    // Returning false bubbles leaf -> pane (false) -> root (true).
    rt.state.log.clear();
    rt.state.child_consumes = false;
    rt.key(ctrl('r'));
    rt.frame(0.0);
    assert_eq!(rt.state.log, vec!["leaf", "pane", "root"]);

    // Erased ActionHandler converted from TxHandler works.
    rt.state.log.clear();
    assert!(rt.dispatch_action("cmd.erased"));
    assert_eq!(rt.state.log, vec!["root-from-tx"]);

    // Inner unset_key_context("Editor") shadows outer Editor tag.
    click(&mut rt, "search");
    assert!(!rt.active_key_context().has_tag("Editor"));
    assert!(rt.active_key_context().has_tag("Search"));
    rt.state.log.clear();
    rt.key(ctrl('r'));
    rt.frame(0.0);
    assert!(rt.state.log.is_empty(), "Editor predicate must not match when unset");

    // Disabled node's action handler is skipped in dispatch and availability.
    click(&mut rt, "leaf");
    rt.update(|s, _| s.child_disabled = true);
    rt.frame(0.0);
    rt.state.log.clear();
    assert!(rt.dispatch_action("cmd.run"));
    assert!(!rt.state.log.contains(&"leaf"), "disabled leaf handler must be skipped");
}

#[test]
fn tracked_cx_invalidation_rebuilds_only_views_that_query_keymap_state() {
    struct S {
        builds: Rc<Cell<usize>>,
        query_actions: bool,
        query_pending: bool,
        last_avail: Rc<Cell<bool>>,
        last_pending: Rc<Cell<Option<String>>>,
        last_label: Rc<Cell<Option<String>>>,
    }
    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.builds.set(s.builds.get() + 1);
        if s.query_actions {
            s.last_avail.set(cx.can_dispatch_action::<SaveDoc>());
            s.last_label.set(cx.shortcut_label(SaveDoc::ID));
        }
        if s.query_pending {
            s.last_pending.set(cx.pending_key_sequence().map(|seq| seq.to_string()));
        }
        col()
            .size(300.0, 120.0)
            .child(
                el().key("editor")
                    .size(100.0, 40.0)
                    .focusable(true)
                    .key_context("Editor")
                    .on_action::<S, SaveDoc>(|_, _| true),
            )
            .child(el().key("sidebar").size(100.0, 40.0).focusable(true))
    }

    let km = Keymap::new()
        .platform(KeyPlatform::Windows)
        .bind_action_when::<SaveDoc>("ctrl+k ctrl+s", "Editor");

    // Case 1: View queries NOTHING -> focus move commits once (no extra keymap rebuild) and
    // pending chords / chord cancels do NOT rebuild the view.
    let builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        S {
            builds: builds.clone(),
            query_actions: false,
            query_pending: false,
            last_avail: Rc::new(Cell::new(false)),
            last_pending: Rc::new(Cell::new(None)),
            last_label: Rc::new(Cell::new(None)),
        },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    )
    .with_keymap(km.clone());
    rt.frame(0.0);
    let after_mount = builds.get();

    click(&mut rt, "editor");
    assert_eq!(builds.get(), after_mount + 1, "focus move commits once without extra keymap invalidation");
    let after_focus = builds.get();
    rt.key(ctrl('k'));
    rt.frame(0.0);
    assert_eq!(builds.get(), after_focus, "unsubscribed view must not rebuild on pending chord");
    rt.key(esc());
    rt.frame(0.0);
    assert_eq!(builds.get(), after_focus, "unsubscribed view must not rebuild on chord cancel");

    // Case 2: View queries action availability & pending sequence -> rebuilds automatically!
    let builds2 = Rc::new(Cell::new(0));
    let last_avail = Rc::new(Cell::new(false));
    let last_pending = Rc::new(Cell::new(None));
    let last_label = Rc::new(Cell::new(None));
    let mut rt2 = Runtime::new(
        S {
            builds: builds2.clone(),
            query_actions: true,
            query_pending: true,
            last_avail: last_avail.clone(),
            last_pending: last_pending.clone(),
            last_label: last_label.clone(),
        },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    )
    .with_keymap(km);
    rt2.frame(0.0);
    assert!(!last_avail.get());
    assert_eq!(last_label.take(), None);

    click(&mut rt2, "editor");
    assert!(last_avail.get(), "focus move into editor must flip cx.can_dispatch_action to true");
    assert_eq!(last_label.take().as_deref(), Some("Ctrl+K Ctrl+S"));

    rt2.key(ctrl('k'));
    rt2.frame(0.0);
    assert_eq!(last_pending.take().as_deref(), Some("ctrl+k"));

    rt2.key(esc());
    rt2.frame(0.0);
    assert_eq!(last_pending.take(), None);

    click(&mut rt2, "sidebar");
    assert!(!last_avail.get(), "focus move to sidebar must flip cx.can_dispatch_action to false");
}

#[test]
fn tx_dispatch_action_and_dynamic_keymap_swap_and_app_builder() {
    #[derive(Default)]
    struct S {
        runs: usize,
        tx_saw_avail: bool,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(200.0, 100.0)
            .key_context("Editor")
            .on_action_id("editor.go", |s: &mut S, tx| {
                s.runs += 1;
                s.tx_saw_avail = tx.is_action_available("editor.go");
                true
            })
            .child(el().key("ed").size(100.0, 40.0).focusable(true).autofocus())
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Queue action via Tx::dispatch_action from update.
    rt.update(|_, tx| tx.dispatch_action("editor.go"));
    rt.frame(0.0);
    assert_eq!(rt.state.runs, 1);
    assert!(rt.state.tx_saw_avail);

    // Install keymap via Tx::set_keymap.
    rt.update(|_, tx| tx.set_keymap(Keymap::new().bind_when("ctrl+g", "Editor", "editor.go")));
    rt.frame(0.0);
    rt.key(ctrl('g'));
    rt.frame(0.0);
    assert_eq!(rt.state.runs, 2);

    // Clear keymap via Tx::clear_keymap.
    rt.update(|_, tx| tx.clear_keymap());
    rt.frame(0.0);
    rt.key(ctrl('g'));
    rt.frame(0.0);
    assert_eq!(rt.state.runs, 2);

    // Verify App::keymap and WindowSpec::keymap builder wiring.
    let spec = AppSpec::new("KM", (300.0, 200.0), S::default, view);
    let app = App::new(spec).keymap(Keymap::new().bind("ctrl+g", "editor.go"));
    assert!(app.runtime.keymap.is_some());
    let win = WindowSpec::new("sub", AppSpec::new("Sub", (300.0, 200.0), S::default, view))
        .keymap(Keymap::new().bind("ctrl+g", "editor.go"));
    assert!(win.app.runtime.keymap.is_some());
}

#[test]
fn repeat_on_pending_prefix_stays_pending_while_single_stroke_repeats() {
    #[derive(Default)]
    struct S {
        single: usize,
        chord: usize,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().key("ed")
            .size(100.0, 40.0)
            .focusable(true)
            .autofocus()
            .key_context("Editor")
            .on_action_id("single", |s: &mut S, _| {
                s.single += 1;
                true
            })
            .on_action_id("chord", |s: &mut S, _| {
                s.chord += 1;
                true
            })
    }

    let km = Keymap::new()
        .bind_when("ctrl+j", "Editor", "single")
        .bind_when("ctrl+k ctrl+s", "Editor", "chord");
    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0)).with_keymap(km);
    rt.frame(0.0);

    // Single stroke fires on initial press and OS repeats.
    rt.key(ctrl('j'));
    rt.repeat_key(ctrl('j'));
    rt.frame(0.0);
    assert_eq!(rt.state.single, 2);

    // Holding a pending chord prefix does not cancel or advance the chord.
    rt.key(ctrl('k'));
    rt.repeat_key(ctrl('k'));
    rt.repeat_key(ctrl('k'));
    rt.frame(0.0);
    assert_eq!(rt.pending_key_sequence().unwrap().to_string(), "ctrl+k");
    assert_eq!(rt.state.chord, 0);

    rt.key(ctrl('s'));
    rt.frame(0.0);
    assert_eq!(rt.state.chord, 1);
}

#[test]
fn key_layer_and_modal_boundaries_scope_context_and_actions() {
    #[derive(Default)]
    struct S {
        show_modal: bool,
        fired: Vec<&'static str>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(300.0, 200.0)
            .key_context("Outer")
            .on_action_id("outer.cmd", |s: &mut S, _| {
                s.fired.push("outer");
                true
            })
            .child(el().key("bg").size(80.0, 30.0).focusable(true).autofocus())
            .children(s.show_modal.then(|| {
                col()
                    .key("modal")
                    .size(160.0, 120.0)
                    .key_context("Modal")
                    .modal(true, |s: &mut S| s.show_modal = false)
                    .on_action_id("modal.cmd", |s: &mut S, _| {
                        s.fired.push("modal");
                        true
                    })
                    .child(el().key("modal_btn").size(80.0, 30.0).focusable(true).autofocus())
            }))
    }

    let km = Keymap::new()
        .bind_when("ctrl+o", "Outer", "outer.cmd")
        .bind_when("ctrl+m", "Modal", "modal.cmd");
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0)).with_keymap(km);
    rt.frame(0.0);

    rt.key(ctrl('o'));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["outer"]);

    // Open modal: Outer context & outer.cmd must NOT leak across the modal boundary.
    rt.update(|s, _| s.show_modal = true);
    rt.frame(0.0);
    assert!(!rt.active_key_context().has_tag("Outer"));
    assert!(rt.active_key_context().has_tag("Modal"));
    assert!(!rt.is_action_available("outer.cmd"));
    assert!(rt.is_action_available("modal.cmd"));

    rt.state.fired.clear();
    rt.key(ctrl('o'));
    rt.key(ctrl('m'));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["modal"]);
}

#[test]
fn priority_override_and_explicit_unbind_in_runtime_dispatch() {
    #[derive(Default)]
    struct S {
        fired: Vec<&'static str>,
        raw: Vec<Key>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(200.0, 100.0)
            .key_context("Workspace")
            .on_action_id("ws.save", |s: &mut S, _| {
                s.fired.push("ws");
                true
            })
            .on_action_id("ed.save", |s: &mut S, _| {
                s.fired.push("ed");
                true
            })
            .on_action_id("user.save", |s: &mut S, _| {
                s.fired.push("user");
                true
            })
            .child(
                el().key("ed")
                    .size(100.0, 40.0)
                    .focusable(true)
                    .key_context("Editor")
                    .on_key(|s: &mut S, ev, _| {
                        s.raw.push(ev.key.clone());
                        true
                    }),
            )
    }

    let km = Keymap::new()
        .bind_when("ctrl+s", "Editor", "ed.save")
        .bind_when("ctrl+s", "Workspace", "ws.save")
        .with_binding(KeyBinding::new(KeySequence::new("ctrl+u"), "ws.save").priority(5))
        .with_binding(KeyBinding::unbind(KeySequence::new("ctrl+u")).priority(10));
    let mut rt = Runtime::new(S::default(), view, (200.0, 100.0), Env::new(true, 1.0)).with_keymap(km);
    rt.frame(0.0);
    click(&mut rt, "ed");

    // Deeper Editor context beats Workspace even though Workspace was added later.
    rt.key(ctrl('s'));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["ed"]);

    // Higher-priority unbind blocks lower-priority binding so key falls through to on_key.
    rt.key(ctrl('u'));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["ed"]);
    assert_eq!(rt.state.raw, vec![Key::Command('u')]);

    // Appending a later Editor binding overrides the earlier one.
    rt.set_keymap(
        Keymap::new()
            .bind_when("ctrl+s", "Editor", "ed.save")
            .bind_when("ctrl+s", "Editor", "user.save"),
    );
    rt.key(ctrl('s'));
    rt.frame(0.0);
    assert_eq!(rt.state.fired, vec!["ed", "user"]);
}
