use super::{Chord, ChordError, ChordKey, ChordMod, KeyPlatform, Keybind};
use super::super::key_table::NAMED_KEYS;

#[test]
fn plus_key_and_trailing_plus_chords_parse_and_round_trip() {
    let ctrl_plus = Chord::new(ChordKey::Char('+')).with(ChordMod::Ctrl);
    let ctrl_shift_plus = ctrl_plus.with(ChordMod::Shift);
    let mod_plus = Chord::new(ChordKey::Char('+')).with(ChordMod::Primary);
    let bare_plus = Chord::new(ChordKey::Char('+'));
    let ctrl_equal = Chord::new(ChordKey::Char('=')).with(ChordMod::Ctrl);
    let ctrl_minus = Chord::new(ChordKey::Char('-')).with(ChordMod::Ctrl);

    let cases = [
        ("ctrl++", ctrl_plus, "ctrl+plus"),
        ("+", bare_plus, "plus"),
        ("ctrl+shift++", ctrl_shift_plus, "ctrl+shift+plus"),
        ("ctrl+plus", ctrl_plus, "ctrl+plus"),
        ("ctrl+=", ctrl_equal, "ctrl+="),
        ("ctrl+-", ctrl_minus, "ctrl+-"),
        ("ctrl+ +", ctrl_plus, "ctrl+plus"),
        ("ctrl + +", ctrl_plus, "ctrl+plus"),
        ("mod++", mod_plus, "mod+plus"),
        ("mod + +", mod_plus, "mod+plus"),
        ("MOD++", mod_plus, "mod+plus"),
        (" + ", bare_plus, "plus"),
        ("++", bare_plus, "plus"),
    ];

    for (input, expected, canonical) in cases {
        let parsed = Chord::parse(input).unwrap_or_else(|e| panic!("failed to parse {input:?}: {e}"));
        assert_eq!(parsed, expected, "input {input:?}");
        assert_eq!(parsed.to_string(), canonical, "Display for {input:?}");
        assert_eq!(Chord::parse(&parsed.to_string()), Ok(parsed), "round-trip for {input:?}");
    }

    let bind: Keybind = "mod++, mod+-".parse().unwrap();
    assert_eq!(bind.spec_on(KeyPlatform::Windows), "mod+plus, mod+-");
    assert_eq!(bind.spec_on(KeyPlatform::Windows).parse::<Keybind>(), Ok(bind));
}

#[test]
fn rejects_malformed_plus_and_modifier_chords() {
    for input in [
        "",
        " ",
        "ctrl",
        "ctrl+",
        "ctrl+ ",
        "ctrl+++",
        "+++",
        "ctrl+a++",
        "a++",
        "ctrl+plus++",
        "ctrl+ctrl++",
        "+ctrl",
        "+ctrl++",
        "ctrl++a",
        "ctrl+a+",
        "a+ctrl",
        "ctrl+a+b",
    ] {
        assert!(matches!(Chord::parse(input), Err(ChordError(_))), "should reject {input:?}");
    }
}

#[test]
fn display_round_trips_for_every_chord_key() {
    let mut keys: Vec<ChordKey> = NAMED_KEYS.iter().map(|k| k.chord).collect();
    keys.extend((1..=24).map(ChordKey::Function));
    keys.extend(
        [' ', '+', ',', '-', '=', '/', ';', '\'', '[', ']', '\\', '`', '{', '}', 'a', '0', 'é']
            .into_iter()
            .map(ChordKey::Char),
    );

    for key in keys {
        for chord in [
            Chord::new(key),
            Chord::new(key).with(ChordMod::Primary),
            Chord::new(key).with(ChordMod::Ctrl).with(ChordMod::Shift),
            Chord::new(key)
                .with(ChordMod::Primary)
                .with(ChordMod::Ctrl)
                .with(ChordMod::Alt)
                .with(ChordMod::Shift)
                .with(ChordMod::Super)
                .with(ChordMod::Hyper),
        ] {
            let printed = chord.to_string();
            assert_eq!(Chord::parse(&printed), Ok(chord), "round-trip failed for {key:?} -> {printed:?}");
        }
    }
}

