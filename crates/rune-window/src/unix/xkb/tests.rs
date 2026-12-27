//! In-memory XKB keymap + compose tests for dead-key composition and cancellation fallback.

use crate::event::ElementState;
use crate::keyboard::{Key, KeyEvent, NamedKey, NativeKey};

use super::{KeyboardContext, MOD_INVALID, XkbContext, keysyms};

const KC_ESC: u32 = 9;
const KC_BKSP: u32 = 22;
const KC_DEAD_ACUTE: u32 = 34; // ABNT2: dead_acute / dead_grave
const KC_BRACKET_LEFT: u32 = 35; // ABNT2: bracketleft
const KC_A: u32 = 38;
const KC_DEAD_CEDILLA: u32 = 47;
const KC_DEAD_TILDE: u32 = 48; // ABNT2: dead_tilde / dead_circumflex
const KC_SHIFT_L: u32 = 50;
const KC_X: u32 = 53;
const KC_C: u32 = 54;
const KC_SPACE: u32 = 65;
const KC_SLASH: u32 = 97; // ABNT2: IntlRo slash
const KC_COMPOSE: u32 = 135; // Multi_key

const ABNT2_KEYMAP: &str = r#"xkb_keymap {
    xkb_keycodes "abnt2_test" {
        minimum = 8;
        maximum = 255;
        <ESC>  = 9;
        <BKSP> = 22;
        <AD11> = 34;
        <AD12> = 35;
        <AC01> = 38;
        <AC10> = 47;
        <AC11> = 48;
        <LFSH> = 50;
        <AB02> = 53;
        <AB03> = 54;
        <SPCE> = 65;
        <AB11> = 97;
        <COMP> = 135;
    };
    xkb_types "abnt2_test" {
        type "ONE_LEVEL" {
            modifiers = none;
            level_name[Level1] = "Any";
        };
        type "TWO_LEVEL" {
            modifiers = Shift;
            map[Shift] = Level2;
            level_name[Level1] = "Base";
            level_name[Level2] = "Shift";
        };
    };
    xkb_compat "abnt2_test" {};
    xkb_symbols "abnt2_test" {
        key <ESC>  { [ Escape ] };
        key <BKSP> { [ BackSpace ] };
        key <AD11> { type = "TWO_LEVEL", [ dead_acute, dead_grave ] };
        key <AD12> { [ bracketleft ] };
        key <AC01> { type = "TWO_LEVEL", [ a, A ] };
        key <AC10> { [ dead_cedilla ] };
        key <AC11> { type = "TWO_LEVEL", [ dead_tilde, dead_circumflex ] };
        key <LFSH> { [ Shift_L ] };
        key <AB02> { type = "TWO_LEVEL", [ x, X ] };
        key <AB03> { type = "TWO_LEVEL", [ c, C ] };
        key <SPCE> { [ space ] };
        key <AB11> { [ slash ] };
        key <COMP> { [ Multi_key ] };
        modifier_map Shift { <LFSH> };
    };
};"#;

const ABNT2_COMPOSE: &str = concat!(
    "<dead_acute> <a> : \"á\" aacute\n",
    "<dead_acute> <A> : \"Á\" Aacute\n",
    "<dead_acute> <dead_acute> : \"´\" acute\n",
    "<dead_tilde> <a> : \"ã\" atilde\n",
    "<dead_tilde> <A> : \"Ã\" Atilde\n",
    "<dead_tilde> <dead_tilde> : \"~\" asciitilde\n",
    "<dead_tilde> <space> : \"~\" asciitilde\n",
    "<dead_circumflex> <a> : \"â\" acircumflex\n",
    "<dead_circumflex> <dead_circumflex> : \"^\" asciicircum\n",
    "<dead_grave> <a> : \"à\" agrave\n",
    "<dead_grave> <dead_grave> : \"`\" grave\n",
    "<dead_cedilla> <c> : \"ç\" ccedilla\n",
    "<dead_cedilla> <dead_cedilla> : \"¸\" cedilla\n",
    "<Multi_key> <a> <x> : \"æ\" ae\n",
);

fn abnt2_context() -> Option<(KeyboardContext, u32)> {
    if XkbContext::new().is_none() {
        assert!(
            std::env::var_os("CI").is_none(),
            "libxkbcommon.so must be loadable on Linux CI",
        );
        return None;
    }
    let mut ctx = KeyboardContext::from_in_memory(ABNT2_KEYMAP, ABNT2_COMPOSE, "en_US.UTF-8")
        .expect("compile in-memory ABNT2 keymap and compose table");
    let shift_idx = ctx.state_mut().expect("xkb state").keymap().mod_get_index("Shift");
    assert_ne!(shift_idx, MOD_INVALID, "Shift modifier must exist in ABNT2 keymap");
    Some((ctx, 1u32 << shift_idx))
}

