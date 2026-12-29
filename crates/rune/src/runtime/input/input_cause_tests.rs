//! End-to-end runtime tests for [`Tx::input_cause`] and [`InputCause`] across every
//! `El::on_input_change` dispatch path, strict scoping to `on_input_change`, panic-safe reset,
//! and `Tx` size budget.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use rune_a11y::{Action as Ak, ActionData};
use rune_json::json;

use super::field_menu::{EditAction, FieldMenu};
use crate::runtime::selection::drag::TextDragDrop;
use crate::runtime::web_runtime::Mirror;
use crate::{
    Autofill, ClipboardContent, Cx, El, Env, Ime, InputCause, InputMode, Key, KeyEvent,
    KeyPlatform, Mods, Runtime, TextEdit, TextStyle, Tx, col, el, text_input,
};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0).lh(20.0)
}

#[derive(Default)]
struct Harness {
    edit: TextEdit,
    other: TextEdit,
    changes: Vec<Option<InputCause>>,
    other_changes: Vec<Option<InputCause>>,
    selections: Vec<Option<InputCause>>,
    input_keys: Vec<Option<InputCause>>,
    app_keys: Vec<Option<InputCause>>,
    presses: Vec<Option<InputCause>>,
    paste_hooks: Vec<Option<InputCause>>,
    copy_hooks: Vec<Option<InputCause>>,
    submits: Vec<Option<InputCause>>,
}

fn view(s: &Harness, _: &mut Cx<Harness>) -> El {
    col()
        .size(360.0, 220.0)
        .on_key_preview(|s: &mut Harness, _, tx| {
            s.app_keys.push(tx.input_cause());
            false
        })
        .child(
            text_input(&s.edit, style())
                .key("field")
                .label("Field")
                .size(320.0, 80.0)
                .spellcheck(true)
                .on_edit(|s: &mut Harness| &mut s.edit)
                .on_input_change(|s: &mut Harness, tx| s.changes.push(tx.input_cause()))
                .on_input_selection(|s: &mut Harness, tx| s.selections.push(tx.input_cause()))
                .on_input_key(|s: &mut Harness, _, tx| {
                    s.input_keys.push(tx.input_cause());
                    false
                })
                .on_input_paste(|s: &mut Harness, _, tx| {
                    s.paste_hooks.push(tx.input_cause());
                    false
                })
                .on_input_copy(|s: &mut Harness, _, tx| {
                    s.copy_hooks.push(tx.input_cause());
                    None
                })
                .on_submit(|s: &mut Harness, tx| s.submits.push(tx.input_cause())),
        )
        .child(
            text_input(&s.other, style())
                .key("other")
                .size(320.0, 60.0)
                .on_edit(|s: &mut Harness| &mut s.other)
                .on_input_change(|s: &mut Harness, tx| s.other_changes.push(tx.input_cause())),
        )
        .child(
            el().key("btn")
                .size(80.0, 32.0)
                .on_press(|s: &mut Harness, tx: &mut Tx| s.presses.push(tx.input_cause())),
        )
}

fn make_rt(initial: &str) -> Runtime<Harness> {
    let mut edit = TextEdit::new(initial).with_return_inserts_newline(true);
    edit.focused = true;
    edit.set_caret(initial.len());
    let mut rt = Runtime::new(
        Harness {
            edit,
            other: TextEdit::new("dest "),
            ..Harness::default()
        },
        view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.state.changes.clear();
    rt.state.other_changes.clear();
    rt.state.selections.clear();
    rt.state.input_keys.clear();
    rt.state.app_keys.clear();
    rt.state.presses.clear();
    rt.state.paste_hooks.clear();
    rt.state.copy_hooks.clear();
    rt.state.submits.clear();
    rt
}

fn node_path<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    rt.tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("node by key")
        .path
        .as_str()
        .to_owned()
}

fn element_center<S: 'static>(rt: &Runtime<S>, key: &str) -> (f32, f32) {
    rt.find(key).expect("element center")
}

