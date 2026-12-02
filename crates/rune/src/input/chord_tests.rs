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