fn press(ctx: &mut KeyboardContext, keycode: u32) -> KeyEvent {
    ctx.key_context().expect("key context").process_key_event(keycode, ElementState::Pressed, false)
}

fn repeat(ctx: &mut KeyboardContext, keycode: u32) -> KeyEvent {
    ctx.key_context().expect("key context").process_key_event(keycode, ElementState::Pressed, true)
}

fn release(ctx: &mut KeyboardContext, keycode: u32) -> KeyEvent {
    ctx.key_context()
        .expect("key context")
        .process_key_event(keycode, ElementState::Released, false)
}

fn set_shift(ctx: &mut KeyboardContext, shift_mask: u32, held: bool) {
    let depressed = if held { shift_mask } else { 0 };
    ctx.state_mut().expect("xkb state").update_mask(depressed, 0, 0, 0, 0, 0);
}

#[test]
fn dead_key_cancelled_pairs_emit_cancelling_key_fallback() {
    let Some((mut ctx, shift_mask)) = abnt2_context() else {
        return;
    };

    // ~ + / -> "/"
    let dead = press(&mut ctx, KC_DEAD_TILDE);
    assert_eq!(dead.logical_key, Key::Dead(Some('~')));
    assert_eq!(dead.text, None);
    assert_eq!(dead.text_with_all_modifiers, None);
    let slash = press(&mut ctx, KC_SLASH);
    assert_eq!(slash.logical_key, Key::character("/"));
    assert_eq!(slash.text.as_deref(), Some("/"));
    assert_eq!(slash.text_with_all_modifiers.as_deref(), Some("/"));

    // ´ + x -> "x"
    let dead = press(&mut ctx, KC_DEAD_ACUTE);
    assert_eq!(dead.logical_key, Key::Dead(Some('´')));
    assert_eq!(dead.text, None);
    let x = press(&mut ctx, KC_X);
    assert_eq!(x.logical_key, Key::character("x"));
    assert_eq!(x.text.as_deref(), Some("x"));
    assert_eq!(x.text_with_all_modifiers.as_deref(), Some("x"));

    // ^ (Shift + dead_tilde) + [ -> "["
    set_shift(&mut ctx, shift_mask, true);
    let dead = press(&mut ctx, KC_DEAD_TILDE);
    assert_eq!(dead.logical_key, Key::Dead(Some('^')));
    assert_eq!(dead.text, None);
    set_shift(&mut ctx, shift_mask, false);
    let bracket = press(&mut ctx, KC_BRACKET_LEFT);
    assert_eq!(bracket.logical_key, Key::character("["));
    assert_eq!(bracket.text.as_deref(), Some("["));
    assert_eq!(bracket.text_with_all_modifiers.as_deref(), Some("["));

    // ` (Shift + dead_acute) + c -> "c"
    set_shift(&mut ctx, shift_mask, true);
    let dead = press(&mut ctx, KC_DEAD_ACUTE);
    assert_eq!(dead.logical_key, Key::Dead(Some('`')));
    assert_eq!(dead.text, None);
    set_shift(&mut ctx, shift_mask, false);
    let c = press(&mut ctx, KC_C);
    assert_eq!(c.logical_key, Key::character("c"));
    assert_eq!(c.text.as_deref(), Some("c"));
    assert_eq!(c.text_with_all_modifiers.as_deref(), Some("c"));
}

