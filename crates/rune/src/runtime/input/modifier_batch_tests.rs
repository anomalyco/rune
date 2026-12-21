//! Regression tests for causal queue-order modifier snapshots across same-frame input batches
//! (issue #5895): later `PhysicalInput::Modifiers`, `PhysicalInput::FocusLost`, or
//! `Runtime::set_key_modifier_state` transitions must not clobber earlier queued events.

use crate::{
    App, AppSpec, Chord, ClipboardContent, Cx, Drag, El, Env, Key, KeyEvent, KeyModifierState,
    KeyPlatform, Modifier, Mods, Phase, PhysicalInput, PhysicalKeyCode, Runtime, TextEdit,
    TextStyle, Tx, col, el, text_input,
};

#[test]
fn set_key_modifier_state_transitions_preserve_causal_order_for_queued_keys() {
    #[derive(Default)]
    struct Seen {
        keys: Vec<(Key, Mods, KeyModifierState, bool)>,
    }
    fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
        el().size(120.0, 80.0)
    }
    let mut rt = Runtime::new(Seen::default(), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, tx| {
        let matched = Chord::parse("hyper+k")
            .unwrap()
            .matches_tx_on(ev, tx, KeyPlatform::Linux);
        s.keys.push((ev.key.clone(), tx.mods(), tx.key_modifier_state(), matched));
        true
    });
    rt.frame(0.0);

    // 1. Hyper pressed -> 'k' -> Hyper released in a single frame batch.
    let hyper = KeyModifierState::default().with_hyper(true);
    rt.set_key_modifier_state(hyper);
    rt.key(KeyEvent { key: Key::Text("k".into()), mods: Mods::default() });
    rt.set_key_modifier_state(KeyModifierState::default());
    assert!(!rt.key_modifier_state().hyper(), "live state updates immediately for later queries");
    rt.frame(0.0);

    assert_eq!(rt.state.keys.len(), 1);
    assert_eq!(rt.state.keys[0].0, Key::Text("k".into()));
    assert_eq!(rt.state.keys[0].2, hyper, "queued key must see arrival-time hyper=true");
    assert!(rt.state.keys[0].3, "hyper+k chord must match via arrival-time KeyModifierState");
    assert_eq!(rt.key_modifier_state(), KeyModifierState::default());

    // 2. Plain 'a' -> Hyper pressed -> FocusLost in one batch: earlier 'a' sees hyper=false,
    //    FocusLost clears hyper while preserving CapsLock.
    rt.state.keys.clear();
    let caps = KeyModifierState::default().with_caps_lock(true);
    rt.set_key_modifier_state(caps);
    rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
    rt.set_key_modifier_state(caps.with_hyper(true));
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);

    assert_eq!(rt.state.keys.len(), 1);
    assert_eq!(rt.state.keys[0].0, Key::Text("a".into()));
    assert_eq!(rt.state.keys[0].2, caps, "earlier key must not see later hyper=true");
    assert_eq!(rt.key_modifier_state(), caps, "FocusLost clears hyper while keeping caps_lock");
}

