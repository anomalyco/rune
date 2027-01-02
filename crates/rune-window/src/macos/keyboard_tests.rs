//! Unit tests for packed macOS physical modifier tracking and `flagsChanged:` transitions.

use rune_alloc::SmallBuf;

use super::super::DEVICE_ID;
use super::{PhysicalModifiers, flags_changed_for_scancode};
use crate::event::{ElementState, Modifiers, WindowEvent};
use crate::keyboard::{Key, KeyCode, KeyLocation, ModifiersKeys, ModifiersState, NamedKey, PhysicalKey};

const SC_SUPER_RIGHT: u16 = 0x36;
const SC_SUPER_LEFT: u16 = 0x37;
const SC_SHIFT_LEFT: u16 = 0x38;
const SC_CAPS_LOCK: u16 = 0x39;
const SC_ALT_LEFT: u16 = 0x3a;
const SC_CONTROL_LEFT: u16 = 0x3b;
const SC_SHIFT_RIGHT: u16 = 0x3c;
const SC_ALT_RIGHT: u16 = 0x3d;
const SC_CONTROL_RIGHT: u16 = 0x3e;
const SC_FN: u16 = 0x3f;

fn mods(state: ModifiersState) -> Modifiers {
    Modifiers::new(state, ModifiersKeys::empty())
}

fn summarize(events: SmallBuf<WindowEvent, 2>) -> Vec<(KeyCode, KeyLocation, ElementState)> {
    assert!(!events.spilled(), "flagsChanged: events must stay inline");
    events
        .into_iter()
        .map(|ev| match ev {
            WindowEvent::KeyboardInput { device_id, event, is_synthetic, .. } => {
                assert_eq!(device_id, DEVICE_ID);
                assert!(!is_synthetic);
                assert!(!event.repeat);
                let PhysicalKey::Code(code) = event.physical_key else {
                    panic!("expected identified physical key, got {:?}", event.physical_key);
                };
                (code, event.location, event.state)
            }
            other => panic!("unexpected event: {other:?}"),
        })
        .collect()
}

#[test]
fn physical_modifiers_pack_independently_in_one_byte() {
    assert_eq!(size_of::<PhysicalModifiers>(), 1);
    assert_eq!(align_of::<PhysicalModifiers>(), 1);

    let mut phys = PhysicalModifiers::default();
    assert_eq!(phys.0, 0);

    let ctrl = Key::Named(NamedKey::Control);
    let shift = Key::Named(NamedKey::Shift);
    let alt = Key::Named(NamedKey::Alt);
    let sup = Key::Named(NamedKey::Super);
    let enter = Key::Named(NamedKey::Enter);

    phys.set(&ctrl, 0xff);
    phys.set(&shift, PhysicalModifiers::RIGHT);
    phys.set(&alt, PhysicalModifiers::LEFT);
    phys.set(&sup, PhysicalModifiers::LEFT | PhysicalModifiers::RIGHT);
    phys.set(&enter, PhysicalModifiers::LEFT);

    assert_eq!(phys.get(&ctrl), PhysicalModifiers::LEFT | PhysicalModifiers::RIGHT);
    assert_eq!(phys.get(&shift), PhysicalModifiers::RIGHT);
    assert_eq!(phys.get(&alt), PhysicalModifiers::LEFT);
    assert_eq!(phys.get(&sup), PhysicalModifiers::LEFT | PhysicalModifiers::RIGHT);
    assert_eq!(phys.get(&enter), 0);
    assert_eq!(phys.0, 0b11_01_10_11);

    phys.set(&alt, 0);
    assert_eq!(phys.0, 0b11_00_10_11);
    assert_eq!(phys.get(&ctrl), PhysicalModifiers::LEFT | PhysicalModifiers::RIGHT);
    assert_eq!(phys.get(&shift), PhysicalModifiers::RIGHT);
    assert_eq!(phys.get(&sup), PhysicalModifiers::LEFT | PhysicalModifiers::RIGHT);
}

#[test]
fn flags_changed_ignores_zero_and_non_modifier_scancodes() {
    let mut phys = PhysicalModifiers::default();
    for sc in [0, SC_CAPS_LOCK, SC_FN] {
        let events = flags_changed_for_scancode(sc, mods(ModifiersState::SHIFT), &mut phys);
        assert!(events.is_empty());
        assert!(!events.spilled());
        assert_eq!(phys, PhysicalModifiers::default());
    }
}