#[test]
fn dead_key_valid_compositions_and_multi_key_mid_sequence_stay_intact() {
    let Some((mut ctx, shift_mask)) = abnt2_context() else {
        return;
    };

    // ´ + a -> "á"
    assert_eq!(press(&mut ctx, KC_DEAD_ACUTE).logical_key, Key::Dead(Some('´')));
    let aacute = press(&mut ctx, KC_A);
    assert_eq!(aacute.logical_key, Key::character("á"));
    assert_eq!(aacute.text.as_deref(), Some("á"));
    assert_eq!(aacute.text_with_all_modifiers.as_deref(), Some("á"));

    // ~ + a -> "ã"
    assert_eq!(press(&mut ctx, KC_DEAD_TILDE).logical_key, Key::Dead(Some('~')));
    let atilde = press(&mut ctx, KC_A);
    assert_eq!(atilde.logical_key, Key::character("ã"));
    assert_eq!(atilde.text.as_deref(), Some("ã"));
    assert_eq!(atilde.text_with_all_modifiers.as_deref(), Some("ã"));

    // ´ + ´ -> "´"
    assert_eq!(press(&mut ctx, KC_DEAD_ACUTE).logical_key, Key::Dead(Some('´')));
    let acute = press(&mut ctx, KC_DEAD_ACUTE);
    assert_eq!(acute.logical_key, Key::character("´"));
    assert_eq!(acute.text.as_deref(), Some("´"));
    assert_eq!(acute.text_with_all_modifiers.as_deref(), Some("´"));

    // ~ + Space -> "~"
    assert_eq!(press(&mut ctx, KC_DEAD_TILDE).logical_key, Key::Dead(Some('~')));
    let tilde = press(&mut ctx, KC_SPACE);
    assert_eq!(tilde.logical_key, Key::Named(NamedKey::Space));
    assert_eq!(tilde.text.as_deref(), Some("~"));
    assert_eq!(tilde.text_with_all_modifiers.as_deref(), Some("~"));

    // ~ + Shift + A -> "Ã"
    assert_eq!(press(&mut ctx, KC_DEAD_TILDE).logical_key, Key::Dead(Some('~')));
    set_shift(&mut ctx, shift_mask, true);
    let shift = press(&mut ctx, KC_SHIFT_L);
    assert_eq!(shift.logical_key, Key::Named(NamedKey::Shift));
    assert_eq!(shift.text, None);
    let upper_atilde = press(&mut ctx, KC_A);
    assert_eq!(upper_atilde.logical_key, Key::character("Ã"));
    assert_eq!(upper_atilde.text.as_deref(), Some("Ã"));
    assert_eq!(upper_atilde.text_with_all_modifiers.as_deref(), Some("Ã"));
    set_shift(&mut ctx, shift_mask, false);

    // Multi_key mid-sequence (XKB_COMPOSE_COMPOSING) must not leak "a" early.
    let compose = press(&mut ctx, KC_COMPOSE);
    assert_eq!(compose.logical_key, Key::Named(NamedKey::Compose));
    assert_eq!(compose.text, None);
    assert_eq!(compose.text_with_all_modifiers, None);
    let mid = press(&mut ctx, KC_A);
    assert_eq!(mid.logical_key, Key::Dead(None));
    assert_eq!(mid.text, None);
    assert_eq!(mid.text_with_all_modifiers, None);
    // Cancelling mid-sequence emits the cancelling key; completing composes "æ".
    let cancelled = press(&mut ctx, KC_C);
    assert_eq!(cancelled.logical_key, Key::character("c"));
    assert_eq!(cancelled.text.as_deref(), Some("c"));
    let _ = press(&mut ctx, KC_COMPOSE);
    let _ = press(&mut ctx, KC_A);
    let ae = press(&mut ctx, KC_X);
    assert_eq!(ae.logical_key, Key::character("æ"));
    assert_eq!(ae.text.as_deref(), Some("æ"));
}

#[test]
fn dead_key_escape_backspace_chained_dead_key_and_repeats_keep_compose_clean() {
    let Some((mut ctx, _shift_mask)) = abnt2_context() else {
        return;
    };

    // ~ + Escape cancels compose and returns Escape with XKB control text; next key is plain.
    assert_eq!(press(&mut ctx, KC_DEAD_TILDE).logical_key, Key::Dead(Some('~')));
    let esc = press(&mut ctx, KC_ESC);
    assert_eq!(esc.logical_key, Key::Named(NamedKey::Escape));
    assert_eq!(esc.text.as_deref(), Some("\u{1b}"));
    assert_eq!(esc.text_with_all_modifiers.as_deref(), Some("\u{1b}"));
    assert_eq!(press(&mut ctx, KC_A).text.as_deref(), Some("a"));

    // ~ + Backspace cancels compose and delivers Backspace; next key is plain.
    assert_eq!(press(&mut ctx, KC_DEAD_TILDE).logical_key, Key::Dead(Some('~')));
    let bksp = press(&mut ctx, KC_BKSP);
    assert_eq!(bksp.logical_key, Key::Named(NamedKey::Backspace));
    assert_eq!(bksp.text.as_deref(), Some("\u{8}"));
    assert_eq!(bksp.text_with_all_modifiers.as_deref(), Some("\u{8}"));
    assert_eq!(press(&mut ctx, KC_A).text.as_deref(), Some("a"));

    // Chained dead key: ~ + dead_cedilla cancels ~ without starting a new compose; a -> "a".
    assert_eq!(press(&mut ctx, KC_DEAD_TILDE).logical_key, Key::Dead(Some('~')));
    let cedilla = press(&mut ctx, KC_DEAD_CEDILLA);
    assert_eq!(cedilla.logical_key, Key::Unidentified(NativeKey::Xkb(keysyms::dead_cedilla)));
    assert_eq!(cedilla.text, None);
    assert_eq!(cedilla.text_with_all_modifiers, None);
    let plain_a = press(&mut ctx, KC_A);
    assert_eq!(plain_a.logical_key, Key::character("a"));
    assert_eq!(plain_a.text.as_deref(), Some("a"));
    // Standalone dead_cedilla + c still composes to "ç".
    assert_eq!(press(&mut ctx, KC_DEAD_CEDILLA).logical_key, Key::Dead(Some('¸')));
    assert_eq!(press(&mut ctx, KC_C).text.as_deref(), Some("ç"));

    // Auto-repeats and releases must not advance or corrupt compose_state1.
    assert_eq!(press(&mut ctx, KC_DEAD_TILDE).logical_key, Key::Dead(Some('~')));
    assert_eq!(repeat(&mut ctx, KC_DEAD_TILDE).text, None);
    assert_eq!(release(&mut ctx, KC_DEAD_TILDE).text, None);
    let composed = press(&mut ctx, KC_A);
    assert_eq!(composed.logical_key, Key::character("ã"));
    assert_eq!(composed.text.as_deref(), Some("ã"));

    // Releases and repeats around a cancelled pair leave compose clean.
    assert_eq!(press(&mut ctx, KC_DEAD_TILDE).logical_key, Key::Dead(Some('~')));
    assert_eq!(release(&mut ctx, KC_DEAD_TILDE).text, None);
    assert_eq!(press(&mut ctx, KC_SLASH).text.as_deref(), Some("/"));
    assert_eq!(repeat(&mut ctx, KC_SLASH).text.as_deref(), Some("/"));
    assert_eq!(release(&mut ctx, KC_SLASH).text.as_deref(), Some("/"));
    assert_eq!(press(&mut ctx, KC_A).text.as_deref(), Some("a"));
}

