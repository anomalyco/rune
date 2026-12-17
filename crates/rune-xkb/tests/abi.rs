#![cfg(all(
    unix,
    not(any(
        target_vendor = "apple",
        target_os = "android",
        target_os = "redox",
        target_family = "wasm"
    ))
))]

use core::ffi::{c_char, c_int};
use core::mem::{align_of, offset_of, size_of};

use rune_xkb::{
    Keysym, XKB_KEYCODE_INVALID, XKB_KEYCODE_MAX, XKB_LAYOUT_INVALID, XKB_LED_INVALID,
    XKB_LED_NAME_CAPS, XKB_LED_NAME_NUM, XKB_LED_NAME_SCROLL, XKB_LEVEL_INVALID, XKB_MOD_INVALID,
    XKB_MOD_NAME_ALT, XKB_MOD_NAME_CAPS, XKB_MOD_NAME_CTRL, XKB_MOD_NAME_LOGO, XKB_MOD_NAME_NUM,
    XKB_MOD_NAME_SHIFT, XkbCommon, XkbCommonCompose, keysyms, x11, xkb_compose_compile_flags,
    xkb_compose_feed_result, xkb_compose_format, xkb_compose_state, xkb_compose_state_flags,
    xkb_compose_status, xkb_compose_table, xkb_context, xkb_context_flags, xkb_key_direction,
    xkb_keycode_t, xkb_keymap, xkb_keymap_compile_flags, xkb_keymap_format, xkb_keysym_flags,
    xkb_keysym_t, xkb_layout_index_t, xkb_layout_mask_t, xkb_led_index_t, xkb_led_mask_t,
    xkb_level_index_t, xkb_log_level, xkb_mod_index_t, xkb_mod_mask_t, xkb_rule_names, xkb_state,
    xkb_state_component, xkbcommon_compose_option, xkbcommon_option,
};

const PTR_SIZE: usize = size_of::<*const c_char>();

// Compile-time ABI layout and alignment assertions.
const _: () = {
    // Opaque C handles are zero-sized, 1-byte aligned.
    assert!(size_of::<xkb_context>() == 0 && align_of::<xkb_context>() == 1);
    assert!(size_of::<xkb_keymap>() == 0 && align_of::<xkb_keymap>() == 1);
    assert!(size_of::<xkb_state>() == 0 && align_of::<xkb_state>() == 1);
    assert!(size_of::<xkb_compose_table>() == 0 && align_of::<xkb_compose_table>() == 1);
    assert!(size_of::<xkb_compose_state>() == 0 && align_of::<xkb_compose_state>() == 1);

    // Scalar typedefs are 32-bit unsigned integers.
    assert!(size_of::<xkb_keycode_t>() == 4);
    assert!(size_of::<xkb_keysym_t>() == 4);
    assert!(size_of::<xkb_layout_index_t>() == 4);
    assert!(size_of::<xkb_layout_mask_t>() == 4);
    assert!(size_of::<xkb_level_index_t>() == 4);
    assert!(size_of::<xkb_mod_index_t>() == 4);
    assert!(size_of::<xkb_mod_mask_t>() == 4);
    assert!(size_of::<xkb_led_index_t>() == 4);
    assert!(size_of::<xkb_led_mask_t>() == 4);
    assert!(size_of::<xkb_state_component>() == 4 && align_of::<xkb_state_component>() == 4);
    assert!(size_of::<Keysym>() == 4 && align_of::<Keysym>() == 4);

    // xkb_rule_names consists of 5 contiguous `const char *` fields.
    assert!(size_of::<xkb_rule_names>() == 5 * PTR_SIZE);
    assert!(align_of::<xkb_rule_names>() == align_of::<*const c_char>());
    assert!(offset_of!(xkb_rule_names, rules) == 0);
    assert!(offset_of!(xkb_rule_names, model) == PTR_SIZE);
    assert!(offset_of!(xkb_rule_names, layout) == 2 * PTR_SIZE);
    assert!(offset_of!(xkb_rule_names, variant) == 3 * PTR_SIZE);
    assert!(offset_of!(xkb_rule_names, options) == 4 * PTR_SIZE);

    // C-repr enums match C `int` size and alignment on desktop Unix.
    assert!(size_of::<xkb_keysym_flags>() == size_of::<c_int>());
    assert!(align_of::<xkb_keysym_flags>() == align_of::<c_int>());
    assert!(size_of::<xkb_context_flags>() == size_of::<c_int>());
    assert!(size_of::<xkb_log_level>() == size_of::<c_int>());
    assert!(size_of::<xkb_keymap_compile_flags>() == size_of::<c_int>());
    assert!(size_of::<xkb_keymap_format>() == size_of::<c_int>());
    assert!(size_of::<xkb_key_direction>() == size_of::<c_int>());
    assert!(size_of::<xkb_compose_compile_flags>() == size_of::<c_int>());
    assert!(size_of::<xkb_compose_format>() == size_of::<c_int>());
    assert!(size_of::<xkb_compose_state_flags>() == size_of::<c_int>());
    assert!(size_of::<xkb_compose_status>() == size_of::<c_int>());
    assert!(size_of::<xkb_compose_feed_result>() == size_of::<c_int>());
    assert!(size_of::<x11::xkb_x11_setup_xkb_extension_flags>() == size_of::<c_int>());
};