#[test]
fn flags_changed_handles_independent_and_simultaneous_sides() {
    let cases = [
        (SC_CONTROL_LEFT, SC_CONTROL_RIGHT, KeyCode::ControlLeft, KeyCode::ControlRight, ModifiersState::CONTROL),
        (SC_SHIFT_LEFT, SC_SHIFT_RIGHT, KeyCode::ShiftLeft, KeyCode::ShiftRight, ModifiersState::SHIFT),
        (SC_ALT_LEFT, SC_ALT_RIGHT, KeyCode::AltLeft, KeyCode::AltRight, ModifiersState::ALT),
        (SC_SUPER_LEFT, SC_SUPER_RIGHT, KeyCode::SuperLeft, KeyCode::SuperRight, ModifiersState::SUPER),
    ];

    for (sc_l, sc_r, code_l, code_r, flag) in cases {
        let mut phys = PhysicalModifiers::default();
        let active = mods(flag);
        let empty = mods(ModifiersState::empty());

        // Press left, repeat left while held, press right, release left, release right.
        assert_eq!(
            summarize(flags_changed_for_scancode(sc_l, active, &mut phys)),
            vec![(code_l, KeyLocation::Left, ElementState::Pressed)],
        );
        assert_eq!(
            summarize(flags_changed_for_scancode(sc_l, active, &mut phys)),
            vec![(code_l, KeyLocation::Left, ElementState::Pressed)],
        );
        assert_eq!(
            summarize(flags_changed_for_scancode(sc_r, active, &mut phys)),
            vec![(code_r, KeyLocation::Right, ElementState::Pressed)],
        );
        assert_eq!(
            summarize(flags_changed_for_scancode(sc_l, active, &mut phys)),
            vec![(code_l, KeyLocation::Left, ElementState::Released)],
        );
        assert_eq!(
            summarize(flags_changed_for_scancode(sc_r, empty, &mut phys)),
            vec![(code_r, KeyLocation::Right, ElementState::Released)],
        );
        assert_eq!(phys, PhysicalModifiers::default());

        // Simultaneous release emits both left and right without spilling inline storage.
        let _ = flags_changed_for_scancode(sc_l, active, &mut phys);
        let _ = flags_changed_for_scancode(sc_r, active, &mut phys);
        assert_eq!(
            summarize(flags_changed_for_scancode(sc_l, empty, &mut phys)),
            vec![
                (code_l, KeyLocation::Left, ElementState::Released),
                (code_r, KeyLocation::Right, ElementState::Released),
            ],
        );
        assert_eq!(phys, PhysicalModifiers::default());
        assert!(flags_changed_for_scancode(sc_l, empty, &mut phys).is_empty());
    }
}

#[test]
fn flags_changed_keeps_other_modifiers_isolated() {
    let mut phys = PhysicalModifiers::default();
    let mut active = ModifiersState::empty();
    for (sc, flag) in [
        (SC_CONTROL_LEFT, ModifiersState::CONTROL),
        (SC_SHIFT_RIGHT, ModifiersState::SHIFT),
        (SC_ALT_LEFT, ModifiersState::ALT),
        (SC_SUPER_RIGHT, ModifiersState::SUPER),
    ] {
        active.insert(flag);
        let _ = flags_changed_for_scancode(sc, mods(active), &mut phys);
    }
    active.remove(ModifiersState::SHIFT);
    assert_eq!(
        summarize(flags_changed_for_scancode(SC_SHIFT_RIGHT, mods(active), &mut phys)),
        vec![(KeyCode::ShiftRight, KeyLocation::Right, ElementState::Released)],
    );
    assert_eq!(phys.get(&Key::Named(NamedKey::Control)), PhysicalModifiers::LEFT);
    assert_eq!(phys.get(&Key::Named(NamedKey::Shift)), 0);
    assert_eq!(phys.get(&Key::Named(NamedKey::Alt)), PhysicalModifiers::LEFT);
    assert_eq!(phys.get(&Key::Named(NamedKey::Super)), PhysicalModifiers::RIGHT);
}

