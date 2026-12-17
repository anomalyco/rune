//! Headless `Runtime` tests verifying `Ctrl+Insert` copies selected text on Windows and Linux
//! only (never on macOS, never with extra modifiers, and never from secure text fields).

use crate::{
    Cx, El, Env, Key, KeyEvent, KeyPlatform, Mods, Runtime, TextEdit, TextStyle, col, text,
    text_input,
};

fn key_ev(key: Key, mods: Mods) -> KeyEvent {
    KeyEvent { key, mods }
}

fn ctrl_mods() -> Mods {
    Mods { ctrl: true, ..Mods::default() }
}

fn logo_mods() -> Mods {
    Mods { logo: true, ..Mods::default() }
}

#[test]
fn ctrl_insert_copies_focused_text_fields_off_macos_only() {
    struct State {
        editable: TextEdit,
        read_only: TextEdit,
        secret: TextEdit,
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
                    .on_edit(|s: &mut State| &mut s.editable),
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

    let mut editable = TextEdit::new("editable");
    editable.focused = true;
    editable.set_selection(0, 8);
    let mut read_only = TextEdit::new("read-only");
    read_only.set_selection(0, 9);
    let mut secret = TextEdit::new("s3cr3t");
    secret.set_selection(0, 6);

    let mut rt = Runtime::new(
        State { editable, read_only, secret, seen_app_keys: Vec::new() },
        view,
        (300.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.on_key = Some(|s, ev, _| {
        s.seen_app_keys.push(ev.clone());
        false
    });
    rt.frame(0.0);

    let ctrl_ins = key_ev(Key::Insert, ctrl_mods());

    // Editable field: Ctrl+Insert copies on Linux and Windows without mutating the buffer.
    for platform in [KeyPlatform::Linux, KeyPlatform::Windows] {
        rt.set_key_platform(platform);
        rt.state.seen_app_keys.clear();
        rt.key(ctrl_ins.clone());
        rt.frame(0.0);
        assert_eq!(rt.take_copy_request().as_deref(), Some("editable"), "{platform:?}");
        assert_eq!(rt.state.editable.text, "editable");
        assert!(rt.state.seen_app_keys.is_empty(), "{platform:?} copy must not reach app.on_key");
    }

    // macOS: neither Ctrl+Insert nor Cmd+Insert copies from a focused field.
    rt.set_key_platform(KeyPlatform::Mac);
    for ev in [ctrl_ins.clone(), key_ev(Key::Insert, logo_mods())] {
        rt.state.seen_app_keys.clear();
        rt.key(ev.clone());
        rt.frame(0.0);
        assert!(rt.take_copy_request().is_none(), "Mac must ignore {ev:?}");
        assert_eq!(rt.state.seen_app_keys.last(), Some(&ev));
    }

    // Bare Insert and extra modifiers are left for the app on Linux and Windows.
    for platform in [KeyPlatform::Linux, KeyPlatform::Windows] {
        rt.set_key_platform(platform);
        for ev in [
            KeyEvent::from(Key::Insert),
            key_ev(Key::Insert, Mods { ctrl: true, shift: true, ..Mods::default() }),
            key_ev(Key::Insert, Mods { ctrl: true, alt: true, ..Mods::default() }),
            key_ev(Key::Insert, Mods { ctrl: true, logo: true, ..Mods::default() }),
            key_ev(Key::Insert, logo_mods()),
        ] {
            rt.state.seen_app_keys.clear();
            rt.key(ev.clone());
            rt.frame(0.0);
            assert!(rt.take_copy_request().is_none(), "{platform:?} must ignore {ev:?}");
            assert_eq!(rt.state.seen_app_keys.last(), Some(&ev));
        }
    }

    // Read-only field: Ctrl+Insert copies on Linux and Windows, ignored on macOS.
    rt.update(|s, _| {
        s.editable.focused = false;
        s.read_only.focused = true;
        s.read_only.set_selection(0, 9);
    });
    rt.frame(0.0);
    for platform in [KeyPlatform::Linux, KeyPlatform::Windows] {
        rt.set_key_platform(platform);
        rt.key(ctrl_ins.clone());
        rt.frame(0.0);
        assert_eq!(rt.take_copy_request().as_deref(), Some("read-only"), "{platform:?}");
        assert_eq!(rt.state.read_only.text, "read-only");
    }
    rt.set_key_platform(KeyPlatform::Mac);
    rt.key(ctrl_ins.clone());
    rt.frame(0.0);
    assert!(rt.take_copy_request().is_none());

    // Secure field: Ctrl+Insert never copies on any platform.
    rt.update(|s, _| {
        s.read_only.focused = false;
        s.secret.focused = true;
        s.secret.set_selection(0, 6);
    });
    rt.frame(0.0);
    for platform in [KeyPlatform::Linux, KeyPlatform::Windows, KeyPlatform::Mac] {
        rt.set_key_platform(platform);
        rt.key(ctrl_ins.clone());
        rt.frame(0.0);
        assert!(rt.take_copy_request().is_none(), "secure field must not copy on {platform:?}");
        assert_eq!(rt.state.secret.text, "s3cr3t");
    }
}

#[test]
fn ctrl_insert_copies_selectable_text_off_macos_only() {
    #[derive(Default)]
    struct State {
        seen_app_keys: Vec<KeyEvent>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .size(260.0, 100.0)
            .selection_group(true)
            .child(text("select me".to_owned()).key("t").font(style).w(200.0).selectable(true))
    }

    let mut rt = Runtime::new(State::default(), view, (260.0, 100.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, _| {
        s.seen_app_keys.push(ev.clone());
        false
    });
    rt.set_key_platform(KeyPlatform::Linux);
    rt.frame(0.0);

    rt.key(key_ev(Key::Text("a".into()), ctrl_mods()));
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("select me"));

    let ctrl_ins = key_ev(Key::Insert, ctrl_mods());
    for platform in [KeyPlatform::Linux, KeyPlatform::Windows] {
        rt.set_key_platform(platform);
        rt.state.seen_app_keys.clear();
        rt.key(ctrl_ins.clone());
        rt.frame(0.0);
        assert_eq!(rt.take_copy_request().as_deref(), Some("select me"), "{platform:?}");
        assert_eq!(rt.selected_text().as_deref(), Some("select me"), "{platform:?}");
    }

    rt.set_key_platform(KeyPlatform::Mac);
    for ev in [ctrl_ins, key_ev(Key::Insert, logo_mods())] {
        rt.state.seen_app_keys.clear();
        rt.key(ev.clone());
        rt.frame(0.0);
        assert!(rt.take_copy_request().is_none(), "Mac must ignore {ev:?}");
        assert_eq!(rt.state.seen_app_keys.last(), Some(&ev));
    }

    rt.set_key_platform(KeyPlatform::Linux);
    for ev in [
        KeyEvent::from(Key::Insert),
        key_ev(Key::Insert, Mods { ctrl: true, shift: true, ..Mods::default() }),
        key_ev(Key::Insert, Mods { ctrl: true, alt: true, ..Mods::default() }),
        key_ev(Key::Insert, Mods { ctrl: true, logo: true, ..Mods::default() }),
        key_ev(Key::Insert, logo_mods()),
    ] {
        rt.state.seen_app_keys.clear();
        rt.key(ev.clone());
        rt.frame(0.0);
        assert!(rt.take_copy_request().is_none(), "Linux must ignore {ev:?}");
        assert_eq!(rt.state.seen_app_keys.last(), Some(&ev));
    }
}