// Compile-time enum discriminants and sentinel constants.
const _: () = {
    assert!(XKB_KEYCODE_INVALID == 0xffff_ffff);
    assert!(XKB_LAYOUT_INVALID == 0xffff_ffff);
    assert!(XKB_LEVEL_INVALID == 0xffff_ffff);
    assert!(XKB_MOD_INVALID == 0xffff_ffff);
    assert!(XKB_LED_INVALID == 0xffff_ffff);
    assert!(XKB_KEYCODE_MAX == 0xffff_fffe);

    assert!(xkb_keysym_flags::XKB_KEYSYM_NO_FLAGS as i32 == 0);
    assert!(xkb_keysym_flags::XKB_KEYSYM_CASE_INSENSITIVE as i32 == 1);

    assert!(xkb_context_flags::XKB_CONTEXT_NO_FLAGS as i32 == 0);
    assert!(xkb_context_flags::XKB_CONTEXT_NO_DEFAULT_INCLUDES as i32 == 1);
    assert!(xkb_context_flags::XKB_CONTEXT_NO_ENVIRONMENT_NAMES as i32 == 2);

    assert!(xkb_log_level::XKB_LOG_LEVEL_CRITICAL as i32 == 10);
    assert!(xkb_log_level::XKB_LOG_LEVEL_ERROR as i32 == 20);
    assert!(xkb_log_level::XKB_LOG_LEVEL_WARNING as i32 == 30);
    assert!(xkb_log_level::XKB_LOG_LEVEL_INFO as i32 == 40);
    assert!(xkb_log_level::XKB_LOG_LEVEL_DEBUG as i32 == 50);

    assert!(xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS as i32 == 0);
    assert!(xkb_keymap_format::XKB_KEYMAP_USE_ORIGINAL_FORMAT as i32 == 0);
    assert!(xkb_keymap_format::XKB_KEYMAP_FORMAT_TEXT_V1 as i32 == 1);

    assert!(xkb_key_direction::XKB_KEY_UP as i32 == 0);
    assert!(xkb_key_direction::XKB_KEY_DOWN as i32 == 1);

    assert!(xkb_compose_compile_flags::XKB_COMPOSE_COMPILE_NO_FLAGS as i32 == 0);
    assert!(xkb_compose_format::XKB_COMPOSE_FORMAT_TEXT_V1 as i32 == 1);
    assert!(xkb_compose_state_flags::XKB_COMPOSE_STATE_NO_FLAGS as i32 == 0);
    assert!(xkb_compose_status::XKB_COMPOSE_NOTHING as i32 == 0);
    assert!(xkb_compose_status::XKB_COMPOSE_COMPOSING as i32 == 1);
    assert!(xkb_compose_status::XKB_COMPOSE_COMPOSED as i32 == 2);
    assert!(xkb_compose_status::XKB_COMPOSE_CANCELLED as i32 == 3);
    assert!(xkb_compose_feed_result::XKB_COMPOSE_FEED_IGNORED as i32 == 0);
    assert!(xkb_compose_feed_result::XKB_COMPOSE_FEED_ACCEPTED as i32 == 1);

    assert!(x11::XKB_X11_MIN_MAJOR_XKB_VERSION == 1);
    assert!(x11::XKB_X11_MIN_MINOR_XKB_VERSION == 0);
    assert!(x11::xkb_x11_setup_xkb_extension_flags::XKB_X11_SETUP_XKB_EXTENSION_NO_FLAGS as i32 == 0);

    assert!(xkb_state_component::XKB_STATE_MODS_DEPRESSED.bits() == 0x001);
    assert!(xkb_state_component::XKB_STATE_MODS_LATCHED.bits() == 0x002);
    assert!(xkb_state_component::XKB_STATE_MODS_LOCKED.bits() == 0x004);
    assert!(xkb_state_component::XKB_STATE_MODS_EFFECTIVE.bits() == 0x008);
    assert!(xkb_state_component::XKB_STATE_LAYOUT_DEPRESSED.bits() == 0x010);
    assert!(xkb_state_component::XKB_STATE_LAYOUT_LATCHED.bits() == 0x020);
    assert!(xkb_state_component::XKB_STATE_LAYOUT_LOCKED.bits() == 0x040);
    assert!(xkb_state_component::XKB_STATE_LAYOUT_EFFECTIVE.bits() == 0x080);
    assert!(xkb_state_component::XKB_STATE_LEDS.bits() == 0x100);
    assert!(xkb_state_component::all().bits() == 0x1ff);
};