#[test]
fn tx_size_and_default_input_cause_invariants() {
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "size_of::<Tx>() = {}, must stay <= 400",
        std::mem::size_of::<Tx>(),
    );
    assert_eq!(std::mem::size_of::<Option<InputCause>>(), 1);
    let tx = Tx::default();
    assert_eq!(tx.input_cause(), None);
    assert!(tx.cold.is_none());
}

#[test]
fn with_input_cause_restores_none_after_panic() {
    let mut tx = Tx::default();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tx.with_input_cause(InputCause::Typed, |tx| {
            assert_eq!(tx.input_cause(), Some(InputCause::Typed));
            panic!("boom");
        });
    }));
    assert!(res.is_err());
    assert_eq!(tx.input_cause(), None);
}

#[test]
fn keyboard_typing_linebreak_delete_undo_redo_and_non_change_scoping() {
    let mut rt = make_rt("");
    rt.set_key_platform(KeyPlatform::Mac);

    // Typed characters.
    rt.key(KeyEvent { key: Key::Text("hi".into()), mods: Mods::NONE });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hi");
    assert_eq!(rt.state.changes, [Some(InputCause::Typed)]);
    assert!(!rt.state.selections.is_empty());
    assert!(rt.state.selections.iter().all(Option::is_none));
    assert!(rt.state.input_keys.iter().all(Option::is_none));

    // Enter -> LineBreak.
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::NONE });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hi\n");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::LineBreak)));
    assert!(rt.state.selections.iter().all(Option::is_none));

    // Type more text on second line.
    rt.key(KeyEvent { key: Key::Text("alpha beta".into()), mods: Mods::NONE });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hi\nalpha beta");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Typed)));

    // Backspace -> Delete.
    rt.key(KeyEvent { key: Key::Backspace, mods: Mods::NONE });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hi\nalpha bet");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Delete)));

    // Word delete (Option+Backspace on Mac) -> Delete.
    rt.key(KeyEvent { key: Key::Backspace, mods: Mods::ALT });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hi\nalpha ");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Delete)));

    // Line delete (Cmd+Backspace on Mac) -> Delete.
    rt.key(KeyEvent { key: Key::Backspace, mods: Mods::CMD });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hi\n");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Delete)));

    // Forward Delete and macOS Ctrl+K -> Delete.
    rt.update(|s, _| s.edit.set_caret(0));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Delete, mods: Mods::NONE });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "i\n");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Delete)));

    rt.key(KeyEvent { key: Key::Text("k".into()), mods: Mods { ctrl: true, ..Mods::NONE } });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "\n");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Delete)));

    // Undo (Cmd+Z) -> Undo, Redo (Cmd+Shift+Z) -> Redo.
    rt.key(KeyEvent { key: Key::Command('z'), mods: Mods::CMD });
    rt.frame(0.0);
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Undo)));

    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods { cmd: true, shift: true, ..Mods::NONE },
    });
    rt.frame(0.0);
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Redo)));

    // Windows Ctrl+Y -> Redo.
    rt.set_key_platform(KeyPlatform::Windows);
    rt.key(KeyEvent { key: Key::Command('z'), mods: Mods::CMD });
    rt.frame(0.0);
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Undo)));
    rt.key(KeyEvent { key: Key::Command('y'), mods: Mods::CMD });
    rt.frame(0.0);
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Redo)));

    // Submit (primary+Enter with return_inserts_newline) sees None in on_submit.
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::CMD });
    rt.frame(0.0);
    assert_eq!(rt.state.submits, [None]);

    // Key while a text field is focused sees None in ancestor on_key_preview (element on_key skips focused inputs).
    rt.state.app_keys.clear();
    rt.key(KeyEvent { key: Key::Function(2), mods: Mods::NONE });
    rt.frame(0.0);
    assert!(!rt.state.app_keys.is_empty());
    assert!(rt.state.app_keys.iter().all(Option::is_none));

    // Button press sees None in on_press, and window-level on_key sees None too.
    rt.on_key = Some(|s, _, tx| {
        s.app_keys.push(tx.input_cause());
        false
    });
    let (bx, by) = element_center(&rt, "btn");
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    assert_eq!(rt.state.presses, [None]);
    let keys_before = rt.state.app_keys.len();
    rt.key(KeyEvent { key: Key::Function(2), mods: Mods::NONE });
    rt.frame(0.0);
    assert!(rt.state.app_keys.len() > keys_before);
    assert!(rt.state.app_keys.iter().all(Option::is_none));
    assert!(rt.state.selections.iter().all(Option::is_none));
    assert!(rt.state.input_keys.iter().all(Option::is_none));
}

