//! Headless `Runtime` tests for Smart Quotes, Smart Dashes, macOS/system Text Replacement,
//! single-step Cmd+Z substitution revert, suppression on secure/URL/email/code fields,
//! and 64-bit `El` / `Node` size invariants.

use super::*;
use crate::{
    Block, Cx, El, Env, Ime, InputMode, Key, KeyEvent, KeyPlatform, Mark, MarkRange, Mods,
    TextEdit, TextReplacement, TextSubstitutions, TextStyle, col, text_input,
};

fn style() -> TextStyle {
    TextStyle::new(14.0, 400.0)
}

fn focus_field<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let (x, y) = rt.find(key).expect("field should be laid out");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

fn type_str<S: 'static>(rt: &mut Runtime<S>, s: &str) {
    for ch in s.chars() {
        let mut buf = [0u8; 4];
        let text = ch.encode_utf8(&mut buf).to_owned();
        rt.key(KeyEvent {
            key: Key::Text(text),
            mods: Mods::default(),
        });
        rt.frame(0.0);
    }
}

fn cmd_z<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent {
        key: Key::Command('z'),
        mods: Mods { cmd: true, ..Mods::default() },
    });
    rt.frame(0.0);
}

#[test]
fn el_and_node_size_budgets_stay_untouched() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must stay packed at 160 bytes");
        assert_eq!(std::mem::size_of::<Node>(), 136, "Node must stay packed at 136 bytes");
        assert!(std::mem::size_of::<crate::el::ElCold>() <= 160);
        assert!(std::mem::size_of::<crate::runtime::types::NodeCold>() <= 160);
        assert!(std::mem::size_of::<crate::el::Handlers>() <= 128);
    }
}

