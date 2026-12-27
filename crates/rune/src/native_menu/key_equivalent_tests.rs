use super::key_equivalent::*;
use crate::Shortcut;

fn equivalent(accelerator: &str) -> (String, usize) {
    let e = KeyEquivalent::new(&accelerator.parse().unwrap());
    (e.key, e.mask)
}
fn eq(key: &str, mask: usize) -> (String, usize) { (key.into(), mask) }

#[test]
fn equivalents_are_the_characters_the_accelerators_name() {
    assert_eq!(equivalent("cmd+b"), eq("b", COMMAND));
    assert_eq!(equivalent("cmd+="), eq("=", COMMAND));
    assert_eq!(equivalent("cmd+-"), eq("-", COMMAND));
    assert_eq!(equivalent("cmd+r"), eq("r", COMMAND));
    assert_eq!(equivalent("cmd+1"), eq("1", COMMAND));
    assert_eq!(equivalent("ctrl+cmd+s"), eq("s", CONTROL | COMMAND));
    // ⌃⌘F, never the function-key flag (1 << 23) that AppKit draws as 🌐.
    assert_eq!(equivalent("ctrl+cmd+f"), eq("f", CONTROL | COMMAND));
    // Shift stays in the mask beside the unshifted character.
    assert_eq!(equivalent("cmd+shift+z"), eq("z", SHIFT | COMMAND));
    assert_eq!(equivalent("cmd+shift+="), eq("=", SHIFT | COMMAND));
    assert_eq!(equivalent("ctrl+alt+shift+cmd+k"), eq("k", CONTROL | OPTION | SHIFT | COMMAND));
}

#[test]
fn named_keys_use_appkit_characters() {
    assert_eq!(equivalent("alt+cmd+left"), eq("\u{f702}", OPTION | COMMAND));
    assert_eq!(equivalent("cmd+up"), eq("\u{f700}", COMMAND));
    assert_eq!(equivalent("f5"), eq("\u{f708}", 0));
    assert_eq!(equivalent("shift+f24"), eq("\u{f71b}", SHIFT));
    assert_eq!(equivalent("cmd+enter"), eq("\r", COMMAND));
    assert_eq!(equivalent("cmd+backspace"), eq("\u{8}", COMMAND));
    assert_eq!(equivalent("cmd+delete"), eq("\u{f728}", COMMAND));
    assert_eq!(equivalent("cmd+escape"), eq("\u{1b}", COMMAND));
    assert_eq!(equivalent("ctrl+tab"), eq("\t", CONTROL));
    assert_eq!(equivalent("cmd+space"), eq(" ", COMMAND));
    assert_eq!(equivalent("printscreen"), eq("\u{f72e}", 0));
}

#[test]
fn every_key_has_one_lowercase_character() {
    let names = ["a", "z", "0", "9", "minus", "equal", "comma", "period", "slash", "semicolon", "quote",
        "bracketleft", "bracketright", "backslash", "backquote", "f1", "f24", "escape", "enter", "space", "tab",
        "backspace", "delete", "insert", "home", "end", "pageup", "pagedown", "left", "right", "up", "down",
        "printscreen"];
    for name in names {
        let (key, _) = equivalent(&format!("cmd+{name}"));
        assert_eq!(key.chars().count(), 1, "{name}: {key:?}");
        assert_eq!(key.to_lowercase(), key, "{name}: a capital would add Shift");
    }
}

#[test]
fn menu_keycaps_show_the_accelerator() {
    let _guard = crate::labels::test_lock();
    crate::set_labels(|_| None);
    let caps = |s: &str| s.parse::<Shortcut>().unwrap().menu_keycaps();
    let mac = cfg!(target_os = "macos");
    assert_eq!(caps("cmd+b"), [if mac { "⌘" } else { "Super" }, "B"]);
    assert_eq!(caps("ctrl+cmd+f").last().unwrap(), "F");
    assert_eq!(caps("cmd+=").last().unwrap(), "=");
    assert_eq!(caps("cmd+shift+z").last().unwrap(), "Z");
    assert_eq!(caps("ctrl+f5").last().unwrap(), "F5");
    assert_eq!(caps("ctrl+left").last().unwrap(), "←");
}