// Compile-time sentinel keysym checks against X11 / xkeysym 0.2.1.
const _: () = {
    assert!(keysyms::NoSymbol == 0x0000);
    assert!(keysyms::VoidSymbol == 0x00ff_ffff);
    assert!(keysyms::space == 0x0020);
    assert!(keysyms::BackSpace == 0xff08);
    assert!(keysyms::Tab == 0xff09);
    assert!(keysyms::Clear == 0xff0b);
    assert!(keysyms::Return == 0xff0d);
    assert!(keysyms::Pause == 0xff13);
    assert!(keysyms::Scroll_Lock == 0xff14);
    assert!(keysyms::Sys_Req == 0xff15);
    assert!(keysyms::Escape == 0xff1b);
    assert!(keysyms::Multi_key == 0xff20);
    assert!(keysyms::Home == 0xff50);
    assert!(keysyms::Select == 0xff60);
    assert!(keysyms::Break == 0xff6b);
    assert!(keysyms::Mode_switch == 0xff7e);
    assert!(keysyms::Num_Lock == 0xff7f);
    assert!(keysyms::KP_Space == 0xff80);
    assert!(keysyms::KP_Tab == 0xff89);
    assert!(keysyms::KP_Enter == 0xff8d);
    assert!(keysyms::KP_F1 == 0xff91);
    assert!(keysyms::KP_F4 == 0xff94);
    assert!(keysyms::KP_Multiply == 0xffaa);
    assert!(keysyms::KP_0 == 0xffb0);
    assert!(keysyms::KP_9 == 0xffb9);
    assert!(keysyms::KP_Equal == 0xffbd);
    assert!(keysyms::F1 == 0xffbe);
    assert!(keysyms::F12 == 0xffc9);
    assert!(keysyms::F35 == 0xffe0);
    assert!(keysyms::Shift_L == 0xffe1);
    assert!(keysyms::Meta_L == 0xffe7);
    assert!(keysyms::Meta_R == 0xffe8);
    assert!(keysyms::Alt_L == 0xffe9);
    assert!(keysyms::Super_L == 0xffeb);
    assert!(keysyms::Hyper_R == 0xffee);
    assert!(keysyms::Delete == 0xffff);
    assert!(keysyms::_3270_Attn == 0xfd0e);
    assert!(keysyms::_3270_Enter == 0xfd1e);
    assert!(keysyms::ISO_Lock == 0xfe01);
    assert!(keysyms::ISO_Level3_Shift == 0xfe03);
    assert!(keysyms::ISO_Level5_Lock == 0xfe13);
    assert!(keysyms::ISO_Left_Tab == 0xfe20);
    assert!(keysyms::dead_acute == 0xfe51);
    assert!(keysyms::dead_cedilla == 0xfe5b);
    assert!(keysyms::SUN_AudioLowerVolume == 0x1005_ff77);
    assert!(keysyms::SUN_AudioMute == 0x1005_ff78);
    assert!(keysyms::SUN_AudioRaiseVolume == 0x1005_ff79);
    assert!(keysyms::XF86_Next_VMode == 0x1008_fe22);
    assert!(keysyms::XF86_MonBrightnessUp == 0x1008_ff02);
    assert!(keysyms::XF86_AudioPlay == 0x1008_ff14);
    assert!(keysyms::XF86_Calculator == 0x1008_ff1d);
    assert!(keysyms::XF86_Back == 0x1008_ff26);
    assert!(keysyms::XF86_Forward == 0x1008_ff27);
    assert!(keysyms::XF86_Calculater == 0x1008_ff54);
};

