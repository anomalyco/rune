//! Tests for `ChordMachine` (`Pop`, deadline sanitization, `MAX_PENDING_STROKES`), stroke-aware
//! `continuations()`, conflict detection, scope-preserving `replace_action_bindings`, and
//! `shortcut_label` primary-alternative ordering.

use super::{
    BufferedKey, ChordContinuation, ChordEffect, ChordEvent, ChordMachine, ChordState,
    DEFAULT_CHORD_TIMEOUT_SECS, KeyBinding, KeyBindings, KeyConflict, KeyConflictKind, KeyContext,
    KeyPredicate, KeySequence, Keymap, MAX_PENDING_STROKES, PendingScope,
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
fn chord_machine_backspace_pop_restores_exact_len_and_supports_no_timeout() {
    let mut machine = ChordMachine::new();
    let scope = PendingScope::default();

    assert_eq!(*machine.state(), ChordState::Idle);
    assert_eq!(machine.pending_len(), 0);
    assert!(
        machine
            .step(ChordEvent::Pop {
                now: 0.0,
                timeout_secs: 1.0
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

    // Explicit +INFINITY enters no-timeout mode, omits WakeAt, never expires, trims exact_len.
    machine.step(ChordEvent::Buffer {
        key: buffered(ctrl('k'), "ctrl+k"),
        has_exact_match: false,
        scope: scope.clone(),
        now: 2.0,
        timeout_secs: f64::INFINITY,
    });
    assert_eq!(machine.pending_deadline(), None);
    assert_eq!(machine, machine);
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
fn chord_machine_sanitizes_non_finite_and_non_positive_deadlines_with_reflexive_eq() {
    let scope = PendingScope::default();
    let expected = 10.0 + DEFAULT_CHORD_TIMEOUT_SECS;

    // NaN, -inf, 0.0, -0.0, and negative timeout_secs all fall back to DEFAULT_CHORD_TIMEOUT_SECS.
    for bad_timeout in [f64::NAN, f64::NEG_INFINITY, 0.0, -0.0, -1.0] {
        let mut m = ChordMachine::new();
        let e1: Vec<_> = m
            .step(ChordEvent::Buffer {
                key: buffered(plain('g'), "g"),
                has_exact_match: false,
                scope: scope.clone(),
                now: 10.0,
                timeout_secs: bad_timeout,
            })
            .into_iter()
            .collect();
        assert_eq!(
            e1,
            vec![ChordEffect::WakeAt(expected), ChordEffect::PendingChanged]
        );
        assert_eq!(m.pending_deadline(), Some(expected));
        assert_eq!(
            m, m,
            "reflexivity broken for Idle+Buffer timeout={bad_timeout}"
        );

        let e2: Vec<_> = m
            .step(ChordEvent::Buffer {
                key: buffered(plain('c'), "c"),
                has_exact_match: false,
                scope: scope.clone(),
                now: 10.0,
                timeout_secs: bad_timeout,
            })
            .into_iter()
            .collect();
        assert_eq!(
            e2,
            vec![ChordEffect::WakeAt(expected), ChordEffect::PendingChanged]
        );
        assert_eq!(
            m, m,
            "reflexivity broken for Pending+Buffer timeout={bad_timeout}"
        );

        let e3: Vec<_> = m
            .step(ChordEvent::Pop {
                now: 10.0,
                timeout_secs: bad_timeout,
            })
            .into_iter()
            .collect();
        assert_eq!(
            e3,
            vec![ChordEffect::WakeAt(expected), ChordEffect::PendingChanged]
        );
        assert_eq!(
            m, m,
            "reflexivity broken for Pending+Pop timeout={bad_timeout}"
        );
    }

    // Non-finite `now` normalizes to 0.0 for finite timeouts and keeps +inf for no-timeout.
    for bad_now in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut m = ChordMachine::new();
        let evs: Vec<_> = m
            .step(ChordEvent::Buffer {
                key: buffered(plain('g'), "g"),
                has_exact_match: false,
                scope: scope.clone(),
                now: bad_now,
                timeout_secs: 0.5,
            })
            .into_iter()
            .collect();
        assert_eq!(
            evs,
            vec![ChordEffect::WakeAt(0.5), ChordEffect::PendingChanged]
        );
        assert_eq!(m.pending_deadline(), Some(0.5));
        assert_eq!(m, m, "reflexivity broken for now={bad_now}");

        let mut inf_m = ChordMachine::new();
        let inf_evs: Vec<_> = inf_m
            .step(ChordEvent::Buffer {
                key: buffered(plain('g'), "g"),
                has_exact_match: false,
                scope: scope.clone(),
                now: bad_now,
                timeout_secs: f64::INFINITY,
            })
            .into_iter()
            .collect();
        assert_eq!(inf_evs, vec![ChordEffect::PendingChanged]);
        assert_eq!(inf_m.pending_deadline(), None);
        assert_eq!(
            inf_m, inf_m,
            "reflexivity broken for inf timeout with now={bad_now}"
        );
    }

    // Finite addition overflow clamps to f64::MAX instead of silently entering no-timeout mode.
    let mut overflow = ChordMachine::new();
    let ov: Vec<_> = overflow
        .step(ChordEvent::Buffer {
            key: buffered(plain('g'), "g"),
            has_exact_match: false,
            scope,
            now: f64::MAX,
            timeout_secs: f64::MAX,
        })
        .into_iter()
        .collect();
    assert_eq!(
        ov,
        vec![ChordEffect::WakeAt(f64::MAX), ChordEffect::PendingChanged]
    );
    assert_eq!(overflow.pending_deadline(), Some(f64::MAX));
    assert_eq!(overflow, overflow);

    // `Due` with NaN clock never falsely expires a pending deadline.
    let attempt = overflow.pending_attempt().unwrap();
    assert!(
        overflow
            .step(ChordEvent::Due {
                attempt,
                now: f64::NAN,
                scope_matches: true,
            })
            .is_empty()
    );
    assert!(overflow.is_pending());
}

#[test]
fn chord_machine_bounds_pending_buffer_at_max_pending_strokes() {
    let mut machine = ChordMachine::new();
    let scope = PendingScope::default();

    for i in 0..MAX_PENDING_STROKES {
        let effects: Vec<_> = machine
            .step(ChordEvent::Buffer {
                key: buffered(plain('g'), "g"),
                has_exact_match: true,
                scope: scope.clone(),
                now: i as f64,
                timeout_secs: f64::INFINITY,
            })
            .into_iter()
            .collect();
        assert_eq!(effects, vec![ChordEffect::PendingChanged]);
        assert_eq!(machine.pending_len(), i + 1);
    }
    let full_attempt = machine.pending_attempt().unwrap();
    assert_eq!(machine.pending_last_exact_len(), Some(MAX_PENDING_STROKES));

    // One more stroke overflows the cap and resets cleanly to Idle without Flush.
    let overflow: Vec<_> = machine
        .step(ChordEvent::Buffer {
            key: buffered(plain('g'), "g"),
            has_exact_match: false,
            scope: scope.clone(),
            now: 100.0,
            timeout_secs: f64::INFINITY,
        })
        .into_iter()
        .collect();
    assert_eq!(overflow, vec![ChordEffect::PendingChanged]);
    assert!(!machine.is_pending());
    assert_eq!(machine.pending_len(), 0);
    assert_eq!(machine.pending_last_exact_len(), None);

    // Stale attempt from before overflow is ignored, and a fresh sequence can start cleanly.
    assert!(
        machine
            .step(ChordEvent::Due {
                attempt: full_attempt,
                now: 200.0,
                scope_matches: true,
            })
            .is_empty()
    );
    machine.step(ChordEvent::Buffer {
        key: buffered(ctrl('k'), "ctrl+k"),
        has_exact_match: false,
        scope,
        now: 101.0,
        timeout_secs: 1.0,
    });
    assert_eq!(machine.pending_len(), 1);
}

#[test]
fn continuations_supports_depth_precedence_unbind_and_stroke_matching() {
    let root = KeyContext::new().with_tag("Workspace");
    let editor = KeyContext::new().with_tag("Editor");
    let resolved = KeyContext::resolve([&editor, &root]);
    let chain = [&root, &editor];

    let km = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind_when("ctrl+k ctrl+c", "Editor", "editor.comment")
        .bind_when("ctrl+k ctrl+c", "Workspace", "workspace.comment")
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

    let w = Chord::parse("ctrl+w").unwrap();
    assert_eq!(
        km.continuations(&[k, w], &resolved),
        vec![ChordContinuation {
            chord: Chord::parse("ctrl+s").unwrap(),
            action: Some("window.save_all"),
            has_more: false,
        }]
    );

    let trimmed = km.unbind("ctrl+k ctrl+w ctrl+s");
    let w_hint = trimmed
        .continuations(&[k], &resolved)
        .into_iter()
        .find(|h| h.chord.same_keys(&w, KeyPlatform::Linux))
        .unwrap();
    assert_eq!(w_hint.action, Some("window.close"));
    assert!(!w_hint.has_more);

    // `pending_continuations` matches the full buffered stroke (`KeyEvent` + `key_base`), so
    // `Ctrl+Shift+=` (typed `+`, base `=`) surfaces continuations for both `ctrl+plus` and `ctrl+shift+=`.
    let ambig = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind("ctrl+plus a", "zoom.a")
        .bind("ctrl+shift+= b", "zoom.b");
    let mut ambig_machine = ChordMachine::new();
    ambig_machine.step(ChordEvent::Buffer {
        key: BufferedKey {
            ev: KeyEvent {
                key: Key::Command('+'),
                mods: Mods {
                    ctrl: true,
                    shift: true,
                    ..Mods::default()
                },
            },
            physical_key: None,
            key_base: Some('='),
            key_modifier_state: KeyModifierState::default(),
            key_fallback: None,
            chord: Chord::parse("ctrl+plus").unwrap(),
        },
        has_exact_match: false,
        scope: PendingScope::default(),
        now: 0.0,
        timeout_secs: f64::INFINITY,
    });
    assert_eq!(
        ambig.pending_continuations(&ambig_machine, &KeyContext::new()),
        vec![
            ChordContinuation {
                chord: Chord::parse("a").unwrap(),
                action: Some("zoom.a"),
                has_more: false,
            },
            ChordContinuation {
                chord: Chord::parse("b").unwrap(),
                action: Some("zoom.b"),
                has_more: false,
            },
        ]
    );

    // Deduplication across `mod` and `ctrl` on Linux vs distinction on macOS.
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
fn detect_conflicts_excludes_same_action_exact_aliases_and_keeps_prefix_clashes() {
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

    // Same-action exact aliases (`mod+enter, ctrl+enter`) do NOT self-conflict on Windows/Linux.
    let alias = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind_alternatives("mod+enter, ctrl+enter", "prompt.submit");
    assert!(alias.detect_conflicts().is_empty());
    assert!(alias.detect_conflicts_on(KeyPlatform::Windows).is_empty());
    assert!(alias.detect_conflicts_in(&KeyContext::new()).is_empty());

    // Strict prefix clash on the SAME action is still reported.
    let same_prefix = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind_alternatives("ctrl+k, ctrl+k ctrl+c", "same.action");
    assert_eq!(
        same_prefix.detect_conflicts(),
        vec![KeyConflict {
            first: 0,
            second: 1,
            kind: KeyConflictKind::PrefixOfSecond,
        }]
    );

    // Cross-action Exact, PrefixOfSecond, and PrefixOfFirst.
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

    // Explicit unbinds suppress conflicts respecting precedence.
    let unbound = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind("ctrl+k", "kill")
        .unbind("ctrl+k")
        .bind("ctrl+k ctrl+c", "comment");
    assert!(unbound.detect_conflicts().is_empty());

    let editor = KeyContext::new().with_tag("Editor");
    let cond = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind_when("ctrl+k", "Editor", "kill")
        .unbind("ctrl+k")
        .bind_when("ctrl+k ctrl+c", "Editor", "comment");
    assert_eq!(cond.detect_conflicts().len(), 1);
    assert_eq!(cond.detect_conflicts_in(&editor).len(), 1);

    let cond_unbound = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind_when("ctrl+k", "Editor", "kill")
        .unbind_when("ctrl+k", "Editor")
        .bind_when("ctrl+k ctrl+c", "Editor", "comment");
    assert!(cond_unbound.detect_conflicts().is_empty());
    assert!(cond_unbound.detect_conflicts_in(&editor).is_empty());

    let scoped = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind_when("ctrl+k", "Editor", "ed.kill")
        .bind_when("ctrl+k ctrl+c", "Terminal", "term.comment");
    assert!(scoped.detect_conflicts_in(&editor).is_empty());
    assert_eq!(
        scoped
            .detect_conflicts_in(&editor.with_tag("Terminal"))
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
fn replace_action_bindings_preserves_scope_and_shortcut_label_prefers_first_alternative() {
    let empty = KeyContext::new();
    let editor = KeyContext::new().with_tag("Editor");

    // Primary alternative (`mod+k`) wins `shortcut_label` over later alternatives in the same group.
    let km = Keymap::new()
        .platform(KeyPlatform::Mac)
        .bind_alternatives("mod+k, mod+shift+p, mod+alt+p", "palette");
    assert_eq!(km.shortcut_label("palette", &empty).as_deref(), Some("⌘K"));

    // Shadowing the first alternative falls back to the second, then the third.
    let shadowed_first = km.clone().unbind("mod+k");
    assert_eq!(
        shadowed_first.shortcut_label("palette", &empty).as_deref(),
        Some("⇧⌘P")
    );
    let shadowed_two = shadowed_first.unbind("mod+shift+p");
    assert_eq!(
        shadowed_two.shortcut_label("palette", &empty).as_deref(),
        Some("⌥⌘P")
    );

    // A later `bind_alternatives` batch overrides the earlier batch while picking its own first item.
    let overridden = km.bind_alternatives("mod+p, mod+o", "palette");
    assert_eq!(
        overridden.shortcut_label("palette", &empty).as_deref(),
        Some("⌘P")
    );

    // Separate `.bind` calls keep later-wins override semantics.
    let separate = Keymap::new()
        .platform(KeyPlatform::Linux)
        .bind("ctrl+k", "palette")
        .bind("ctrl+p", "palette");
    assert_eq!(
        separate.shortcut_label("palette", &empty).as_deref(),
        Some("Ctrl+P")
    );

    // `replace_action_bindings` preserves `when`, `platform`, and `priority` (never leaks globally).
    let mut scoped = Keymap::new()
        .platform(KeyPlatform::Linux)
        .with_binding(
            KeyBinding::new(KeySequence::new("mod+s"), "editor.save")
                .when(KeyPredicate::new("Editor"))
                .platform(KeyPlatform::Linux)
                .priority(5),
        )
        .bind("mod+q", "app.quit");
    scoped.replace_action_bindings("editor.save", KeyBindings::new("mod+shift+s, mod+alt+s"));
    let replaced: Vec<_> = scoped.bindings_for_action("editor.save").collect();
    assert_eq!(replaced.len(), 2);
    for b in &replaced {
        assert_eq!(
            b.predicate().map(ToString::to_string).as_deref(),
            Some("Editor")
        );
        assert_eq!(b.target_platform(), Some(KeyPlatform::Linux));
        assert_eq!(b.priority_value(), 5);
    }
    assert_eq!(scoped.shortcut_label("editor.save", &empty), None);
    assert_eq!(
        scoped.shortcut_label("editor.save", &editor).as_deref(),
        Some("Ctrl+Shift+S")
    );

    // `replace_action_bindings_with` lets callers replace scope metadata explicitly.
    scoped.replace_action_bindings_with("editor.save", KeyBindings::new("mod+w, mod+e"), |b| {
        b.when(KeyPredicate::new("Terminal")).priority(2)
    });
    assert_eq!(scoped.shortcut_label("editor.save", &editor), None);
    assert_eq!(
        scoped
            .shortcut_label("editor.save", &KeyContext::new().with_tag("Terminal"))
            .as_deref(),
        Some("Ctrl+W")
    );

    // Replacing with `"none"` removes every binding for the action while leaving others intact.
    scoped.replace_action_bindings("editor.save", KeyBindings::new("none"));
    assert_eq!(scoped.bindings_for_action("editor.save").count(), 0);
    assert_eq!(scoped.bindings_for_action("app.quit").count(), 1);
}
