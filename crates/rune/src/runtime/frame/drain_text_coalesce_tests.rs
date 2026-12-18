//! Regression tests verifying that consecutive queued plain-text edits (keys and IME commits)
//! into a focused text field coalesce their mid-queue pre-route commits while preserving per-edit
//! revisions, exact ordering, key-up/shortcut/IME boundaries, and state-changing callback gates.

use std::cell::Cell;

use crate::{Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, col, text_input};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

fn text_key(s: &str) -> KeyEvent {
    KeyEvent {
        key: Key::Text(s.into()),
        mods: Mods::default(),
    }
}

fn settle<S: 'static>(rt: &mut Runtime<S>, mut pending: bool) {
    for _ in 0..120 {
        if !pending {
            return;
        }
        pending = rt.frame(1.0 / 120.0);
    }
}

struct PlainState {
    edit: TextEdit,
    builds: Cell<usize>,
    with_key_up: bool,
    key_ups: usize,
}

fn plain_view(s: &PlainState, _: &mut Cx<PlainState>) -> El {
    s.builds.set(s.builds.get() + 1);
    let mut root = col().key("root").size(320.0, 160.0);
    if s.with_key_up {
        root = root.on_key_up(|s: &mut PlainState, _, _| {
            s.key_ups += 1;
            false
        });
    }
    root.child(
        text_input(&s.edit, style())
            .key("field")
            .size(300.0, 120.0)
            .on_edit(|s: &mut PlainState| &mut s.edit),
    )
}

fn plain_runtime(initial: &str, with_key_up: bool) -> Runtime<PlainState> {
    let mut edit = TextEdit::new(initial);
    edit.focused = true;
    edit.set_caret(initial.len());
    let mut rt = Runtime::new(
        PlainState {
            edit,
            builds: Cell::new(0),
            with_key_up,
            key_ups: 0,
        },
        plain_view,
        (320.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.set_system_caret_blink(None);
    let pending = rt.frame(0.0);
    settle(&mut rt, pending);
    rt.state.builds.set(0);
    rt
}

#[test]
fn queued_plain_text_keys_coalesce_into_one_commit_and_preserve_order() {
    let mut rt = plain_runtime("hi ", false);
    let commits0 = rt.stats.commits;
    let rev0 = rt.state.edit.content_revision();
    rt.key(text_key("a"));
    rt.key(KeyEvent {
        key: Key::Text("B".into()),
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    });
    rt.key(text_key("c"));
    rt.key(text_key("d"));
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.edit.text, "hi aBcd");
    assert_eq!(rt.state.edit.focus, 7);
    assert_eq!(
        rt.state.edit.content_revision() - rev0,
        4,
        "edits must stay distinct"
    );
    assert_eq!(
        rt.stats.commits - commits0,
        1,
        "expected one commit for four queued text keys"
    );
    assert_eq!(
        rt.state.builds.get(),
        1,
        "expected one root view build for four queued text keys"
    );
}

#[test]
fn queued_ime_commits_coalesce_into_one_commit_and_preserve_order() {
    let mut rt = plain_runtime("", false);
    let commits0 = rt.stats.commits;
    let rev0 = rt.state.edit.content_revision();
    for s in ["一", "二", "三", "四"] {
        rt.ime(Ime::Commit(s.into()));
    }
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.edit.text, "一二三四");
    assert_eq!(
        rt.state.edit.content_revision() - rev0,
        4,
        "IME commits must stay distinct"
    );
    assert_eq!(
        rt.stats.commits - commits0,
        1,
        "expected one commit for four queued IME commits"
    );
    assert_eq!(
        rt.state.builds.get(),
        1,
        "expected one root view build for four queued IME commits"
    );
}

#[test]
fn interleaved_key_up_coalesces_only_without_key_up_listener() {
    let mut rt = plain_runtime("", false);
    let commits0 = rt.stats.commits;
    rt.key(text_key("a"));
    assert!(rt.key_up(text_key("a")));
    rt.key(text_key("b"));
    assert!(rt.key_up(text_key("b")));
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.edit.text, "ab");
    assert_eq!(rt.stats.commits - commits0, 1);

    let mut observed = plain_runtime("", true);
    let commits1 = observed.stats.commits;
    observed.key(text_key("a"));
    assert!(observed.key_up(text_key("a")));
    observed.key(text_key("b"));
    observed.frame(1.0 / 120.0);
    assert_eq!(observed.state.edit.text, "ab");
    assert_eq!(observed.state.key_ups, 1);
    assert!(
        observed.stats.commits - commits1 >= 2,
        "key-up listener must observe pre-route commit"
    );
}