// Symbol tables contain only `'static` function pointers and are `Send + Sync + Copy`.
const _: fn() = || {
    fn assert_send_sync_copy<T: Send + Sync + Copy>() {}
    assert_send_sync_copy::<XkbCommon>();
    assert_send_sync_copy::<XkbCommonCompose>();
    assert_send_sync_copy::<x11::XkbCommonX11>();
};

#[test]
fn mod_and_led_names_are_nul_terminated() {
    assert_eq!(XKB_MOD_NAME_SHIFT, b"Shift\0");
    assert_eq!(XKB_MOD_NAME_CAPS, b"Lock\0");
    assert_eq!(XKB_MOD_NAME_CTRL, b"Control\0");
    assert_eq!(XKB_MOD_NAME_ALT, b"Mod1\0");
    assert_eq!(XKB_MOD_NAME_NUM, b"Mod2\0");
    assert_eq!(XKB_MOD_NAME_LOGO, b"Mod4\0");
    assert_eq!(XKB_LED_NAME_CAPS, b"Caps Lock\0");
    assert_eq!(XKB_LED_NAME_NUM, b"Num Lock\0");
    assert_eq!(XKB_LED_NAME_SCROLL, b"Scroll Lock\0");
}

#[test]
fn rule_names_default_is_all_null() {
    let names = xkb_rule_names::default();
    assert!(names.rules.is_null());
    assert!(names.model.is_null());
    assert!(names.layout.is_null());
    assert!(names.variant.is_null());
    assert!(names.options.is_null());
}

