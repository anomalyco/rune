//! Desktop-parity tests for `KeyBindings` alternative parsing, literal & shifted comma handling,
//! `types_character` suppression, and ASCII C0 vs named-key Control-character folding.

use super::{
    KeyBindings, KeyContext, KeySequence, Keymap, StrokeRef, fold_ctrl_char, fold_ctrl_char_on,
    types_character,
};
use crate::{Chord, Key, KeyEvent, KeyModifierState, KeyPlatform, Mods};

fn ctrl(c: char) -> KeyEvent {
    KeyEvent {
        key: Key::Command(c),
        mods: Mods {
            ctrl: true,
            ..Mods::default()
        },
    }
}

fn plain(c: char) -> KeyEvent {
    KeyEvent {
        key: Key::Text(c.to_string()),
        mods: Mods::default(),
    }
}

#[test]
fn key_bindings_parse_alternatives_literal_commas_plus_and_none() {
    for empty in ["", "   ", "none", "NONE", " None "] {
        let kb = KeyBindings::parse_alternatives(empty).unwrap();
        assert!(kb.is_empty(), "expected empty for {empty:?}");
        assert_eq!(kb.len(), 0);
        assert_eq!(kb.first(), None);
        assert_eq!(kb.label_on(KeyPlatform::Linux), "");
        assert!(kb.keycaps_on(KeyPlatform::Linux).is_empty());
        assert_eq!(kb.to_string(), "none");
    }

    let alts = KeyBindings::parse_alternatives("mod+k, mod+shift+p").unwrap();
    assert_eq!(alts.len(), 2);
    assert_eq!(alts.sequences()[0].to_string(), "mod+k");
    assert_eq!(alts.sequences()[1].to_string(), "mod+shift+p");
    assert_eq!(alts.label_on(KeyPlatform::Mac), "⌘K");
    assert_eq!(alts.label_on(KeyPlatform::Linux), "Ctrl+K");
    assert_eq!(alts.keycaps_on(KeyPlatform::Linux), vec!["Ctrl", "K"]);
    assert_eq!(alts.to_string(), "mod+k, mod+shift+p");

    let tight = KeyBindings::parse_alternatives("mod+k,mod+c").unwrap();
    assert_eq!(tight.len(), 2);
    assert_eq!(tight.to_string(), "mod+k, mod+c");

    // Multi-stroke chords mixed with single-stroke alternatives preserve first-choice order.
    let mixed = KeyBindings::parse_alternatives("mod+k mod+c, mod+shift+c, g c c").unwrap();
    assert_eq!(mixed.len(), 3);
    assert_eq!(mixed.first().unwrap().to_string(), "mod+k mod+c");
    assert_eq!(mixed.label_on(KeyPlatform::Windows), "Ctrl+K Ctrl+C");
    assert_eq!(mixed.keycaps_on(KeyPlatform::Mac), vec!["⌘K", "⌘C"]);
    assert_eq!(mixed.to_string(), "mod+k mod+c, mod+shift+c, g c c");

    // Literal commas after modifier `+` never split the chord.
    for (raw, canonical) in [
        ("ctrl+,", "ctrl+comma"),
        ("mod+,", "mod+comma"),
        ("shift+,", "shift+comma"),
        ("mod+shift+,", "mod+shift+comma"),
        ("CTRL + , , SHIFT + ,", "ctrl+comma, shift+comma"),
        ("ctrl+,, ctrl+.", "ctrl+comma, ctrl+."),
        ("ctrl+, ctrl+k, alt+,", "ctrl+comma ctrl+k, alt+comma"),
        ("mod++, mod+-", "mod+plus, mod+-"),
        ("mod + +, mod + ,", "mod+plus, mod+comma"),
        ("+, -", "plus, -"),
        ("g +, h", "g plus, h"),
        ("comma, mod+shift+comma", "comma, mod+shift+comma"),
    ] {
        let parsed = KeyBindings::parse_alternatives(raw).unwrap();
        assert_eq!(parsed.to_string(), canonical, "raw={raw:?}");
        let round_trip: KeyBindings = parsed.to_string().parse().unwrap();
        assert_eq!(round_trip, parsed, "round-trip failed for {raw:?}");
    }

    assert_eq!(
        KeyBindings::parse_alternatives("alt+ü, ctrl+ö")
            .unwrap()
            .len(),
        2
    );

    // One canonical grammar in `KeySequence::parse`: whitespace separates strokes,
    // literal comma after modifier `+` stays intact, separator commas return `Err`.
    assert_eq!(
        KeySequence::parse("mod+,").unwrap().to_string(),
        "mod+comma"
    );
    assert_eq!(
        KeySequence::parse("shift+,").unwrap().to_string(),
        "shift+comma"
    );
    assert_eq!(
        KeySequence::parse("mod+, mod+s").unwrap().to_string(),
        "mod+comma mod+s"
    );
    assert_eq!(
        KeySequence::parse("ctrl+k ctrl+,").unwrap().to_string(),
        "ctrl+k ctrl+comma"
    );
    assert_eq!(
        KeySequence::parse("ctrl + , ctrl + s").unwrap().to_string(),
        "ctrl+comma ctrl+s"
    );
    assert_eq!(
        KeySequence::parse("ctrl+k + s").unwrap().to_string(),
        "ctrl+k plus s"
    );
    assert_eq!(KeySequence::parse("+ +").unwrap().len(), 2);
    assert!(KeySequence::parse("ctrl+k, ctrl+s").is_err());
    assert!(KeySequence::parse("ctrl+k, ctrl+,").is_err());
    assert!(KeySequence::parse("mod+k,mod+c").is_err());

    for bad in [
        ",",
        ", ctrl+k",
        "ctrl+k,",
        "ctrl+k, ",
        "ctrl+k, , ctrl+s",
        "ctrl+,,",
        "ctrl+k, none",
        "foo+,",
        "ctrl, alt",
        "mod+k+,",
        "mod+k++,",
        "+k",
        "ctrl+,k",
        "mod++k",
        "ctrl+",
    ] {
        assert!(
            KeyBindings::parse_alternatives(bad).is_err(),
            "expected error for {bad:?}"
        );
    }

    // Invalid `when` still errors even when alternative spec is `"none"`.
    assert!(
        Keymap::new()
            .try_bind_alternatives_when("none", "Editor &&", "cmd")
            .is_err()
    );
}