#[test]
fn appkit_swallowed_ctrl_key_down_matches_tab_and_escape_only() {
    use rune_objc::app_kit::{NSEventModifierFlags, NSEventType};

    use super::super::send_event::is_appkit_swallowed_ctrl_key_down;

    let ctrl = NSEventModifierFlags::Control;
    let shift = NSEventModifierFlags::Shift;
    let opt = NSEventModifierFlags::Option;
    let cmd = NSEventModifierFlags::Command;
    let none = NSEventModifierFlags::empty();

    // Hardware kVK_Tab (0x30) and kVK_Escape (0x35) with Control and without Command.
    assert!(is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl, 0x30, Some("\t")));
    assert!(is_appkit_swallowed_ctrl_key_down(
        NSEventType::KeyDown,
        ctrl | shift,
        0x30,
        Some("\u{19}"),
    ));
    assert!(is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl | opt, 0x30, None));
    assert!(is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl, 0x35, Some("\u{1b}")));

    // Layout-remapped Tab, BackTab, and Escape characters under a non-standard key code.
    assert!(is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl, 0x00, Some("\t")));
    assert!(is_appkit_swallowed_ctrl_key_down(
        NSEventType::KeyDown,
        ctrl | shift,
        0x00,
        Some("\u{19}"),
    ));
    assert!(is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl, 0x00, Some("\u{1b}")));

    // Control-letter chords whose `characters` are \t, \x1b, \x19 must not match via
    // `charactersIgnoringModifiers`.
    assert!(!is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl, 0x22, Some("i")));
    assert!(!is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl, 0x21, Some("[")));
    assert!(!is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, ctrl, 0x10, Some("y")));

    // Command-modified, unmodified/Shift-only, and non-KeyDown events stay untouched.
    assert!(!is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, cmd, 0x30, Some("\t")));
    assert!(!is_appkit_swallowed_ctrl_key_down(
        NSEventType::KeyDown,
        ctrl | cmd,
        0x30,
        Some("\t"),
    ));
    assert!(!is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, none, 0x30, Some("\t")));
    assert!(!is_appkit_swallowed_ctrl_key_down(NSEventType::KeyDown, shift, 0x30, Some("\u{19}")));
    assert!(!is_appkit_swallowed_ctrl_key_down(NSEventType::KeyUp, ctrl, 0x30, Some("\t")));
}

#[test]
fn resolve_command_layer_switches_only_when_command_table_differs() {
    use super::resolve_command_layer;
    use crate::keyboard::SmolStr;

    let pair = |logical: &str, base: &str| Some((SmolStr::new(logical), SmolStr::new(base)));

    // Layouts whose ⌘ table matches the unmodified table stay on `charactersIgnoringModifiers`
    // (preserving US ⌘⇧= -> "+", German ⌘⇧7 -> "/", plain Dvorak, and AZERTY).
    assert_eq!(resolve_command_layer(Some("w"), Some("w"), Some("w"), false), None);
    assert_eq!(resolve_command_layer(Some("="), Some("="), Some("="), true), None);
    assert_eq!(resolve_command_layer(Some("7"), Some("7"), Some("7"), true), None);
    assert_eq!(resolve_command_layer(Some(","), Some(","), Some(","), false), None);
    assert_eq!(resolve_command_layer(Some("&"), Some("&"), Some("1"), true), None);

    // "Dvorak - QWERTY ⌘": letters and punctuation switch to the QWERTY ⌘ layer for both
    // `logical_key` and `key_without_modifiers` so ⌘W does not also match ⌘,.
    assert_eq!(resolve_command_layer(Some(","), Some("w"), None, false), pair("w", "w"));
    assert_eq!(resolve_command_layer(Some("w"), Some(","), None, false), pair(",", ","));
    assert_eq!(resolve_command_layer(Some("y"), Some("t"), Some("t"), true), pair("T", "t"));
    assert_eq!(resolve_command_layer(Some("]"), Some("="), Some("+"), true), pair("+", "="));
    assert_eq!(resolve_command_layer(Some("/"), Some("["), Some("{"), true), pair("{", "["));
    assert_eq!(resolve_command_layer(Some("w"), Some(","), Some("<"), true), pair("<", ","));

    // Non-Latin layouts (Cyrillic, Hebrew, Greek, Pinyin punctuation) switch to their ⌘ layer.
    assert_eq!(resolve_command_layer(Some("й"), Some("q"), Some("Q"), true), pair("Q", "q"));
    assert_eq!(resolve_command_layer(Some("/"), Some("q"), None, false), pair("q", "q"));
    assert_eq!(resolve_command_layer(Some(";"), Some("q"), None, false), pair("q", "q"));
    assert_eq!(resolve_command_layer(Some("【"), Some("["), Some("{"), true), pair("{", "["));

    // Missing, empty, or control-character ⌘ translations never override the key.
    assert_eq!(resolve_command_layer(Some("ё"), None, None, false), None);
    assert_eq!(resolve_command_layer(Some("ё"), Some(""), None, false), None);
    assert_eq!(resolve_command_layer(None, Some("\u{10}"), None, false), None);
    assert_eq!(resolve_command_layer(Some("a"), Some("\u{01}"), None, false), None);
    // A control-character `cmdKey | shiftKey` entry falls back to the printable ⌘ entry.
    assert_eq!(resolve_command_layer(Some("y"), Some("t"), Some("\u{14}"), true), pair("T", "t"));
    assert_eq!(resolve_command_layer(Some("]"), Some("="), Some("\u{1d}"), true), pair("=", "="));
    // A printable ⌘ entry with no unmodified translation still resolves.
    assert_eq!(resolve_command_layer(None, Some("q"), None, false), pair("q", "q"));
}

