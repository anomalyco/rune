use super::*;

const A: Knob = Knob::new("A", 0.0, 10.0, 5.0);
const B: Knob = Knob::new("B", -1.0, 1.0, 0.0).step(0.5);
const C: Knob = Knob::choice("C", &["x", "y", "z"], 0);
const G: Group = Group::new("G", "g", &[A, B, C]).presets(&[Preset { name: "Wide", values: &[("A", 9.0)] }]);

#[test]
fn random_stays_in_range_and_on_steps() {
    let mut k = Knobs::default();
    for _ in 0..200 {
        k.random(&G);
        for d in G.knobs {
            let v = k.values[d.name];
            assert!((d.min..=d.max).contains(&v), "{} = {v}", d.name);
        }
        assert_eq!((k.values["B"] * 2.0).fract(), 0.0);
        assert_eq!(k.values["C"].fract(), 0.0);
    }
    let before = k.values.clone();
    k.random(&G);
    k.undo();
    assert_eq!(k.values, before);
}

#[test]
fn presets_reset_and_undo() {
    let mut k = Knobs::default();
    k.apply(&G, "Wide");
    assert_eq!(k.values.get("A"), Some(&9.0));
    assert_eq!(k.active(&G), "Wide");
    k.set(&A, 2.0);
    assert!(k.drifted(&G, "Wide"));
    k.reset(&G);
    assert_eq!(k.get(&A), 9.0, "reset goes back to the active preset first");
    k.reset(&G);
    assert!(k.values.is_empty());
    assert_eq!(k.active(&G), "Default");
    k.undo();
    assert_eq!(k.get(&A), 9.0);
    k.set(&A, 3.0);
    let name = k.save(&G);
    k.apply(&G, DEFAULT);
    k.apply(&G, &name);
    assert_eq!(k.get(&A), 3.0);
    assert_eq!(k.code(&G), "A = 3\nB = 0\nC = 0 (x)");
}

#[test]
fn change_undoes_and_redoes_and_a_new_change_drops_redo() {
    let mut k = Knobs::default();
    k.change(&A, 7.0);
    k.change(&A, 7.0);
    k.change(&C, 2.0);
    assert!(k.undo());
    assert_eq!((k.get(&A), k.get(&C)), (7.0, 0.0));
    assert!(k.redo());
    assert_eq!(k.get(&C), 2.0);
    assert!(k.undo() && k.undo());
    assert!(k.values.is_empty(), "a repeat of the same value is no change");
    assert!(!k.undo());
    assert!(k.redo());
    k.change(&B, 0.5);
    assert!(!k.can_redo());
}

#[test]
fn keep_marks_what_differs_and_revert_goes_back_undoably() {
    let mut k = Knobs::default();
    k.set(&A, 8.0);
    assert!(k.differs(&A), "nothing kept yet: the defaults are");
    k.keep();
    assert!(!k.differs(&A));
    k.change(&A, 1.0);
    k.change(&C, 1.0);
    assert!(k.differs(&A) && k.differs(&C) && !k.differs(&B));
    k.revert(&[A]);
    assert_eq!((k.get(&A), k.get(&C)), (8.0, 1.0));
    k.revert(G.knobs);
    assert_eq!(k.get(&C), 0.0);
    assert!(!k.values.contains_key("C"), "kept at its default, so back to no value");
    assert!(k.undo());
    assert_eq!(k.get(&C), 1.0);
    k.keep_some(&[C]);
    k.change(&A, 3.0);
    k.revert(G.knobs);
    assert_eq!((k.get(&A), k.get(&C)), (8.0, 1.0));
}

