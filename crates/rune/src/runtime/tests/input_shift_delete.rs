//! Headless `Runtime` tests verifying `Shift+Delete` cuts selected text on Windows and Linux
//! only (never on macOS, never with extra or extended modifiers, never on an empty selection,
//! and never from read-only or secure text fields).

use crate::{
    Cx, El, Env, Key, KeyEvent, KeyModifierState, KeyPlatform, Mods, Runtime, TextEdit, TextStyle,
    col, text_input,
};

fn key_ev(key: Key, mods: Mods) -> KeyEvent {
    KeyEvent { key, mods }
}

fn shift_mods() -> Mods {
    Mods { shift: true, ..Mods::default() }
}

#[test]
fn shift_delete_cuts_focused_text_fields_off_macos_only() {
    struct State {
        editable: TextEdit,
        read_only: TextEdit,
        secret: TextEdit,
        intercept_delete: bool,
        seen_app_keys: Vec<KeyEvent>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .size(300.0, 140.0)
            .child(
                text_input(&s.editable, style)
                    .key("editable")
                    .size(260.0, 32.0)
                    .on_edit(|s: &mut State| &mut s.editable)
                    .on_input_key(|s: &mut State, ev, _| {
                        s.intercept_delete && ev.key == Key::Delete && ev.mods.shift
                    }),
            )
            .child(
                text_input(&s.read_only, style)
                    .key("read_only")
                    .size(260.0, 32.0)
                    .read_only(true)
                    .on_edit(|s: &mut State| &mut s.read_only),
            )
            .child(
                text_input(&s.secret, style)
                    .key("secret")
                    .size(260.0, 32.0)
                    .secure()
                    .on_edit(|s: &mut State| &mut s.secret),
            )
    }

    let mut editable = TextEdit::new("alpha beta");
    editable.focused = true;
    editable.set_selection(6, 10);
    let mut read_only = TextEdit::new("read-only");
    read_only.set_selection(0, 9);
    let mut secret = TextEdit::new("s3cr3t");
    secret.set_selection(0, 6);

    let mut rt = Runtime::new(
        State {
            editable,
            read_only,
            secret,
            intercept_delete: false,
            seen_app_keys: Vec::new(),
        },
        view,
        (300.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(|s, ev, _| {
        s.seen_app_keys.push(ev.clone());
        false
    });
    rt.frame(0.0);

    let shift_del = key_ev(Key::Delete, shift_mods());

    // Editable field with selection: Shift+Delete cuts on Linux and Windows.
    for platform in [KeyPlatform::Linux, KeyPlatform::Windows] {
        rt.set_key_platform(platform);
        rt.update(|s, _| {
            s.editable = TextEdit::new("alpha beta");
            s.editable.focused = true;
            s.editable.set_selection(6, 10);
            s.seen_app_keys.clear();
        });
        rt.frame(0.0);
        rt.key(shift_del.clone());
        rt.frame(0.0);
        assert_eq!(rt.take_copy_request().as_deref(), Some("beta"), "{platform:?}");
        assert_eq!(rt.state.editable.text, "alpha ", "{platform:?}");
        assert!(rt.state.seen_app_keys.is_empty(), "{platform:?} cut must not reach app.on_key");
    }

    // Editable field with empty selection: Shift+Delete matches Ctrl+X (no copy, no delete).
    for platform in [KeyPlatform::Linux, KeyPlatform::Windows] {
        rt.set_key_platform(platform);
        rt.update(|s, _| {
            s.editable = TextEdit::new("alpha");
            s.editable.focused = true;
            s.editable.set_caret(2);
            s.seen_app_keys.clear();
        });
        rt.frame(0.0);
        rt.key(shift_del.clone());
        rt.frame(0.0);
        assert!(rt.take_copy_request().is_none(), "{platform:?} empty cut must not copy");
        assert_eq!(rt.state.editable.text, "alpha", "{platform:?} empty cut must not delete");
        assert!(rt.state.seen_app_keys.is_empty(), "{platform:?} empty cut stays consumed");
    }

    // on_input_key returning true intercepts Shift+Delete before cut (e.g. address-bar history).
    rt.set_key_platform(KeyPlatform::Windows);
    rt.update(|s, _| {
        s.editable = TextEdit::new("alpha beta");
        s.editable.focused = true;
        s.editable.set_selection(6, 10);
        s.intercept_delete = true;
    });
    rt.frame(0.0);
    rt.key(shift_del.clone());
    rt.frame(0.0);
    assert!(rt.take_copy_request().is_none());
    assert_eq!(rt.state.editable.text, "alpha beta");
    rt.update(|s, _| s.intercept_delete = false);

    // macOS: Shift+Delete deletes the selection without copying it to the clipboard.
    rt.set_key_platform(KeyPlatform::Mac);
    rt.update(|s, _| {
        s.editable = TextEdit::new("alpha beta");
        s.editable.focused = true;
        s.editable.set_selection(6, 10);
    });
    rt.frame(0.0);
    rt.key(shift_del.clone());
    rt.frame(0.0);
    assert!(rt.take_copy_request().is_none(), "Mac must not cut on Shift+Delete");
    assert_eq!(rt.state.editable.text, "alpha ");

    // Bare Delete and extra modifiers never copy on Linux or Windows.
    for platform in [KeyPlatform::Linux, KeyPlatform::Windows] {
        rt.set_key_platform(platform);
        for ev in [
            KeyEvent::from(Key::Delete),
            key_ev(Key::Delete, Mods { shift: true, ctrl: true, ..Mods::default() }),
            key_ev(Key::Delete, Mods { shift: true, alt: true, ..Mods::default() }),
            key_ev(Key::Delete, Mods { shift: true, logo: true, ..Mods::default() }),
        ] {
            rt.update(|s, _| {
                s.editable = TextEdit::new("alpha beta");
                s.editable.focused = true;
                s.editable.set_selection(6, 10);
            });
            rt.frame(0.0);
            rt.key(ev.clone());
            rt.frame(0.0);
            assert!(rt.take_copy_request().is_none(), "{platform:?} must not copy on {ev:?}");
        }
    }

    // Extended modifiers (Hyper / XKB Meta) keep Shift+Delete from cutting or mutating.
    for platform in [KeyPlatform::Linux, KeyPlatform::Windows] {
        rt.set_key_platform(platform);
        for ext in [
            KeyModifierState::default().with_hyper(true),
            KeyModifierState::default().with_xkb_meta(true),
        ] {
            rt.update(|s, _| {
                s.editable = TextEdit::new("alpha beta");
                s.editable.focused = true;
                s.editable.set_selection(6, 10);
                s.seen_app_keys.clear();
            });
            rt.frame(0.0);
            rt.set_key_modifier_state(ext);
            rt.key(shift_del.clone());
            rt.frame(0.0);
            assert!(rt.take_copy_request().is_none(), "{platform:?} {ext:?} must not copy");
            assert_eq!(rt.state.editable.text, "alpha beta", "{platform:?} {ext:?} must not delete");
            assert_eq!(rt.state.seen_app_keys.last(), Some(&shift_del), "{platform:?} {ext:?}");
        }
    }
    rt.set_key_modifier_state(KeyModifierState::default());

    // Read-only field: Shift+Delete never copies or deletes on any platform.
    rt.update(|s, _| {
        s.editable.focused = false;
        s.read_only.focused = true;
        s.read_only.set_selection(0, 9);
    });
    rt.frame(0.0);
    for platform in [KeyPlatform::Linux, KeyPlatform::Windows, KeyPlatform::Mac] {
        rt.set_key_platform(platform);
        rt.state.seen_app_keys.clear();
        rt.key(shift_del.clone());
        rt.frame(0.0);
        assert!(rt.take_copy_request().is_none(), "read-only must not cut on {platform:?}");
        assert_eq!(rt.state.read_only.text, "read-only", "read-only must not delete on {platform:?}");
        if platform != KeyPlatform::Mac {
            assert_eq!(rt.state.seen_app_keys.last(), Some(&shift_del), "{platform:?}");
        }
    }

    // Secure field: Shift+Delete never copies or deletes off macOS (matches Ctrl+X).
    rt.update(|s, _| {
        s.read_only.focused = false;
        s.secret.focused = true;
        s.secret.set_selection(0, 6);
    });
    rt.frame(0.0);
    for platform in [KeyPlatform::Linux, KeyPlatform::Windows] {
        rt.set_key_platform(platform);
        rt.key(shift_del.clone());
        rt.frame(0.0);
        assert!(rt.take_copy_request().is_none(), "secure field must not cut on {platform:?}");
        assert_eq!(rt.state.secret.text, "s3cr3t", "secure field must not delete on {platform:?}");
    }
}

#[test]
fn shift_delete_cuts_in_direct_text_edit_off_macos_only() {
    let shift_del = key_ev(Key::Delete, shift_mods());
    for platform in [KeyPlatform::Linux, KeyPlatform::Windows] {
        let mut edit = TextEdit::new("alpha beta");
        edit.set_selection(6, 10);
        let out = edit.key_in_on(&shift_del, None, platform);
        assert_eq!(out.copy.as_deref(), Some("beta"), "{platform:?}");
        assert_eq!(edit.text, "alpha ", "{platform:?}");
    }

    let mut mac = TextEdit::new("alpha beta");
    mac.set_selection(6, 10);
    let out = mac.key_in_on(&shift_del, None, KeyPlatform::Mac);
    assert!(out.copy.is_none());
    assert_eq!(mac.text, "alpha ");
}
