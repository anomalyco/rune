//! Desktop-parity test matrix for `KeyBindings`, literal & shifted comma handling, `ChordEvent::Pop`
//! (`Backspace`), `continuations()`, prefix-clash `detect_conflicts()`, `types_character`, and
//! ASCII C0 Control-character folding.

use super::{
    BufferedKey, ChordContinuation, ChordEffect, ChordEvent, ChordMachine, ChordState, KeyBinding,
    KeyBindings, KeyConflict, KeyConflictKind, KeyContext, KeySequence, Keymap, PendingScope,
    StrokeRef, fold_ctrl_char, fold_ctrl_char_on, types_character,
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

fn buffered(ev: KeyEvent, chord: &str) -> BufferedKey {
    BufferedKey {
        ev,
        physical_key: None,
        key_base: None,
        key_modifier_state: KeyModifierState::default(),
        key_fallback: None,
        chord: Chord::parse(chord).unwrap(),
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

    // Literal commas in `KeySequence::parse` and strict `parse_space_separated`.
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
        KeySequence::parse("ctrl+k, ctrl+,").unwrap().to_string(),
        "ctrl+k ctrl+comma"
    );
    assert_eq!(
        KeySequence::parse_space_separated("ctrl + , ctrl + s")
            .unwrap()
            .to_string(),
        "ctrl+comma ctrl+s"
    );
    assert_eq!(
        KeySequence::parse_space_separated("ctrl+k + s")
            .unwrap()
            .to_string(),
        "ctrl+k plus s"
    );
    assert_eq!(KeySequence::parse_space_separated("+ +").unwrap().len(), 2);
    assert!(KeySequence::parse_space_separated("ctrl+k, ctrl+s").is_err());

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

    // Owned in-place replacement (no leaking) + `"none"` clear + invalid predicate check.
    let mut km = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind_alternatives("mod+k, mod+shift+p", "palette")
        .bind("mod+s", "save");
    assert_eq!(km.bindings_for_action("palette").count(), 2);
    km.replace_action_bindings("palette", KeyBindings::new("mod+p"));
    let seqs: Vec<_> = km
        .bindings_for_action("palette")
        .map(|b| b.sequence().to_string())
        .collect();
    assert_eq!(seqs, vec!["mod+p"]);
    km.replace_action_bindings("palette", KeyBindings::new("none"));
    assert_eq!(km.bindings_for_action("palette").count(), 0);
    assert_eq!(km.bindings_for_action("save").count(), 1);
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
fn chord_machine_backspace_pop_restores_exact_len_and_supports_no_timeout() {
    let mut machine = ChordMachine::new();
    let scope = PendingScope::default();

    assert_eq!(*machine.state(), ChordState::Idle);
    assert_eq!(machine.pending_len(), 0);
    assert!(
        machine
            .step(ChordEvent::Pop {
                now: 0.0,
                timeout_secs: 1.0,
            })
            .is_empty()
    );

    // Buffer 3 strokes: len 1 exact, len 2 exact, len 3 not exact.
    for (ch, spec, exact, now) in [
        ('g', "g", true, 1.0),
        ('c', "c", true, 1.1),
        ('w', "w", false, 1.2),
    ] {
        machine.step(ChordEvent::Buffer {
            key: buffered(plain(ch), spec),
            has_exact_match: exact,
            scope: scope.clone(),
            now,
            timeout_secs: 1.0,
        });
    }
    let before_pop = machine.pending_attempt().unwrap();
    assert_eq!(machine.pending_last_exact_len(), Some(2));
    assert_eq!(machine.pending_chords().count(), 3);

    // Pop 'w' -> [g, c], exact_len stays 2, fresh attempt minted, deadline refreshed.
    let p1: Vec<_> = machine
        .step(ChordEvent::Pop {
            now: 1.5,
            timeout_secs: 0.5,
        })
        .into_iter()
        .collect();
    assert_eq!(
        p1,
        vec![ChordEffect::WakeAt(2.0), ChordEffect::PendingChanged]
    );
    assert_eq!(machine.pending_sequence().unwrap().to_string(), "g c");
    assert_eq!(machine.pending_last_exact_len(), Some(2));
    assert_ne!(before_pop, machine.pending_attempt().unwrap());
    assert!(
        machine
            .step(ChordEvent::Due {
                attempt: before_pop,
                now: 5.0,
                scope_matches: true,
            })
            .is_empty()
    );

    // Pop 'c' -> [g], exact_len drops cleanly from Some(2) back to Some(1).
    let p2: Vec<_> = machine
        .step(ChordEvent::Pop {
            now: 1.6,
            timeout_secs: 0.5,
        })
        .into_iter()
        .collect();
    assert_eq!(
        p2,
        vec![ChordEffect::WakeAt(2.1), ChordEffect::PendingChanged]
    );
    assert_eq!(machine.pending_sequence().unwrap().to_string(), "g");
    assert_eq!(machine.pending_last_exact_len(), Some(1));

    // Pop final stroke -> Idle with PendingChanged only (no WakeAt).
    let p3: Vec<_> = machine
        .step(ChordEvent::Pop {
            now: 1.7,
            timeout_secs: 0.5,
        })
        .into_iter()
        .collect();
    assert_eq!(p3, vec![ChordEffect::PendingChanged]);
    assert!(!machine.is_pending());
    assert_eq!(machine.pending_deadline(), None);
    assert_eq!(machine.pending_last_exact_len(), None);

    // No-timeout mode (`f64::INFINITY`) emits no WakeAt, never expires, and trims exact_len to None.
    machine.step(ChordEvent::Buffer {
        key: buffered(ctrl('k'), "ctrl+k"),
        has_exact_match: false,
        scope: scope.clone(),
        now: 2.0,
        timeout_secs: f64::INFINITY,
    });
    assert_eq!(machine.pending_deadline(), None);
    let b2: Vec<_> = machine
        .step(ChordEvent::Buffer {
            key: buffered(ctrl('w'), "ctrl+w"),
            has_exact_match: true,
            scope,
            now: 2.1,
            timeout_secs: f64::INFINITY,
        })
        .into_iter()
        .collect();
    assert_eq!(b2, vec![ChordEffect::PendingChanged]);
    let inf_attempt = machine.pending_attempt().unwrap();
    assert!(
        machine
            .step(ChordEvent::Due {
                attempt: inf_attempt,
                now: 99_999.0,
                scope_matches: true,
            })
            .is_empty()
    );
    let pop_inf: Vec<_> = machine
        .step(ChordEvent::Pop {
            now: 2.2,
            timeout_secs: f64::INFINITY,
        })
        .into_iter()
        .collect();
    assert_eq!(pop_inf, vec![ChordEffect::PendingChanged]);
    assert_eq!(machine.pending_last_exact_len(), None);
    assert!(
        machine.pending_keys()[0]
            .as_stroke()
            .matches(&Chord::parse("ctrl+k").unwrap(), KeyPlatform::Linux)
    );
}

#[test]
fn continuations_deduplicates_respects_unbind_depth_precedence_and_has_more() {
    let root = KeyContext::new().with_tag("Workspace");
    let editor = KeyContext::new().with_tag("Editor");
    let resolved = KeyContext::resolve([&editor, &root]);
    let chain = [&root, &editor];

    let km = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind_when("ctrl+k ctrl+c", "Editor", "editor.comment")
        .bind_when("ctrl+k ctrl+c", "Workspace", "workspace.comment") // registered later, shallower depth
        .bind("ctrl+k ctrl+u", "uncomment")
        .bind("ctrl+k ctrl+w", "window.close")
        .bind("ctrl+k ctrl+w ctrl+s", "window.save_all")
        .bind("ctrl+k ctrl+x", "removed.cmd")
        .unbind("ctrl+k ctrl+x")
        .bind_when("ctrl+k ctrl+t", "Terminal", "terminal.only")
        .bind("ctrl+k ctrl+p ctrl+a", "nested.only");

    assert!(km.continuations(&[], &resolved).is_empty());

    let k = Chord::parse("ctrl+k").unwrap();
    let hints = km.continuations_in(&[k], &resolved, &chain);
    assert_eq!(
        hints,
        vec![
            ChordContinuation {
                chord: Chord::parse("ctrl+c").unwrap(),
                action: Some("editor.comment"),
                has_more: false,
            },
            ChordContinuation {
                chord: Chord::parse("ctrl+u").unwrap(),
                action: Some("uncomment"),
                has_more: false,
            },
            ChordContinuation {
                chord: Chord::parse("ctrl+w").unwrap(),
                action: Some("window.close"),
                has_more: true,
            },
            ChordContinuation {
                chord: Chord::parse("ctrl+p").unwrap(),
                action: None,
                has_more: true,
            },
        ]
    );

    // `pending_continuations_in` reads directly from `ChordMachine` without prefix allocation.
    let mut machine = ChordMachine::new();
    assert!(km.pending_continuations(&machine, &resolved).is_empty());
    machine.step(ChordEvent::Buffer {
        key: buffered(ctrl('k'), "ctrl+k"),
        has_exact_match: false,
        scope: PendingScope::default(),
        now: 0.0,
        timeout_secs: f64::INFINITY,
    });
    assert_eq!(
        km.pending_continuations_in(&machine, &resolved, &chain),
        hints
    );

    // Deeper prefix `[ctrl+k, ctrl+w]`.
    let w = Chord::parse("ctrl+w").unwrap();
    assert_eq!(
        km.continuations(&[k, w], &resolved),
        vec![ChordContinuation {
            chord: Chord::parse("ctrl+s").unwrap(),
            action: Some("window.save_all"),
            has_more: false,
        }]
    );

    // Unbinding the longer branch clears `has_more` while keeping the shorter action.
    let trimmed = km.clone().unbind("ctrl+k ctrl+w ctrl+s");
    let w_hint = trimmed
        .continuations(&[k], &resolved)
        .into_iter()
        .find(|h| h.chord.same_keys(&w, KeyPlatform::Linux))
        .unwrap();
    assert_eq!(w_hint.action, Some("window.close"));
    assert!(!w_hint.has_more);

    // Same-key deduplication: `mod+k mod+u` folds onto `ctrl+k ctrl+u` on Linux, not on macOS.
    let dedup = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind("ctrl+k ctrl+u", "first")
        .bind("mod+k mod+u", "override");
    assert_eq!(
        dedup.continuations(&[k], &resolved),
        vec![ChordContinuation {
            chord: Chord::parse("mod+u").unwrap(),
            action: Some("override"),
            has_more: false,
        }]
    );
    let mac = dedup.platform(KeyPlatform::Mac);
    assert_eq!(
        mac.continuations(&[Chord::parse("mod+k").unwrap()], &resolved),
        vec![ChordContinuation {
            chord: Chord::parse("mod+u").unwrap(),
            action: Some("override"),
            has_more: false,
        }]
    );
}

#[test]
fn detect_conflicts_catches_exact_and_prefix_clashes() {
    let short = KeySequence::new("mod+k");
    let long = KeySequence::new("ctrl+k ctrl+c");
    assert!(short.clashes_with(&long, KeyPlatform::Linux));
    assert!(long.clashes_with(&short, KeyPlatform::Linux));
    assert!(long.starts_with(short.chords(), KeyPlatform::Linux));
    assert!(!short.starts_with(long.chords(), KeyPlatform::Linux));
    assert!(!short.clashes_with(&long, KeyPlatform::Mac));

    assert!(
        KeyBindings::new("mod+p, mod+k")
            .clashes_with(&KeyBindings::new("ctrl+k ctrl+c"), KeyPlatform::Windows)
    );
    assert!(
        !KeyBindings::new("mod+p, mod+k")
            .clashes_with(&KeyBindings::new("ctrl+k ctrl+c"), KeyPlatform::Mac)
    );

    let km = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind("ctrl+k", "kill")
        .bind("ctrl+k ctrl+c", "comment")
        .bind("g c c", "gcc")
        .bind("g", "goto")
        .bind("mod+s", "save_mod")
        .bind("ctrl+s", "save_ctrl");
    let conflicts = km.detect_conflicts();
    assert_eq!(
        conflicts,
        vec![
            KeyConflict {
                first: 0,
                second: 1,
                kind: KeyConflictKind::PrefixOfSecond
            },
            KeyConflict {
                first: 2,
                second: 3,
                kind: KeyConflictKind::PrefixOfFirst
            },
            KeyConflict {
                first: 4,
                second: 5,
                kind: KeyConflictKind::Exact
            },
        ]
    );
    assert!(conflicts[0].is_prefix());
    assert!(conflicts[1].is_prefix());
    assert!(!conflicts[2].is_prefix());
    assert_eq!(km.detect_conflicts_on(KeyPlatform::Mac).len(), 2);

    // Unconditional unbind suppresses earlier unconditional binding.
    let unbound = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind("ctrl+k", "kill")
        .unbind("ctrl+k")
        .bind("ctrl+k ctrl+c", "comment");
    assert!(unbound.detect_conflicts().is_empty());

    // Same-priority unconditional unbind does NOT beat a conditional `when` binding.
    let editor = KeyContext::new().with_tag("Editor");
    let cond = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind_when("ctrl+k", "Editor", "kill")
        .unbind("ctrl+k")
        .bind_when("ctrl+k ctrl+c", "Editor", "comment");
    assert_eq!(cond.detect_conflicts().len(), 1);
    assert_eq!(cond.detect_conflicts_in(&editor).len(), 1);

    // Matching-predicate unbind clears the conflict in both checks.
    let cond_unbound = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind_when("ctrl+k", "Editor", "kill")
        .unbind_when("ctrl+k", "Editor")
        .bind_when("ctrl+k ctrl+c", "Editor", "comment");
    assert!(cond_unbound.detect_conflicts().is_empty());
    assert!(cond_unbound.detect_conflicts_in(&editor).is_empty());

    // Context-scoped detection ignores inactive predicates and respects disjoint platforms.
    let scoped = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind_when("ctrl+k", "Editor", "ed.kill")
        .bind_when("ctrl+k ctrl+c", "Terminal", "term.comment");
    assert!(scoped.detect_conflicts_in(&editor).is_empty());
    assert_eq!(
        scoped
            .detect_conflicts_in(&editor.clone().with_tag("Terminal"))
            .len(),
        1
    );

    let disjoint = Keymap::new()
        .platform(KeyPlatform::Mac)
        .with_binding(KeyBinding::new(KeySequence::new("ctrl+k"), "mac").platform(KeyPlatform::Mac))
        .with_binding(
            KeyBinding::new(KeySequence::new("ctrl+k ctrl+c"), "win")
                .platform(KeyPlatform::Windows),
        );
    assert!(disjoint.detect_conflicts().is_empty());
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
            suppress(true)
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
fn ctrl_char_folding_matches_c0_control_letters_cross_platform() {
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