#[test]
fn should_fallback_to_mmap_matches_only_non_readable_or_non_seekable_errnos() {
    for errno in [
        libc::ESPIPE,
        libc::EINVAL,
        libc::EOPNOTSUPP,
        libc::ENOSYS,
        libc::EACCES,
        libc::EPERM,
    ] {
        let err = std::io::Error::from_raw_os_error(errno);
        assert!(super::keymap::should_fallback_to_mmap(&err), "errno {errno} must fall back");
    }
    for errno in [libc::ENOENT, libc::EBADF, libc::ENOMEM, libc::EAGAIN] {
        let err = std::io::Error::from_raw_os_error(errno);
        assert!(!super::keymap::should_fallback_to_mmap(&err), "errno {errno} must not fall back");
    }
    let eof = std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "short read");
    assert!(!super::keymap::should_fallback_to_mmap(&eof));
}

#[cfg(any(feature = "wayland", feature = "wayland-core"))]
#[test]
fn keymap_fd_failure_preserves_existing_keymap_and_default_keymap_is_safe() {
    let dev_null = std::fs::File::open("/dev/null").expect("/dev/null");
    let mut small = [0u8; 4];
    let err = super::read_keymap_fd_at(&dev_null, &mut small, 0).expect_err("short /dev/null");
    assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
    assert!(super::read_keymap_fd_at(&dev_null, &mut [], 0).is_ok());

    if let Ok(dev_zero) = std::fs::File::open("/dev/zero") {
        let mut zeros = [0xFFu8; 8];
        super::read_keymap_fd_at(&dev_zero, &mut zeros, 0).expect("/dev/zero read");
        assert_eq!(zeros, [0u8; 8]);
    }

    if let Some((mut ctx, _)) = abnt2_context() {
        let zero_fd = dev_null.try_clone().expect("clone /dev/null").into();
        ctx.set_keymap_from_fd(zero_fd, 0);
        assert!(ctx.key_context().is_some(), "invalid size must preserve previous keymap");
        let eof_fd = dev_null.try_clone().expect("clone /dev/null").into();
        ctx.set_keymap_from_fd(eof_fd, 16);
        assert!(ctx.key_context().is_some(), "short fd must preserve previous keymap");
    }

    if let Ok(mut fresh) = KeyboardContext::new() {
        if fresh.set_default_keymap() {
            assert!(fresh.key_context().is_some());
        }
    }
}