#[test]
fn shifted_comma_matches_shift_comma_without_matching_plain_comma() {
    let ctx = KeyContext::new();
    let km = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind_alternatives("mod+,", "settings.open")
        .bind_alternatives("mod+shift+,", "settings.openWindow");

    let shift_lt_cmd = KeyEvent {
        key: Key::Command('<'),
        mods: Mods {
            ctrl: true,
            shift: true,
            ..Mods::default()
        },
    };
    let shift_lt_text = KeyEvent {
        key: Key::Text("<".into()),
        mods: shift_lt_cmd.mods,
    };
    let with_base = StrokeRef {
        ev: &shift_lt_cmd,
        key_base: Some(','),
        physical_key: None,
        key_modifier_state: KeyModifierState::default(),
    };

    for s in [
        StrokeRef::from_event(&shift_lt_cmd),
        StrokeRef::from_event(&shift_lt_text),
        with_base,
    ] {
        assert_eq!(
            km.match_strokes(&[s], &ctx, &[&ctx]).exact,
            vec![Some("settings.openWindow".into())]
        );
    }

    // Without `mod+shift+,` bound, Shift+`<` (with or without `key_base`) never matches plain `mod+,`.
    let plain_only = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind_alternatives("mod+,", "settings.open");
    assert!(
        plain_only
            .match_strokes(&[StrokeRef::from_event(&shift_lt_cmd)], &ctx, &[&ctx])
            .exact
            .is_empty()
    );
    assert!(
        plain_only
            .match_strokes(&[with_base], &ctx, &[&ctx])
            .exact
            .is_empty()
    );

    let plain_comma = ctrl(',');
    assert_eq!(
        plain_only
            .match_strokes(&[StrokeRef::from_event(&plain_comma)], &ctx, &[&ctx])
            .exact,
        vec![Some("settings.open".into())]
    );

    // macOS `mod+shift+,` (⇧⌘,) matches Command+Shift+`<` without matching plain ⌘,.
    let mac_km = Keymap::new()
        .platform(KeyPlatform::Mac)
        .bind_alternatives("mod+,", "settings.open")
        .bind_alternatives("mod+shift+,", "settings.openWindow");
    let mac_shift_lt = KeyEvent {
        key: Key::Command('<'),
        mods: Mods {
            logo: true,
            shift: true,
            ..Mods::default()
        },
    };
    assert_eq!(
        mac_km
            .match_strokes(&[StrokeRef::from_event(&mac_shift_lt)], &ctx, &[&ctx])
            .exact,
        vec![Some("settings.openWindow".into())]
    );
}

