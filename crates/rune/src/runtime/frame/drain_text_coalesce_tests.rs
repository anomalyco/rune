//! Regression tests verifying that consecutive queued plain-text edits (keys and IME commits)
//! into a focused text field coalesce their mid-queue pre-route commits while preserving per-edit
//! revisions, exact ordering, key-up/shortcut/IME boundaries, and state-changing callback gates.

use std::cell::Cell;

use std::time::Duration;

use crate::{
    Cx, El, Env, FileDialogOptions, Ime, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode,
    PopupMenu, Runtime, TextEdit, TextStyle, Tx, WakeKey, col, text_input,
};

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
            .coalesce_edits(true)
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
        .coalesce_edits(true)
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

#[derive(Clone, Copy)]
enum PolicyMode {
    ReadOnly,
    Disabled,
    Rebind,
}

struct PolicyState {
    edit: TextEdit,
    other: TextEdit,
    mode: PolicyMode,
}

fn policy_view(s: &PolicyState, _: &mut Cx<PolicyState>) -> El {
    let locked = !s.edit.text.is_empty();
    let field = match s.mode {
        PolicyMode::ReadOnly => text_input(&s.edit, style())
            .key("field")
            .size(300.0, 120.0)
            .read_only(locked)
            .on_edit(|s: &mut PolicyState| &mut s.edit),
        PolicyMode::Disabled => text_input(&s.edit, style())
            .key("field")
            .size(300.0, 120.0)
            .disabled(locked)
            .on_edit(|s: &mut PolicyState| &mut s.edit),
        PolicyMode::Rebind if !locked => text_input(&s.edit, style())
            .key("field")
            .size(300.0, 120.0)
            .on_edit(|s: &mut PolicyState| &mut s.edit),
        PolicyMode::Rebind => text_input(&s.other, style())
            .key("field")
            .size(300.0, 120.0)
            .on_edit(|s: &mut PolicyState| &mut s.other),
    };
    col().key("root").size(320.0, 160.0).child(field)
}

#[test]
fn callback_free_policy_and_binding_changes_do_not_coalesce_without_opt_in() {
    for mode in [
        PolicyMode::ReadOnly,
        PolicyMode::Disabled,
        PolicyMode::Rebind,
    ] {
        for use_ime in [false, true] {
            let mut edit = TextEdit::new("");
            edit.focused = true;
            let mut rt = Runtime::new(
                PolicyState {
                    edit,
                    other: TextEdit::new(""),
                    mode,
                },
                policy_view,
                (320.0, 160.0),
                Env::new(true, 1.0),
            );
            rt.set_system_caret_blink(None);
            let pending = rt.frame(0.0);
            settle(&mut rt, pending);
            for s in ["a", "b"] {
                if use_ime {
                    rt.ime(Ime::Commit(s.into()));
                } else {
                    rt.key(text_key(s));
                }
            }
            rt.frame(1.0 / 120.0);
            assert_eq!(rt.state.edit.text, "a", "use_ime={use_ime}");
            let expected_other = if matches!(mode, PolicyMode::Rebind) {
                "b"
            } else {
                ""
            };
            assert_eq!(rt.state.other.text, expected_other, "use_ime={use_ime}");
        }
    }
}

fn phys_key(key: PhysicalKeyCode, pressed: bool) -> PhysicalInput {
    PhysicalInput::Key {
        key,
        mods: Mods::default(),
        pressed,
        repeat: false,
        text: None,
        consumed_mods: Default::default(),
    }
}