#[cfg(feature = "x11")]
#[test]
fn apply_x11_keymap_pair_replaces_atomically_and_preserves_previous_on_failure() {
    use super::{XkbKeymap, XkbState};
    use crate::keyboard::ModifiersState;

    const INITIAL_KEYMAP: &str = r#"xkb_keymap {
        xkb_keycodes "remap_test" {
            minimum = 8;
            maximum = 255;
            <LFSH> = 50;
            <CAPS> = 66;
            <K255> = 255;
        };
        xkb_types "remap_test" {
            type "ONE_LEVEL" {
                modifiers = none;
                level_name[Level1] = "Any";
            };
            type "TWO_LEVEL" {
                modifiers = Shift;
                map[Shift] = Level2;
                level_name[Level1] = "Base";
                level_name[Level2] = "Shift";
            };
        };
        xkb_compat "remap_test" {};
        xkb_symbols "remap_test" {
            key <LFSH> { [ Shift_L ] };
            key <CAPS> { [ Caps_Lock ] };
            key <K255> { type = "TWO_LEVEL", [ a, A ] };
            modifier_map Shift { <LFSH> };
            modifier_map Lock { <CAPS> };
        };
    };"#;
    const REMAPPED_KEYMAP: &str = r#"xkb_keymap {
        xkb_keycodes "remap_test" {
            minimum = 8;
            maximum = 255;
            <LFSH> = 50;
            <CAPS> = 66;
            <K254> = 254;
            <K255> = 255;
        };
        xkb_types "remap_test" {
            type "ONE_LEVEL" {
                modifiers = none;
                level_name[Level1] = "Any";
            };
            type "TWO_LEVEL" {
                modifiers = Shift;
                map[Shift] = Level2;
                level_name[Level1] = "Base";
                level_name[Level2] = "Shift";
            };
        };
        xkb_compat "remap_test" {};
        xkb_symbols "remap_test" {
            key <LFSH> { [ Shift_L ] };
            key <CAPS> { [ Caps_Lock ] };
            key <K254> { type = "TWO_LEVEL", [ c, C ] };
            key <K255> { type = "TWO_LEVEL", [ b, B ] };
            modifier_map Shift { <LFSH> };
            modifier_map Lock { <CAPS> };
        };
    };"#;

    if XkbContext::new().is_none() {
        assert!(
            std::env::var_os("CI").is_none(),
            "libxkbcommon.so must be loadable on Linux CI",
        );
        return;
    }
    let mut ctx = KeyboardContext::from_in_memory(INITIAL_KEYMAP, ABNT2_COMPOSE, "en_US.UTF-8")
        .expect("compile initial keymap");
    let lock_idx = ctx.state_mut().expect("xkb state").keymap().mod_get_index("Lock");
    assert_ne!(lock_idx, MOD_INVALID, "Lock modifier must exist in test keymap");
    let lock_bit = 1u32 << lock_idx;
    ctx.state_mut().expect("xkb state").update_mask(0, 0, lock_bit, 0, 0, 0);

    let (km2, st2) = {
        let xkb_ctx = ctx.xkb_context_for_test();
        let km = XkbKeymap::new_from_str(xkb_ctx, REMAPPED_KEYMAP).expect("compile remapped");
        let st = XkbState::new(&km).expect("create remapped state");
        (km, st)
    };

    // Transient failures (both missing or either half missing) must keep the previous pair intact.
    assert!(!ctx.apply_x11_keymap_pair(None, None));
    assert!(!ctx.apply_x11_keymap_pair(Some(km2.clone()), None));
    let st_only = XkbState::new(&km2).expect("create temp state");
    assert!(!ctx.apply_x11_keymap_pair(None, Some(st_only)));
    assert_eq!(press(&mut ctx, 255).text.as_deref(), Some("A"));
    assert_eq!(press(&mut ctx, 254).text, None);
    assert_eq!(ctx.state_mut().expect("xkb state").modifiers(), ModifiersState::CAPS_LOCK);

    // Replacing both succeeds and reflects the remapped and newly mapped spare keycodes.
    assert!(ctx.apply_x11_keymap_pair(Some(km2), Some(st2)));
    assert_eq!(press(&mut ctx, 255).text.as_deref(), Some("b"));
    assert_eq!(press(&mut ctx, 254).text.as_deref(), Some("c"));
    assert_eq!(ctx.state_mut().expect("xkb state").modifiers(), ModifiersState::empty());
}