#[test]
fn types_character_suppresses_initial_typing_keys_only() {
    for spec in [
        "a",
        "g",
        "shift+a",
        "space",
        "shift+space",
        "comma",
        "shift+,",
        "plus",
        "1",
        "/",
    ] {
        assert!(
            types_character(Chord::parse(spec).unwrap()),
            "expected true for {spec:?}"
        );
    }
    for spec in [
        "tab",
        "shift+tab",
        "escape",
        "enter",
        "backspace",
        "delete",
        "left",
        "f1",
        "f12",
        "mediaplaypause",
        "ctrl+a",
        "mod+k",
        "alt+x",
        "super+j",
        "hyper+k",
        "ctrl+shift+a",
    ] {
        assert!(
            !types_character(Chord::parse(spec).unwrap()),
            "expected false for {spec:?}"
        );
    }
    assert!(KeySequence::new("g c c").types_character());
    assert!(!KeySequence::new("ctrl+k c").types_character());

    let ctx = KeyContext::new();
    let km = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind("a", "bare_a")
        .bind("g c c", "comment")
        .bind("shift+,", "shift_comma")
        .bind("tab", "next_tab")
        .bind("f5", "refresh")
        .bind("ctrl+k c", "chord_comment");

    let suppress = |editing: bool| move |c: Chord| editing && types_character(c);
    let ev_a = plain('a');
    let ev_g = plain('g');
    let ev_lt = KeyEvent {
        key: Key::Text("<".into()),
        mods: Mods {
            shift: true,
            ..Mods::default()
        },
    };
    let ev_tab = KeyEvent::from(Key::Tab);
    let ev_f5 = KeyEvent::from(Key::Function(5));
    let ev_ck = ctrl('k');
    let ev_c = plain('c');

    assert!(
        km.match_strokes_filtered(
            &[StrokeRef::from_event(&ev_a)],
            &ctx,
            &[&ctx],
            suppress(true)
        )
        .exact
        .is_empty()
    );
    assert!(
        !km.match_strokes_filtered(
            &[StrokeRef::from_event(&ev_g)],
            &ctx,
            &[&ctx],
            suppress(true)
        )
        .has_longer_prefix
    );
    assert!(
        km.match_strokes_filtered(
            &[StrokeRef::from_event(&ev_lt)],
            &ctx,
            &[&ctx],
            suppress(true)
        )
        .exact
        .is_empty()
    );
    assert_eq!(
        km.match_strokes_filtered(
            &[StrokeRef::from_event(&ev_tab)],
            &ctx,
            &[&ctx],
            suppress(true)
        )
        .exact,
        vec![Some("next_tab".into())]
    );
    assert_eq!(
        km.match_strokes_filtered(
            &[StrokeRef::from_event(&ev_f5)],
            &ctx,
            &[&ctx],
            suppress(true)
        )
        .exact,
        vec![Some("refresh".into())]
    );
    assert!(
        km.match_strokes_filtered(
            &[StrokeRef::from_event(&ev_ck)],
            &ctx,
            &[&ctx],
            suppress(true)
        )
        .has_longer_prefix
    );

    // Continuation stroke (`c` after pending `ctrl+k`) still fires while editing.
    assert_eq!(
        km.match_strokes_filtered(
            &[StrokeRef::from_event(&ev_ck), StrokeRef::from_event(&ev_c)],
            &ctx,
            &[&ctx],
            suppress(true),
        )
        .exact,
        vec![Some("chord_comment".into())]
    );
    // Outside a text field, bare keys match normally.
    assert_eq!(
        km.match_strokes_filtered(
            &[StrokeRef::from_event(&ev_a)],
            &ctx,
            &[&ctx],
            suppress(false)
        )
        .exact,
        vec![Some("bare_a".into())]
    );
    assert!(
        km.match_strokes_filtered(
            &[StrokeRef::from_event(&ev_g)],
            &ctx,
            &[&ctx],
            suppress(false)
        )
        .has_longer_prefix
    );
}