#[test]
fn same_batch_modifiers_preserve_causal_order_for_pointer_wheel_and_on_modifiers() {
    #[derive(Default)]
    struct Seen {
        presses: Vec<Mods>,
        drags: Vec<(Phase, Mods, Mods)>,
        wheels: Vec<Mods>,
        on_mods: Vec<Mods>,
    }
    fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
        el().key("target")
            .size(160.0, 120.0)
            .on_press(|s: &mut Seen, tx: &mut Tx| s.presses.push(tx.mods()))
            .on_drag(|s: &mut Seen, d: &mut Drag, tx| s.drags.push((d.phase, d.press_mods(), tx.mods())))
            .on_wheel(|s: &mut Seen, _, tx| {
                s.wheels.push(tx.mods());
                true
            })
    }

    let shift = Mods { shift: true, ..Mods::default() };
    let alt = Mods { alt: true, ..Mods::default() };
    let mut rt = Runtime::new(Seen::default(), view, (160.0, 120.0), Env::new(true, 1.0));
    rt.hooks.on_mods = Some(|s, mods, _| s.on_mods.push(mods));
    rt.frame(0.0);

    // Shift pressed -> pointer_down -> pointer_up -> Shift released -> Alt pressed -> wheel -> Alt released.
    rt.physical_input(PhysicalInput::Modifiers(shift));
    rt.pointer_down(40.0, 40.0);
    rt.pointer_up(40.0, 40.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.physical_input(PhysicalInput::Modifiers(alt));
    rt.wheel_xy(40.0, 40.0, 0.0, -24.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(0.0);

    assert_eq!(rt.state.presses, [shift], "queued press sees Shift held at arrival");
    assert_eq!(
        rt.state.drags,
        [(Phase::Down, shift, shift), (Phase::Up, shift, shift)],
        "queued drag down/up before release both see Shift"
    );
    assert_eq!(rt.state.wheels, [alt], "queued wheel sees Alt held at arrival");
    assert_eq!(
        rt.state.on_mods,
        [shift, Mods::default(), alt, Mods::default()],
        "App::on_modifiers hears every transition in causal queue order"
    );
    assert_eq!(rt.kbd.held_mods, Mods::default());
}

#[test]
fn multi_transition_burst_delivers_exact_arrival_modifiers_to_every_key() {
    #[derive(Default)]
    struct Seen(Vec<(String, Mods, KeyModifierState)>);
    fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
        el().size(100.0, 100.0)
    }

    let mut rt = Runtime::new(Seen::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, tx| {
        if let Key::Text(t) = &ev.key {
            s.0.push((t.clone(), tx.mods(), tx.key_modifier_state()));
        }
        true
    });
    rt.frame(0.0);

    let shift = Mods { shift: true, ..Mods::default() };
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let hyper = KeyModifierState::default().with_hyper(true);
    let xkb_meta = KeyModifierState::default().with_xkb_meta(true);

    rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
    rt.physical_input(PhysicalInput::Modifiers(shift));
    rt.set_key_modifier_state(hyper);
    rt.key(KeyEvent { key: Key::Text("b".into()), mods: shift });
    rt.physical_input(PhysicalInput::Modifiers(ctrl));
    rt.set_key_modifier_state(xkb_meta);
    rt.key(KeyEvent { key: Key::Text("c".into()), mods: ctrl });
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.set_key_modifier_state(KeyModifierState::default());
    rt.key(KeyEvent { key: Key::Text("d".into()), mods: Mods::default() });
    rt.frame(0.0);

    assert_eq!(
        rt.state.0,
        [
            ("a".into(), Mods::default(), KeyModifierState::default()),
            ("b".into(), shift, hyper),
            ("c".into(), ctrl, xkb_meta),
            ("d".into(), Mods::default(), KeyModifierState::default()),
        ]
    );
}

#[test]
fn paste_buffered_key_keeps_arrival_modifiers_after_later_release() {
    #[derive(Default)]
    struct Seen {
        edit: TextEdit,
        keys: Vec<(Key, KeyModifierState)>,
    }
    fn view(s: &Seen, _: &mut Cx<Seen>) -> El {
        col().size(200.0, 80.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .single_line()
                .key("field")
                .size(180.0, 32.0)
                .on_edit(|s: &mut Seen| &mut s.edit),
        )
    }

    let mut rt = Runtime::new(Seen::default(), view, (200.0, 80.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, tx| {
        s.keys.push((ev.key.clone(), tx.key_modifier_state()));
        true
    });
    rt.frame(0.0);

    let (x, y) = rt.find("field").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);

    // Start an async clipboard paste, then buffer a Hyper+k press behind it.
    let cmd = Mods { cmd: true, ..Mods::default() };
    rt.key(KeyEvent { key: Key::Command('v'), mods: cmd });
    let hyper = KeyModifierState::default().with_hyper(true);
    rt.set_key_modifier_state(hyper);
    rt.key(KeyEvent { key: Key::Text("k".into()), mods: Mods::default() });
    rt.frame(0.0);

    let req = rt.edit.paste_queue.pop_outbound().expect("paste request queued");
    // Release Hyper while the paste is still in flight, then resolve the paste.
    rt.set_key_modifier_state(KeyModifierState::default());
    assert!(rt.paste_result_queued(req.id, Some(ClipboardContent::new("hi"))));
    rt.frame(0.0);

    assert_eq!(rt.state.edit.text, "hi", "Hyper+k must not insert text into the field");
    assert_eq!(
        rt.state.keys,
        [(Key::Text("k".into()), hyper)],
        "buffered key keeps arrival-time hyper=true across paste resolution"
    );
    assert_eq!(rt.key_modifier_state(), KeyModifierState::default());
}

