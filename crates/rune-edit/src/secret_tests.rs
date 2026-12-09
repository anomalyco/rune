use super::*;
use crate::{Key, Mods};

#[test]
fn debug_is_strictly_redacted_for_secret_string_and_secret_input() {
    for sample in ["", "x", "hunter2-very-secret-token-12345", "pässwörd🔐"] {
        let s = SecretString::new(sample);
        assert_eq!(format!("{s:?}"), "Secret(***)");

        let mut input = SecretInput::new(sample);
        assert_eq!(format!("{input:?}"), "Secret(***)");
        input.set_visibility(SecretVisibility::Revealed);
        assert_eq!(format!("{input:?}"), "Secret(***)");
    }
}

#[test]
fn secret_string_scoped_exposure_and_zeroizing_mutations() {
    let mut s = SecretString::empty();
    assert!(s.is_empty());
    assert_eq!(s.len(), 0);
    assert_eq!(s.capacity(), 0);

    // Growth across repeated push_str and push (non-ASCII included).
    s.push_str("abc");
    let first_cap = s.capacity();
    s.push_str(&"z".repeat(first_cap + 64));
    assert!(s.capacity() > first_cap);
    s.push('🔑');
    let total_len = s.expose_secret(str::len);
    assert_eq!(total_len, 3 + first_cap + 64 + '🔑'.len_utf8());

    // In-place replace_str reuses capacity when fitting, and reallocates cleanly when larger.
    let cap_before = s.capacity();
    s.replace_str("short");
    assert_eq!(s.capacity(), cap_before);
    assert!(s.ct_eq_str("short"));

    let bigger = "L".repeat(cap_before + 32);
    s.replace_str(&bigger);
    assert!(s.capacity() >= bigger.len());
    assert!(s.ct_eq_str(&bigger));

    // replace_range grows and shrinks cleanly.
    s.replace_str("héllo🔐world");
    let start = "héllo".len();
    let end = start + '🔐'.len_utf8();
    s.replace_range(start..end, "-");
    assert_eq!(s.expose_secret(str::to_owned), "héllo-world");

    // Truncate shrinks cleanly.
    s.truncate("héllo".len());
    assert!(s.ct_eq_str("héllo"));
    assert_eq!(s.char_count(), 5);

    // replace_from transfers owned String with zero copy.
    let mut owned = String::from("transferred-secret");
    let owned_ptr = owned.as_ptr();
    s.replace_from(&mut owned);
    assert!(owned.is_empty());
    assert_eq!(owned.capacity(), 0);
    assert_eq!(s.expose_secret(str::as_ptr), owned_ptr);

    // take moves without copying.
    let taken = s.take();
    assert!(s.is_empty());
    assert_eq!(taken.expose_secret(str::as_ptr), owned_ptr);
    assert_eq!(taken, SecretString::from("transferred-secret"));
    assert_ne!(taken, SecretString::from("transferred-secreX"));
    assert_ne!(taken, SecretString::from("short"));

    // clear keeps capacity (wiped); clear_and_shrink frees allocation.
    let mut reusable = SecretString::new("keep-cap");
    let cap = reusable.capacity();
    assert!(cap >= 8);
    reusable.clear();
    assert!(reusable.is_empty());
    assert_eq!(reusable.capacity(), cap);
    reusable.clear_and_shrink();
    assert_eq!(reusable.capacity(), 0);
}

#[test]
fn secret_string_reserve_grows_without_losing_contents() {
    let mut s = SecretString::new("seed");
    let old_cap = s.capacity();
    s.reserve(256);
    assert!(s.capacity() >= old_cap + 256);
    assert!(s.ct_eq_str("seed"));
}