#[cfg(any(feature = "wayland", feature = "wayland-core"))]
#[test]
fn set_keymap_from_fd_preserves_modifiers_and_clamps_layout_group() {
    use std::io::Write;
    use super::xkb_state_component;
    use crate::keyboard::ModifiersState;

    const TWO_GROUP: &str = r#"xkb_keymap {
        xkb_keycodes "g2" {
            minimum = 8; maximum = 255;
            <LCTL> = 37; <CAPS> = 66; <K255> = 255;
        };
        xkb_types "g2" {
            type "ONE_LEVEL" { modifiers = none; level_name[Level1] = "Any"; };
        };
        xkb_compat "g2" {};
        xkb_symbols "g2" {
            name[group1] = "G1";
            name[group2] = "G2";
            key <LCTL> { [ Control_L ] };
            key <CAPS> { [ Caps_Lock ] };
            key <K255> { type = "ONE_LEVEL", [ a ], [ b ] };
            modifier_map Control { <LCTL> };
            modifier_map Lock { <CAPS> };
        };
    };"#;
    const ONE_GROUP: &str = r#"xkb_keymap {
        xkb_keycodes "g1" {
            minimum = 8; maximum = 255;
            <LCTL> = 37; <CAPS> = 66; <K255> = 255;
        };
        xkb_types "g1" {
            type "ONE_LEVEL" { modifiers = none; level_name[Level1] = "Any"; };
        };
        xkb_compat "g1" {};
        xkb_symbols "g1" {
            name[group1] = "G1";
            key <LCTL> { [ Control_L ] };
            key <CAPS> { [ Caps_Lock ] };
            key <K255> { type = "ONE_LEVEL", [ c ] };
            modifier_map Control { <LCTL> };
            modifier_map Lock { <CAPS> };
        };
    };"#;

    if XkbContext::new().is_none() {
        assert!(std::env::var_os("CI").is_none(), "libxkbcommon.so must be loadable on Linux CI");
        return;
    }
    let load_str = |ctx: &mut KeyboardContext, src: &str, tag: &str| {
        let path = std::env::temp_dir().join(format!("rune-xkb-{}-{tag}.xkb", std::process::id()));
        {
            let mut f = std::fs::File::create(&path).expect("create temp keymap");
            f.write_all(src.as_bytes()).expect("write temp keymap");
        }
        let f = std::fs::File::open(&path).expect("open temp keymap");
        std::fs::remove_file(&path).ok();
        assert!(ctx.set_keymap_from_fd(f.into(), src.len()), "load {tag} keymap");
    };

    let mut ctx = KeyboardContext::new().expect("xkb context");
    load_str(&mut ctx, TWO_GROUP, "g2-a");
    let st = ctx.state_mut().expect("xkb state");
    assert_eq!(st.keymap().num_layouts(), 2);
    let ctrl_bit = 1u32 << st.keymap().mod_get_index("Control");
    let lock_bit = 1u32 << st.keymap().mod_get_index("Lock");
    st.update_mask(ctrl_bit, 0, lock_bit, 0, 0, 1);
    assert_eq!(st.modifiers(), ModifiersState::CONTROL | ModifiersState::CAPS_LOCK);
    assert_eq!(st.serialize_layout(xkb_state_component::XKB_STATE_LAYOUT_LOCKED), 1);

    // Reloading a 2-group keymap preserves both modifiers and locked layout group 1.
    load_str(&mut ctx, TWO_GROUP, "g2-b");
    let st = ctx.state_mut().expect("xkb state after g2 reload");
    assert_eq!(st.modifiers(), ModifiersState::CONTROL | ModifiersState::CAPS_LOCK);
    assert_eq!(st.serialize_layout(xkb_state_component::XKB_STATE_LAYOUT_LOCKED), 1);

    // Shrinking to a 1-group keymap preserves modifiers and clamps layout group to 0.
    load_str(&mut ctx, ONE_GROUP, "g1");
    let st = ctx.state_mut().expect("xkb state after g1 reload");
    assert_eq!(st.keymap().num_layouts(), 1);
    assert_eq!(st.modifiers(), ModifiersState::CONTROL | ModifiersState::CAPS_LOCK);
    assert_eq!(st.serialize_layout(xkb_state_component::XKB_STATE_LAYOUT_LOCKED), 0);
}