#[test]
fn pointer_lock_motion_does_not_coalesce_across_modifier_state_changes() {
    #[derive(Default)]
    struct Seen {
        motions: Vec<([f32; 2], KeyModifierState)>,
    }
    fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
        el().key("viewport")
            .size(160.0, 120.0)
            .pointer_lock(|s: &mut Seen, delta, tx| {
                s.motions.push((delta, tx.key_modifier_state()));
            })
    }

    let mut rt = Runtime::new(Seen::default(), view, (160.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_down(80.0, 60.0);
    rt.pointer_up(80.0, 60.0);
    rt.frame(0.0);
    assert!(rt.pointer_locked());

    let plain = KeyModifierState::default();
    let hyper = plain.with_hyper(true);

    // Motions before a modifier transition stay stamped under `plain`; motions after
    // `set_key_modifier_state(hyper)` must not coalesce into the pre-modifier action, but do
    // coalesce with each other under `hyper`.
    rt.pointer_motion(10.0, 2.0);
    rt.pointer_motion(4.0, 3.0);
    rt.set_key_modifier_state(hyper);
    rt.pointer_motion(5.0, -1.0);
    rt.pointer_motion(2.0, -4.0);
    rt.set_key_modifier_state(plain);
    rt.pointer_motion(1.0, 1.0);
    rt.frame(0.0);

    assert_eq!(
        rt.state.motions,
        [
            ([14.0, 5.0], plain),
            ([7.0, -5.0], hyper),
            ([1.0, 1.0], plain),
        ],
        "pointer_lock motion only coalesces within matching modifier snapshots"
    );
    assert_eq!(rt.key_modifier_state(), plain);

    // Toggling away and back to the exact same snapshot with no intervening actions still allows
    // coalescing with the matching stamped motion.
    rt.state.motions.clear();
    rt.pointer_motion(3.0, 1.0);
    rt.set_key_modifier_state(hyper);
    rt.set_key_modifier_state(plain);
    rt.pointer_motion(2.0, 4.0);
    rt.frame(0.0);

    assert_eq!(rt.state.motions, [([5.0, 5.0], plain)]);
}

#[test]
fn physical_key_input_with_modifier_routes_standalone_modifier_and_alt_graph_override() {
    #[derive(Default)]
    struct Seen {
        physical: Vec<PhysicalInput>,
        keys: Vec<(KeyEvent, Option<PhysicalKeyCode>, bool)>,
    }
    fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
        el().key("pane")
            .size(120.0, 80.0)
            .focusable(true)
            .on_physical_input(|s: &mut Seen, ev, _| {
                s.physical.push(ev.clone());
                false
            })
    }

    let key_ev = |key, pressed, mods| PhysicalInput::Key {
        key,
        mods,
        pressed,
        repeat: false,
        text: None,
        consumed_mods: Mods::default(),
    };

    let mut rt = Runtime::new(Seen::default(), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.set_modifier_keys(true);
    rt.on_key = Some(|s, ev, tx| {
        s.keys.push((ev.clone(), tx.physical_key(), tx.key_inferred()));
        true
    });
    rt.frame(0.0);
    let (x, y) = rt.find("pane").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);

    let recorded_keys = |events: &[PhysicalInput]| -> Vec<(PhysicalKeyCode, bool, Mods, bool)> {
        events
            .iter()
            .map(|ev| match ev {
                PhysicalInput::Key { key, pressed, mods, repeat, .. } => {
                    (*key, *pressed, *mods, *repeat)
                }
                other => panic!("expected PhysicalInput::Key, got {other:?}"),
            })
            .collect()
    };

    // Physical AltRight with layout-level Modifier::AltGraph override (key: None).
    assert!(rt.physical_key_input_with_modifier(
        key_ev(PhysicalKeyCode::AltRight, true, Mods::default()),
        None,
        None,
        Some(Modifier::AltGraph),
    ));
    rt.frame(0.0);
    assert!(rt.physical_key_input_with_modifier(
        key_ev(PhysicalKeyCode::AltRight, false, Mods::default()),
        None,
        None,
        Some(Modifier::AltGraph),
    ));
    rt.frame(0.0);

    assert_eq!(
        recorded_keys(&rt.state.physical),
        [
            (PhysicalKeyCode::AltRight, true, Mods::default(), false),
            (PhysicalKeyCode::AltRight, false, Mods::default(), false),
        ]
    );
    assert_eq!(
        rt.state.keys,
        [
            (
                KeyEvent {
                    key: Key::Modifier { modifier: Modifier::AltGraph, pressed: true },
                    mods: Mods::default(),
                },
                Some(PhysicalKeyCode::AltRight),
                false,
            ),
            (
                KeyEvent {
                    key: Key::Modifier { modifier: Modifier::AltGraph, pressed: false },
                    mods: Mods::default(),
                },
                Some(PhysicalKeyCode::AltRight),
                false,
            ),
        ],
        "AltRight with AltGraph override reaches on_key with physical_key and !key_inferred"
    );

    // Standalone physical modifier press/release without an override (ShiftLeft, key: None).
    rt.state.physical.clear();
    rt.state.keys.clear();
    let shift = Mods { shift: true, ..Mods::default() };
    assert!(rt.physical_key_input_with_modifier(
        key_ev(PhysicalKeyCode::ShiftLeft, true, Mods::default()),
        None,
        None,
        None,
    ));
    rt.frame(0.0);
    assert!(rt.physical_key_input_with_modifier(
        key_ev(PhysicalKeyCode::ShiftLeft, false, shift),
        None,
        None,
        None,
    ));
    rt.frame(0.0);

    assert_eq!(
        recorded_keys(&rt.state.physical),
        [
            (PhysicalKeyCode::ShiftLeft, true, Mods::default(), false),
            (PhysicalKeyCode::ShiftLeft, false, shift, false),
        ]
    );
    assert_eq!(
        rt.state.keys,
        [
            (
                KeyEvent {
                    key: Key::Modifier { modifier: Modifier::ShiftLeft, pressed: true },
                    mods: shift,
                },
                Some(PhysicalKeyCode::ShiftLeft),
                false,
            ),
            (
                KeyEvent {
                    key: Key::Modifier { modifier: Modifier::ShiftLeft, pressed: false },
                    mods: Mods::default(),
                },
                Some(PhysicalKeyCode::ShiftLeft),
                false,
            ),
        ]
    );
}