const KB_LAYOUT_CHILD_ENV: &str = "RUNE_WINDOW_KB_LAYOUT_MAIN_CHILD";

extern "C" fn run_kb_layout_child() {
    if rune_core::env::var_os(KB_LAYOUT_CHILD_ENV).is_none() {
        return;
    }
    let Some(mtm) = super::super::MainThreadMarker::new() else {
        return;
    };
    let passed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rune_objc::autoreleasepool(|| translate_command_layer_on_main(mtm));
    }))
    .is_ok();
    std::process::exit(if passed { 0 } else { 1 });
}

#[allow(unsafe_code)]
#[used]
// SAFETY: Mach-O `__DATA,__mod_init_func` holds C-ABI function pointers invoked by dyld on the
// main thread before `main` (matching `fullscreen_tests.rs`).
#[unsafe(link_section = "__DATA,__mod_init_func")]
static RUN_KB_LAYOUT_CHILD: extern "C" fn() = run_kb_layout_child;

#[test]
fn translate_command_layer_matches_installed_macos_layouts() {
    if let Some(mtm) = super::super::MainThreadMarker::new() {
        rune_objc::autoreleasepool(|| translate_command_layer_on_main(mtm));
        return;
    }
    assert!(
        rune_core::env::var_os(KB_LAYOUT_CHILD_ENV).is_none(),
        "keyboard layout test re-run did not execute on the main thread",
    );
    let name = std::thread::current()
        .name()
        .map(str::to_owned)
        .expect("test thread must be named");
    let exe = std::env::current_exe().expect("current test binary path");
    let status = std::process::Command::new(exe)
        .args(["--exact", &name, "--test-threads=1", "--nocapture"])
        .env(KB_LAYOUT_CHILD_ENV, "1")
        .status()
        .expect("spawn main-thread keyboard layout test child");
    assert!(status.success(), "main-thread keyboard layout test failed ({status})");
}