#[test]
fn clamp_handles_inverted_bounds_nan_bounds_and_nan_values() {
    let mut k = Knobs::default();
    k.set(&A, -5.0);
    assert_eq!(k.get(&A), 0.0);
    k.set(&A, 42.0);
    assert_eq!(k.get(&A), 10.0);
    k.set(&B, 0.3);
    assert_eq!(k.get(&B), 0.5);

    const INV: Knob = Knob::new("Inv", 10.0, 2.0, 5.0);
    const INV_STEP: Knob = Knob::new("InvStep", 10.0, 2.0, 5.0).step(1.0);
    const INV_GROUP: Group = Group::new("InvG", "g", &[INV, INV_STEP]);
    assert_eq!(k.get(&INV), 10.0);
    assert_eq!(k.get(&INV_STEP), 10.0);
    k.set(&INV, 4.0);
    k.set(&INV_STEP, 4.0);
    assert_eq!((k.get(&INV), k.get(&INV_STEP)), (10.0, 10.0));
    k.step(&INV, true, false);
    k.random(&INV_GROUP);
    assert_eq!((k.get(&INV), k.get(&INV_STEP)), (10.0, 10.0));

    k.set(&A, f32::NAN);
    assert_eq!(k.get(&A), 0.0);
    k.set(&B, f32::NAN);
    assert_eq!(k.get(&B), -1.0);
    const NAN_DEFAULT: Knob = Knob::new("NanDefault", 2.0, 8.0, f32::NAN);
    assert_eq!(k.get(&NAN_DEFAULT), 2.0);

    const NAN_MAX: Knob = Knob::new("NanMax", 3.0, f32::NAN, 5.0).step(0.5);
    const NAN_MIN: Knob = Knob::new("NanMin", f32::NAN, 7.0, 5.0).step(0.5);
    const BOTH_NAN: Knob = Knob::new("BothNan", f32::NAN, f32::NAN, 4.0);
    const ALL_NAN: Knob = Knob::new("AllNan", f32::NAN, f32::NAN, f32::NAN);
    assert_eq!(k.get(&NAN_MAX), 3.0);
    assert_eq!(k.get(&NAN_MIN), 7.0);
    assert_eq!(k.get(&BOTH_NAN), 4.0);
    assert_eq!(k.get(&ALL_NAN), 0.0);
    for knob in [&NAN_MAX, &NAN_MIN, &BOTH_NAN, &ALL_NAN] {
        k.set(knob, 5.0);
        k.set(knob, f32::NAN);
        assert!(k.get(knob).is_finite(), "{} must stay finite", knob.name);
    }

    const INF_STEP: Knob = Knob::new("InfStep", 0.0, 10.0, 5.0).step(f32::INFINITY);
    const NAN_STEP: Knob = Knob::new("NanStep", 0.0, 10.0, 5.0).step(f32::NAN);
    const INF_BOUNDS: Knob = Knob::new("InfBounds", f32::NEG_INFINITY, f32::INFINITY, 5.0).step(1.0);
    k.set(&INF_STEP, 6.0);
    k.set(&NAN_STEP, 6.0);
    k.set(&INF_BOUNDS, 6.0);
    assert_eq!((k.get(&INF_STEP), k.get(&NAN_STEP), k.get(&INF_BOUNDS)), (6.0, 6.0, 6.0));
}

#[test]
fn keybind_uses_ctrl_alt_cmd_k_on_mac_and_ctrl_alt_shift_k_elsewhere() {
    use rune::{Key, KeyEvent, KeyPlatform, Mods};

    let kb = keybind();
    assert_eq!(kb.label_on(KeyPlatform::Mac), "⌃⌥⌘K");
    assert_eq!(kb.label_on(KeyPlatform::Windows), "Ctrl+Alt+Shift+K");
    assert_eq!(kb.label_on(KeyPlatform::Linux), "Ctrl+Alt+Shift+K");

    let mac_chord = KeyEvent {
        key: Key::Command('k'),
        mods: Mods { ctrl: true, alt: true, logo: true, ..Mods::default() },
    };
    let old_cmd_shift_k = KeyEvent {
        key: Key::Command('k'),
        mods: Mods { shift: true, logo: true, ..Mods::default() },
    };
    let win_chord = KeyEvent {
        key: Key::Command('k'),
        mods: Mods { ctrl: true, alt: true, shift: true, ..Mods::default() },
    };
    let altgr_k = KeyEvent {
        key: Key::Command('k'),
        mods: Mods { ctrl: true, alt: true, ..Mods::default() },
    };

    assert!(kb.matches_on(&mac_chord, KeyPlatform::Mac));
    assert!(!kb.matches_on(&old_cmd_shift_k, KeyPlatform::Mac));
    assert!(!kb.matches_on(&altgr_k, KeyPlatform::Mac));
    assert!(kb.matches_on(&win_chord, KeyPlatform::Windows));
    assert!(kb.matches_on(&win_chord, KeyPlatform::Linux));
    assert!(!kb.matches_on(&altgr_k, KeyPlatform::Windows));
    assert!(!kb.matches_on(&altgr_k, KeyPlatform::Linux));

    let mut k = Knobs::default();
    assert!(!key(&mut k, &old_cmd_shift_k), "⌘⇧K no longer toggles knobs");
    let here = if KeyPlatform::current() == KeyPlatform::Mac { mac_chord } else { win_chord };
    assert!(key(&mut k, &here));
    assert!(k.open);

    const G2: Group = Group::new("G2", "g2", &[A]);
    const GS: &[Group] = &[G, G2];
    k.open_groups(&[G]);
    assert!(!k.menu_open(), "single-group panels do not open a group picker");
    k.open_groups(GS);
    assert!(k.menu_open());
    let esc = KeyEvent { key: Key::Escape, mods: Mods::default() };
    assert!(key(&mut k, &esc), "first Esc closes the open popover menu");
    assert!(k.open && !k.menu_open());
    assert!(key(&mut k, &esc), "second Esc closes the panel");
    assert!(!k.open);
}

