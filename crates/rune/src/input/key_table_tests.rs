use std::collections::HashSet;

use super::*;

#[test]
fn tables_have_unique_entries_and_consistent_mappings() {
    let mut mod_aliases = HashSet::new();
    for (i, m) in MODS.iter().enumerate() {
        assert_eq!(mod_spec(m.chord).chord, m.chord);
        assert_eq!(MODS[i].chord, m.chord);
        assert!(!m.aliases.is_empty());
        for &a in m.aliases {
            assert!(mod_aliases.insert(a), "duplicate modifier alias: {a}");
            assert_eq!(modifier_named(a), Some(m.chord));
        }
    }

    let mut key_aliases = HashSet::new();
    let mut chords = HashSet::new();
    let mut winit_keys = HashSet::new();
    for k in NAMED_KEYS {
        assert!(chords.insert(k.chord), "duplicate ChordKey: {:?}", k.chord);
        assert!(winit_keys.insert(k.winit), "duplicate NamedKey: {:?}", k.winit);
        assert_eq!(super::key_from_named(k.winit), Some(k.key.clone()));
        assert_eq!(named_key_from_str(k.dom_name), Some(k.key.clone()));
        assert_eq!(dom_key(&k.key).as_deref(), Some(k.dom_name));
        assert_eq!(key_from_dom(k.dom_name), Some(k.key.clone()));
        assert_eq!(named_key_from_str(k.script_name), Some(k.key.clone()));
        assert_eq!(chord_key_from_key(&k.key), Some(k.chord));
        assert_eq!(chord_key_canonical(k.chord), k.aliases[0]);
        assert_eq!(overlay_key_label(&k.key), Some(k.overlay_label));
        assert_eq!(overlay_named_label(k.aliases[0]), k.overlay_label);
        for &a in k.aliases {
            assert!(key_aliases.insert(a), "duplicate key alias: {a}");
            assert_eq!(chord_key_named(a), Some(k.chord));
            assert_eq!(canonical_named_alias(a), Some(k.aliases[0]));
        }
    }

    assert_eq!(WINIT_FUNCTION_KEYS.len(), 24);
    for n in 1..=24u8 {
        let f_upper = format!("F{n}");
        let f_lower = format!("f{n}");
        assert_eq!(key_from_winit(WINIT_FUNCTION_KEYS[(n - 1) as usize]), Some(Key::Function(n)));
        assert_eq!(named_key_from_str(&f_upper), Some(Key::Function(n)));
        assert_eq!(key_from_dom(&f_upper), Some(Key::Function(n)));
        assert_eq!(dom_key(&Key::Function(n)).as_deref(), Some(f_upper.as_str()));
        assert_eq!(parse_function_key(&f_upper, 'F'), Some(n));
        assert_eq!(parse_function_key(&f_lower, 'f'), Some(n));
        assert_eq!(shortcut_named_label(&f_lower), Some(f_upper));
    }
    for bad in ["F", "F0", "F01", "F+1", "F25", "f1"] {
        assert_eq!(named_key_from_str(bad), None, "should reject {bad:?}");
    }
    for text in ["a", "A", " ", "é"] {
        assert_eq!(key_from_dom(text), Some(Key::Text(text.into())));
        assert_eq!(dom_key(&Key::Text(text.into())).as_deref(), Some(text));
    }
    assert_eq!(key_from_dom("Left"), None, "script names aren't DOM names");
    assert_eq!(key_from_dom("Shift"), None);
}

#[test]
fn punctuation_and_keycap_formatting_match_every_platform() {
    for &(ch, name, sym) in PUNCTUATION {
        assert_eq!(char_named(name), Some(ch));
        assert_eq!(char_name(ch), Some(name));
        assert_eq!(punctuation_symbol(name), Some(sym));
        assert_eq!(punctuation_name(sym), Some(name));
        assert_eq!(overlay_named_label(name), sym);
    }
    assert_eq!(char_named("space"), Some(' '));
    assert_eq!(char_named("plus"), Some('+'));
    assert_eq!(char_name(' '), Some("space"));
    assert_eq!(char_name('+'), Some("plus"));

    assert_eq!(modifier_label(ChordMod::Super, KeyPlatform::Mac), "⌘");
    assert_eq!(modifier_label(ChordMod::Super, KeyPlatform::Windows), "Win");
    assert_eq!(modifier_label(ChordMod::Super, KeyPlatform::Linux), "Super");
    assert_eq!(chord_key_label(ChordKey::Enter, KeyPlatform::Mac), "↩");
    assert_eq!(chord_key_label(ChordKey::Enter, KeyPlatform::Windows), "Enter");
    assert_eq!(shortcut_named_label("enter").as_deref(), Some(if cfg!(target_os = "macos") { "↩" } else { "Return" }));
    assert_eq!(overlay_named_label("space"), "␣");
    assert_eq!(overlay_named_label("insert"), "Ins");
    assert_eq!(overlay_named_label("contextmenu"), "≣");

    assert_eq!(capital_keycap("k"), "K");
    assert_eq!(capital_keycap("K"), "K");
    assert_eq!(capital_keycap("ß"), "ß");
    assert_eq!(capital_keycap("ı"), "ı");
    assert_eq!(capital_keycap("/"), "/");
    assert_eq!(capital_keycap("Space"), "Space");
    assert_eq!(title_case("k"), "K");
    assert_eq!(title_case("ß"), "ß");
    assert_eq!(title_case("ı"), "ı");
    assert_eq!(title_case("capslock"), "Capslock");
    assert_eq!(title_case("SPACE"), "Space");
    assert_eq!(title_case(""), "");
}