#[allow(unsafe_code)]
fn translate_command_layer_on_main(_mtm: super::super::MainThreadMarker) {
    use std::ffi::{CString, c_char, c_void};
    use std::ptr;

    use super::super::ffi;
    use super::translate_command_layer;
    use crate::keyboard::SmolStr;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn TISCreateInputSourceList(filter: *const c_void, all: u8) -> *const c_void;
        static kTISPropertyInputSourceID: *const c_void;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            s: *const c_char,
            encoding: u32,
        ) -> *const c_void;
        fn CFDictionaryCreate(
            alloc: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            count: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> *const c_void;
        fn CFArrayGetCount(array: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
        fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
        fn CFRelease(value: *const c_void);
    }

    fn with_layout(id: &str, f: impl FnOnce(*const ffi::UCKeyboardLayout, u8)) -> bool {
        let c_id = CString::new(id).expect("valid layout id");
        // SAFETY: verified on the main thread above; every created CF object is released once,
        // and `list` stays alive while `f` reads the layout's `CFData` bytes.
        unsafe {
            let value = CFStringCreateWithCString(ptr::null(), c_id.as_ptr(), 0x0800_0100);
            let key = kTISPropertyInputSourceID;
            let filter = CFDictionaryCreate(
                ptr::null(),
                &raw const key,
                &raw const value,
                1,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            );
            let list = TISCreateInputSourceList(filter, 1);
            CFRelease(filter);
            CFRelease(value);
            if list.is_null() {
                return false;
            }
            let found = CFArrayGetCount(list) > 0;
            if found {
                let src = CFArrayGetValueAtIndex(list, 0).cast_mut().cast::<ffi::TISInputSource>();
                let data =
                    ffi::TISGetInputSourceProperty(src, ffi::kTISPropertyUnicodeKeyLayoutData);
                assert!(!data.is_null(), "{id} has no Unicode layout data");
                let layout = CFDataGetBytePtr(data.cast_const()).cast::<ffi::UCKeyboardLayout>();
                assert!(!layout.is_null(), "{id} has null layout bytes");
                f(layout, ffi::LMGetKbdType());
            }
            CFRelease(list);
            found
        }
    }

    let pair = |logical: &str, base: &str| Some((SmolStr::new(logical), SmolStr::new(base)));
    let check = |layout, kbd, code, shift| {
        // SAFETY: `layout` is a live `UCKeyboardLayout` borrowed from `with_layout`.
        unsafe { translate_command_layer(layout, code, kbd, shift) }
    };

    // ANSI virtual key codes.
    const K_F: u16 = 3;
    const K_C: u16 = 8;
    const K_V: u16 = 9;
    const K_Q: u16 = 12;
    const K_W: u16 = 13;
    const K_T: u16 = 17;
    const K_EQ: u16 = 24;
    const K_7: u16 = 26;
    const K_LBRACKET: u16 = 33;
    const K_K: u16 = 40;
    const K_COMMA: u16 = 43;

    let checked_dq = with_layout("com.apple.keylayout.DVORAK-QWERTYCMD", |layout, kbd| {
        assert_eq!(check(layout, kbd, K_W, false), (Key::Character(",".into()), pair("w", "w")));
        assert_eq!(check(layout, kbd, K_COMMA, false), (Key::Character("w".into()), pair(",", ",")));
        assert_eq!(check(layout, kbd, K_T, false), (Key::Character("y".into()), pair("t", "t")));
        assert_eq!(check(layout, kbd, K_T, true), (Key::Character("y".into()), pair("T", "t")));
        assert_eq!(check(layout, kbd, K_K, false), (Key::Character("t".into()), pair("k", "k")));
        assert_eq!(check(layout, kbd, K_C, false), (Key::Character("j".into()), pair("c", "c")));
        assert_eq!(check(layout, kbd, K_V, false), (Key::Character("k".into()), pair("v", "v")));
        assert_eq!(check(layout, kbd, K_F, false), (Key::Character("u".into()), pair("f", "f")));
        assert_eq!(check(layout, kbd, K_Q, false), (Key::Character("'".into()), pair("q", "q")));
        assert_eq!(check(layout, kbd, K_EQ, true), (Key::Character("]".into()), pair("+", "=")));
        assert_eq!(
            check(layout, kbd, K_LBRACKET, true),
            (Key::Character("/".into()), pair("{", "[")),
        );
    });
    assert!(checked_dq, "com.apple.keylayout.DVORAK-QWERTYCMD should be installed on macOS");

    for id in [
        "com.apple.keylayout.US",
        "com.apple.keylayout.Dvorak",
        "com.apple.keylayout.German",
        "com.apple.keylayout.French",
    ] {
        with_layout(id, |layout, kbd| {
            for code in [K_Q, K_W, K_T, K_K, K_C, K_V, K_F, K_COMMA, K_EQ, K_7, K_LBRACKET] {
                assert_eq!(check(layout, kbd, code, false).1, None, "{id} key {code}");
                assert_eq!(check(layout, kbd, code, true).1, None, "{id} shift key {code}");
            }
        });
    }

    with_layout("com.apple.keylayout.Russian", |layout, kbd| {
        assert_eq!(check(layout, kbd, K_V, false).1, pair("v", "v"));
        assert_eq!(check(layout, kbd, K_Q, true).1, pair("Q", "q"));
    });
    with_layout("com.apple.keylayout.Hebrew", |layout, kbd| {
        assert_eq!(check(layout, kbd, K_Q, false), (Key::Character("/".into()), pair("q", "q")));
        assert_eq!(
            check(layout, kbd, K_LBRACKET, false),
            (Key::Character("]".into()), pair("[", "[")),
        );
    });
    with_layout("com.apple.keylayout.Greek", |layout, kbd| {
        assert_eq!(check(layout, kbd, K_Q, false), (Key::Character(";".into()), pair("q", "q")));
    });
    with_layout("com.apple.keylayout.PinyinKeyboard", |layout, kbd| {
        assert_eq!(check(layout, kbd, K_LBRACKET, false).1, pair("[", "["));
        assert_eq!(check(layout, kbd, K_LBRACKET, true).1, pair("{", "["));
    });
}