#[test]
fn media_key_chords_parse_aliases_format_labels_and_keep_pause_distinct() {
    use crate::{Key, KeyEvent, MediaKey};

    assert_eq!(Chord::parse("pause").unwrap().key(), ChordKey::Pause);
    assert_eq!(Chord::parse("mediapause").unwrap().key(), ChordKey::Media(MediaKey::Pause));
    for (spec, expected, canonical, mac, pc) in [
        ("playpause", MediaKey::PlayPause, "mediaplaypause", "⏯", "Play/Pause"),
        ("MediaPlayPause", MediaKey::PlayPause, "mediaplaypause", "⏯", "Play/Pause"),
        ("mediaplay", MediaKey::Play, "mediaplay", "▶", "Play"),
        ("mediapause", MediaKey::Pause, "mediapause", "⏸", "Pause"),
        ("medianext", MediaKey::Next, "mediatracknext", "⏭", "Next Track"),
        ("mediaprev", MediaKey::Previous, "mediatrackprevious", "⏮", "Previous Track"),
        ("mediaprevious", MediaKey::Previous, "mediatrackprevious", "⏮", "Previous Track"),
        ("mediastop", MediaKey::Stop, "mediastop", "⏹", "Stop"),
        ("fastforward", MediaKey::FastForward, "mediafastforward", "⏩", "Fast Forward"),
        ("rewind", MediaKey::Rewind, "mediarewind", "⏪", "Rewind"),
    ] {
        let chord = Chord::parse(spec).unwrap();
        assert_eq!(chord.key(), ChordKey::Media(expected), "{spec}");
        assert_eq!(chord.to_string(), canonical, "{spec}");
        assert_eq!(chord.label_on(KeyPlatform::Mac), mac, "{spec}");
        assert_eq!(chord.label_on(KeyPlatform::Windows), pc, "{spec}");
        assert!(chord.matches(&KeyEvent::from(Key::Media(expected))), "{spec}");
    }
}

#[test]
fn browser_navigation_chords_parse_format_and_match() {
    use crate::{Key, KeyEvent, Mods};

    for (spec, expected, key, canonical, label) in [
        ("browserback", ChordKey::BrowserBack, Key::BrowserBack, "browserback", "Back"),
        ("BrowserBack", ChordKey::BrowserBack, Key::BrowserBack, "browserback", "Back"),
        ("browserforward", ChordKey::BrowserForward, Key::BrowserForward, "browserforward", "Forward"),
        ("BrowserForward", ChordKey::BrowserForward, Key::BrowserForward, "browserforward", "Forward"),
    ] {
        let chord = Chord::parse(spec).unwrap();
        assert_eq!(chord.key(), expected, "{spec}");
        assert_eq!(chord.to_string(), canonical, "{spec}");
        assert_eq!(chord.label_on(KeyPlatform::Mac), label, "{spec}");
        assert_eq!(chord.label_on(KeyPlatform::Windows), label, "{spec}");
        assert!(chord.matches(&KeyEvent::from(key.clone())), "{spec}");
        assert!(!chord.matches(&KeyEvent { key, mods: Mods { shift: true, ..Mods::default() } }), "{spec}");
    }
}