#[test]
fn dom_code_roundtrips_every_mapped_physical_key_and_matches_w3c_names() {
    assert_eq!(DOM_CODES.len(), 193);
    let mut keys = HashSet::new();
    let mut names = HashSet::new();
    for &(key, name) in DOM_CODES {
        assert!(keys.insert(key), "duplicate PhysicalKeyCode: {key:?}");
        assert!(names.insert(name), "duplicate DOM code name: {name}");
        assert_eq!(dom_code(key), Some(name));
        assert_eq!(physical_key_from_dom(name), Some(key));
    }

    // Spot-check keys absent from shortcuts/keys.rs and W3C naming divergences from winit.
    for (key, expected) in [
        (PhysicalKeyCode::KeyA, "KeyA"),
        (PhysicalKeyCode::ShiftLeft, "ShiftLeft"),
        (PhysicalKeyCode::ShiftRight, "ShiftRight"),
        (PhysicalKeyCode::ControlLeft, "ControlLeft"),
        (PhysicalKeyCode::AltRight, "AltRight"),
        (PhysicalKeyCode::SuperLeft, "MetaLeft"),
        (PhysicalKeyCode::SuperRight, "MetaRight"),
        (PhysicalKeyCode::Numpad0, "Numpad0"),
        (PhysicalKeyCode::NumpadEnter, "NumpadEnter"),
        (PhysicalKeyCode::IntlBackslash, "IntlBackslash"),
        (PhysicalKeyCode::IntlRo, "IntlRo"),
        (PhysicalKeyCode::IntlYen, "IntlYen"),
        (PhysicalKeyCode::CapsLock, "CapsLock"),
        (PhysicalKeyCode::NumLock, "NumLock"),
        (PhysicalKeyCode::Fn, "Fn"),
        (PhysicalKeyCode::PrintScreen, "PrintScreen"),
        (PhysicalKeyCode::F24, "F24"),
        (PhysicalKeyCode::F35, "F35"),
        (PhysicalKeyCode::MediaPlayPause, "MediaPlayPause"),
        (PhysicalKeyCode::BrowserBack, "BrowserBack"),
    ] {
        assert_eq!(dom_code(key), Some(expected));
        assert_eq!(physical_key_from_dom(expected), Some(key));
    }

    assert_eq!(dom_code(PhysicalKeyCode::Meta), None);
    for bad in ["", "keya", "shiftleft", "SuperLeft", "SuperRight", "Meta", "Super", "Unidentified", "KeyA+KeyB", "0"] {
        assert_eq!(physical_key_from_dom(bad), None, "should reject {bad:?}");
    }
}

#[test]
fn packed_dom_codes_const_eval_and_case_or_length_misses() {
    const FIRST: Option<&str> = dom_code(PhysicalKeyCode::Backquote);
    const KEY_A: Option<&str> = dom_code(PhysicalKeyCode::KeyA);
    const SUPER_L: Option<&str> = dom_code(PhysicalKeyCode::SuperLeft);
    const SUPER_R: Option<&str> = dom_code(PhysicalKeyCode::SuperRight);
    const LAST: Option<&str> = dom_code(PhysicalKeyCode::F35);
    const META: Option<&str> = dom_code(PhysicalKeyCode::Meta);
    assert_eq!(FIRST, Some("Backquote"));
    assert_eq!(KEY_A, Some("KeyA"));
    assert_eq!(SUPER_L, Some("MetaLeft"));
    assert_eq!(SUPER_R, Some("MetaRight"));
    assert_eq!(LAST, Some("F35"));
    assert_eq!(META, None);

    let names: HashSet<&str> = DOM_CODES.iter().map(|&(_, name)| name).collect();
    assert_eq!(names.len(), 193);
    for &(key, name) in DOM_CODES {
        assert_eq!(dom_code(key), Some(name));
        assert_eq!(physical_key_from_dom(name), Some(key));
        let lower = name.to_ascii_lowercase();
        let upper = name.to_ascii_uppercase();
        if lower != name { assert_eq!(physical_key_from_dom(&lower), None, "lowercase {lower:?}"); }
        if upper != name { assert_eq!(physical_key_from_dom(&upper), None, "uppercase {upper:?}"); }
        let flipped_first = format!("{}{}", char::from(name.as_bytes()[0].to_ascii_lowercase()), &name[1..]);
        if !names.contains(flipped_first.as_str()) {
            assert_eq!(physical_key_from_dom(&flipped_first), None, "flipped {flipped_first:?}");
        }
        assert_eq!(physical_key_from_dom(&format!("{name} ")), None);
        assert_eq!(physical_key_from_dom(&format!(" {name}")), None);
        let prefix = &name[..name.len() - 1];
        if !names.contains(prefix) { assert_eq!(physical_key_from_dom(prefix), None, "prefix {prefix:?}"); }
    }
    let too_long = "A".repeat(21);
    for bad in ["A", "F", "0", " ", too_long.as_str(), "KeyA\0", "AudioVolumeMuteX", "F36", "F0"] {
        assert_eq!(physical_key_from_dom(bad), None, "should reject {bad:?}");
    }
}