#[test]
fn ctrl_char_folding_matches_c0_control_letters_and_keeps_named_keys_distinct() {
    let ctrl_mods = Mods {
        ctrl: true,
        ..Mods::default()
    };

    for offset in 0..26u8 {
        let code = char::from(offset + 1);
        let expected = char::from(b'a' + offset);
        let text_ev = KeyEvent {
            key: Key::Text(code.to_string()),
            mods: ctrl_mods,
        };
        let cmd_ev = KeyEvent {
            key: Key::Command(code),
            mods: ctrl_mods,
        };
        for plat in [KeyPlatform::Mac, KeyPlatform::Windows, KeyPlatform::Linux] {
            assert_eq!(fold_ctrl_char_on(&text_ev, plat), Some(expected));
            assert_eq!(fold_ctrl_char_on(&cmd_ev, plat), Some(expected));
        }
    }

    let ctrl_r = KeyEvent {
        key: Key::Text("\u{12}".into()),
        mods: ctrl_mods,
    };
    assert_eq!(fold_ctrl_char(&ctrl_r), Some('r'));

    for ev in [
        KeyEvent {
            key: Key::Text("\u{0}".into()),
            mods: ctrl_mods,
        },
        KeyEvent {
            key: Key::Text("\u{1b}".into()),
            mods: ctrl_mods,
        },
        KeyEvent {
            key: Key::Text("\u{1}b".into()),
            mods: ctrl_mods,
        },
        KeyEvent {
            key: Key::Text("r".into()),
            mods: ctrl_mods,
        },
        KeyEvent {
            key: Key::Text("\u{12}".into()),
            mods: Mods::default(),
        },
        KeyEvent {
            key: Key::Text("\u{12}".into()),
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
        },
    ] {
        assert_eq!(fold_ctrl_char_on(&ev, KeyPlatform::Linux), None);
    }

    // Named Backspace/Tab/Enter + Ctrl never fold to 'h'/'i'/'m'/'j' and never match letter chords.
    for (named_key, letter_chord, named_chord) in [
        (Key::Backspace, "ctrl+h", "ctrl+backspace"),
        (Key::Tab, "ctrl+i", "ctrl+tab"),
        (Key::Enter, "ctrl+m", "ctrl+enter"),
        (Key::Enter, "ctrl+j", "ctrl+enter"),
    ] {
        let ev = KeyEvent {
            key: named_key,
            mods: ctrl_mods,
        };
        assert_eq!(fold_ctrl_char_on(&ev, KeyPlatform::Linux), None);
        assert_eq!(fold_ctrl_char_on(&ev, KeyPlatform::Mac), None);
        assert!(
            !StrokeRef::from_event(&ev)
                .matches(&Chord::parse(letter_chord).unwrap(), KeyPlatform::Linux)
        );
        assert!(
            StrokeRef::from_event(&ev)
                .matches(&Chord::parse(named_chord).unwrap(), KeyPlatform::Linux)
        );
    }

    // C0 control characters \u{08}/\t/\n/\r + Ctrl fold to h/i/j/m and never match named chords.
    for (c0, expected_letter, letter_chord, named_chord) in [
        ('\u{08}', 'h', "ctrl+h", "ctrl+backspace"),
        ('\t', 'i', "ctrl+i", "ctrl+tab"),
        ('\n', 'j', "ctrl+j", "ctrl+enter"),
        ('\r', 'm', "ctrl+m", "ctrl+enter"),
    ] {
        for ev in [
            KeyEvent {
                key: Key::Text(c0.to_string()),
                mods: ctrl_mods,
            },
            KeyEvent {
                key: Key::Command(c0),
                mods: ctrl_mods,
            },
        ] {
            assert_eq!(
                fold_ctrl_char_on(&ev, KeyPlatform::Linux),
                Some(expected_letter)
            );
            assert!(
                StrokeRef::from_event(&ev)
                    .matches(&Chord::parse(letter_chord).unwrap(), KeyPlatform::Linux)
            );
            assert!(
                !StrokeRef::from_event(&ev)
                    .matches(&Chord::parse(named_chord).unwrap(), KeyPlatform::Linux)
            );
        }
    }

    let cmd_only = KeyEvent {
        key: Key::Text("\u{12}".into()),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    };
    assert_eq!(fold_ctrl_char_on(&cmd_only, KeyPlatform::Mac), None);
    assert_eq!(
        fold_ctrl_char_on(&cmd_only, KeyPlatform::Windows),
        Some('r')
    );
    assert_eq!(fold_ctrl_char_on(&cmd_only, KeyPlatform::Linux), Some('r'));

    let ctrl_r_chord = Chord::parse("ctrl+r").unwrap();
    let mod_r_chord = Chord::parse("mod+r").unwrap();
    let ctrl_shift_r_chord = Chord::parse("ctrl+shift+r").unwrap();
    assert!(StrokeRef::from_event(&ctrl_r).matches(&ctrl_r_chord, KeyPlatform::Mac));
    assert!(!StrokeRef::from_event(&ctrl_r).matches(&mod_r_chord, KeyPlatform::Mac));
    assert!(StrokeRef::from_event(&ctrl_r).matches(&mod_r_chord, KeyPlatform::Linux));
    assert!(!StrokeRef::from_event(&ctrl_r).matches(&ctrl_shift_r_chord, KeyPlatform::Linux));

    let ctrl_shift_r = KeyEvent {
        key: Key::Text("\u{12}".into()),
        mods: Mods {
            ctrl: true,
            shift: true,
            ..Mods::default()
        },
    };
    assert!(StrokeRef::from_event(&ctrl_shift_r).matches(&ctrl_shift_r_chord, KeyPlatform::Linux));
    assert!(!StrokeRef::from_event(&ctrl_shift_r).matches(&ctrl_r_chord, KeyPlatform::Linux));

    let xkb_meta = StrokeRef {
        ev: &ctrl_r,
        key_base: None,
        physical_key: None,
        key_modifier_state: KeyModifierState::default().with_xkb_meta(true),
    };
    assert!(!xkb_meta.matches(&ctrl_r_chord, KeyPlatform::Linux));

    let hyper = StrokeRef {
        ev: &ctrl_r,
        key_base: None,
        physical_key: None,
        key_modifier_state: KeyModifierState::default().with_hyper(true),
    };
    assert!(hyper.matches(&Chord::parse("ctrl+hyper+r").unwrap(), KeyPlatform::Linux));
    assert!(!hyper.matches(&ctrl_r_chord, KeyPlatform::Linux));

    // Multi-stroke C0 sequence (`\u{0b}` = Ctrl+K, `\u{13}` = Ctrl+S).
    let ctx = KeyContext::new();
    let km = Keymap::new()
        .platform(KeyPlatform::Mac)
        .bind("ctrl+k ctrl+s", "save_all");
    let ck = KeyEvent {
        key: Key::Text("\u{0b}".into()),
        mods: ctrl_mods,
    };
    let cs = KeyEvent {
        key: Key::Text("\u{13}".into()),
        mods: ctrl_mods,
    };
    assert!(
        km.match_strokes(&[StrokeRef::from_event(&ck)], &ctx, &[&ctx])
            .has_longer_prefix
    );
    assert_eq!(
        km.match_strokes(
            &[StrokeRef::from_event(&ck), StrokeRef::from_event(&cs)],
            &ctx,
            &[&ctx]
        )
        .exact,
        vec![Some("save_all".into())]
    );
}
