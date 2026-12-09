use crate::tooling::test_alloc::{ReleaseCheck, watch_release};
use crate::{
    Cx, El, Env, Key, KeyEvent, Mods, Runtime, SecretInput, SecretString, SecretVisibility,
    TextStyle, col, secret_input,
};

#[test]
fn secret_string_wipes_heap_before_release_on_grow_shrink_replace_and_drop() {
    let mut secret = SecretString::new("initial-secret-0123456789");

    // 1. Growing past capacity via push_str must wipe old allocation before release.
    let (old_ptr, old_cap) = (secret.expose_secret(str::as_ptr), secret.capacity());
    let extra = "X".repeat(old_cap + 64);
    let (_, check) = watch_release(old_ptr, old_cap, || {
        secret.push_str(&extra);
    });
    assert_eq!(check, ReleaseCheck::Zeroed, "push_str growth must wipe old buffer");

    // 2. replace_range shrink must wipe full old allocation (including trailing bytes).
    let (old_ptr, old_cap) = (secret.expose_secret(str::as_ptr), secret.capacity());
    let (_, check) = watch_release(old_ptr, old_cap, || {
        secret.replace_range(4..secret.len(), "");
    });
    assert_eq!(check, ReleaseCheck::Zeroed, "replace_range shrink must wipe old buffer");

    // 3. replace_str beyond capacity must wipe old allocation.
    let (old_ptr, old_cap) = (secret.expose_secret(str::as_ptr), secret.capacity());
    let (_, check) = watch_release(old_ptr, old_cap, || {
        secret.replace_str("a-much-longer-replacement-secret-past-old-capacity-9999");
    });
    assert_eq!(check, ReleaseCheck::Zeroed, "replace_str growth must wipe old buffer");

    // 4. Drop must wipe entire allocation.
    let (old_ptr, old_cap) = (secret.expose_secret(str::as_ptr), secret.capacity());
    let (_, check) = watch_release(old_ptr, old_cap, || {
        drop(secret);
    });
    assert_eq!(check, ReleaseCheck::Zeroed, "Drop must wipe buffer");
}

#[test]
fn secret_input_wipes_heap_before_release_across_visibility_modes() {
    for vis in [SecretVisibility::Hidden, SecretVisibility::Revealed] {
        let mut input = SecretInput::new("password-alpha-012345").with_visibility(vis);

        let (old_ptr, old_cap) = (input.expose_secret(str::as_ptr), input.capacity());
        let (_, check) = watch_release(old_ptr, old_cap, || {
            input.insert("-extended-beyond-initial-capacity-9876543210");
        });
        assert_eq!(check, ReleaseCheck::Zeroed, "insert ({vis:?}) must wipe old buffer");

        let (old_ptr, old_cap) = (input.expose_secret(str::as_ptr), input.capacity());
        let (_, check) = watch_release(old_ptr, old_cap, || {
            input.replace_str("tiny");
        });
        assert_eq!(check, ReleaseCheck::Zeroed, "replace_str ({vis:?}) must wipe old buffer");

        let (old_ptr, old_cap) = (input.expose_secret(str::as_ptr), input.capacity());
        let (_, check) = watch_release(old_ptr, old_cap, || {
            input.clear_and_hide();
        });
        assert_eq!(check, ReleaseCheck::Zeroed, "clear_and_hide ({vis:?}) must wipe old buffer");

        input.replace_str("final-secret-on-drop");
        let (old_ptr, old_cap) = (input.expose_secret(str::as_ptr), input.capacity());
        let (_, check) = watch_release(old_ptr, old_cap, || {
            drop(input);
        });
        assert_eq!(check, ReleaseCheck::Zeroed, "Drop ({vis:?}) must wipe buffer");
    }
}

#[test]
fn secret_input_element_starts_redacted_and_masks_single_line_bullets() {
    struct Form {
        password: SecretInput,
    }
    let form = Form { password: SecretInput::new("pw12") };
    let field = secret_input(&form.password, TextStyle::new(14.0, 400.0))
        .on_secret_edit(|f: &mut Form| &mut f.password);
    assert!(field.cold.a11y.secure);
    let spec = field.text.as_ref().unwrap();
    assert!(spec.redacted);
    assert_eq!(spec.content_str(), "••••");

    let revealed = SecretInput::new("pw12").with_visibility(SecretVisibility::Revealed);
    let field_rev = secret_input(&revealed, TextStyle::new(14.0, 400.0));
    assert!(field_rev.cold.a11y.secure);
    let spec_rev = field_rev.text.as_ref().unwrap();
    assert!(spec_rev.redacted);
    assert_eq!(spec_rev.content_str(), "pw12");
}

#[test]
fn runtime_typing_via_on_secret_edit_advances_revision_and_idle_frames_do_not() {
    struct Form {
        password: SecretInput,
    }
    fn view(s: &Form, _: &mut Cx<Form>) -> El {
        col().size(240.0, 80.0).child(
            secret_input(&s.password, TextStyle::new(14.0, 400.0))
                .key("pw")
                .size(200.0, 32.0)
                .on_secret_edit(|f: &mut Form| &mut f.password),
        )
    }
    let mut rt = Runtime::new(
        Form { password: SecretInput::empty() },
        view,
        (240.0, 80.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.password.revision(), 0);

    rt.pointer_down(20.0, 16.0);
    rt.pointer_up(20.0, 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.password.revision(),
        0,
        "focus sync and idle frame must not bump SecretInput::revision"
    );

    rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    let rev_after_a = rt.state.password.revision();
    assert!(rev_after_a > 0, "typing via El::on_secret_edit must bump revision");
    assert!(rt.state.password.ct_eq_secret(&SecretString::from("a")));

    // Idle frame must leave revision untouched; subsequent typing advances it strictly.
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.password.revision(), rev_after_a);

    rt.key(KeyEvent { key: Key::Text("b".into()), mods: Mods::default() });
    rt.frame(3.0 / 60.0);
    assert!(rt.state.password.revision() > rev_after_a);
    assert!(rt.state.password.ct_eq_secret(&SecretString::from("ab")));
}