#[test]
fn cmd_q_shortcut_matches_builtin_terminate_yield_equivalent() {
    let ke = KeyEquivalent::new(&"cmd+q".parse::<Shortcut>().unwrap());
    let eq = super::standard::Equivalent::new(
        &ke.key,
        ke.mask & COMMAND != 0,
        ke.mask & SHIFT != 0,
        ke.mask & OPTION != 0,
        ke.mask & CONTROL != 0,
    );
    assert_eq!(eq, super::standard::yieldable_equivalent(true, false, false, Some("terminate:")));
}

#[test]
fn label_key_translation_never_affects_native_key_equivalents() {
    let _guard = crate::labels::test_lock();
    crate::set_labels(|l| match l {
        crate::Label::Key(_) => Some("TRANSLATED".into()),
        _ => None,
    });
    assert_eq!(equivalent("cmd+s"), eq("s", COMMAND));
    assert_eq!(equivalent("cmd+="), eq("=", COMMAND));
    assert_eq!(equivalent("cmd+space"), eq(" ", COMMAND));
    assert_eq!(equivalent("cmd+enter"), eq("\r", COMMAND));
    assert_eq!(equivalent("alt+cmd+left"), eq("\u{f702}", OPTION | COMMAND));
    assert_eq!(equivalent("f5"), eq("\u{f708}", 0));
}

#[test]
fn disabled_keys_first_item_passes_matching_keys_to_window() {
    let press = |chars, unshifted, flags, repeat| KeyPress { chars, unshifted, flags, repeat };
    // Initial press and repeat of a disabled `keys_first` printable shortcut reach the window.
    assert_eq!(
        classify_keys_first(false, false, "j", COMMAND, press("j", None, COMMAND, false)),
        KeysFirstAction::PassToWindow,
    );
    assert_eq!(
        classify_keys_first(false, false, "j", COMMAND, press("j", None, COMMAND, true)),
        KeysFirstAction::PassToWindow,
    );
    // Caps Lock (1 << 16) does not turn ⌘J into ⇧⌘J.
    const CAPS_LOCK: usize = 1 << 16;
    assert_eq!(
        classify_keys_first(false, false, "j", COMMAND, press("J", None, COMMAND | CAPS_LOCK, false)),
        KeysFirstAction::PassToWindow,
    );
    // Shift + letter and uppercase `item_key` (which implies Shift in AppKit).
    assert_eq!(
        classify_keys_first(false, false, "j", SHIFT | COMMAND, press("J", None, SHIFT | COMMAND, false)),
        KeysFirstAction::PassToWindow,
    );
    assert_eq!(
        classify_keys_first(false, false, "J", COMMAND, press("J", None, SHIFT | COMMAND, false)),
        KeysFirstAction::PassToWindow,
    );
    assert_eq!(
        classify_keys_first(false, false, "J", COMMAND, press("j", None, COMMAND, false)),
        KeysFirstAction::PassToAppKit,
    );
    // Shifted punctuation matches via `unshifted` only when Shift is held.
    assert_eq!(
        classify_keys_first(false, false, "=", SHIFT | COMMAND, press("+", Some("="), SHIFT | COMMAND, false)),
        KeysFirstAction::PassToWindow,
    );
    assert_eq!(
        classify_keys_first(false, false, "=", COMMAND, press("+", Some("="), COMMAND, false)),
        KeysFirstAction::PassToAppKit,
    );
    // AppKit's NSBackTabCharacter, NSDeleteCharacter, and extra arrow-key modifier bits normalize.
    const NUMERIC_PAD: usize = 1 << 21;
    const FUNCTION: usize = 1 << 23;
    assert_eq!(
        classify_keys_first(false, false, "\t", SHIFT | CONTROL, press("\u{19}", None, SHIFT | CONTROL, false)),
        KeysFirstAction::PassToWindow,
    );
    assert_eq!(
        classify_keys_first(false, false, "\u{8}", COMMAND, press("\u{7f}", None, COMMAND, false)),
        KeysFirstAction::PassToWindow,
    );
    assert_eq!(
        classify_keys_first(false, false, "\u{f701}", OPTION, press("\u{f701}", None, OPTION | NUMERIC_PAD | FUNCTION, false)),
        KeysFirstAction::PassToWindow,
    );
    // Non-matching keys, mismatched modifiers, and empty equivalents stay with AppKit.
    assert_eq!(
        classify_keys_first(false, false, "j", COMMAND, press("k", None, COMMAND, false)),
        KeysFirstAction::PassToAppKit,
    );
    assert_eq!(
        classify_keys_first(false, false, "j", COMMAND, press("J", None, SHIFT | COMMAND, false)),
        KeysFirstAction::PassToAppKit,
    );
    assert_eq!(
        classify_keys_first(false, false, "", COMMAND, press("", None, COMMAND, false)),
        KeysFirstAction::PassToAppKit,
    );
    assert_eq!(
        classify_keys_first(false, false, "j", COMMAND, press("", None, COMMAND, false)),
        KeysFirstAction::PassToAppKit,
    );
}