#[test]
fn modifier_release_and_on_modifiers_flush_physical_coalescing() {
    let mut rt = plain_runtime("", false);
    rt.set_modifier_keys(true);
    rt.physical_with_fallback(phys_key(PhysicalKeyCode::ShiftLeft, true), None);
    let pending = rt.frame(1.0 / 120.0);
    settle(&mut rt, pending);
    rt.state.builds.set(0);
    rt.on_key = Some(|s, ev, _| {
        if matches!(ev.key, Key::Modifier { pressed: false, .. }) {
            s.key_ups += s.builds.get();
        }
        false
    });
    rt.key(text_key("a"));
    rt.physical_with_fallback(phys_key(PhysicalKeyCode::ShiftLeft, false), None);
    rt.key(text_key("b"));
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.edit.text, "ab");
    assert_eq!(
        rt.state.key_ups, 1,
        "on_key must observe the post-edit commit when a physical modifier releases"
    );
    assert_eq!(
        rt.state.builds.get(),
        2,
        "physical modifier release must flush prior deferred edit before routing"
    );

    let mut observed = plain_runtime("", false);
    observed.hooks.on_mods = Some(|s, _, _| {
        s.key_ups += 1;
    });
    let commits0 = observed.stats.commits;
    observed.physical_with_fallback(phys_key(PhysicalKeyCode::KeyA, true), Some(text_key("a")));
    observed.physical_with_fallback(phys_key(PhysicalKeyCode::KeyB, true), Some(text_key("b")));
    observed.frame(1.0 / 120.0);
    assert_eq!(observed.state.edit.text, "ab");
    assert!(
        observed.stats.commits - commits0 >= 2,
        "physical text press must not coalesce while on_modifiers is mounted"
    );
}

#[test]
fn tx_clean_check_rejects_cold_requests_and_allows_baseline_edit_state() {
    let mut clean = Tx::default();
    assert!(clean.is_clean_for_text_coalesce());
    clean.instant();
    clean.local_only();
    clean.by_keys = true;
    let _ = clean.cold_mut();
    clean.cold_mut().trace = Some(Default::default());
    assert!(clean.is_clean_for_text_coalesce());

    let mut settled = Tx::default();
    settled.settle();
    assert!(!settled.is_clean_for_text_coalesce());

    let mut clip = Tx::default();
    clip.read_clipboard(|_: &mut (), _, _| {});
    assert!(!clip.is_clean_for_text_coalesce());

    let mut dialog = Tx::default();
    dialog.open_file(FileDialogOptions::default(), |_: &mut (), _, _| {});
    assert!(!dialog.is_clean_for_text_coalesce());

    let mut popup = Tx::default();
    popup.popup_menu(PopupMenu::new(), "anchor", |_: &mut (), _, _| {});
    assert!(!popup.is_clean_for_text_coalesce());

    let mut keyed = Tx::default();
    keyed.wake_after_key(WakeKey::new(1), Duration::from_millis(16));
    assert!(!keyed.is_clean_for_text_coalesce());

    let mut wall = Tx::default();
    wall.wake_at_unix(1_700_000_000_000);
    assert!(!wall.is_clean_for_text_coalesce());
}