#[test]
#[allow(unsafe_code)]
fn read_keysym_utf8_with_grows_on_too_small_caps_retries_and_rejects_out_of_bounds() {
    use std::ffi::{c_char, c_int};
    use super::{KEYSYM_UTF8_INITIAL_BUF, KEYSYM_UTF8_MAX_BUF, make_string_with, read_keysym_utf8_with};

    assert_eq!(KEYSYM_UTF8_INITIAL_BUF, 16);
    assert_eq!(KEYSYM_UTF8_MAX_BUF, 4096);

    let sim_keysym = |src: &'static [u8]| {
        move |dst: *mut c_char, cap: usize| -> c_int {
            let needed = src.len() + 1;
            if cap < needed {
                return -1;
            }
            // SAFETY: `dst` has `cap >= src.len() + 1` writable bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(src.as_ptr(), dst.cast::<u8>(), src.len());
                *dst.cast::<u8>().add(src.len()) = 0;
            }
            needed as c_int
        }
    };

    let mut scratch = Vec::with_capacity(KEYSYM_UTF8_INITIAL_BUF);

    // Unmapped, unexpected negative, and normal short outputs.
    assert_eq!(read_keysym_utf8_with(&mut scratch, |_, _| 0), None);
    assert_eq!(read_keysym_utf8_with(&mut scratch, |_, _| -2), None);
    assert_eq!(read_keysym_utf8_with(&mut scratch, sim_keysym("á".as_bytes())).as_deref(), Some("á"));

    // Exact 16-byte fit (15 UTF-8 bytes + NUL).
    assert_eq!(
        read_keysym_utf8_with(&mut scratch, sim_keysym(b"123456789012345")).as_deref(),
        Some("123456789012345"),
    );

    // Output requiring buffer growth after `-1` (20 bytes + NUL -> 16 then 32).
    let mut seen_caps = Vec::new();
    let long = b"0123456789abcdefghij";
    let grown = read_keysym_utf8_with(&mut scratch, |dst, cap| {
        assert!(
            seen_caps.last().is_none_or(|&prev| cap > prev),
            "buffer size must strictly grow after -1 (saw {cap} after {:?})",
            seen_caps.last(),
        );
        seen_caps.push(cap);
        sim_keysym(long)(dst, cap)
    });
    assert_eq!(grown.as_deref(), Some("0123456789abcdefghij"));
    assert_eq!(seen_caps, vec![16, 32]);

    // Perpetual `-1` stops cleanly at `KEYSYM_UTF8_MAX_BUF` instead of looping forever.
    let mut cap_trace = Vec::new();
    let capped = read_keysym_utf8_with(&mut scratch, |_, cap| {
        assert!(
            cap_trace.last().is_none_or(|&prev| cap > prev),
            "buffer size must strictly grow after -1 (saw {cap} after {:?})",
            cap_trace.last(),
        );
        cap_trace.push(cap);
        -1
    });
    assert_eq!(capped, None);
    assert_eq!(cap_trace, vec![16, 32, 64, 128, 256, 512, 1024, 2048, 4096]);

    // Out-of-bounds positive return lengths are rejected cleanly without UB.
    assert_eq!(read_keysym_utf8_with(&mut scratch, |_, cap| (cap + 1) as c_int), None);
    assert_eq!(read_keysym_utf8_with(&mut scratch, |_, _| c_int::MAX), None);

    // Invalid UTF-8 returns None.
    assert_eq!(read_keysym_utf8_with(&mut scratch, sim_keysym(&[0xff, 0xfe])), None);

    // Sibling `make_string_with` handles normal, mismatched, error, and invalid UTF-8 cases.
    let sim_snprintf = |src: &'static [u8]| {
        move |dst: *mut c_char, cap: usize| -> i32 {
            if !dst.is_null() && cap > 0 {
                let copy = src.len().min(cap - 1);
                // SAFETY: `dst` has `cap` writable bytes.
                unsafe {
                    std::ptr::copy_nonoverlapping(src.as_ptr(), dst.cast::<u8>(), copy);
                    *dst.cast::<u8>().add(copy) = 0;
                }
            }
            src.len() as i32
        }
    };
    assert_eq!(make_string_with(&mut scratch, |_, _| 0), None);
    assert_eq!(make_string_with(&mut scratch, |_, _| -1), None);
    assert_eq!(make_string_with(&mut scratch, sim_snprintf("ç".as_bytes())).as_deref(), Some("ç"));
    assert_eq!(make_string_with(&mut scratch, sim_snprintf(long)).as_deref(), Some("0123456789abcdefghij"));
    assert_eq!(make_string_with(&mut scratch, sim_snprintf(&[0xff, 0xfe])), None);
    let mut call = 0;
    assert_eq!(
        make_string_with(&mut scratch, |_, _| {
            call += 1;
            if call == 1 { 4 } else { 3 }
        }),
        None,
    );
}