#[test]
fn cut_paste_and_edit_actions_report_exact_causes() {
    let clipboard = crate::clipboard::memory();
    let mut rt = make_rt("hello world");
    rt.use_clipboard(&clipboard);
    rt.update(|s, _| s.edit.set_selection(0, 5));
    rt.frame(0.0);
    rt.state.changes.clear();
    rt.state.selections.clear();

    // Keyboard Cut -> Cut (copy hook and selection callback both see None).
    rt.key(KeyEvent { key: Key::Command('x'), mods: Mods::CMD });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, " world");
    assert_eq!(rt.state.changes, [Some(InputCause::Cut)]);
    assert_eq!(rt.state.copy_hooks, [None]);
    assert!(rt.state.selections.iter().all(Option::is_none));

    // Clipboard Paste -> Paste (paste hook and selection callback both see None).
    clipboard.set_content(ClipboardContent::new("HELLO"));
    rt.update(|_, tx| tx.request_paste());
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "HELLO world");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Paste)));
    assert_eq!(rt.state.paste_hooks, [None]);
    assert!(rt.state.selections.iter().all(Option::is_none));

    // Host responder EditAction::Undo / Redo / Cut.
    assert!(rt.perform_edit_action(EditAction::Undo));
    rt.frame(0.0);
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Undo)));

    assert!(rt.perform_edit_action(EditAction::Redo));
    rt.frame(0.0);
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Redo)));

    rt.update(|s, _| s.edit.set_selection(0, 5));
    rt.frame(0.0);
    assert!(rt.perform_edit_action(EditAction::Cut));
    rt.frame(0.0);
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Cut)));
    assert!(rt.state.selections.iter().all(Option::is_none));
}