#[test]
fn coalesced_12_key_and_ime_bursts_compute_one_fingerprint_pair_and_combined_last_edit() {
    let initial = ("words here. ".repeat(5) + "abc\n").repeat(64);
    let mut rt = plain_runtime(&initial, false);
    rt.state.edit.set_caret(2);
    let pending = rt.frame(1.0 / 120.0);
    settle(&mut rt, pending);

    // Reference: single 12-char insertion at byte 2.
    let mut single = TextEdit::new(initial.clone());
    single.set_caret(2);
    single.insert("abababababab");
    let single_le = single.last_edit().expect("single insert last_edit");

    // 1. 12 queued Key::Text events -> 1 commit, 1 view build, 1 fingerprint pair, combined LastEdit.
    let commits0 = rt.stats.commits;
    rt.state.builds.set(0);
    let rev0 = rt.state.edit.content_revision();
    let h0 = rt.state.edit.text_fingerprint().1;
    #[cfg(debug_assertions)]
    let _ = TextEdit::take_splice_fingerprint_pairs();
    for i in 0..12 {
        rt.key(text_key(if i % 2 == 0 { "a" } else { "b" }));
    }
    let pending = rt.frame(1.0 / 120.0);
    settle(&mut rt, pending);
    assert_eq!(rt.stats.commits - commits0, 1);
    assert_eq!(rt.state.builds.get(), 1);
    assert_eq!(rt.state.edit.text, single.text);
    assert_eq!(rt.state.edit.content_revision(), rev0 + 12);
    let le = rt.state.edit.last_edit().expect("combined last_edit");
    assert_eq!(
        (le.prev_rev, le.new_rev, le.prev_hash, le.new_hash, le.at, le.removed, le.inserted),
        (
            rev0,
            rev0 + 12,
            h0,
            rt.state.edit.text_fingerprint().1,
            single_le.at,
            single_le.removed,
            single_le.inserted,
        )
    );
    #[cfg(debug_assertions)]
    assert_eq!(TextEdit::take_splice_fingerprint_pairs(), 1);

    // 2. 12 queued Ime::Commit events at byte 14 -> 1 commit, 1 build, 1 pair, combined LastEdit.
    let commits1 = rt.stats.commits;
    rt.state.builds.set(0);
    let rev1 = rt.state.edit.content_revision();
    let h1 = rt.state.edit.text_fingerprint().1;
    #[cfg(debug_assertions)]
    let _ = TextEdit::take_splice_fingerprint_pairs();
    for i in 0..12 {
        rt.ime(Ime::Commit(if i % 2 == 0 { "x" } else { "y" }.into()));
    }
    let pending = rt.frame(1.0 / 120.0);
    settle(&mut rt, pending);
    assert_eq!(rt.stats.commits - commits1, 1);
    assert_eq!(rt.state.builds.get(), 1);
    assert_eq!(rt.state.edit.content_revision(), rev1 + 12);
    let le_ime = rt.state.edit.last_edit().expect("combined ime last_edit");
    assert_eq!(
        (le_ime.prev_rev, le_ime.new_rev, le_ime.prev_hash, le_ime.new_hash, le_ime.at, le_ime.removed, le_ime.inserted),
        (rev1, rev1 + 12, h1, rt.state.edit.text_fingerprint().1, 14, 0, 12)
    );
    #[cfg(debug_assertions)]
    assert_eq!(TextEdit::take_splice_fingerprint_pairs(), 1);

    // 3. Burst interrupted by Key::Left flushes cleanly before routing the non-text key, then
    //    combines the trailing 4-key burst into its own single fingerprint pair.
    let rev2 = rt.state.edit.content_revision();
    #[cfg(debug_assertions)]
    let _ = TextEdit::take_splice_fingerprint_pairs();
    for _ in 0..4 {
        rt.key(text_key("p"));
    }
    rt.key(KeyEvent { key: Key::Left, mods: Mods::default() });
    for _ in 0..4 {
        rt.key(text_key("q"));
    }
    let pending = rt.frame(1.0 / 120.0);
    settle(&mut rt, pending);
    assert_eq!(rt.state.edit.content_revision(), rev2 + 8);
    let le_tail = rt.state.edit.last_edit().expect("trailing burst last_edit");
    assert_eq!((le_tail.prev_rev, le_tail.new_rev, le_tail.removed, le_tail.inserted), (rev2 + 4, rev2 + 8, 0, 4));
    #[cfg(debug_assertions)]
    assert_eq!(TextEdit::take_splice_fingerprint_pairs(), 2);

    // 4. Single unbatched keystroke still records a single-step LastEdit and 1 fingerprint pair.
    let rev3 = rt.state.edit.content_revision();
    #[cfg(debug_assertions)]
    let _ = TextEdit::take_splice_fingerprint_pairs();
    rt.key(text_key("z"));
    let pending = rt.frame(1.0 / 120.0);
    settle(&mut rt, pending);
    let le_one = rt.state.edit.last_edit().expect("single key last_edit");
    assert_eq!((le_one.prev_rev, le_one.new_rev, le_one.removed, le_one.inserted), (rev3, rev3 + 1, 0, 1));
    #[cfg(debug_assertions)]
    assert_eq!(TextEdit::take_splice_fingerprint_pairs(), 1);
}
