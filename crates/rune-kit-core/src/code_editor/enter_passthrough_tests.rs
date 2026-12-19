use rune::{Cx, El, Env, Ime, Key, KeyEvent, Mods, Runtime, TextEdit, col, el};

use super::edit::{EditOptions, handle_code_key};
use super::{CodeEditor, IndentStyle};
use crate::{Kit, State};

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(0.0);
}

fn press_shift<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(0.0);
}

fn press_primary<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    let mods = if cfg!(any(target_os = "macos", target_os = "ios")) {
        Mods { cmd: true, logo: true, ..Mods::default() }
    } else {
        Mods { cmd: true, ctrl: true, ..Mods::default() }
    };
    rt.key(KeyEvent { key, mods });
    rt.frame(0.0);
}

fn focus_input<S: 'static>(rt: &mut Runtime<S>) {
    let r = find(rt, "input").expect("input element").rect;
    rt.pointer_down(r[0] + 4.0, r[1] + 4.0);
    rt.pointer_up(r[0] + 4.0, r[1] + 4.0);
    rt.frame(0.0);
}

#[test]
fn handle_code_key_gates_plain_enter_on_handle_enter_option() {
    let enter = KeyEvent { key: Key::Enter, mods: Mods::default() };

    let mut passthrough = TextEdit::new("  if ok {");
    passthrough.set_caret(passthrough.text.len());
    let handled = handle_code_key(
        &mut passthrough,
        &enter,
        EditOptions {
            indent: IndentStyle::Spaces(4),
            indent_with_tab: true,
            handle_enter: false,
            auto_indent: true,
            auto_close_pairs: false,
        },
    );
    assert!(!handled, "handle_enter(false) must decline plain Enter");
    assert_eq!(passthrough.text, "  if ok {");

    let mut owned = TextEdit::new("  if ok {");
    owned.set_caret(owned.text.len());
    let handled = handle_code_key(
        &mut owned,
        &enter,
        EditOptions {
            indent: IndentStyle::Spaces(4),
            indent_with_tab: true,
            handle_enter: true,
            auto_indent: true,
            auto_close_pairs: false,
        },
    );
    assert!(handled, "handle_enter(true) must consume plain Enter");
    assert_eq!(owned.text, "  if ok {\n      ");
}

#[test]
fn default_handle_enter_inserts_newline_and_auto_indents_without_submitting() {
    struct S {
        code: TextEdit,
        auto_indent: bool,
        changes: usize,
        submitted: usize,
        default_presses: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(
                CodeEditor::new(&s.code)
                    .auto_indent(s.auto_indent)
                    .on_edit(|s: &mut S| &mut s.code)
                    .on_change(|s: &mut S, _| s.changes += 1)
                    .on_submit(|s: &mut S, _| s.submitted += 1)
                    .build(&k),
            )
            .child(
                el().key("default-btn")
                    .size(80.0, 24.0)
                    .default_button()
                    .on_press(|s: &mut S| s.default_presses += 1),
            )
    }

    let mut code = TextEdit::new("    if ok {");
    code.set_caret(code.text.len());
    let mut rt = Runtime::new(
        S { code, auto_indent: true, changes: 0, submitted: 0, default_presses: 0 },
        view,
        (360.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    focus_input(&mut rt);
    rt.update(|s, _| s.code.set_caret(s.code.text.len()));
    rt.frame(0.0);

    // Default handle_enter(true) auto-indents plain Enter and does not submit or press default button.
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "    if ok {\n        ");
    assert_eq!(rt.state.changes, 1);
    assert_eq!(rt.state.submitted, 0);
    assert_eq!(rt.state.default_presses, 0);

    // auto_indent(false) with default handle_enter(true) inserts a raw newline without submitting.
    rt.update(|s, _| {
        s.auto_indent = false;
        s.code.replace_text("    plain");
        s.code.set_caret(s.code.text.len());
    });
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "    plain\n");
    assert_eq!(rt.state.changes, 2);
    assert_eq!(rt.state.submitted, 0);
    assert_eq!(rt.state.default_presses, 0);

    // Cmd/Ctrl+Enter still submits.
    press_primary(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "    plain\n");
    assert_eq!(rt.state.submitted, 1);
    assert_eq!(rt.state.default_presses, 0);
}