#[test]
fn ime_commit_and_finish_composition_report_ime_commit_never_typed() {
    let mut rt = make_rt("");

    // Direct Ime::Commit -> ImeCommit (never Typed).
    rt.ime(Ime::Preedit("か".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    assert!(rt.state.changes.is_empty(), "preedit alone does not fire on_input_change");

    rt.ime(Ime::Commit("家".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "家");
    assert_eq!(rt.state.changes, [Some(InputCause::ImeCommit)]);
    assert_ne!(rt.state.changes[0], Some(InputCause::Typed));
    assert!(rt.state.selections.iter().all(Option::is_none));

    // Active preedit finalized by finish_composition -> ImeCommit.
    rt.ime(Ime::Preedit("ね".into(), Some((0, 3)), Vec::new()));
    rt.frame(0.0);
    rt.finish_composition();
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "家ね");
    assert_eq!(rt.state.changes, [Some(InputCause::ImeCommit), Some(InputCause::ImeCommit)]);
    assert!(rt.state.selections.iter().all(Option::is_none));
}

#[test]
fn text_drag_drop_insert_and_source_delete_report_drop() {
    let mut rt = make_rt("hello world");

    // 1. External text drop into field -> Drop.
    let (fx, fy) = element_center(&rt, "field");
    rt.drop_text("!", Some((fx, fy)));
    rt.frame(0.0);
    assert!(rt.state.edit.text.contains('!'));
    assert_eq!(rt.state.changes, [Some(InputCause::Drop)]);
    assert!(rt.state.selections.iter().all(Option::is_none));

    // 2. Cross-field drag-move: target insert AND source delete both report Drop.
    rt.update(|s, _| {
        s.edit = TextEdit::new("hello world");
        s.edit.focused = true;
        s.edit.set_selection(0, 5);
        s.other = TextEdit::new("dest ");
    });
    rt.frame(0.0);
    rt.state.changes.clear();
    rt.state.other_changes.clear();
    rt.state.selections.clear();

    let src_path = node_path(&rt, "field");
    let dst_path = node_path(&rt, "other");
    let (core, mut app) = rt.split_mut();
    let mut tx = core.transaction(&app);
    let ok = core.run_text_drag_drop(
        &mut app,
        TextDragDrop {
            source_path: src_path,
            source_range: (0, 5),
            source_read_only: false,
            target_path: dst_path,
            drop_offset: 5,
            copy: false,
            plain_text: None,
        },
        &mut tx,
    );
    assert!(ok);
    assert_eq!(tx.input_cause(), None);
    assert_eq!(rt.state.other.text, "dest hello");
    assert_eq!(rt.state.edit.text, " world");
    assert_eq!(rt.state.other_changes, [Some(InputCause::Drop)]);
    assert_eq!(rt.state.changes, [Some(InputCause::Drop)]);
    assert!(rt.state.selections.iter().all(Option::is_none));
}

#[test]
fn spellcheck_a11y_and_web_autofill_report_replace_and_web_edit_reports_other() {
    // 1. Spellcheck suggestion -> Replace.
    let _spell_guard = crate::spell::with_test_misspelled(|s| {
        s.find("wrnog").map(|p| vec![(p, p + 5)]).unwrap_or_default()
    });
    let mut rt = make_rt("hi wrnog");
    let path = node_path(&rt, "field");
    {
        let cached = FieldMenu::test_suggestion(&path, (3, 8, "wrnog"), "wrong");
        let (core, mut app) = rt.split_mut();
        let mut tx = core.transaction(&app);
        core.field_menu_pick(&mut app, cached, "suggestion-0", &mut tx);
        assert_eq!(tx.input_cause(), None);
    }
    assert_eq!(rt.state.edit.text, "hi wrong");
    assert_eq!(rt.state.changes, [Some(InputCause::Replace)]);
    assert!(rt.state.selections.iter().all(Option::is_none));

    // 2. Accessibility SetValue and ReplaceSelectedText -> Replace.
    assert!(rt.accessibility_action(
        "field",
        Ak::SetValue,
        Some(ActionData::Value("replaced".into())),
    ));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "replaced");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Replace)));

    rt.update(|s, _| s.edit.set_selection(0, 2));
    rt.frame(0.0);
    assert!(rt.accessibility_action(
        "field",
        Ak::ReplaceSelectedText,
        Some(ActionData::Value("RE".into())),
    ));
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "REplaced");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Replace)));
    assert!(rt.state.selections.iter().all(Option::is_none));

    // 3. Web DOM mirror fallback edit -> Other.
    let mut mirror = Mirror::default();
    let event = json!({
        "kind": "edit",
        "key": path.as_str(),
        "base": 0,
        "expected": "REplaced",
        "start": 8,
        "end": 8,
        "text": "!",
        "anchor": 9,
        "focus": 9,
    });
    rt.web_edit(&event, &mut mirror);
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "REplaced!");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Other)));
    assert!(rt.state.selections.iter().all(Option::is_none));

    // 4. Web autofill (peer + secure replace) -> Replace.
    struct Login {
        email: TextEdit,
        pw: TextEdit,
        pw_causes: Vec<Option<InputCause>>,
        pw_sels: Vec<Option<InputCause>>,
    }
    fn login_view(s: &Login, _: &mut Cx<Login>) -> El {
        col().key("form").role("form").size(300.0, 120.0)
            .child(
                text_input(&s.email, style())
                    .key("email")
                    .single_line()
                    .input_mode(InputMode::Email)
                    .autofill(Autofill::Username)
                    .on_edit(|s: &mut Login| &mut s.email),
            )
            .child(
                text_input(&s.pw, style())
                    .key("pw")
                    .single_line()
                    .secure()
                    .autofill(Autofill::CurrentPassword)
                    .on_edit(|s: &mut Login| &mut s.pw)
                    .on_input_change(|s: &mut Login, tx| s.pw_causes.push(tx.input_cause()))
                    .on_input_selection(|s: &mut Login, tx| s.pw_sels.push(tx.input_cause())),
            )
    }
    let mut login_rt = Runtime::new(
        Login {
            email: TextEdit::default(),
            pw: TextEdit::default().secure(),
            pw_causes: Vec::new(),
            pw_sels: Vec::new(),
        },
        login_view,
        (300.0, 120.0),
        Env::default(),
    );
    login_rt.frame(0.0);
    let email_path = node_path(&login_rt, "email");
    let pw_path = node_path(&login_rt, "pw");
    login_rt.set_focus(Some(email_path), true);
    login_rt.frame(0.0);
    let mut login_mirror = Mirror::default();
    assert!(login_rt.web_context(&mut login_mirror));

    login_rt.web_autofill(&pw_path, "secret-1".into(), true);
    login_rt.frame(0.0);
    assert_eq!(login_rt.state.pw.text.as_str(), "secret-1");
    assert_eq!(login_rt.state.pw_causes, [Some(InputCause::Replace)]);
    assert!(login_rt.state.pw_sels.iter().all(Option::is_none));

    login_rt.set_focus(Some(pw_path.clone()), true);
    login_rt.frame(0.0);
    login_rt.web_secure_replace(&pw_path, "secret-2".into());
    login_rt.frame(0.0);
    assert_eq!(login_rt.state.pw.text.as_str(), "secret-2");
    assert_eq!(login_rt.state.pw_causes, [Some(InputCause::Replace), Some(InputCause::Replace)]);
    assert!(login_rt.state.pw_sels.iter().all(Option::is_none));
}