#[test]
fn physical_key_input_with_modifier_modifiers_observation_and_held_mods_snapshots() {
    #[derive(Default)]
    struct Seen {
        presses: Vec<Mods>,
        keys: Vec<(Key, bool, Option<PhysicalKeyCode>)>,
    }
    fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
        el().key("btn")
            .size(120.0, 80.0)
            .on_press(|s: &mut Seen, tx: &mut Tx| s.presses.push(tx.mods()))
    }

    let shift = Mods { shift: true, ..Mods::default() };
    let alt = Mods { alt: true, ..Mods::default() };

    let mut rt = Runtime::new(Seen::default(), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.set_modifier_keys(true);
    rt.on_key = Some(|s, ev, tx| {
        s.keys.push((ev.key.clone(), tx.key_inferred(), tx.physical_key()));
        true
    });
    rt.frame(0.0);
    assert!(!rt.needs_commit());
    assert_eq!(rt.held_mods(), Mods::default());

    // 1. Modifiers observation at rest without on_modifiers or active release: no frame needed,
    //    !needs_commit(), and held_mods updates immediately.
    assert!(
        !rt.physical_key_input_with_modifier(PhysicalInput::Modifiers(shift), None, None, None),
        "Modifiers observation at rest with no handler or release needs no frame"
    );
    assert!(!rt.needs_commit());
    assert_eq!(rt.held_mods(), shift);

    // 2. Queued press keeps arrival-time Shift snapshot when a later Modifiers(empty) arrives
    //    in the same batch, while live held_mods clears immediately.
    rt.pointer_down(40.0, 40.0);
    rt.pointer_up(40.0, 40.0);
    assert!(
        !rt.physical_key_input_with_modifier(
            PhysicalInput::Modifiers(Mods::default()),
            None,
            None,
            None,
        ),
        "queued observation behind existing input does not request a second frame"
    );
    assert_eq!(rt.held_mods(), Mods::default());
    rt.frame(0.0);
    assert_eq!(rt.state.presses, [shift]);
    assert_eq!(rt.held_mods(), Mods::default());

    // 3. Active modifier release via Modifiers returns true and delivers an inferred release.
    assert!(rt.physical_key_input_with_modifier(
        PhysicalInput::Key {
            key: PhysicalKeyCode::ShiftLeft,
            mods: Mods::default(),
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Mods::default(),
        },
        None,
        None,
        None,
    ));
    rt.frame(0.0);
    assert!(!rt.physical_key_input_with_modifier(PhysicalInput::Modifiers(shift), None, None, None));
    assert!(!rt.needs_commit());
    assert_eq!(rt.held_mods(), shift);
    assert!(
        rt.physical_key_input_with_modifier(
            PhysicalInput::Modifiers(Mods::default()),
            None,
            None,
            None,
        ),
        "Modifiers releasing an active modifier key requests a frame"
    );
    assert_eq!(rt.held_mods(), Mods::default());
    rt.frame(0.0);
    assert_eq!(
        rt.state.keys,
        [
            (
                Key::Modifier { modifier: Modifier::ShiftLeft, pressed: true },
                false,
                Some(PhysicalKeyCode::ShiftLeft),
            ),
            (
                Key::Modifier { modifier: Modifier::ShiftLeft, pressed: false },
                true,
                None,
            ),
        ]
    );

    // 4. App::on_modifiers consumes a Modifiers transition at rest: returns true, marks
    //    needs_commit(), and updates held_mods immediately.
    let spec = AppSpec::new("Mods", (120.0, 80.0), Vec::<Mods>::new, |_, _| {
        el().size(120.0, 80.0)
    });
    let mut app_rt = App::new(spec)
        .on_modifiers(|s, mods, _| s.push(mods))
        .headless_runtime((120.0, 80.0), Env::new(true, 1.0));
    app_rt.frame(0.0);
    assert!(!app_rt.needs_commit());
    assert!(
        app_rt.physical_key_input_with_modifier(PhysicalInput::Modifiers(alt), None, None, None),
        "App::on_modifiers consuming a transition requests a frame"
    );
    assert!(app_rt.needs_commit());
    assert_eq!(app_rt.held_mods(), alt);
    assert_eq!(app_rt.state, [alt]);
}