#[test]
fn hyper_chord_parses_formats_matches_via_tx_and_stays_distinct_from_super_and_meta() {
    use crate::{Cx, Env, Key, KeyEvent, KeyModifierState, Mods, Runtime, el::{El, el}};

    // "meta+..." remains aliased to Super for W3C/cross-platform compatibility.
    let super_k = Chord::parse("super+k").unwrap();
    let meta_k = Chord::parse("meta+k").unwrap();
    let hyper_k = Chord::parse("hyper+k").unwrap();
    assert_eq!(super_k, meta_k);
    assert_ne!(hyper_k, super_k);
    assert!(!hyper_k.same_keys(&super_k, KeyPlatform::Linux));
    assert!(!hyper_k.same_keys(&super_k, KeyPlatform::Mac));
    assert!(!hyper_k.same_keys(&super_k, KeyPlatform::Windows));
    assert!(hyper_k.has(ChordMod::Hyper));
    assert!(!hyper_k.has(ChordMod::Super));
    assert_eq!(hyper_k.to_string(), "hyper+k");
    assert_eq!(Chord::parse("HYPER + K").unwrap(), hyper_k);
    assert_eq!(Chord::parse("hyper+k").unwrap().label_on(KeyPlatform::Linux), "Hyper+K");
    assert_eq!(Chord::parse("hyper+k").unwrap().label_on(KeyPlatform::Windows), "Hyper+K");
    assert_eq!(Chord::parse("hyper+k").unwrap().keycaps_on(KeyPlatform::Mac), ["Hyper", "K"]);
    assert_eq!(Chord::parse("super+hyper+k").unwrap().to_string(), "super+hyper+k");
    assert_eq!(Chord::parse("ctrl+hyper+k").unwrap().label_on(KeyPlatform::Linux), "Ctrl+Hyper+K");

    // Duplicate hyper or bare hyper is rejected, and global Shortcut rejects hyper.
    assert!(matches!(Chord::parse("hyper"), Err(ChordError(_))));
    assert!(matches!(Chord::parse("hyper+hyper+k"), Err(ChordError(_))));
    assert!("hyper+k".parse::<crate::Shortcut>().is_err());

    // Without Tx, hyper chords never falsely match plain or Super events.
    let plain_k = KeyEvent { key: Key::Text("k".into()), mods: Mods::default() };
    let logo_k = KeyEvent { key: Key::Text("k".into()), mods: Mods { logo: true, ..Mods::default() } };
    assert!(!hyper_k.matches_on(&plain_k, KeyPlatform::Linux));
    assert!(!hyper_k.matches_on(&logo_k, KeyPlatform::Linux));

    // With Tx, matches_tx distinguishes plain k, super+k, hyper+k, super+hyper+k, and xkb_meta.
    #[derive(Default)]
    struct Hits {
        plain: usize,
        super_k: usize,
        hyper_k: usize,
        super_hyper_k: usize,
        ctrl_hyper_k: usize,
        xkb_meta_k: usize,
    }
    fn view(_: &Hits, _: &mut Cx<Hits>) -> El { el().size(40.0, 40.0) }
    let mut rt = Runtime::new(Hits::default(), view, (40.0, 40.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, tx| {
        let plain = Chord::parse("k").unwrap();
        let sup = Chord::parse("super+k").unwrap();
        let hyp = Keybind::new("hyper+k");
        let sup_hyp = Chord::parse("super+hyper+k").unwrap();
        let ctrl_hyp = Chord::parse("ctrl+hyper+k").unwrap();
        if plain.matches_tx_on(ev, tx, KeyPlatform::Linux) { s.plain += 1; }
        if sup.matches_tx_on(ev, tx, KeyPlatform::Linux) { s.super_k += 1; }
        if hyp.matches_tx_on(ev, tx, KeyPlatform::Linux) { s.hyper_k += 1; }
        if sup_hyp.matches_tx_on(ev, tx, KeyPlatform::Linux) { s.super_hyper_k += 1; }
        if ctrl_hyp.matches_tx_on(ev, tx, KeyPlatform::Linux) { s.ctrl_hyper_k += 1; }
        if tx.key_modifier_state().xkb_meta() && ev.key == Key::Text("k".into()) { s.xkb_meta_k += 1; }
        true
    });
    rt.frame(0.0);

    // 1. Hyper+k (Mods::logo is false): matches ONLY hyper+k, never plain k or super+k.
    rt.set_key_modifier_state(KeyModifierState::default().with_hyper(true));
    rt.key(plain_k.clone());
    rt.frame(0.0);
    assert_eq!((rt.state.plain, rt.state.super_k, rt.state.hyper_k, rt.state.super_hyper_k), (0, 0, 1, 0));

    // 2. Super+k (hyper is false): matches ONLY super+k, never hyper+k.
    rt.set_key_modifier_state(KeyModifierState::default());
    rt.key(logo_k.clone());
    rt.frame(0.0);
    assert_eq!((rt.state.plain, rt.state.super_k, rt.state.hyper_k, rt.state.super_hyper_k), (0, 1, 1, 0));

    // 3. Super+Hyper+k: matches ONLY super+hyper+k.
    rt.set_key_modifier_state(KeyModifierState::default().with_hyper(true));
    rt.key(logo_k);
    rt.frame(0.0);
    assert_eq!((rt.state.plain, rt.state.super_k, rt.state.hyper_k, rt.state.super_hyper_k), (0, 1, 1, 1));

    // 4. Ctrl+Hyper+k: matches ONLY ctrl+hyper+k.
    // Use `ctrl: true` without `cmd: true`: on macOS builds `cmd` aliases `logo` when another
    // physical modifier is set, which would add `Super` under `KeyPlatform::Linux`.
    rt.set_key_modifier_state(KeyModifierState::default().with_hyper(true));
    rt.key(KeyEvent { key: Key::Text("k".into()), mods: Mods { ctrl: true, ..Mods::default() } });
    rt.frame(0.0);
    assert_eq!(rt.state.ctrl_hyper_k, 1);

    // 5. Distinct XKB Meta+k: does NOT match plain k, super+k, or hyper+k, while tx.key_modifier_state().xkb_meta() is true.
    rt.set_key_modifier_state(KeyModifierState::default().with_xkb_meta(true));
    rt.key(plain_k);
    rt.frame(0.0);
    assert_eq!((rt.state.plain, rt.state.super_k, rt.state.hyper_k, rt.state.xkb_meta_k), (0, 1, 1, 1));
}

#[test]
fn keybind_parses_literal_comma_chords_and_keeps_plus_separators() {
    use crate::{Key, KeyEvent, Mods};

    let ctrl_comma = Chord::new(ChordKey::Char(',')).with(ChordMod::Ctrl);
    let mod_comma = Chord::new(ChordKey::Char(',')).with(ChordMod::Primary);
    let shift_comma = Chord::new(ChordKey::Char(',')).with(ChordMod::Shift);
    let alt_comma = Chord::new(ChordKey::Char(',')).with(ChordMod::Alt);
    let super_comma = Chord::new(ChordKey::Char(',')).with(ChordMod::Super);
    let hyper_comma = Chord::new(ChordKey::Char(',')).with(ChordMod::Hyper);
    let mod_shift_comma = mod_comma.with(ChordMod::Shift);
    let ctrl_dot = Chord::new(ChordKey::Char('.')).with(ChordMod::Ctrl);
    let ctrl_a = Chord::new(ChordKey::Char('a')).with(ChordMod::Ctrl);
    let ctrl_b = Chord::new(ChordKey::Char('b')).with(ChordMod::Ctrl);
    let mod_a = Chord::new(ChordKey::Char('a')).with(ChordMod::Primary);
    let mod_b = Chord::new(ChordKey::Char('b')).with(ChordMod::Primary);
    let mod_eacute = Chord::new(ChordKey::Char('é')).with(ChordMod::Primary);
    let mod_plus = Chord::new(ChordKey::Char('+')).with(ChordMod::Primary);
    let mod_shift_plus = mod_plus.with(ChordMod::Shift);
    let mod_minus = Chord::new(ChordKey::Char('-')).with(ChordMod::Primary);
    let bare_plus = Chord::new(ChordKey::Char('+'));
    let bare_minus = Chord::new(ChordKey::Char('-'));

    let cases = [
        ("ctrl+,", vec![ctrl_comma], "ctrl+comma"),
        ("mod+,", vec![mod_comma], "mod+comma"),
        ("shift+,", vec![shift_comma], "shift+comma"),
        ("alt+,", vec![alt_comma], "alt+comma"),
        ("super+,", vec![super_comma], "super+comma"),
        ("hyper+,", vec![hyper_comma], "hyper+comma"),
        ("mod+shift+,", vec![mod_shift_comma], "mod+shift+comma"),
        ("ctrl + ,", vec![ctrl_comma], "ctrl+comma"),
        ("MOD + SHIFT + ,", vec![mod_shift_comma], "mod+shift+comma"),
        ("ctrl+,, ctrl+.", vec![ctrl_comma, ctrl_dot], "ctrl+comma, ctrl+."),
        ("ctrl+,,ctrl+.", vec![ctrl_comma, ctrl_dot], "ctrl+comma, ctrl+."),
        ("ctrl + , , ctrl + .", vec![ctrl_comma, ctrl_dot], "ctrl+comma, ctrl+."),
        ("ctrl+a, ctrl+,, ctrl+b", vec![ctrl_a, ctrl_comma, ctrl_b], "ctrl+a, ctrl+comma, ctrl+b"),
        ("mod+a, mod+,", vec![mod_a, mod_comma], "mod+a, mod+comma"),
        ("ctrl+,, mod+,", vec![ctrl_comma, mod_comma], "ctrl+comma, mod+comma"),
        ("mod+é, mod+,", vec![mod_eacute, mod_comma], "mod+é, mod+comma"),
        ("ctrl+comma, ctrl+.", vec![ctrl_comma, ctrl_dot], "ctrl+comma, ctrl+."),
        ("mod++, mod+-", vec![mod_plus, mod_minus], "mod+plus, mod+-"),
        ("mod + +, mod + -", vec![mod_plus, mod_minus], "mod+plus, mod+-"),
        ("mod+shift++, mod+shift+,", vec![mod_shift_plus, mod_shift_comma], "mod+shift+plus, mod+shift+comma"),
        ("+, -", vec![bare_plus, bare_minus], "plus, -"),
        ("mod+a, +, mod+b", vec![mod_a, bare_plus, mod_b], "mod+a, plus, mod+b"),
        ("+, ctrl+,", vec![bare_plus, ctrl_comma], "plus, ctrl+comma"),
        ("++, -", vec![bare_plus, bare_minus], "plus, -"),
        ("+ +, -", vec![bare_plus, bare_minus], "plus, -"),
    ];

    for (spec, expected, canonical) in cases {
        let bind: Keybind = spec.parse().unwrap_or_else(|e| panic!("failed to parse {spec:?}: {e}"));
        assert_eq!(bind.chords_on(KeyPlatform::Linux), expected.as_slice(), "spec {spec:?}");
        assert_eq!(bind.spec_on(KeyPlatform::Windows), canonical, "canonical for {spec:?}");
        assert_eq!(canonical.parse::<Keybind>(), Ok(bind), "round-trip for {spec:?}");
    }

    let per_os = Keybind::new("mod+,").on(KeyPlatform::Windows, "ctrl+,, ctrl+.");
    assert_eq!(per_os.spec_on(KeyPlatform::Mac), "mod+comma");
    assert_eq!(per_os.spec_on(KeyPlatform::Windows), "ctrl+comma, ctrl+.");
    let ctrl_mods = Mods { ctrl: true, ..Mods::default() };
    assert!(per_os.matches_on(&KeyEvent { key: Key::Text(",".into()), mods: ctrl_mods }, KeyPlatform::Windows));
    assert!(per_os.matches_on(&KeyEvent { key: Key::Text(".".into()), mods: ctrl_mods }, KeyPlatform::Windows));

    assert!("".parse::<Keybind>().unwrap().chords_on(KeyPlatform::Linux).is_empty());
    assert!("none".parse::<Keybind>().unwrap().chords_on(KeyPlatform::Linux).is_empty());

    for invalid in [
        ",",
        ",,",
        "ctrl+,,",
        "ctrl+,,,",
        "ctrl+, ,",
        ", ctrl+a",
        ", ctrl+,",
        "ctrl+a, ",
        "ctrl+a,, ctrl+b",
        "+,",
        "ctrl++,",
        "ctrl+,+a",
        "ctrl+, ctrl+.",
        "a+,",
        "a+, b",
    ] {
        assert!(matches!(invalid.parse::<Keybind>(), Err(ChordError(_))), "should reject {invalid:?}");
    }
}

#[test]
fn chord_matches_folds_c0_ctrl_letters_and_preserves_modifiers() {
    use crate::{Key, KeyEvent, KeyModifierState, Mods};

    let ctrl_only = Mods { ctrl: true, ..Mods::default() };
    for offset in 0..26u8 {
        let c0 = char::from(offset + 1);
        let letter = char::from(b'a' + offset);
        let other = char::from(b'a' + (offset + 1) % 26);
        let ctrl_chord = Chord::new(ChordKey::Char(letter)).with(ChordMod::Ctrl);
        let mod_chord = Chord::new(ChordKey::Char(letter)).with(ChordMod::Primary);
        let wrong_chord = Chord::new(ChordKey::Char(other)).with(ChordMod::Ctrl);

        for key in [Key::Text(c0.to_string()), Key::Command(c0)] {
            let ev = KeyEvent { key, mods: ctrl_only };
            for platform in [KeyPlatform::Mac, KeyPlatform::Windows, KeyPlatform::Linux] {
                assert!(ctrl_chord.matches_on(&ev, platform), "{letter} on {platform:?}");
                assert!(!wrong_chord.matches_on(&ev, platform), "wrong {other} for {letter} on {platform:?}");
            }
            assert!(mod_chord.matches_on(&ev, KeyPlatform::Windows), "mod+{letter} on Windows");
            assert!(mod_chord.matches_on(&ev, KeyPlatform::Linux), "mod+{letter} on Linux");
            assert!(!mod_chord.matches_on(&ev, KeyPlatform::Mac), "ctrl+{letter} must not match mod+{letter} on Mac");
        }
    }

    let ctrl_r = Chord::parse("ctrl+r").unwrap();
    let mod_r = Chord::parse("mod+r").unwrap();
    let super_r = Chord::parse("super+r").unwrap();
    let ctrl_mod_r = Chord::parse("ctrl+mod+r").unwrap();
    let ctrl_super_r = Chord::parse("ctrl+super+r").unwrap();
    let ctrl_shift_r = Chord::parse("ctrl+shift+r").unwrap();
    let ctrl_alt_r = Chord::parse("ctrl+alt+r").unwrap();
    let ctrl_hyper_r = Chord::parse("ctrl+hyper+r").unwrap();
    let hyper_r = Chord::parse("hyper+r").unwrap();

    // Bare `cmd` resolves to primary: Control on Windows/Linux (folds), ⌘ on macOS (does not fold).
    for key in [Key::Text("\u{12}".into()), Key::Command('\u{12}')] {
        let bare_cmd = KeyEvent { key, mods: Mods { cmd: true, ..Mods::default() } };
        assert!(ctrl_r.matches_on(&bare_cmd, KeyPlatform::Windows));
        assert!(mod_r.matches_on(&bare_cmd, KeyPlatform::Windows));
        assert!(ctrl_r.matches_on(&bare_cmd, KeyPlatform::Linux));
        assert!(mod_r.matches_on(&bare_cmd, KeyPlatform::Linux));
        assert!(!mod_r.matches_on(&bare_cmd, KeyPlatform::Mac));
        assert!(!ctrl_r.matches_on(&bare_cmd, KeyPlatform::Mac));
    }

    // macOS ⌘ alone (without `ctrl`) never folds C0 control characters.
    for mods in [
        Mods { logo: true, ..Mods::default() },
        Mods { cmd: true, logo: true, ..Mods::default() },
    ] {
        let cmd_c0 = KeyEvent { key: Key::Text("\u{12}".into()), mods };
        assert!(!mod_r.matches_on(&cmd_c0, KeyPlatform::Mac));
        assert!(!super_r.matches_on(&cmd_c0, KeyPlatform::Mac));
        assert!(!ctrl_r.matches_on(&cmd_c0, KeyPlatform::Mac));
        assert!(!ctrl_mod_r.matches_on(&cmd_c0, KeyPlatform::Mac));
    }

    // Without Control, C0 characters never fold.
    assert!(!Chord::parse("r").unwrap().matches_on(
        &KeyEvent { key: Key::Text("\u{12}".into()), mods: Mods::default() },
        KeyPlatform::Linux,
    ));
    assert!(!Chord::parse("shift+r").unwrap().matches_on(
        &KeyEvent { key: Key::Text("\u{12}".into()), mods: Mods { shift: true, ..Mods::default() } },
        KeyPlatform::Linux,
    ));
    assert!(!Chord::parse("alt+r").unwrap().matches_on(
        &KeyEvent { key: Key::Text("\u{12}".into()), mods: Mods { alt: true, ..Mods::default() } },
        KeyPlatform::Mac,
    ));
    assert!(!super_r.matches_on(
        &KeyEvent { key: Key::Text("\u{12}".into()), mods: Mods { logo: true, ..Mods::default() } },
        KeyPlatform::Linux,
    ));

    // Extra modifiers remain strictly matched.
    let c_shift = KeyEvent { key: Key::Text("\u{12}".into()), mods: Mods { ctrl: true, shift: true, ..Mods::default() } };
    let c_alt = KeyEvent { key: Key::Text("\u{12}".into()), mods: Mods { ctrl: true, alt: true, ..Mods::default() } };
    let c_logo = KeyEvent { key: Key::Text("\u{12}".into()), mods: Mods { ctrl: true, logo: true, ..Mods::default() } };
    for platform in [KeyPlatform::Mac, KeyPlatform::Windows, KeyPlatform::Linux] {
        assert!(ctrl_shift_r.matches_on(&c_shift, platform));
        assert!(!ctrl_r.matches_on(&c_shift, platform));
        assert!(ctrl_alt_r.matches_on(&c_alt, platform));
        assert!(!ctrl_r.matches_on(&c_alt, platform));
        assert!(!ctrl_r.matches_on(&c_logo, platform));
        assert!(!mod_r.matches_on(&c_logo, platform));
    }
    assert!(ctrl_mod_r.matches_on(&c_logo, KeyPlatform::Mac));
    assert!(ctrl_super_r.matches_on(&c_logo, KeyPlatform::Linux));
    assert!(ctrl_super_r.matches_on(&c_logo, KeyPlatform::Windows));

    // Hyper and xkb_meta semantics remain intact alongside C0 folding.
    let ctrl_c0_r = KeyEvent { key: Key::Text("\u{12}".into()), mods: ctrl_only };
    let hyper_state = Some(KeyModifierState::default().with_hyper(true));
    let xkb_meta_state = Some(KeyModifierState::default().with_xkb_meta(true));
    for platform in [KeyPlatform::Linux, KeyPlatform::Mac] {
        assert!(ctrl_hyper_r.matches_with(&ctrl_c0_r, None, None, hyper_state, platform));
        assert!(!ctrl_r.matches_with(&ctrl_c0_r, None, None, hyper_state, platform));
        assert!(!hyper_r.matches_with(&ctrl_c0_r, None, None, hyper_state, platform));
        assert!(!hyper_r.matches_with(
            &KeyEvent { key: Key::Text("\u{12}".into()), mods: Mods::default() },
            None,
            None,
            hyper_state,
            platform,
        ));
        assert!(!ctrl_r.matches_with(&ctrl_c0_r, None, None, xkb_meta_state, platform));
        assert!(!ctrl_hyper_r.matches_with(&ctrl_c0_r, None, None, xkb_meta_state, platform));
    }

    // Out-of-range control codes and multi-character strings do not fold.
    for raw in ["", "\u{00}", "\u{1b}", "\u{1c}", "\u{1f}", "\u{01}\u{02}"] {
        let ev = KeyEvent { key: Key::Text(raw.into()), mods: ctrl_only };
        for spec in ["ctrl+a", "ctrl+b", "ctrl+z", "ctrl+[", "ctrl+escape", "ctrl+@"] {
            assert!(!Chord::parse(spec).unwrap().matches_on(&ev, KeyPlatform::Linux), "{raw:?} vs {spec}");
        }
    }

    // Control-letter C0 codes stay distinct from named Backspace/Tab/Enter chords.
    for (c0, letter_spec, named_spec) in [
        ("\u{08}", "ctrl+h", "ctrl+backspace"),
        ("\u{09}", "ctrl+i", "ctrl+tab"),
        ("\u{0a}", "ctrl+j", "ctrl+enter"),
        ("\u{0d}", "ctrl+m", "ctrl+enter"),
    ] {
        let ev = KeyEvent { key: Key::Text(c0.into()), mods: ctrl_only };
        assert!(Chord::parse(letter_spec).unwrap().matches_on(&ev, KeyPlatform::Mac));
        assert!(!Chord::parse(named_spec).unwrap().matches_on(&ev, KeyPlatform::Mac));
    }
    let ctrl_tab_ev = KeyEvent { key: Key::Tab, mods: ctrl_only };
    assert!(Chord::parse("ctrl+tab").unwrap().matches_on(&ctrl_tab_ev, KeyPlatform::Mac));
    assert!(!Chord::parse("ctrl+i").unwrap().matches_on(&ctrl_tab_ev, KeyPlatform::Mac));

    // Direct Keybind::matches_on and normal character matching remain working.
    let bind = Keybind::new("ctrl+r, ctrl+,");
    assert!(bind.matches_on(&ctrl_c0_r, KeyPlatform::Mac));
    assert!(ctrl_r.matches_on(&KeyEvent { key: Key::Text("r".into()), mods: ctrl_only }, KeyPlatform::Mac));
    assert!(ctrl_r.matches_on(&KeyEvent { key: Key::Text("R".into()), mods: ctrl_only }, KeyPlatform::Mac));
    assert!(ctrl_r.matches_on(&KeyEvent { key: Key::Command('r'), mods: ctrl_only }, KeyPlatform::Linux));
    assert!(Chord::parse("mod+plus").unwrap().matches_on(
        &KeyEvent { key: Key::Text("+".into()), mods: Mods { ctrl: true, shift: true, ..Mods::default() } },
        KeyPlatform::Linux,
    ));
}