#[test]
fn handle_enter_false_fires_on_submit_and_keeps_shift_enter_newline() {
    struct S {
        code: TextEdit,
        changes: usize,
        submitted: usize,
        default_presses: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(
                CodeEditor::new(&s.code)
                    .handle_enter(false)
                    .on_edit(|s: &mut S| &mut s.code)
                    .on_change(|s: &mut S, _| s.changes += 1)
                    .on_submit(|s: &mut S, _| s.submitted += 1)
                    .build(&k),
            )
            .child(
                el().key("default-btn")
                    .size(80.0, 24.0)
                    .default_button()
                    .on_press(|s: &mut S| s.default_presses += 1),
            )
    }

    let mut code = TextEdit::new("    let x = 1;");
    code.set_caret(code.text.len());
    let mut rt = Runtime::new(
        S { code, changes: 0, submitted: 0, default_presses: 0 },
        view,
        (360.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    focus_input(&mut rt);
    rt.update(|s, _| s.code.set_caret(s.code.text.len()));
    rt.frame(0.0);

    // Plain Enter passes through to default TextEdit and fires on_submit without mutating text.
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "    let x = 1;");
    assert_eq!(rt.state.changes, 0);
    assert_eq!(rt.state.submitted, 1);
    assert_eq!(rt.state.default_presses, 0);

    // Shift+Enter still inserts a newline via TextEdit without submitting.
    press_shift(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "    let x = 1;\n");
    assert_eq!(rt.state.changes, 1);
    assert_eq!(rt.state.submitted, 1);
    assert_eq!(rt.state.default_presses, 0);

    // Multi-caret on default TextEdit: plain Enter submits, Shift+Enter inserts a newline at each caret.
    rt.update(|s, _| {
        s.code.replace_text("a1b2");
        s.code.set_caret(1);
        s.code.add_caret(3);
    });
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "a1b2");
    assert_eq!(rt.state.submitted, 2);

    press_shift(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "a\n1b\n2");
    assert_eq!(rt.state.changes, 2);
    assert_eq!(rt.state.submitted, 2);
}

#[test]
fn handle_enter_false_without_on_submit_delegates_plain_enter_to_default_button() {
    struct S {
        code: TextEdit,
        handle_enter: bool,
        default_presses: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(
                CodeEditor::new(&s.code)
                    .handle_enter(s.handle_enter)
                    .on_edit(|s: &mut S| &mut s.code)
                    .build(&k),
            )
            .child(
                el().key("default-btn")
                    .size(80.0, 24.0)
                    .default_button()
                    .on_press(|s: &mut S| s.default_presses += 1),
            )
    }

    let mut code = TextEdit::new("  send me");
    code.set_caret(code.text.len());
    let mut rt = Runtime::new(
        S { code, handle_enter: false, default_presses: 0 },
        view,
        (360.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    focus_input(&mut rt);
    rt.update(|s, _| s.code.set_caret(s.code.text.len()));
    rt.frame(0.0);

    // Plain Enter reaches the window's default_button when no on_submit is attached.
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "  send me");
    assert_eq!(rt.state.default_presses, 1);

    // Shift+Enter inserts a newline without pressing the default button.
    press_shift(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "  send me\n");
    assert_eq!(rt.state.default_presses, 1);

    // Re-enabling handle_enter(true) restores code-editor Enter handling and shields default_button.
    rt.update(|s, _| {
        s.handle_enter = true;
        s.code.replace_text("  fn f() {");
        s.code.set_caret(s.code.text.len());
    });
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "  fn f() {\n      ");
    assert_eq!(rt.state.default_presses, 1);
}