#[test]
fn physical_key_input_with_modifier_pairs_key_base_and_updates_held_mods_on_escape_drag() {
    #[derive(Default)]
    struct Seen {
        keys: Vec<(Key, Option<PhysicalKeyCode>, Option<char>, Mods)>,
        drag_phases: Vec<(Phase, bool)>,
    }
    fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
        el().key("tile")
            .size(120.0, 80.0)
            .on_drag(|s: &mut Seen, d: &mut Drag, _| {
                s.drag_phases.push((d.phase, d.cancelled()));
            })
    }

    let alt = Mods { alt: true, ..Mods::default() };
    let ctrl = Mods { ctrl: true, ..Mods::default() };

    let mut rt = Runtime::new(Seen::default(), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, tx| {
        s.keys.push((ev.key.clone(), tx.physical_key(), tx.key_base(), tx.mods()));
        true
    });
    rt.frame(0.0);

    // Paired logical KeyEvent + base: Some('e') + logical_modifier: None sets tx.key_base().
    assert!(rt.physical_key_input_with_modifier(
        PhysicalInput::Key {
            key: PhysicalKeyCode::KeyE,
            mods: alt,
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Mods::default(),
        },
        Some(KeyEvent { key: Key::Text("€".into()), mods: alt }),
        Some('e'),
        None,
    ));
    assert_eq!(rt.held_mods(), alt);
    rt.frame(0.0);
    assert_eq!(
        rt.state.keys,
        [(Key::Text("€".into()), Some(PhysicalKeyCode::KeyE), Some('e'), alt)]
    );

    // Escape short-circuiting cancel_drag_key still updates held_mods immediately.
    rt.pointer_down(40.0, 40.0);
    rt.pointer_move(60.0, 40.0);
    rt.frame(0.0);
    assert!(rt.pressing());
    assert!(rt.physical_key_input_with_modifier(
        PhysicalInput::Key {
            key: PhysicalKeyCode::Escape,
            mods: ctrl,
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Mods::default(),
        },
        Some(KeyEvent { key: Key::Escape, mods: ctrl }),
        None,
        None,
    ));
    assert_eq!(rt.held_mods(), ctrl, "held_mods updates even when cancel_drag_key short-circuits");
    rt.frame(0.0);
    assert!(!rt.pressing());
    assert_eq!(rt.state.drag_phases.last(), Some(&(Phase::Up, true)));
}