#[test]
fn platform_edit_commands_map_delete_linebreak_and_yank_causes() {
    use crate::edit::{EditCmd, KeyCommands};

    let mut rt = make_rt("hello world");
    rt.core_mut().queue_edit_commands(KeyCommands {
        cmds: vec![EditCmd::DeleteWordBackward],
        from_selector: true,
    });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hello ");
    assert_eq!(rt.state.changes, [Some(InputCause::Delete)]);

    rt.core_mut().queue_edit_commands(KeyCommands {
        cmds: vec![EditCmd::Yank],
        from_selector: true,
    });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hello world");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::Paste)));

    rt.core_mut().queue_edit_commands(KeyCommands {
        cmds: vec![EditCmd::InsertNewlineIgnoringFieldEditor],
        from_selector: true,
    });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "hello world\n");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::LineBreak)));
    assert!(rt.state.selections.iter().all(Option::is_none));

    // Leading no-op DeleteBackward at offset 0 followed by InsertLineBreak must report LineBreak,
    // not Delete.
    rt.update(|s, _| {
        s.edit = TextEdit::new("hello");
        s.edit.focused = true;
        s.edit.set_caret(0);
    });
    rt.frame(0.0);
    rt.state.changes.clear();
    rt.core_mut().queue_edit_commands(KeyCommands {
        cmds: vec![EditCmd::DeleteBackward, EditCmd::InsertLineBreak],
        from_selector: true,
    });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "\nhello");
    assert_eq!(rt.state.changes, [Some(InputCause::LineBreak)]);
}