#[test]
fn on_key_returning_true_consumes_enter_before_submit_and_default_button() {
    struct S {
        code: TextEdit,
        consume_enter: bool,
        on_key_hits: usize,
        submitted: usize,
        default_presses: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(
                CodeEditor::new(&s.code)
                    .handle_enter(false)
                    .on_edit(|s: &mut S| &mut s.code)
                    .on_key(|s: &mut S, ev, _| {
                        if ev.key == Key::Enter {
                            s.on_key_hits += 1;
                            return s.consume_enter;
                        }
                        false
                    })
                    .on_submit(|s: &mut S, _| s.submitted += 1)
                    .build(&k),
            )
            .child(
                el().key("default-btn")
                    .size(80.0, 24.0)
                    .default_button()
                    .on_press(|s: &mut S| s.default_presses += 1),
            )
    }

    let mut code = TextEdit::new("query");
    code.set_caret(code.text.len());
    let mut rt = Runtime::new(
        S { code, consume_enter: true, on_key_hits: 0, submitted: 0, default_presses: 0 },
        view,
        (360.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    focus_input(&mut rt);

    // Returning true from on_key stops Enter before TextEdit submit and default_button.
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.on_key_hits, 1);
    assert_eq!(rt.state.submitted, 0);
    assert_eq!(rt.state.default_presses, 0);
    assert_eq!(rt.state.code.text, "query");

    // Returning false lets Enter pass through to on_submit.
    rt.update(|s, _| s.consume_enter = false);
    rt.frame(0.0);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.on_key_hits, 2);
    assert_eq!(rt.state.submitted, 1);
    assert_eq!(rt.state.default_presses, 0);
    assert_eq!(rt.state.code.text, "query");
}

#[test]
fn handle_enter_false_respects_return_inserts_newline_including_multi_caret_and_primary_submit() {
    struct S {
        code: TextEdit,
        changes: usize,
        submitted: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        CodeEditor::new(&s.code)
            .handle_enter(false)
            .on_edit(|s: &mut S| &mut s.code)
            .on_change(|s: &mut S, _| s.changes += 1)
            .on_submit(|s: &mut S, _| s.submitted += 1)
            .build(&k)
    }

    let mut code = TextEdit::new("    hi").with_return_inserts_newline(true);
    code.set_caret(code.text.len());
    let mut rt = Runtime::new(
        S { code, changes: 0, submitted: 0 },
        view,
        (360.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    focus_input(&mut rt);
    rt.update(|s, _| s.code.set_caret(s.code.text.len()));
    rt.frame(0.0);

    // Single caret: plain Enter inserts a raw newline via TextEdit (no auto-indent, no submit).
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "    hi\n");
    assert_eq!(rt.state.changes, 1);
    assert_eq!(rt.state.submitted, 0);

    // Multi-caret: plain Enter inserts a newline at every caret without submitting.
    rt.update(|s, _| {
        s.code.replace_text("a1b2");
        s.code.set_caret(1);
        s.code.add_caret(3);
    });
    rt.frame(0.0);
    assert!(rt.state.code.return_inserts_newline());
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "a\n1b\n2");
    assert_eq!(rt.state.changes, 2);
    assert_eq!(rt.state.submitted, 0);

    // Cmd/Ctrl+Enter still submits even with return_inserts_newline(true) and multiple carets.
    press_primary(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "a\n1b\n2");
    assert_eq!(rt.state.submitted, 1);
}

#[test]
fn ime_composition_blocks_enter_passthrough_until_committed() {
    struct S {
        code: TextEdit,
        submitted: usize,
        default_presses: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(
                CodeEditor::new(&s.code)
                    .handle_enter(false)
                    .on_edit(|s: &mut S| &mut s.code)
                    .on_submit(|s: &mut S, _| s.submitted += 1)
                    .build(&k),
            )
            .child(
                el().key("default-btn")
                    .size(80.0, 24.0)
                    .default_button()
                    .on_press(|s: &mut S| s.default_presses += 1),
            )
    }

    let mut code = TextEdit::new("hello ");
    code.set_caret(code.text.len());
    let mut rt = Runtime::new(
        S { code, submitted: 0, default_presses: 0 },
        view,
        (360.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    focus_input(&mut rt);
    rt.update(|s, _| s.code.set_caret(s.code.text.len()));
    rt.frame(0.0);

    // Open an IME composition: plain Enter belongs to the input method, never submitting.
    rt.ime(Ime::Preedit("nihon".into(), Some((5, 5)), Vec::new()));
    rt.frame(0.0);
    assert!(rt.state.code.is_composing());

    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.submitted, 0);
    assert_eq!(rt.state.default_presses, 0);
    assert_eq!(rt.state.code.text, "hello ");
    assert!(rt.state.code.is_composing());

    // Once committed, plain Enter submits normally.
    rt.ime(Ime::Commit("日本".into()));
    rt.frame(0.0);
    assert!(!rt.state.code.is_composing());
    assert_eq!(rt.state.code.text, "hello 日本");

    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.submitted, 1);
    assert_eq!(rt.state.default_presses, 0);
}