#[test]
fn seed_held_modifiers_releases_without_press_and_preserves_focus_lost_order() {
    type Seen = Vec<(Key, Mods, bool, Option<PhysicalKeyCode>)>;
    fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
        el().size(120.0, 80.0)
    }
    let none = Mods::default();
    let alt = Mods { alt: true, ..none };
    let shift = Mods { shift: true, ..none };
    let key_ev = |key, pressed, mods| PhysicalInput::Key {
        key,
        mods,
        pressed,
        repeat: false,
        text: None,
        consumed_mods: none,
    };

    // 1. Disabled modifier_keys ignores seeded snapshots, even if enabled afterward.
    let mut rt = Runtime::new(Seen::new(), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, ev, tx| {
        s.push((ev.key.clone(), ev.mods, tx.key_inferred(), tx.physical_key()));
        true
    });
    rt.frame(0.0);
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.physical_key_input_with_modifier(key_ev(PhysicalKeyCode::AltLeft, false, alt), None, None, None);
    rt.frame(0.0);
    assert!(rt.state.is_empty());
    rt.set_modifier_keys(true);
    rt.physical_key_input_with_modifier(key_ev(PhysicalKeyCode::AltLeft, false, alt), None, None, None);
    rt.frame(0.0);
    assert!(rt.state.is_empty());

    // 2. Non-modifier keys are ignored and seeding never synthesizes a press.
    rt.seed_held_modifiers(&[(PhysicalKeyCode::Tab, None)]);
    rt.physical_key_input_with_modifier(key_ev(PhysicalKeyCode::Tab, false, none), None, None, None);
    rt.frame(0.0);
    assert!(rt.state.is_empty());

    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None), (PhysicalKeyCode::Tab, None)]);
    assert!(rt.core().kbd.modifier_keys.has_held());
    assert!(!rt.physical_key_input_with_modifier(PhysicalInput::Modifiers(alt), None, None, None));
    rt.frame(0.0);
    assert!(rt.state.is_empty(), "seeding must not emit a press callback");

    // 3. Real key-up emits one non-inferred release; trailing Modifiers(none) does not duplicate it.
    assert!(rt.physical_key_input_with_modifier(key_ev(PhysicalKeyCode::AltLeft, false, alt), None, None, None));
    rt.physical_key_input_with_modifier(PhysicalInput::Modifiers(none), None, None, None);
    rt.frame(0.0);
    assert_eq!(
        rt.state,
        [(Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, none, false, Some(PhysicalKeyCode::AltLeft))]
    );
    assert!(!rt.core().kbd.modifier_keys.has_held());
    rt.state.clear();

    // 4. Dual-side AltLeft + AltRight keeps mods.alt set until both sides release.
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None), (PhysicalKeyCode::AltRight, None)]);
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, false, alt));
    rt.physical_input(key_ev(PhysicalKeyCode::AltRight, false, alt));
    rt.frame(0.0);
    assert_eq!(
        rt.state,
        [
            (Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, alt, false, Some(PhysicalKeyCode::AltLeft)),
            (Key::Modifier { modifier: Modifier::AltRight, pressed: false }, none, false, Some(PhysicalKeyCode::AltRight)),
        ]
    );
    rt.state.clear();

    // 5. Layout-level logical modifier override (AltRight -> AltGraph) matches its release.
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltRight, Some(Modifier::AltGraph))]);
    assert!(rt.physical_key_input_with_modifier(
        key_ev(PhysicalKeyCode::AltRight, false, none),
        None,
        None,
        Some(Modifier::AltGraph),
    ));
    rt.frame(0.0);
    assert_eq!(
        rt.state,
        [(Key::Modifier { modifier: Modifier::AltGraph, pressed: false }, none, false, Some(PhysicalKeyCode::AltRight))]
    );
    rt.state.clear();

    // 6. FocusLost releases a seeded modifier as inferred.
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    assert_eq!(
        rt.state,
        [(Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, none, true, None)]
    );
    rt.state.clear();

    // 7. Same-turn FocusLost -> seed -> Key(Released) keeps FIFO order.
    rt.physical_input(key_ev(PhysicalKeyCode::ShiftLeft, true, shift));
    rt.frame(0.0);
    rt.state.clear();
    rt.physical_input(PhysicalInput::FocusLost);
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    assert!(rt.core().kbd.modifier_keys.has_held());
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, false, alt));
    rt.frame(0.0);
    assert_eq!(
        rt.state,
        [
            (Key::Modifier { modifier: Modifier::ShiftLeft, pressed: false }, none, true, None),
            (Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, none, false, Some(PhysicalKeyCode::AltLeft)),
        ]
    );
    rt.state.clear();

    // 8. Same-turn FocusLost -> seed -> FocusLost releases prior held key, then seeded key.
    rt.physical_input(key_ev(PhysicalKeyCode::ShiftLeft, true, shift));
    rt.frame(0.0);
    rt.state.clear();
    rt.physical_input(PhysicalInput::FocusLost);
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.physical_input(PhysicalInput::FocusLost);
    rt.frame(0.0);
    assert_eq!(
        rt.state,
        [
            (Key::Modifier { modifier: Modifier::ShiftLeft, pressed: false }, none, true, None),
            (Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, none, true, None),
        ]
    );
    rt.state.clear();

    // 9. Toggling modifier_keys off discards queued pending seeds.
    rt.physical_input(PhysicalInput::FocusLost);
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.set_modifier_keys(false);
    rt.set_modifier_keys(true);
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, false, alt));
    rt.frame(0.0);
    assert!(rt.state.is_empty());
}