#[test]
fn menu_key_guards_ime_composition_and_prunes_unmounted_menus() {
    use rune::{Ime, Key, KeyEvent, Mods};

    const D2: Knob = Knob::new("Pad", 0.0, 20.0, 4.0).step(1.0);
    const G2: Group = Group::new("Second", "g2", &[D2]);
    const GS: &[Group] = &[G, G2];

    let plain = |key| KeyEvent { key, mods: Mods::default() };
    let mut k = Knobs::default();
    k.show();
    k.open_groups(GS);
    assert!(k.groups_open());

    // Active IME composition owns Up, Down, Enter and Escape.
    k.group_edit_mut().ime(&Ime::Preedit("se".into(), Some((0, 2)), Vec::new()));
    assert!(k.group_edit_mut().is_composing());
    for key in [Key::Down, Key::Up, Key::Enter, Key::Escape] {
        assert!(!k.menu_key(GS, &plain(key.clone())).handled, "{key:?} must pass through during IME composition");
    }
    assert!(k.groups_open());
    assert_eq!(k.group, None);

    // Once composition commits, menu navigation and Enter work again.
    k.group_edit_mut().ime(&Ime::Commit("second".into()));
    assert!(!k.group_edit_mut().is_composing());
    k.step_menu(menu::Event::QueryEdited { groups: GS });
    assert!(k.menu_key(GS, &plain(Key::Enter)).handled);
    assert!(!k.menu_open());
    assert_eq!(k.group.as_deref(), Some("Second"));

    // Filtering and query updates close any open menu.
    assert!(k.open_choice(GS, "C"));
    assert!(k.choice_open("G", "C"));
    k.set_query("pad");
    assert!(!k.menu_open());

    assert!(k.open_choice(GS, "C"));
    k.filter("pad");
    assert!(!k.menu_open());
    k.stop_filter();
    k.set_query("");

    // If the active group no longer matches Menu::Choice, keys are not trapped in a stale menu.
    assert!(k.open_choice(GS, "C"));
    k.group = Some("Second".into());
    assert!(k.panel_key(GS, &plain(Key::Right)));
    assert!(!k.menu_open());
    assert_eq!(k.get(&D2), 5.0);
}

#[test]
fn group_step_keybinds_use_ctrl_alt_on_mac_and_ctrl_alt_shift_elsewhere() {
    use rune::{Key, KeyEvent, KeyPlatform, Mods};

    let prev = prev_group_keybind();
    let next = next_group_keybind();
    assert_eq!(prev.label_on(KeyPlatform::Mac), "⌃⌥[");
    assert_eq!(next.label_on(KeyPlatform::Mac), "⌃⌥]");
    assert_eq!(prev.label_on(KeyPlatform::Windows), "Ctrl+Alt+Shift+[");
    assert_eq!(next.label_on(KeyPlatform::Windows), "Ctrl+Alt+Shift+]");
    assert_eq!(prev.label_on(KeyPlatform::Linux), "Ctrl+Alt+Shift+[");
    assert_eq!(next.label_on(KeyPlatform::Linux), "Ctrl+Alt+Shift+]");

    let mac_prev = KeyEvent {
        key: Key::Text("[".into()),
        mods: Mods { ctrl: true, alt: true, ..Mods::default() },
    };
    let mac_next = KeyEvent {
        key: Key::Text("]".into()),
        mods: Mods { ctrl: true, alt: true, ..Mods::default() },
    };
    let altgr_prev = KeyEvent {
        key: Key::Text("[".into()),
        mods: Mods { ctrl: true, alt: true, cmd: true, ..Mods::default() },
    };
    let win_prev = KeyEvent {
        key: Key::Text("{".into()),
        mods: Mods { ctrl: true, alt: true, cmd: false, shift: true, ..Mods::default() },
    };
    let win_next = KeyEvent {
        key: Key::Text("}".into()),
        mods: Mods { ctrl: true, alt: true, cmd: false, shift: true, ..Mods::default() },
    };

    assert!(prev.matches_on(&mac_prev, KeyPlatform::Mac));
    assert!(next.matches_on(&mac_next, KeyPlatform::Mac));
    assert!(!prev.matches_on(&win_prev, KeyPlatform::Mac));

    for platform in [KeyPlatform::Windows, KeyPlatform::Linux] {
        assert!(!prev.matches_on(&mac_prev, platform), "Ctrl+Alt+[ must not collide with AltGr on {platform:?}");
        assert!(!prev.matches_on(&altgr_prev, platform), "AltGr+[ must not match on {platform:?}");
        assert!(prev.matches_on(&win_prev, platform), "Ctrl+Alt+Shift+[ matches on {platform:?}");
        assert!(next.matches_on(&win_next, platform), "Ctrl+Alt+Shift+] matches on {platform:?}");
    }
}

#[test]
fn light_and_dark_styles_keep_hover_distinct_from_wells_and_cards() {
    for st in [Style::dark(), Style::light()] {
        assert_ne!(st.fill_hover, st.inset);
        assert_ne!(st.fill_hover, st.fill);
        assert_ne!(st.fill_selected, st.fill_hover);
    }
}