#[test]
fn enabled_keys_first_item_only_intercepts_repeated_navigation_keys() {
    let press = |chars, flags, repeat| KeyPress { chars, unshifted: None, flags, repeat };
    assert_eq!(
        classify_keys_first(true, false, "j", COMMAND, press("j", COMMAND, false)),
        KeysFirstAction::PassToAppKit,
    );
    assert_eq!(
        classify_keys_first(true, false, "j", COMMAND, press("j", COMMAND, true)),
        KeysFirstAction::PassToAppKit,
    );
    assert_eq!(
        classify_keys_first(true, false, "\u{f701}", OPTION, press("\u{f701}", OPTION, false)),
        KeysFirstAction::PassToAppKit,
    );
    assert_eq!(
        classify_keys_first(true, false, "\u{f701}", OPTION, press("\u{f701}", OPTION, true)),
        KeysFirstAction::DeferWithFallback,
    );
    assert_eq!(
        classify_keys_first(true, false, "\t", SHIFT | CONTROL, press("\u{19}", SHIFT | CONTROL, true)),
        KeysFirstAction::DeferWithFallback,
    );
    // System Settings overrides on enabled items stay with AppKit.
    assert_eq!(
        classify_keys_first(true, true, "\u{f701}", OPTION, press("\u{f701}", OPTION, true)),
        KeysFirstAction::PassToAppKit,
    );
}

/// Dvorak's characters at QWERTY positions, by Carbon key code, under any modifiers.
#[cfg(target_os = "macos")]
fn dvorak(key: u32, _modifiers: u32) -> Option<String> {
    Some(match key { 11 => "x", 45 => "b", 3 => "u", 16 => "f", 15 => "p", 1 => "o", 6 => ";", 24 => "]", 27 => "[", _ => return None }.into())
}

#[cfg(target_os = "macos")]
#[test]
fn dvorak_moves_keycaps_but_not_menu_equivalents() {
    let _guard = crate::labels::test_lock();
    crate::set_labels(|_| None);
    crate::shortcuts::force_layout(Some(dvorak));
    let shortcut = |s: &str| s.parse::<Shortcut>().unwrap();
    // Layout labels follow the key's position: QWERTY B types "x" on Dvorak.
    assert_eq!(shortcut("cmd+b").keycaps(), ["⌘", "X"]);
    assert_eq!(shortcut("cmd+=").keycaps(), ["⌘", "]"]);
    for (accelerator, key, mask) in [("cmd+b", "b", COMMAND), ("cmd+=", "=", COMMAND), ("cmd+-", "-", COMMAND),
        ("cmd+r", "r", COMMAND), ("ctrl+cmd+s", "s", CONTROL | COMMAND), ("ctrl+cmd+f", "f", CONTROL | COMMAND),
        ("cmd+shift+z", "z", SHIFT | COMMAND), ("cmd+left", "\u{f702}", COMMAND), ("f5", "\u{f708}", 0)] {
        assert_eq!(equivalent(accelerator), eq(key, mask), "{accelerator}");
        let caps = shortcut(accelerator).menu_keycaps();
        let label = caps.last().unwrap();
        assert!(key.chars().all(|c| c as u32 >= 0xf700) || *label == key.to_uppercase(), "{accelerator}: {caps:?}");
    }
    crate::shortcuts::force_layout(None);
}