#[test]
fn seed_and_unseed_order_behind_all_queued_physical_events() {
    type Seen = Vec<(Key, Mods, bool, Option<PhysicalKeyCode>)>;
    fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
        el().size(120.0, 80.0)
    }
    let none = Mods::default();
    let alt = Mods { alt: true, ..none };
    let key_ev = |key, pressed, mods| PhysicalInput::Key {
        key,
        mods,
        pressed,
        repeat: false,
        text: None,
        consumed_mods: none,
    };

    let mut rt = Runtime::new(Seen::new(), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.set_modifier_keys(true);
    rt.on_key = Some(|s, ev, tx| {
        s.push((ev.key.clone(), ev.mods, tx.key_inferred(), tx.physical_key()));
        true
    });
    rt.frame(0.0);

    // 1. Seat A's queued AltLeft release -> seat B enters holding AltLeft (no blur) ->
    //    seat B's AltLeft release must still fire (not be swallowed by A's earlier release).
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, true, alt));
    rt.frame(0.0);
    rt.state.clear();
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, false, none));
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, false, none));
    rt.frame(0.0);
    assert_eq!(
        rt.state,
        [
            (Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, none, false, Some(PhysicalKeyCode::AltLeft)),
            (Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, none, false, Some(PhysicalKeyCode::AltLeft)),
        ]
    );
    rt.state.clear();

    // 2. Same scenario when AltLeft was not previously held: A's orphaned release advances past
    //    the seed without consuming it, so B's real release fires once.
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, false, none));
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, false, none));
    rt.frame(0.0);
    assert_eq!(
        rt.state,
        [(Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, none, false, Some(PhysicalKeyCode::AltLeft))]
    );
    rt.state.clear();

    // 3. Direct seed -> unseed clears held silently and lets the next press emit pressed: true.
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    assert!(rt.core().kbd.modifier_keys.has_held());
    rt.unseed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    assert!(!rt.core().kbd.modifier_keys.has_held());
    rt.frame(0.0);
    assert!(rt.state.is_empty(), "unseed must not emit a spurious release");
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, true, alt));
    rt.frame(0.0);
    assert_eq!(
        rt.state,
        [(Key::Modifier { modifier: Modifier::AltLeft, pressed: true }, alt, false, Some(PhysicalKeyCode::AltLeft))]
    );
    rt.state.clear();
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, false, none));
    rt.frame(0.0);
    rt.state.clear();

    // 4. Same-turn seed -> Key(Released) -> unseed -> Key(Pressed) stays in strict FIFO order.
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, false, none));
    rt.unseed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, true, alt));
    rt.frame(0.0);
    assert_eq!(
        rt.state,
        [
            (Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, none, false, Some(PhysicalKeyCode::AltLeft)),
            (Key::Modifier { modifier: Modifier::AltLeft, pressed: true }, alt, false, Some(PhysicalKeyCode::AltLeft)),
        ]
    );
    rt.state.clear();

    // 5. Same after_physical slot preserves alternating seed -> unseed -> seed order (no wrong merge).
    rt.physical_input(key_ev(PhysicalKeyCode::KeyA, true, none));
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.unseed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, false, none));
    rt.frame(0.0);
    assert_eq!(
        rt.state,
        [(Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, none, false, Some(PhysicalKeyCode::AltLeft))]
    );
    rt.state.clear();

    // 6. Overlapping seats both hold AltLeft: seat A releases -> re-seed keeps AltLeft held
    //    behind A's release -> A's merged Modifiers(alt) does not drop it -> seat B's release
    //    fires a second non-inferred release (both within a single frame batch and across frames).
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.physical_input(PhysicalInput::Modifiers(alt));
    rt.frame(0.0);
    assert!(rt.state.is_empty());

    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, false, alt));
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.physical_input(PhysicalInput::Modifiers(alt));
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, false, alt));
    rt.physical_input(PhysicalInput::Modifiers(none));
    rt.frame(0.0);
    assert_eq!(
        rt.state,
        [
            (Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, none, false, Some(PhysicalKeyCode::AltLeft)),
            (Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, none, false, Some(PhysicalKeyCode::AltLeft)),
        ]
    );
    assert!(!rt.core().kbd.modifier_keys.has_held());
    rt.state.clear();

    // 7. Same overlapping-seat flow split across frames (A releases on frame 1, B on frame 2).
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.physical_input(PhysicalInput::Modifiers(alt));
    rt.frame(0.0);
    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, false, alt));
    rt.seed_held_modifiers(&[(PhysicalKeyCode::AltLeft, None)]);
    rt.physical_input(PhysicalInput::Modifiers(alt));
    rt.frame(0.0);
    assert_eq!(
        rt.state,
        [(Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, none, false, Some(PhysicalKeyCode::AltLeft))]
    );
    assert!(rt.core().kbd.modifier_keys.has_held());
    rt.state.clear();

    rt.physical_input(key_ev(PhysicalKeyCode::AltLeft, false, alt));
    rt.physical_input(PhysicalInput::Modifiers(none));
    rt.frame(0.0);
    assert_eq!(
        rt.state,
        [(Key::Modifier { modifier: Modifier::AltLeft, pressed: false }, none, false, Some(PhysicalKeyCode::AltLeft))]
    );
    assert!(!rt.core().kbd.modifier_keys.has_held());
}