#[test]
fn state_component_bitops() {
    let mut flags = xkb_state_component::empty();
    assert!(flags.is_empty());
    assert!(!flags.contains(xkb_state_component::XKB_STATE_MODS_EFFECTIVE));
    assert!(flags.contains(xkb_state_component::empty()));

    flags |= xkb_state_component::XKB_STATE_MODS_DEPRESSED;
    flags |= xkb_state_component::XKB_STATE_MODS_EFFECTIVE;
    assert_eq!(flags.bits(), 0x009);
    assert!(flags.contains(xkb_state_component::XKB_STATE_MODS_EFFECTIVE));
    assert!(flags.intersects(
        xkb_state_component::XKB_STATE_MODS_DEPRESSED
            | xkb_state_component::XKB_STATE_LAYOUT_EFFECTIVE
    ));
    assert_eq!(
        flags & xkb_state_component::XKB_STATE_MODS_EFFECTIVE,
        xkb_state_component::XKB_STATE_MODS_EFFECTIVE
    );

    flags &= xkb_state_component::XKB_STATE_MODS_EFFECTIVE;
    assert_eq!(flags, xkb_state_component::XKB_STATE_MODS_EFFECTIVE);

    flags ^= xkb_state_component::XKB_STATE_MODS_EFFECTIVE | xkb_state_component::XKB_STATE_LEDS;
    assert_eq!(flags, xkb_state_component::XKB_STATE_LEDS);
    assert_eq!(
        flags.union(xkb_state_component::XKB_STATE_MODS_LOCKED),
        xkb_state_component::XKB_STATE_LEDS | xkb_state_component::XKB_STATE_MODS_LOCKED
    );
    assert_eq!(
        flags.intersection(xkb_state_component::all()),
        xkb_state_component::XKB_STATE_LEDS
    );
    assert_eq!(xkb_state_component::from_bits_truncate(0xffff).bits(), 0x1ff);
    assert_eq!(xkb_state_component::from_bits_retain(0x8000).bits(), 0x8000);
}

#[test]
fn keysym_predicates_and_conversions() {
    assert_eq!(Keysym::default(), Keysym::NO_SYMBOL);
    assert_eq!(Keysym::default(), keysyms::NO_SYMBOL);
    assert_eq!(Keysym::from(0xff08u32).raw(), keysyms::BackSpace);
    assert_eq!(u32::from(Keysym::new(keysyms::Return)), 0xff0d);
    assert_eq!(format!("{:?}", Keysym::new(keysyms::BackSpace)), "Keysym(0xff08)");

    assert!(Keysym::new(keysyms::KP_0).is_keypad_key());
    assert!(Keysym::new(keysyms::KP_Space).is_keypad_key());
    assert!(Keysym::new(keysyms::KP_Equal).is_keypad_key());
    assert!(!Keysym::new(keysyms::Return).is_keypad_key());

    assert!(Keysym::new(0x1100_0000).is_private_keypad_key());
    assert!(Keysym::new(0x1100_ffff).is_private_keypad_key());
    assert!(!Keysym::new(0x1101_0000).is_private_keypad_key());

    assert!(Keysym::new(keysyms::Home).is_cursor_key());
    assert!(Keysym::new(keysyms::Left).is_cursor_key());
    assert!(!Keysym::new(keysyms::Tab).is_cursor_key());

    assert!(Keysym::new(keysyms::KP_F1).is_pf_key());
    assert!(Keysym::new(keysyms::KP_F4).is_pf_key());
    assert!(!Keysym::new(keysyms::F1).is_pf_key());

    assert!(Keysym::new(keysyms::F1).is_function_key());
    assert!(Keysym::new(keysyms::F35).is_function_key());
    assert!(!Keysym::new(keysyms::Escape).is_function_key());

    assert!(Keysym::new(keysyms::Select).is_misc_function_key());
    assert!(Keysym::new(keysyms::Break).is_misc_function_key());
    assert!(!Keysym::new(keysyms::Home).is_misc_function_key());

    assert!(Keysym::new(keysyms::Shift_L).is_modifier_key());
    assert!(Keysym::new(keysyms::Hyper_R).is_modifier_key());
    assert!(Keysym::new(keysyms::ISO_Level3_Shift).is_modifier_key());
    assert!(Keysym::new(keysyms::Mode_switch).is_modifier_key());
    assert!(Keysym::new(keysyms::Num_Lock).is_modifier_key());
    assert!(!Keysym::new(keysyms::space).is_modifier_key());
}