#[test]
fn secure_field_ime_commit_preserves_ime_commit_cause() {
    use crate::runtime::KeyboardEdit;

    struct SecState {
        pw: TextEdit,
        causes: Vec<Option<InputCause>>,
        sels: Vec<Option<InputCause>>,
    }
    fn sec_view(s: &SecState, _: &mut Cx<SecState>) -> El {
        col().size(300.0, 80.0).child(
            text_input(&s.pw, style())
                .key("pw")
                .single_line()
                .secure()
                .size(260.0, 32.0)
                .on_edit(|s: &mut SecState| &mut s.pw)
                .on_input_change(|s: &mut SecState, tx| s.causes.push(tx.input_cause()))
                .on_input_selection(|s: &mut SecState, tx| s.sels.push(tx.input_cause())),
        )
    }
    let mut pw = TextEdit::default().secure();
    pw.focused = true;
    let mut rt = Runtime::new(
        SecState { pw, causes: Vec::new(), sels: Vec::new() },
        sec_view,
        (300.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. iOS-style KeyboardEdit::Ime(Ime::Commit) on focused secure field -> ImeCommit.
    let target = rt.core().keyboard_target().expect("focused secure field target");
    rt.core_mut()
        .queue_keyboard_edit(target, KeyboardEdit::Ime(Ime::Commit("abc".into())));
    rt.frame(0.0);
    assert_eq!(rt.state.pw.text.as_str(), "abc");
    assert_eq!(rt.state.causes, [Some(InputCause::ImeCommit)]);
    assert!(rt.state.sels.iter().all(Option::is_none));

    // Following ordinary Key::Text still reports Typed (override never leaks).
    rt.key(KeyEvent { key: Key::Text("!".into()), mods: Mods::NONE });
    rt.frame(0.0);
    assert_eq!(rt.state.pw.text.as_str(), "abc!");
    assert_eq!(rt.state.causes.last().copied(), Some(Some(InputCause::Typed)));

    // 2. Android-style commit_secure_text -> ImeCommit.
    assert!(rt.core_mut().commit_secure_text("xyz".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.pw.text.as_str(), "abc!xyz");
    assert_eq!(rt.state.causes.last().copied(), Some(Some(InputCause::ImeCommit)));

    // Following ordinary Key::Text still reports Typed.
    rt.key(KeyEvent { key: Key::Text("?".into()), mods: Mods::NONE });
    rt.frame(0.0);
    assert_eq!(rt.state.pw.text.as_str(), "abc!xyz?");
    assert_eq!(rt.state.causes.last().copied(), Some(Some(InputCause::Typed)));
    assert!(rt.state.sels.iter().all(Option::is_none));
}

#[test]
fn multiline_text_key_with_linebreak_reports_line_break_cause() {
    let mut rt = make_rt("a");

    rt.key(KeyEvent { key: Key::Text("\n".into()), mods: Mods::NONE });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "a\n");
    assert_eq!(rt.state.changes, [Some(InputCause::LineBreak)]);

    rt.key(KeyEvent { key: Key::Text("\r".into()), mods: Mods::NONE });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "a\n\r");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::LineBreak)));

    rt.key(KeyEvent { key: Key::Text("\r\n".into()), mods: Mods::NONE });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "a\n\r\n");
    assert_eq!(rt.state.changes.last().copied(), Some(Some(InputCause::LineBreak)));

    // On a single-line plain field, interior line breaks collapse to a space so Key::Text("x\ny")
    // reports Typed.
    struct Single {
        edit: TextEdit,
        causes: Vec<Option<InputCause>>,
    }
    fn single_view(s: &Single, _: &mut Cx<Single>) -> El {
        col().size(300.0, 60.0).child(
            text_input(&s.edit, style())
                .key("single")
                .single_line()
                .size(260.0, 32.0)
                .on_edit(|s: &mut Single| &mut s.edit)
                .on_input_change(|s: &mut Single, tx| s.causes.push(tx.input_cause())),
        )
    }
    let mut edit = TextEdit::default();
    edit.focused = true;
    let mut srt = Runtime::new(
        Single { edit, causes: Vec::new() },
        single_view,
        (300.0, 60.0),
        Env::new(true, 1.0),
    );
    srt.frame(0.0);
    srt.key(KeyEvent { key: Key::Text("x\ny".into()), mods: Mods::NONE });
    srt.frame(0.0);
    assert_eq!(srt.state.edit.text, "x y");
    assert_eq!(srt.state.causes, [Some(InputCause::Typed)]);
}
