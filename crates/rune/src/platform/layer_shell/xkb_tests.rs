#![forbid(unsafe_code)]

use std::ffi::OsStr;

use super::xkb::*;

#[test]
fn dlopen_xkb_handles_absent_led_interior_nul_keysyms_and_long_compose() {
    let Some(ctx) = Context::new() else {
        // Host has no loadable libxkbcommon.so (e.g. static musl without dlopen).
        assert_eq!(keysym_to_utf8(Keysym::new('a' as u32)), "");
        assert_eq!(keysym_to_utf32(Keysym::new('a' as u32)), 0);
        return;
    };

    assert_eq!(keysym_to_utf8(Keysym::new('a' as u32)), "a");
    assert_eq!(keysym_to_utf8(Keysym::new(keysyms::Shift_L)), "");
    assert_eq!(keysym_to_utf32(Keysym::new('a' as u32)), 'a' as u32);
    assert_eq!(keysym_to_utf32(Keysym::new(keysyms::Shift_L)), 0);

    let map_src = r#"xkb_keymap {
        xkb_keycodes "test" { minimum = 8; maximum = 255; <AD01> = 24; };
        xkb_types "test" { type "ONE_LEVEL" { modifiers = none; level_name[Level1] = "Any"; }; };
        xkb_compat "test" {};
        xkb_symbols "test" { key <AD01> { [ q ] }; };
    };"#;
    let keymap = Keymap::new_from_str(&ctx, map_src).expect("valid minimal keymap");
    assert_eq!(keymap.mod_get_index("bad\0name"), MOD_INVALID);
    assert_eq!(keymap.led_get_index(LED_NAME_SCROLL), LED_INVALID);

    let state = State::new(&keymap).expect("xkb state");
    assert!(!state.led_index_is_active(LED_INVALID), "absent LED must return false, not true");
    assert_eq!(state.key_get_utf8(Keycode::new(24)), "q");
    assert!(keymap.key_repeats(Keycode::new(24)));

    // Interior NUL in locale returns None cleanly instead of panicking.
    assert!(compose::Table::new_from_locale(&ctx, OsStr::new("en_US\0bad")).is_none());

    // Multi-byte compose output exceeding the 64-byte stack buffer retries on the heap.
    let long = "x".repeat(96);
    let table_src = format!("<dead_acute> <a> : \"{long}\"\n");
    let table =
        compose::Table::new_from_buffer(&ctx, table_src.as_bytes(), "en_US.UTF-8").expect("table");
    let mut compose_state = compose::State::new(&table).expect("compose state");
    assert_eq!(compose_state.feed(Keysym::new(keysyms::dead_acute)), compose::FeedResult::Accepted);
    assert_eq!(compose_state.feed(Keysym::new('a' as u32)), compose::FeedResult::Accepted);
    assert_eq!(compose_state.status(), compose::Status::Composed);
    assert_eq!(compose_state.utf8(), Some(long));
}