#[test]
fn active_key_label_tracks_keymap_groups_dead_keys_and_generation() {
    use super::{
        active_key_label, active_layout_generation, clear_active_layout, publish_keymap_layout,
    };
    use crate::keyboard::KeyCode;

    const US_FR_KEYMAP: &str = r#"xkb_keymap {
        xkb_keycodes "us_fr" {
            minimum = 8; maximum = 255;
            <ESC> = 9;
            <AE01> = 10;
            <AE02> = 11;
            <AD01> = 24;
            <AD11> = 34;
            <LCTL> = 37;
            <AC01> = 38;
            <LFSH> = 50;
            <SPCE> = 65;
        };
        xkb_types "us_fr" {
            type "ONE_LEVEL" { modifiers = none; level_name[Level1] = "Any"; };
            type "TWO_LEVEL" {
                modifiers = Shift;
                map[Shift] = Level2;
                level_name[Level1] = "Base";
                level_name[Level2] = "Shift";
            };
        };
        xkb_compat "us_fr" {};
        xkb_symbols "us_fr" {
            name[group1] = "US";
            name[group2] = "FR";
            key <ESC>  { type = "ONE_LEVEL", [ Escape ] };
            key <LCTL> { type = "ONE_LEVEL", [ Control_L ] };
            key <LFSH> { type = "ONE_LEVEL", [ Shift_L ] };
            key <SPCE> { type = "ONE_LEVEL", [ space ] };
            key <AE01> { type = "TWO_LEVEL", [ 1, exclam ], [ ampersand, 1 ] };
            key <AE02> { type = "TWO_LEVEL", [ 2, at ], [ eacute, 2 ] };
            key <AD01> { type = "TWO_LEVEL", [ q, Q ], [ a, A ] };
            key <AD11> { type = "TWO_LEVEL", [ bracketleft, braceleft ], [ dead_circumflex, dead_diaeresis ] };
            key <AC01> { type = "TWO_LEVEL", [ a, A ], [ q, Q ] };
            modifier_map Control { <LCTL> };
            modifier_map Shift { <LFSH> };
        };
    };"#;

    struct ClearGuard;
    impl Drop for ClearGuard {
        fn drop(&mut self) {
            clear_active_layout();
        }
    }

    if XkbContext::new().is_none() {
        assert!(std::env::var_os("CI").is_none(), "libxkbcommon.so must be loadable on Linux CI");
        return;
    }

    clear_active_layout();
    let _clear = ClearGuard;
    let gen0 = active_layout_generation();
    assert_eq!(active_key_label(KeyCode::Digit1), None);

    let mut ctx = KeyboardContext::from_in_memory(US_FR_KEYMAP, ABNT2_COMPOSE, "en_US.UTF-8")
        .expect("compile US/FR keymap");
    assert!(ctx.sync_active_layout());
    let gen1 = active_layout_generation();
    assert_eq!(gen1, gen0 + 1);
    assert_eq!(active_key_label(KeyCode::Digit1).as_deref(), Some("1"));
    assert_eq!(active_key_label(KeyCode::KeyQ).as_deref(), Some("q"));
    assert_eq!(active_key_label(KeyCode::BracketLeft).as_deref(), Some("["));
    // Non-printable and whitespace keys are excluded so callers keep named labels.
    assert_eq!(active_key_label(KeyCode::Escape), None);
    assert_eq!(active_key_label(KeyCode::Space), None);
    assert_eq!(active_key_label(KeyCode::ControlLeft), None);
    // Unmapped keys return None so callers fall back to US labels.
    assert_eq!(active_key_label(KeyCode::KeyK), None);

    // Modifier-only updates keep the same effective layout and must not bump generation.
    let shift_bit = 1u32 << ctx.state_mut().expect("xkb state").keymap().mod_get_index("Shift");
    ctx.state_mut().expect("xkb state").update_mask(shift_bit, 0, 0, 0, 0, 0);
    assert!(!ctx.sync_active_layout());
    assert_eq!(active_layout_generation(), gen1);
    assert_eq!(active_key_label(KeyCode::Digit1).as_deref(), Some("1"));

    // Switching to group 1 (FR AZERTY) updates labels (including dead keys) and bumps generation.
    ctx.state_mut().expect("xkb state").update_mask(shift_bit, 0, 0, 0, 0, 1);
    assert!(ctx.sync_active_layout());
    let gen2 = active_layout_generation();
    assert_eq!(gen2, gen1 + 1);
    assert_eq!(active_key_label(KeyCode::Digit1).as_deref(), Some("&"));
    assert_eq!(active_key_label(KeyCode::Digit2).as_deref(), Some("é"));
    assert_eq!(active_key_label(KeyCode::KeyQ).as_deref(), Some("a"));
    assert_eq!(active_key_label(KeyCode::KeyA).as_deref(), Some("q"));
    assert_eq!(active_key_label(KeyCode::BracketLeft).as_deref(), Some("^"));

    // Republishing an identical label table under a new keymap id does not bump generation.
    let st = ctx.state_mut().expect("xkb state");
    assert!(!publish_keymap_layout(st.keymap(), st));
    assert_eq!(active_layout_generation(), gen2);

    // Clearing removes labels and bumps generation once.
    clear_active_layout();
    assert_eq!(active_layout_generation(), gen2 + 1);
    assert_eq!(active_key_label(KeyCode::Digit1), None);
    clear_active_layout();
    assert_eq!(active_layout_generation(), gen2 + 1);
}