#[test]
fn keysym_key_char_mappings() {
    // ASCII and Latin-1 1:1 mappings, excluding C0/C1 gaps.
    assert_eq!(Keysym::new(keysyms::space).key_char(), Some(' '));
    assert_eq!(Keysym::new(u32::from('A')).key_char(), Some('A'));
    assert_eq!(Keysym::new(u32::from('~')).key_char(), Some('~'));
    assert_eq!(Keysym::new(0x00a0).key_char(), Some('\u{00a0}'));
    assert_eq!(Keysym::new(0x00ff).key_char(), Some('ÿ'));
    assert_eq!(Keysym::new(0x0001).key_char(), None);
    assert_eq!(Keysym::new(0x007f).key_char(), None);
    assert_eq!(Keysym::new(0x009f).key_char(), None);

    // Special ASCII control and keypad keysyms.
    assert_eq!(Keysym::new(keysyms::KP_Space).key_char(), Some(' '));
    assert_eq!(Keysym::new(keysyms::BackSpace).key_char(), Some('\x08'));
    assert_eq!(Keysym::new(keysyms::Tab).key_char(), Some('\t'));
    assert_eq!(Keysym::new(keysyms::Clear).key_char(), Some('\x0b'));
    assert_eq!(Keysym::new(keysyms::Return).key_char(), Some('\r'));
    assert_eq!(Keysym::new(keysyms::Escape).key_char(), Some('\x1b'));
    assert_eq!(Keysym::new(keysyms::Delete).key_char(), Some('\x7f'));
    assert_eq!(Keysym::new(keysyms::KP_Tab).key_char(), Some('\t'));
    assert_eq!(Keysym::new(keysyms::KP_Enter).key_char(), Some('\r'));
    assert_eq!(Keysym::new(keysyms::KP_Equal).key_char(), Some('='));
    assert_eq!(Keysym::new(keysyms::KP_Multiply).key_char(), Some('*'));
    assert_eq!(Keysym::new(keysyms::KP_Add).key_char(), Some('+'));
    assert_eq!(Keysym::new(keysyms::KP_0).key_char(), Some('0'));
    assert_eq!(Keysym::new(keysyms::KP_9).key_char(), Some('9'));

    // Direct Unicode encoding and surrogate rejection.
    assert_eq!(Keysym::new(0x0100_0000).key_char(), Some('\0'));
    assert_eq!(Keysym::new(0x0100_20ac).key_char(), Some('€'));
    assert_eq!(Keysym::new(0x0101_f600).key_char(), Some('😀'));
    assert_eq!(Keysym::new(0x0110_ffff).key_char(), Some('\u{10ffff}'));
    assert_eq!(Keysym::new(0x0100_d800).key_char(), None);
    assert_eq!(Keysym::new(0x0100_dfff).key_char(), None);
    assert_eq!(Keysym::new(0x0111_0000).key_char(), None);

    // Legacy KEYSYMTAB entries (Latin-2, Katakana, Cyrillic, Greek, EuroSign).
    assert_eq!(Keysym::new(0x01a1).key_char(), Some('Ą'));
    assert_eq!(Keysym::new(0x04b1).key_char(), Some('ア'));
    assert_eq!(Keysym::new(0x06c1).key_char(), Some('а'));
    assert_eq!(Keysym::new(0x07e1).key_char(), Some('α'));
    assert_eq!(Keysym::new(0x20ac).key_char(), Some('€'));

    // Unmapped, modifiers, dead keys, and XF86 keys.
    assert_eq!(Keysym::NO_SYMBOL.key_char(), None);
    assert_eq!(Keysym::new(keysyms::VoidSymbol).key_char(), None);
    assert_eq!(Keysym::new(keysyms::Shift_L).key_char(), None);
    assert_eq!(Keysym::new(keysyms::dead_acute).key_char(), None);
    assert_eq!(Keysym::new(keysyms::XF86_AudioPlay).key_char(), None);
}

