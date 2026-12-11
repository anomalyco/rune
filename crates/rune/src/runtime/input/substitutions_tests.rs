//! Headless `Runtime` tests for Smart Quotes, Smart Dashes, macOS/system Text Replacement,
//! single-step Cmd+Z substitution revert, suppression on secure/URL/email/code fields,
//! and 64-bit `El` / `Node` size invariants.

use super::*;
use crate::{
    Block, Cx, El, Env, Ime, InputMode, Key, KeyEvent, KeyPlatform, Mods, TextEdit,
    TextSubstitutions, TextStyle, col, text_input,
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
        assert_eq!(std::mem::size_of::<Node>(), 144, "Node must stay packed at 144 bytes");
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