#[test]
fn read_only_and_disabled_guard_enter_passthrough() {
    struct S {
        code: TextEdit,
        read_only: bool,
        disabled: bool,
        show_default_button: bool,
        changes: usize,
        submitted: usize,
        default_presses: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut ed = CodeEditor::new(&s.code)
            .handle_enter(false)
            .read_only(s.read_only)
            .on_edit(|s: &mut S| &mut s.code)
            .on_change(|s: &mut S, _| s.changes += 1)
            .on_submit(|s: &mut S, _| s.submitted += 1);
        if s.disabled {
            ed = ed.state(State::Disabled);
        }
        let mut root = col().gap(8.0).child(ed.build(&k));
        if s.show_default_button {
            root = root.child(
                el().key("default-btn")
                    .size(80.0, 24.0)
                    .default_button()
                    .on_press(|s: &mut S| s.default_presses += 1),
            );
        }
        root
    }

    // Read-only editor stays focusable, but Enter / Shift+Enter / Cmd+Enter neither edit nor submit.
    let mut rt = Runtime::new(
        S {
            code: TextEdit::new("const X = 1;"),
            read_only: true,
            disabled: false,
            show_default_button: true,
            changes: 0,
            submitted: 0,
            default_presses: 0,
        },
        view,
        (360.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    focus_input(&mut rt);
    assert!(rt.state.code.focused);

    press(&mut rt, Key::Enter);
    press_shift(&mut rt, Key::Enter);
    press_primary(&mut rt, Key::Enter);
    assert_eq!(rt.state.code.text, "const X = 1;");
    assert_eq!(rt.state.changes, 0);
    assert_eq!(rt.state.submitted, 0);
    assert_eq!(rt.state.default_presses, 0);

    // Disabled editor does not accept focus, edits, or submit callbacks on any Enter chord.
    let mut rt_disabled = Runtime::new(
        S {
            code: TextEdit::new("const Y = 2;"),
            read_only: false,
            disabled: true,
            show_default_button: false,
            changes: 0,
            submitted: 0,
            default_presses: 0,
        },
        view,
        (360.0, 240.0),
        Env::new(true, 1.0),
    );
    rt_disabled.frame(0.0);
    focus_input(&mut rt_disabled);
    assert!(!rt_disabled.state.code.focused);

    press(&mut rt_disabled, Key::Enter);
    press_shift(&mut rt_disabled, Key::Enter);
    press_primary(&mut rt_disabled, Key::Enter);
    assert_eq!(rt_disabled.state.code.text, "const Y = 2;");
    assert_eq!(rt_disabled.state.changes, 0);
    assert_eq!(rt_disabled.state.submitted, 0);
}

#[test]
fn rich_text_in_code_editor_with_indent_with_tab_false_moves_focus() {
    struct S { code: TextEdit }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .child(CodeEditor::new(&s.code).indent_with_tab(false).on_edit(|s: &mut S| &mut s.code).build(&k))
            .child(el().key("next").focusable(true).size(80.0, 24.0))
    }
    let mut code = TextEdit::from_parts("let x = 1;", vec![], vec![rune::Block::Code]).rich();
    code.set_caret(0);
    code.focused = true;
    let mut rt = Runtime::new(S { code }, view, (360.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    press(&mut rt, Key::Tab);
    assert!(!rt.state.code.focused && rt.state.code.text == "let x = 1;");
}