#[test]
fn runtime_smart_quotes_dashes_and_cmd_z_revert_only_substitution() {
    struct S {
        edit: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(320.0, 120.0).child(
            text_input(&s.edit, style())
                .key("prose")
                .size(300.0, 80.0)
                .autofocus()
                .text_substitutions(TextSubstitutions::PROSE)
                .on_edit(|s: &mut S| &mut s.edit),
        )
    }

    let mut rt = Runtime::new(
        S { edit: TextEdit::default() },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_key_platform(KeyPlatform::Mac);
    rt.frame(0.0);
    focus_field(&mut rt, "prose");

    type_str(&mut rt, "\"don't\" ");
    assert_eq!(rt.state.edit.text, "\u{201C}don\u{2019}t\u{201D} ");

    // Type opening straight quote, then Cmd+Z reverts only `“` -> `"` while keeping `"`.
    type_str(&mut rt, "\"");
    assert_eq!(rt.state.edit.text, "\u{201C}don\u{2019}t\u{201D} \u{201C}");
    cmd_z(&mut rt);
    assert_eq!(rt.state.edit.text, "\u{201C}don\u{2019}t\u{201D} \"");

    // Smart Dashes: `--` -> `–`, Cmd+Z -> `--`, then `-` -> `—`.
    type_str(&mut rt, "a--");
    assert_eq!(rt.state.edit.text, "\u{201C}don\u{2019}t\u{201D} \"a\u{2013}");
    cmd_z(&mut rt);
    assert_eq!(rt.state.edit.text, "\u{201C}don\u{2019}t\u{201D} \"a--");
    type_str(&mut rt, "-");
    assert_eq!(rt.state.edit.text, "\u{201C}don\u{2019}t\u{201D} \"a\u{2014}");
}

#[test]
fn runtime_system_text_replacement_triggers_on_word_boundary_and_reverts() {
    let _guard = crate::spell::with_test_replacements(vec![
        ("omw".into(), "On my way!".into()),
        ("brb".into(), "Be right back".into()),
    ]);

    struct S {
        edit: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(320.0, 120.0).child(
            text_input(&s.edit, style())
                .key("prose")
                .size(300.0, 80.0)
                .autofocus()
                .return_inserts_newline(true)
                .text_replacement(true)
                .on_edit(|s: &mut S| &mut s.edit),
        )
    }

    let mut rt = Runtime::new(
        S { edit: TextEdit::default() },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_key_platform(KeyPlatform::Mac);
    rt.frame(0.0);
    focus_field(&mut rt, "prose");

    // Space boundary expands `omw` -> `On my way! ` and Cmd+Z reverts only the expansion.
    type_str(&mut rt, "omw ");
    assert_eq!(rt.state.edit.text, "On my way! ");
    cmd_z(&mut rt);
    assert_eq!(rt.state.edit.text, "omw ");

    // Mid-word suffix `fromw ` must not expand.
    type_str(&mut rt, "fromw ");
    assert_eq!(rt.state.edit.text, "omw fromw ");

    // Enter newline boundary expands `brb` -> `Be right back\n`, Cmd+Z -> `brb\n`.
    type_str(&mut rt, "brb");
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.edit.text, "omw fromw Be right back\n");
    cmd_z(&mut rt);
    assert_eq!(rt.state.edit.text, "omw fromw brb\n");
}

#[test]
fn runtime_substitutions_suppressed_on_secure_url_email_and_code_fields() {
    let _guard = crate::spell::with_test_replacements(vec![
        ("omw".into(), "On my way!".into()),
    ]);

    struct S {
        secure: TextEdit,
        url: TextEdit,
        email: TextEdit,
        code: TextEdit,
        active: u8,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let field = match s.active {
            0 => text_input(&s.secure, style())
                .key("secure")
                .size(300.0, 40.0)
                .autofocus()
                .secure()
                .text_substitutions(TextSubstitutions::PROSE)
                .on_edit(|s: &mut S| &mut s.secure),
            1 => text_input(&s.url, style())
                .key("url")
                .size(300.0, 40.0)
                .autofocus()
                .input_mode(InputMode::Url)
                .text_substitutions(TextSubstitutions::PROSE)
                .on_edit(|s: &mut S| &mut s.url),
            2 => text_input(&s.email, style())
                .key("email")
                .size(300.0, 40.0)
                .autofocus()
                .input_mode(InputMode::Email)
                .text_substitutions(TextSubstitutions::PROSE)
                .on_edit(|s: &mut S| &mut s.email),
            _ => text_input(&s.code, style())
                .key("code")
                .size(300.0, 40.0)
                .autofocus()
                .text_substitutions(TextSubstitutions::PROSE)
                .on_edit(|s: &mut S| &mut s.code),
        };
        col().size(320.0, 120.0).child(field)
    }

    let mut code = TextEdit::new("").rich();
    code.set_block(Block::Code);

    let mut rt = Runtime::new(
        S {
            secure: TextEdit::default().with_substitutions(TextSubstitutions::PROSE),
            url: TextEdit::default().with_substitutions(TextSubstitutions::PROSE),
            email: TextEdit::default().with_substitutions(TextSubstitutions::PROSE),
            code,
            active: 0,
        },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    focus_field(&mut rt, "secure");

    type_str(&mut rt, "\"omw\" -- ");
    assert_eq!(rt.state.secure.text, "\"omw\" -- ", "secure password field must never substitute");

    rt.update(|s, _| s.active = 1);
    rt.frame(0.0);
    focus_field(&mut rt, "url");
    type_str(&mut rt, "\"omw\" -- ");
    assert_eq!(rt.state.url.text, "\"omw\" -- ", "URL field must never substitute");

    rt.update(|s, _| s.active = 2);
    rt.frame(0.0);
    focus_field(&mut rt, "email");
    type_str(&mut rt, "\"omw\" -- ");
    assert_eq!(rt.state.email.text, "\"omw\" -- ", "Email field must never substitute");

    rt.update(|s, _| s.active = 3);
    rt.frame(0.0);
    focus_field(&mut rt, "code");
    type_str(&mut rt, "\"omw\" -- ");
    assert_eq!(rt.state.code.text, "\"omw\" -- ", "Code block must never substitute");
}

#[test]
fn runtime_ime_commit_triggers_substitutions_on_prose_field() {
    let _guard = crate::spell::with_test_replacements(vec![
        ("omw".into(), "On my way!".into()),
    ]);

    struct S {
        edit: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(320.0, 120.0).child(
            text_input(&s.edit, style())
                .key("prose")
                .size(300.0, 80.0)
                .autofocus()
                .text_substitutions(TextSubstitutions::PROSE)
                .on_edit(|s: &mut S| &mut s.edit),
        )
    }

    let mut rt = Runtime::new(
        S { edit: TextEdit::default() },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_key_platform(KeyPlatform::Mac);
    rt.frame(0.0);
    focus_field(&mut rt, "prose");

    for chunk in ["\"", "o", "m", "w", " ", "-", "-"] {
        rt.ime(Ime::Commit(chunk.into()));
        rt.frame(0.0);
    }
    assert_eq!(rt.state.edit.text, "\u{201C}On my way! \u{2013}");
}

fn press_space<S: 'static>(rt: &mut Runtime<S>, mods: Mods, repeat: bool) {
    let ev = KeyEvent { key: Key::Text(" ".into()), mods };
    if repeat {
        rt.repeat_key(ev);
    } else {
        rt.key(ev);
    }
    rt.frame(0.0);
}

#[test]
fn runtime_smart_period_timing_repeat_undo_and_triple_space() {
    assert!(!crate::spell::SystemSubstitutionPrefs::default().smart_period);

    struct S {
        edit: TextEdit,
        changes: usize,
        swallow_space: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().size(320.0, 120.0).child(
            text_input(&s.edit, style())
                .key("prose")
                .size(300.0, 80.0)
                .autofocus()
                .smart_period(true)
                .on_input_key(|s: &mut S, ev, _| {
                    s.swallow_space && matches!(&ev.key, Key::Text(t) if t == " ")
                })
                .on_input_change(|s: &mut S, _| s.changes += 1)
                .on_edit(|s: &mut S| &mut s.edit),
        )
    }

    let mut rt = Runtime::new(
        S { edit: TextEdit::default(), changes: 0, swallow_space: false },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_key_platform(KeyPlatform::Mac);
    rt.frame(0.0);
    focus_field(&mut rt, "prose");

    // Double-space within window fires `on_input_change` once on the second space.
    type_str(&mut rt, "hello");
    let before = rt.state.changes;
    press_space(&mut rt, Mods::default(), false);
    rt.frame(0.5);
    press_space(&mut rt, Mods::default(), false);
    assert_eq!(rt.state.edit.text, "hello. ");
    assert_eq!(rt.state.changes, before + 2);

    // Triple-space inserts a plain space without adding another period.
    press_space(&mut rt, Mods::default(), false);
    assert_eq!(rt.state.edit.text, "hello.  ");

    // Cmd+Z after double-space reverts `". "` -> `"  "`, and a follow-up space does not re-trigger.
    type_str(&mut rt, "next");
    press_space(&mut rt, Mods::default(), false);
    press_space(&mut rt, Mods::default(), false);
    assert_eq!(rt.state.edit.text, "hello.  next. ");
    cmd_z(&mut rt);
    assert_eq!(rt.state.edit.text, "hello.  next  ");
    press_space(&mut rt, Mods::default(), false);
    assert_eq!(rt.state.edit.text, "hello.  next   ");

    // Timeout (> 1000 ms) inserts two spaces.
    type_str(&mut rt, "slow");
    press_space(&mut rt, Mods::default(), false);
    rt.frame(1.1);
    press_space(&mut rt, Mods::default(), false);
    assert!(rt.state.edit.text.ends_with("slow  "));

    // Held-key repeat does not trigger or stay armed.
    type_str(&mut rt, "hold");
    press_space(&mut rt, Mods::default(), false);
    press_space(&mut rt, Mods::default(), true);
    press_space(&mut rt, Mods::default(), false);
    assert!(rt.state.edit.text.ends_with("hold   "));

    // Consumed `on_input_key` disarms pending space.
    type_str(&mut rt, "hook");
    press_space(&mut rt, Mods::default(), false);
    rt.update(|s, _| s.swallow_space = true);
    rt.frame(0.0);
    press_space(&mut rt, Mods::default(), false);
    rt.update(|s, _| s.swallow_space = false);
    rt.frame(0.0);
    press_space(&mut rt, Mods::default(), false);
    assert!(rt.state.edit.text.ends_with("hook  "));

    // Pointer click inside the field disarms pending space even when focus stays put.
    rt.update(|s, _| {
        s.edit = TextEdit::default();
        s.edit.focused = true;
    });
    rt.frame(0.0);
    type_str(&mut rt, "click");
    press_space(&mut rt, Mods::default(), false);
    let (x, y) = rt.find("prose").expect("prose rect");
    rt.pointer_down(x + 120.0, y);
    rt.pointer_up(x + 120.0, y);
    rt.frame(0.0);
    press_space(&mut rt, Mods::default(), false);
    assert_eq!(rt.state.edit.text, "click  ");

    // Modified space (Ctrl+Space / Alt+Space) does not trigger.
    type_str(&mut rt, "mod");
    press_space(&mut rt, Mods::default(), false);
    press_space(&mut rt, Mods { ctrl: true, ..Mods::default() }, false);
    press_space(&mut rt, Mods::default(), false);
    assert!(rt.state.edit.text.ends_with("mod  "));
}

#[test]
fn runtime_smart_period_edge_cases_and_suppression() {
    struct S {
        prose: TextEdit,
        other: TextEdit,
        secure: TextEdit,
        url: TextEdit,
        code_blk: TextEdit,
        code_mark: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .size(320.0, 260.0)
            .child(
                text_input(&s.prose, style())
                    .key("prose")
                    .size(300.0, 40.0)
                    .smart_period(true)
                    .text_replacement(true)
                    .text_replacements([TextReplacement::new("omw", "On my way!")])
                    .on_edit(|s: &mut S| &mut s.prose),
            )
            .child(
                text_input(&s.other, style())
                    .key("other")
                    .size(300.0, 40.0)
                    .smart_period(true)
                    .on_edit(|s: &mut S| &mut s.other),
            )
            .child(
                text_input(&s.secure, style())
                    .key("secure")
                    .size(300.0, 40.0)
                    .secure()
                    .smart_period(true)
                    .on_edit(|s: &mut S| &mut s.secure),
            )
            .child(
                text_input(&s.url, style())
                    .key("url")
                    .size(300.0, 40.0)
                    .input_mode(InputMode::Url)
                    .smart_period(true)
                    .on_edit(|s: &mut S| &mut s.url),
            )
            .child(
                text_input(&s.code_blk, style())
                    .key("code_blk")
                    .size(300.0, 40.0)
                    .smart_period(true)
                    .on_edit(|s: &mut S| &mut s.code_blk),
            )
            .child(
                text_input(&s.code_mark, style())
                    .key("code_mark")
                    .size(300.0, 40.0)
                    .smart_period(true)
                    .on_edit(|s: &mut S| &mut s.code_mark),
            )
    }

    let mut code_blk = TextEdit::new("").rich();
    code_blk.set_block(Block::Code);
    let mut code_mark = TextEdit::from_parts(
        "foo",
        vec![MarkRange::new(0..3, Mark::Code)],
        vec![Block::Paragraph],
    );
    code_mark.set_caret(3);

    let mut rt = Runtime::new(
        S {
            prose: TextEdit::default(),
            other: TextEdit::default(),
            secure: TextEdit::default(),
            url: TextEdit::default(),
            code_blk,
            code_mark,
        },
        view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.set_key_platform(KeyPlatform::Mac);
    rt.frame(0.0);
    focus_field(&mut rt, "prose");

    // Start-of-text spaces and punctuation never substitute; closing delimiter does.
    type_str(&mut rt, "  hi!  (ok)  ");
    assert_eq!(rt.state.prose.text, "  hi!  (ok). ");

    // After text replacement (`omw ` -> `On my way! `), a second space does not append a period.
    type_str(&mut rt, "omw  ");
    assert_eq!(rt.state.prose.text, "  hi!  (ok). On my way!  ");

    // Replacing a non-empty selection with Space does not arm period substitution.
    rt.update(|s, _| {
        s.prose = TextEdit::new("hellox");
        s.prose.focused = true;
        s.prose.set_selection(5, 6);
    });
    rt.frame(0.0);
    type_str(&mut rt, "  ");
    assert_eq!(rt.state.prose.text, "hello  ");

    // IME events (including Enabled, empty preedit, preedit, and commit) clear armed state.
    rt.update(|s, _| {
        s.prose = TextEdit::new("hi");
        s.prose.focused = true;
        s.prose.set_caret(2);
    });
    rt.frame(0.0);
    press_space(&mut rt, Mods::default(), false);
    rt.ime(Ime::Enabled);
    rt.frame(0.0);
    press_space(&mut rt, Mods::default(), false);
    assert_eq!(rt.state.prose.text, "hi  ");

    type_str(&mut rt, "em ");
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.frame(0.0);
    press_space(&mut rt, Mods::default(), false);
    assert_eq!(rt.state.prose.text, "hi  em  ");

    rt.update(|s, _| {
        s.prose = TextEdit::new("hi");
        s.prose.focused = true;
        s.prose.set_caret(2);
    });
    rt.frame(0.0);
    press_space(&mut rt, Mods::default(), false);
    rt.ime(Ime::Preedit("a".into(), Some((0, 1)), Vec::new()));
    rt.frame(0.0);
    rt.ime(Ime::Preedit(String::new(), None, Vec::new()));
    rt.frame(0.0);
    press_space(&mut rt, Mods::default(), false);
    assert_eq!(rt.state.prose.text, "hi  ");

    type_str(&mut rt, "ok");
    rt.ime(Ime::Commit(" ".into()));
    rt.frame(0.0);
    press_space(&mut rt, Mods::default(), false);
    assert_eq!(rt.state.prose.text, "hi  ok  ");

    type_str(&mut rt, "yo ");
    rt.ime(Ime::Commit(" ".into()));
    rt.frame(0.0);
    assert_eq!(rt.state.prose.text, "hi  ok  yo  ");

    // Focus change to another field and back disarms pending space.
    rt.update(|s, _| {
        s.prose = TextEdit::default();
        s.prose.focused = true;
    });
    rt.frame(0.0);
    type_str(&mut rt, "tab ");
    focus_field(&mut rt, "other");
    focus_field(&mut rt, "prose");
    press_space(&mut rt, Mods::default(), false);
    assert_eq!(rt.state.prose.text, "tab  ");

    // Secure, URL, Block::Code, and Mark::Code suppress smart_period.
    focus_field(&mut rt, "secure");
    type_str(&mut rt, "pass  ");
    assert_eq!(rt.state.secure.text, "pass  ");

    focus_field(&mut rt, "url");
    type_str(&mut rt, "example  ");
    assert_eq!(rt.state.url.text, "example  ");

    focus_field(&mut rt, "code_blk");
    type_str(&mut rt, "let  ");
    assert_eq!(rt.state.code_blk.text, "let  ");

    focus_field(&mut rt, "code_mark");
    rt.update(|s, _| s.code_mark.set_caret(3));
    rt.frame(0.0);
    type_str(&mut rt, "  ");
    assert_eq!(rt.state.code_mark.text, "foo  ");
}