#[test]
fn keysym_from_char_mappings() {
    assert_eq!(Keysym::from_char(' '), Keysym::new(keysyms::space));
    assert_eq!(Keysym::from_char('z'), Keysym::new(u32::from('z')));
    assert_eq!(Keysym::from_char('ÿ'), Keysym::new(0x00ff));

    assert_eq!(Keysym::from_char('\x08'), Keysym::new(keysyms::BackSpace));
    assert_eq!(Keysym::from_char('\t'), Keysym::new(keysyms::Tab));
    assert_eq!(Keysym::from_char('\n'), Keysym::new(0xff0a));
    assert_eq!(Keysym::from_char('\x0b'), Keysym::new(keysyms::Clear));
    assert_eq!(Keysym::from_char('\r'), Keysym::new(keysyms::Return));
    assert_eq!(Keysym::from_char('\x1b'), Keysym::new(keysyms::Escape));
    assert_eq!(Keysym::from_char('\x7f'), Keysym::new(keysyms::Delete));

    // Unicode noncharacters map to NoSymbol.
    for ch in ['\u{fdd0}', '\u{fdef}', '\u{fffe}', '\u{ffff}', '\u{10fffe}', '\u{10ffff}'] {
        assert_eq!(Keysym::from_char(ch), Keysym::NO_SYMBOL);
    }

    // Legacy keysyms are preferred over direct Unicode encoding.
    assert_eq!(Keysym::from_char('Ą'), Keysym::new(0x01a1));
    assert_eq!(Keysym::from_char('ア'), Keysym::new(0x04b1));
    assert_eq!(Keysym::from_char('а'), Keysym::new(0x06c1));
    assert_eq!(Keysym::from_char('α'), Keysym::new(0x07e1));
    assert_eq!(Keysym::from_char('€'), Keysym::new(0x20ac));
    assert_eq!(Keysym::from_char('😀'), Keysym::new(0x0101_f600));

    for ch in ['a', ' ', 'é', 'Ą', 'α', 'а', 'ア', '€', '😀', '\t', '\r', '\x1b', '\x7f'] {
        assert_eq!(Keysym::from_char(ch).key_char(), Some(ch));
    }
}

#[test]
#[allow(unsafe_code)]
fn dlopen_cache_and_live_smoke_if_present() {
    if let (Some(a), Some(b)) = (xkbcommon_option(), xkbcommon_option()) {
        assert!(core::ptr::eq(a, b));
        // SAFETY: `xkb_keysym_to_utf32` is a pure function over a `u32` keysym.
        let ch = unsafe { (a.xkb_keysym_to_utf32)(u32::from('a')) };
        assert_eq!(ch, u32::from('a'));
        // SAFETY: `xkb_context_new` takes only flags and returns a new reference or null.
        let ctx = unsafe { (a.xkb_context_new)(xkb_context_flags::XKB_CONTEXT_NO_FLAGS) };
        if !ctx.is_null() {
            // SAFETY: `ctx` is live; NULL rules request libxkbcommon's default keymap (may be null).
            let km = unsafe {
                (a.xkb_keymap_new_from_names)(
                    ctx,
                    core::ptr::null(),
                    rune_xkb::xkb_keymap_compile_flags::XKB_KEYMAP_COMPILE_NO_FLAGS,
                )
            };
            if !km.is_null() {
                // SAFETY: `km` was returned non-null above and is unreffed once.
                unsafe { (a.xkb_keymap_unref)(km) };
            }
            // SAFETY: `ctx` was returned non-null by `xkb_context_new` above and is unreffed once.
            unsafe { (a.xkb_context_unref)(ctx) };
        }
    }
    if let (Some(a), Some(b)) = (xkbcommon_compose_option(), xkbcommon_compose_option()) {
        assert!(core::ptr::eq(a, b));
    }
    if let (Some(a), Some(b)) = (x11::xkbcommon_x11_option(), x11::xkbcommon_x11_option()) {
        assert!(core::ptr::eq(a, b));
    }
}