#[test]
fn secret_input_visibility_eye_toggle_and_zero_clone_display() {
    let mut input = SecretInput::new("päss🔐");
    assert!(input.is_single_line());
    assert_eq!(input.visibility(), SecretVisibility::Hidden);
    assert!(!input.is_revealed());
    assert_eq!(input.revision(), 0);

    input.with_display(|d| assert_eq!(d, "•••••"));

    // Toggle revealed: borrows exact underlying pointer with zero clone!
    assert_eq!(input.toggle_visibility(), SecretVisibility::Revealed);
    assert!(input.is_revealed());
    assert_eq!(input.revision(), 1);
    let secret_ptr = input.expose_secret(str::as_ptr);
    input.with_display(|d| {
        assert_eq!(d, "päss🔐");
        assert_eq!(d.as_ptr(), secret_ptr);
    });

    // Setting same visibility is a no-op (does not bump revision).
    input.set_visibility(SecretVisibility::Revealed);
    assert_eq!(input.revision(), 1);

    // Toggle back hidden.
    assert_eq!(input.toggle_visibility(), SecretVisibility::Hidden);
    assert_eq!(input.revision(), 2);
    input.with_display(|d| assert_eq!(d, "•••••"));

    // Multi-line mode hides length and line count behind fixed MULTILINE_SECURE_MASK.
    let multi = SecretInput::new("line1\nline2\nline3").multiline();
    assert!(!multi.is_single_line());
    multi.with_display(|d| assert_eq!(d, MULTILINE_SECURE_MASK));

    let empty_multi = SecretInput::empty().multiline();
    empty_multi.with_display(|d| assert_eq!(d, ""));
}

#[test]
fn secret_input_blocks_copy_cut_undo_and_ime_and_strips_single_line_breaks() {
    let primary = Mods {
        cmd: true,
        ctrl: !cfg!(any(target_os = "macos", target_os = "ios")),
        ..Mods::default()
    };
    for vis in [SecretVisibility::Hidden, SecretVisibility::Revealed] {
        let mut input = SecretInput::new("alpha").with_visibility(vis);
        input.set_selection(0, input.len());
        let rev_before = input.revision();

        // Copy and cut never return plaintext, delete secret bytes, or bump revision.
        let copy = input.key(&KeyEvent { key: Key::Command('c'), mods: primary }, None);
        assert_eq!(copy.copy, None, "copy leaked in {vis:?}");
        let cut = input.key(&KeyEvent { key: Key::Command('x'), mods: primary }, None);
        assert_eq!(cut.copy, None, "cut leaked in {vis:?}");
        assert!(input.ct_eq_secret(&SecretString::from("alpha")));
        assert_eq!(input.revision(), rev_before, "blocked chords must not bump revision in {vis:?}");

        // Single-line insert and paste strip line breaks and bump revision.
        input.set_caret(input.len());
        input.insert("\r\nbeta\ngamma");
        assert!(input.ct_eq_secret(&SecretString::from("alphabetagamma")));
        assert!(input.revision() > rev_before);

        let rev_after_insert = input.revision();
        let _ = input.paste("1\n2\r3");
        assert!(input.ct_eq_secret(&SecretString::from("alphabetagamma123")));
        assert!(input.revision() > rev_after_insert);

        // Undo does not restore prior secret states.
        let rev_after_paste = input.revision();
        let _ = input.key(&KeyEvent { key: Key::Command('z'), mods: primary }, None);
        assert!(input.ct_eq_secret(&SecretString::from("alphabetagamma123")));
        assert_eq!(input.revision(), rev_after_paste);

        // IME preedit and commit are ignored in both Hidden and Revealed modes.
        let _ = input.ime(&Ime::Preedit("かな".into(), Some((0, 6)), Vec::new()));
        let _ = input.ime(&Ime::Commit("仮名".into()));
        assert!(input.ct_eq_secret(&SecretString::from("alphabetagamma123")));
        assert_eq!(input.revision(), rev_after_paste);
    }
}

#[test]
fn secret_input_take_secret_clear_and_conceal_semantics() {
    let mut input = SecretInput::new("submit-me").with_visibility(SecretVisibility::Revealed);
    let ptr = input.expose_secret(str::as_ptr);

    let taken = input.take_secret();
    assert_eq!(taken.expose_secret(str::as_ptr), ptr);
    assert!(taken.ct_eq_str("submit-me"));
    assert!(input.is_empty());
    assert_eq!(input.visibility(), SecretVisibility::Hidden);

    input.replace_str("conceal-me");
    input.set_revealed(true);
    input.conceal();
    assert_eq!(input.visibility(), SecretVisibility::Hidden);
    input.expose_secret(|s| assert_eq!(s, "••••••••••"));

    input.replace_str("bye");
    input.set_revealed(true);
    input.clear_and_hide();
    assert!(input.is_empty());
    assert_eq!(input.capacity(), 0);
    assert_eq!(input.visibility(), SecretVisibility::Hidden);
}

#[test]
fn secret_input_respects_input_budget() {
    let mut input = SecretInput::empty().with_input_budget(InputBudget::chars(4));
    let _ = input.paste("abcdef");
    assert_eq!(input.char_count(), 4);
    assert!(input.ct_eq_secret(&SecretString::from("abcd")));
}