#[test]
fn named_keys_mods_and_punctuation_packed_lookup_parity() {
    const ENTER_IDX: usize = named_idx_by_winit(NamedKey::Enter);
    const LAST_IDX: usize = named_idx_by_winit(NamedKey::BrowserForward);
    assert_eq!((ENTER_IDX, LAST_IDX), (0, 31));
    assert_eq!(NAMED_KEYS.len(), 32);
    assert_eq!(named_key_at(NAMED_KEYS.len()), None);
    assert_eq!(named_key_at(usize::MAX), None);

    for (i, k) in NAMED_KEYS.iter().enumerate() {
        assert_eq!(named_idx_by_winit(k.winit), i);
        assert_eq!(named_key_at(i), Some(k.key.clone()));
        assert_eq!(chord_key_label(k.chord, KeyPlatform::Mac), k.mac_label);
        assert_eq!(chord_key_label(k.chord, KeyPlatform::Windows), k.pc_label);
        assert_eq!(chord_key_label(k.chord, KeyPlatform::Linux), k.pc_label);
        assert_eq!(dom_key(&k.key).as_deref(), Some(k.dom_name));
        assert_eq!(overlay_key_label(&k.key), Some(k.overlay_label));
        assert_eq!(named_key_from_str(&k.dom_name.to_ascii_lowercase()), None);
        assert_eq!(named_key_from_str(&k.dom_name.to_ascii_uppercase()), None);
        for &alias in k.aliases {
            assert_eq!(chord_key_named(alias), Some(k.chord));
            assert_eq!(canonical_named_alias(alias), Some(k.aliases[0]));
            assert_eq!(overlay_named_label(alias), k.overlay_label);
            assert_eq!(chord_key_named(&alias.to_ascii_uppercase()), None);
        }
    }

    let modifier_key = Key::Modifier { modifier: Modifier::ShiftLeft, pressed: true };
    assert_eq!(dom_key(&modifier_key), None);
    for non_named in [Key::Text("a".into()), Key::Command('a'), modifier_key] {
        assert_eq!(chord_key_from_key(&non_named), None);
        assert_eq!(overlay_key_label(&non_named), None);
    }
    for non_named_chord in [ChordKey::Char('a'), ChordKey::Function(1)] {
        assert_eq!(chord_key_canonical(non_named_chord), "");
        assert_eq!(chord_key_label(non_named_chord, KeyPlatform::Mac), "");
        assert_eq!(chord_key_label(non_named_chord, KeyPlatform::Linux), "");
    }
    for bad in ["Right", "Up", "Down", "enter", "", "ab", "Unknown"] {
        assert_eq!(key_from_dom(bad), None, "key_from_dom should reject {bad:?}");
    }
    for bad in ["", "left", "RIGHT", "Unknown", "Enter "] {
        assert_eq!(named_key_from_str(bad), None, "named_key_from_str should reject {bad:?}");
    }
    for bad in ["", "Enter", "ESC", "unknown"] {
        assert_eq!(canonical_named_alias(bad), None);
        assert_eq!(shortcut_named_label(bad), None);
    }

    for m in MODS {
        assert_eq!(modifier_label(m.chord, KeyPlatform::Mac), m.glyph);
        assert_eq!(modifier_label(m.chord, KeyPlatform::Linux), m.word);
        assert_eq!(modifier_label(m.chord, KeyPlatform::Windows), m.win_word);
        for &alias in m.aliases {
            assert_eq!(modifier_named(alias), Some(m.chord));
            assert_eq!(modifier_named(&alias.to_ascii_uppercase()), None);
        }
    }
    for bad in ["", "Ctrl", "MOD", "altgr"] { assert_eq!(modifier_named(bad), None); }
    for bad in ["", "MINUS", "space ", "unknown"] {
        assert_eq!(char_named(bad), None);
        assert_eq!(punctuation_symbol(bad), None);
    }
    for bad in ['a', '0', 'é', '\0'] { assert_eq!(char_name(bad), None); }
    for bad in ["", "a", "--", "é"] { assert_eq!(punctuation_name(bad), None); }
}