#[test]
fn navigation_ime_preedit_and_shortcuts_flush_before_routing() {
    let mut rt = plain_runtime("", false);
    let commits0 = rt.stats.commits;
    rt.key(text_key("a"));
    rt.key(text_key("b"));
    rt.key(KeyEvent {
        key: Key::Left,
        mods: Mods::default(),
    });
    rt.key(text_key("X"));
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.edit.text, "aXb");
    assert!(rt.stats.commits - commits0 >= 2);

    let mut ime_rt = plain_runtime("", false);
    ime_rt.ime(Ime::Commit("a".into()));
    ime_rt.ime(Ime::Preedit("b".into(), Some((0, 1)), Vec::new()));
    ime_rt.ime(Ime::Commit("B".into()));
    ime_rt.frame(1.0 / 120.0);
    assert_eq!(ime_rt.state.edit.text, "aB");
    assert!(ime_rt.state.edit.preedit().is_none());

    let mut shortcut_rt = plain_runtime("", false);
    let commits2 = shortcut_rt.stats.commits;
    shortcut_rt.key(text_key("a"));
    shortcut_rt.key(KeyEvent {
        key: Key::Text("q".into()),
        mods: Mods {
            cmd: true,
            ctrl: true,
            ..Mods::default()
        },
    });
    shortcut_rt.key(text_key("b"));
    shortcut_rt.frame(1.0 / 120.0);
    assert_eq!(shortcut_rt.state.edit.text, "ab");
    assert_eq!(
        shortcut_rt.stats.commits - commits2,
        2,
        "modifier chord must flush prior text edit before routing"
    );
}

#[derive(Clone, Copy)]
enum GateMode {
    OnChange,
    OnKeyPreview,
    OnInputKey,
}

struct GatedState {
    edit: TextEdit,
    mode: GateMode,
    locked: bool,
    changes: usize,
}

fn gated_view(s: &GatedState, _: &mut Cx<GatedState>) -> El {
    let mut field = text_input(&s.edit, style())
        .key("field")
        .size(300.0, 120.0)
        .read_only(s.locked)
        .on_edit(|s: &mut GatedState| &mut s.edit);
    if matches!(s.mode, GateMode::OnChange) {
        field = field.on_input_change(|s: &mut GatedState, _| {
            s.changes += 1;
            s.locked = true;
        });
    }
    if matches!(s.mode, GateMode::OnInputKey) {
        field = field.on_input_key(|s: &mut GatedState, _, _| {
            s.locked = true;
            false
        });
    }
    let mut root = col().key("root").size(320.0, 160.0);
    if matches!(s.mode, GateMode::OnKeyPreview) {
        root = root.on_key_preview(|s: &mut GatedState, _, _| {
            s.locked = true;
            false
        });
    }
    root.child(field)
}

fn gated_runtime(mode: GateMode) -> Runtime<GatedState> {
    let mut edit = TextEdit::new("");
    edit.focused = true;
    let mut rt = Runtime::new(
        GatedState {
            edit,
            mode,
            locked: false,
            changes: 0,
        },
        gated_view,
        (320.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.set_system_caret_blink(None);
    let pending = rt.frame(0.0);
    settle(&mut rt, pending);
    rt
}

#[test]
fn callbacks_locking_read_only_reject_second_queued_event() {
    for use_ime in [false, true] {
        let mut rt = gated_runtime(GateMode::OnChange);
        for s in ["a", "b"] {
            if use_ime {
                rt.ime(Ime::Commit(s.into()));
            } else {
                rt.key(text_key(s));
            }
        }
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.state.edit.text, "a", "use_ime={use_ime}");
        assert_eq!(rt.state.changes, 1, "use_ime={use_ime}");
    }
    for mode in [GateMode::OnKeyPreview, GateMode::OnInputKey] {
        let mut rt = gated_runtime(mode);
        rt.key(text_key("a"));
        rt.key(text_key("b"));
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.state.edit.text, "a");
    }
}
