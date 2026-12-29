use std::collections::VecDeque;

use rune_core::FxHashSet;
use rune_x11::{CURRENT_TIME, Event as XrbEvent, xinput::Fp3232, xkb, xproto};

use crate::dpi::{LogicalSize, PhysicalSize, Size};
use crate::event::{ElementState, Ime, Modifiers, WindowEvent};
use crate::keyboard::{Key, ModifiersState, NamedKey};
use crate::unix::xkb::{KeyboardContext, XkbContext, xkb_state_component};
use crate::unix::x11::connection::xkb_select_events_masks;
use crate::unix::x11::event_loop::pop_next_xcb_event;
use crate::unix::x11::hints::{adjust_size_for_dpi, cast_size_to_hint, dpi_normal_hints};
use crate::unix::x11::input::{DeviceValuators, ScrollAxis, ValuatorInfo};
use crate::unix::x11::make_window_id;
use crate::unix::x11::xim::{ImeEvent, x11_key_state_from_xlib};
use crate::unix::x11::monitor::{
    MAX_X11_SCALE_FACTOR, calc_dpi_factor, is_valid_x11_scale_factor,
};
use crate::unix::{EventSink, QueuedEvent};
use crate::window::WindowId;

use super::input::{
    FocusHandoff, apply_focus_in, apply_focus_out, clear_destroyed_window_focus,
    decode_xi_raw_valuators, decode_xi_scroll_valuators, push_xkb_key_event_with_state,
    sync_active_window_modifiers, xi_valuator_index,
};
use super::{
    PendingDndRequest, dispatch_xim_replayed_key, is_keyboard_mapping_notify,
    is_keymap_reload_event, matches_pending_dnd_request, translate_ime_event,
};

fn fp(integral: i32) -> Fp3232 {
    Fp3232 { integral, frac: 0 }
}

#[test]
fn xi2_valuator_decoders_handle_word_indices_past_2048_without_overflow_or_aliasing() {
    assert_eq!(xi_valuator_index::<u16>(0, 0), Some(0));
    assert_eq!(xi_valuator_index::<u16>(2047, 31), Some(u16::MAX));
    assert_eq!(xi_valuator_index::<u16>(2048, 0), None);
    assert_eq!(xi_valuator_index::<u16>(4096, 3), None);
    assert_eq!(xi_valuator_index::<u32>(2048, 0), Some(65_536));
    assert_eq!(xi_valuator_index::<u32>((1usize << 27) - 1, 31), Some(u32::MAX));
    assert_eq!(xi_valuator_index::<u32>(1usize << 27, 0), None);
    assert_eq!(xi_valuator_index::<u32>(usize::MAX, 0), None);

    let mut valuators = DeviceValuators::default();
    valuators.scroll.insert(
        (7, 0),
        ValuatorInfo { axis: ScrollAxis::Vertical, increment: 10.0, last_value: Some(100.0) },
    );
    valuators.scroll.insert(
        (7, u16::MAX),
        ValuatorInfo { axis: ScrollAxis::Horizontal, increment: 5.0, last_value: Some(20.0) },
    );
    valuators.scroll.insert(
        (7, 2),
        ValuatorInfo { axis: ScrollAxis::Vertical, increment: 0.0, last_value: Some(10.0) },
    );
    valuators.scroll.insert(
        (7, 3),
        ValuatorInfo { axis: ScrollAxis::Horizontal, increment: f64::NAN, last_value: Some(10.0) },
    );
    valuators.scroll.insert(
        (7, 4),
        ValuatorInfo {
            axis: ScrollAxis::Horizontal,
            increment: f64::INFINITY,
            last_value: Some(10.0),
        },
    );

    let mut mask = vec![0u32; 2050];
    mask[0] = 1 | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4);
    mask[2047] = 1 << 31;
    mask[2048] = 1;
    mask[2049] = 1 << 31;

    // Bit 1 is unregistered (consumes 777 without shifting subsequent entries); words 2048/2049
    // exceed u16::MAX and must neither overflow nor alias valuator 0 (which stays at 120.0).
    let values = [fp(120), fp(777), fp(50), fp(60), fp(70), fp(35), fp(999), fp(888)];
    let (sx, sy) = decode_xi_scroll_valuators(7, &mask, &values, &mut valuators);
    assert_eq!((sx, sy), (-3.0, -2.0));
    assert_eq!(valuators.scroll[&(7, 0)].last_value, Some(120.0));
    assert_eq!(valuators.scroll[&(7, u16::MAX)].last_value, Some(35.0));

    // Truncated axisvalues stops cleanly after consuming available entries.
    let (sx_short, sy_short) = decode_xi_scroll_valuators(7, &mask, &[fp(130)], &mut valuators);
    assert_eq!((sx_short, sy_short), (0.0, -1.0));
    assert_eq!(valuators.scroll[&(7, 0)].last_value, Some(130.0));
    assert_eq!(valuators.scroll[&(7, u16::MAX)].last_value, Some(35.0));

    // Raw valuators decode word 2048+ as u32 axes without aliasing mouse axes 0/1.
    let mut raw_mask = vec![0u32; 2049];
    raw_mask[0] = 1 << 1;
    raw_mask[2048] = 1 | (1 << 1);
    let mut emitted = Vec::new();
    let delta =
        decode_xi_raw_valuators(&raw_mask, &[fp(4), fp(11), fp(22)], |axis, value| {
            emitted.push((axis, value));
        });
    assert_eq!(delta, (0.0, 4.0));
    assert_eq!(emitted, [(1, 4.0), (65_536, 11.0), (65_537, 22.0)]);

    let mut truncated = Vec::new();
    let delta_short = decode_xi_raw_valuators(&raw_mask, &[fp(-5)], |axis, value| {
        truncated.push((axis, value));
    });
    assert_eq!(delta_short, (0.0, -5.0));
    assert_eq!(truncated, [(1, -5.0)]);
}

#[test]
fn hints_and_x11_scale_guards_reject_non_normal_huge_and_negative_inputs() {
    let subnormal = f64::MIN_POSITIVE / 2.0;

    assert_eq!(
        cast_size_to_hint(Size::Physical(PhysicalSize::new(u32::MAX, 0)), 2.0),
        (i32::MAX, 0),
    );
    assert_eq!(
        cast_size_to_hint(Size::Physical(PhysicalSize::new(i32::MAX as u32 + 1, 800)), 1.0),
        (i32::MAX, 800),
    );

    for bad_scale in
        [0.0, -0.0, -1.5, f64::NAN, -f64::NAN, f64::INFINITY, f64::NEG_INFINITY, subnormal]
    {
        assert_eq!(
            cast_size_to_hint(Size::Logical(LogicalSize::new(400.0, 300.0)), bad_scale),
            (400, 300),
        );
    }

    // NaN must map to 0 even though `f64::NAN.is_sign_positive()` is `true`.
    assert_eq!(cast_size_to_hint(Size::Logical(LogicalSize::new(f64::NAN, -f64::NAN)), 2.0), (0, 0));
    assert_eq!(
        cast_size_to_hint(Size::Logical(LogicalSize::new(-10.0, f64::NEG_INFINITY)), 2.0),
        (0, 0),
    );
    assert_eq!(
        cast_size_to_hint(Size::Logical(LogicalSize::new(f64::INFINITY, 1e308)), 2.0),
        (i32::MAX, i32::MAX),
    );
    assert_eq!(
        cast_size_to_hint(Size::Logical(LogicalSize::new(f64::from(i32::MAX), 10.0)), 2.0),
        (i32::MAX, 20),
    );
    assert_eq!(cast_size_to_hint(Size::Logical(LogicalSize::new(100.0, 50.0)), 1.25), (125, 63));
    assert_eq!(
        dpi_normal_hints(
            Some(Size::Logical(LogicalSize::new(100.0, f64::NAN))),
            None,
            None,
            None,
            f64::NAN,
        )
        .max_size,
        Some((100, 0)),
    );

    let max_dim = u32::from(u16::MAX);
    for bad in [0.0, -0.0, -2.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, subnormal] {
        assert_eq!(adjust_size_for_dpi(bad, 2.0, 800, 600), (800, 600));
        assert_eq!(adjust_size_for_dpi(2.0, bad, 800, 600), (800, 600));
    }
    assert_eq!(adjust_size_for_dpi(f64::MIN_POSITIVE, f64::MAX, 800, 600), (800, 600));
    assert_eq!(adjust_size_for_dpi(f64::MAX, f64::MIN_POSITIVE, 800, 600), (800, 600));
    assert_eq!(adjust_size_for_dpi(f64::NAN, 1.0, 0, u32::MAX), (1, max_dim));
    assert_eq!(adjust_size_for_dpi(1.0, 2.0, 50_000, 0), (max_dim, 1));
    assert_eq!(adjust_size_for_dpi(1.0, 1e308, 1000, 1000), (max_dim, max_dim));
    assert_eq!(adjust_size_for_dpi(10_000.0, 1.0, 10, 10), (1, 1));
    assert_eq!(adjust_size_for_dpi(1.0, 1.0, u32::MAX, 400), (max_dim, 400));

    assert_eq!(MAX_X11_SCALE_FACTOR, 20.0);
    assert!(is_valid_x11_scale_factor(1.0));
    assert!(is_valid_x11_scale_factor(MAX_X11_SCALE_FACTOR));
    assert!(is_valid_x11_scale_factor(f64::MIN_POSITIVE));
    for bad in
        [0.0, -0.0, -1.0, subnormal, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 20.0001, f64::MAX]
    {
        assert!(!is_valid_x11_scale_factor(bad), "expected scale {bad} to be rejected");
    }
    assert_eq!(calc_dpi_factor((1920, 1080), (0, 300)), 1.0);
    assert_eq!(calc_dpi_factor((1920, 1080), (500, 0)), 1.0);
    assert_eq!(calc_dpi_factor((u32::MAX, u32::MAX), (1, 1)), 1.0);
    assert_eq!(calc_dpi_factor((1920, 1080), (u64::MAX, u64::MAX)), 1.0);
}

#[test]
fn pending_dnd_request_ignores_stale_window_source_target_and_time_replies() {
    let req = PendingDndRequest { requestor: 2, source: 10, target: 42, time: 200, for_drop: false };
    assert!(matches_pending_dnd_request(Some(req), Some(10), 2, 42, 200));
    assert!(!matches_pending_dnd_request(Some(req), Some(10), 1, 42, 200));
    assert!(!matches_pending_dnd_request(Some(req), Some(20), 2, 42, 200));
    assert!(!matches_pending_dnd_request(Some(req), None, 2, 42, 200));
    assert!(!matches_pending_dnd_request(Some(req), Some(10), 2, 99, 200));
    assert!(!matches_pending_dnd_request(Some(req), Some(10), 2, 42, 100));
    assert!(!matches_pending_dnd_request(Some(req), Some(10), 2, 42, CURRENT_TIME));
    assert!(!matches_pending_dnd_request(None, Some(10), 2, 42, 200));

    let current = PendingDndRequest { time: CURRENT_TIME, ..req };
    assert!(matches_pending_dnd_request(Some(current), Some(10), 2, 42, CURRENT_TIME));
    assert!(matches_pending_dnd_request(Some(current), Some(10), 2, 42, 250));
    assert!(!matches_pending_dnd_request(Some(current), Some(10), 2, 99, CURRENT_TIME));
    assert!(!matches_pending_dnd_request(Some(current), Some(10), 1, 42, CURRENT_TIME));

    let drop_req = PendingDndRequest { for_drop: true, time: 512, ..req };
    assert!(matches_pending_dnd_request(Some(drop_req), Some(10), 2, 42, 512));
    assert!(!matches_pending_dnd_request(Some(drop_req), Some(10), 2, 42, 513));
    assert!(!matches_pending_dnd_request(Some(drop_req), Some(10), 2, 42, CURRENT_TIME));
    let drop_v0 = PendingDndRequest { time: CURRENT_TIME, ..drop_req };
    assert!(matches_pending_dnd_request(Some(drop_v0), Some(10), 2, 42, CURRENT_TIME));
    assert!(matches_pending_dnd_request(Some(drop_v0), Some(10), 2, 42, 999));
}

fn drain_window_events(sink: &mut EventSink) -> Vec<(WindowId, WindowEvent)> {
    sink.drain()
        .map(|ev| match ev {
            QueuedEvent::Window { window_id, event } => (window_id, event),
            other => panic!("expected window event, got {other:?}"),
        })
        .collect()
}

#[test]
fn focus_handoff_defocuses_previous_window_and_clears_destroyed_active_window() {
    const WIN_A: u32 = 10;
    const WIN_B: u32 = 20;
    let wid_a = make_window_id(WIN_A);
    let wid_b = make_window_id(WIN_B);

    let mut active = None;
    let mut pressed = FxHashSet::default();
    let mut composing = FxHashSet::default();
    let mut sink = EventSink::new();

    // FocusIn(A) activates A; duplicate FocusIn(A) is a no-op.
    assert_eq!(
        apply_focus_in(&mut active, &mut pressed, &mut composing, &mut sink, WIN_A),
        FocusHandoff { prev_win: None, activate_new: true },
    );
    assert_eq!(active, Some(WIN_A));
    assert_eq!(drain_window_events(&mut sink), vec![(wid_a, WindowEvent::Focused(true))]);

    pressed.insert(38);
    composing.insert(WIN_A);
    assert_eq!(
        apply_focus_in(&mut active, &mut pressed, &mut composing, &mut sink, WIN_A),
        FocusHandoff { prev_win: None, activate_new: false },
    );
    assert!(drain_window_events(&mut sink).is_empty());
    assert!(pressed.contains(&38));
    assert!(composing.contains(&WIN_A));

    // FocusIn(B) before FocusOut(A) defocuses A first (clearing keys/composition) then focuses B.
    assert_eq!(
        apply_focus_in(&mut active, &mut pressed, &mut composing, &mut sink, WIN_B),
        FocusHandoff { prev_win: Some(WIN_A), activate_new: true },
    );
    assert_eq!(active, Some(WIN_B));
    assert!(pressed.is_empty());
    assert!(composing.is_empty());
    assert_eq!(
        drain_window_events(&mut sink),
        vec![
            (wid_a, WindowEvent::ModifiersChanged(Modifiers::default())),
            (wid_a, WindowEvent::Focused(false)),
            (wid_b, WindowEvent::Focused(true)),
        ],
    );

    // Late FocusOut(A) must not clear B's focus or pressed keys or emit duplicate blur events.
    pressed.insert(39);
    composing.insert(WIN_B);
    assert!(!apply_focus_out(&mut active, &mut pressed, &mut sink, WIN_A));
    assert_eq!(active, Some(WIN_B));
    assert_eq!(pressed.len(), 1);
    assert!(pressed.contains(&39));
    assert!(drain_window_events(&mut sink).is_empty());

    // Destroying inactive A only drops A's composition entry; B stays active.
    composing.insert(WIN_A);
    assert!(!clear_destroyed_window_focus(&mut active, &mut pressed, &mut composing, WIN_A));
    assert_eq!(active, Some(WIN_B));
    assert!(pressed.contains(&39));
    assert!(!composing.contains(&WIN_A));
    assert!(composing.contains(&WIN_B));

    // Destroying active B clears active_window, pressed_keys, and B's composition entry.
    assert!(clear_destroyed_window_focus(&mut active, &mut pressed, &mut composing, WIN_B));
    assert_eq!(active, None);
    assert!(pressed.is_empty());
    assert!(composing.is_empty());
    assert!(!apply_focus_out(&mut active, &mut pressed, &mut sink, WIN_B));
    assert!(drain_window_events(&mut sink).is_empty());

    // Normal FocusIn -> FocusOut defocuses active window and emits default modifiers then blur.
    apply_focus_in(&mut active, &mut pressed, &mut composing, &mut sink, WIN_A);
    drop(drain_window_events(&mut sink));
    pressed.insert(40);
    assert!(apply_focus_out(&mut active, &mut pressed, &mut sink, WIN_A));
    assert_eq!(active, None);
    assert!(pressed.is_empty());
    assert_eq!(
        drain_window_events(&mut sink),
        vec![
            (wid_a, WindowEvent::ModifiersChanged(Modifiers::default())),
            (wid_a, WindowEvent::Focused(false)),
        ],
    );
}

#[test]
fn x11_key_event_reconciles_ev_state_and_inactive_window_without_clobbering_xkb() {
    const KEYMAP: &str = r#"xkb_keymap {
        xkb_keycodes "test" {
            minimum = 8;
            maximum = 255;
            <LCTL> = 37;
            <AC01> = 38;
            <LFSH> = 50;
            <CAPS> = 66;
            <INS>  = 118;
        };
        xkb_types "test" {
            type "ONE_LEVEL" {
                modifiers = none;
                level_name[Level1] = "Any";
            };
            type "TWO_LEVEL" {
                modifiers = Shift;
                map[Shift] = Level2;
                level_name[Level1] = "Base";
                level_name[Level2] = "Shift";
            };
        };
        xkb_compat "test" {};
        xkb_symbols "test" {
            key <LCTL> { [ Control_L ] };
            key <AC01> { type = "TWO_LEVEL", [ a, A ] };
            key <LFSH> { [ Shift_L ] };
            key <CAPS> { [ Caps_Lock ] };
            key <INS>  { [ Insert ] };
            modifier_map Shift { <LFSH> };
            modifier_map Lock { <CAPS> };
            modifier_map Control { <LCTL> };
        };
    };"#;
    const COMPOSE: &str = "<dead_acute> <a> : \"á\" aacute\n";
    const SHIFT: u16 = 0x01;
    const LOCK: u16 = 0x02;
    const CTRL: u16 = 0x04;
    const BUTTON1: u16 = 0x0100;
    const WIN_A: u32 = 10;
    const KC_A: u32 = 38;
    const KC_INS: u32 = 118;

    if XkbContext::new().is_none() {
        assert!(
            std::env::var_os("CI").is_none(),
            "libxkbcommon.so must be loadable on Linux CI",
        );
        return;
    }
    let mut xkb = KeyboardContext::from_in_memory(KEYMAP, COMPOSE, "en_US.UTF-8")
        .expect("compile in-memory keymap");
    let mut pressed = FxHashSet::default();
    let mut sink = EventSink::new();
    let wid_a = make_window_id(WIN_A);

    // 1. Focused window with CapsLock locked; ev.state adds Shift (plus Button1Mask, ignored).
    xkb.state_mut().unwrap().update_mask(0, 0, u32::from(LOCK), 0, 0, 0);
    push_xkb_key_event_with_state(
        &mut xkb,
        &mut pressed,
        Some(WIN_A),
        &mut sink,
        WIN_A,
        KC_INS,
        true,
        SHIFT | LOCK | BUTTON1,
    );
    let evs = drain_window_events(&mut sink);
    assert_eq!(evs.len(), 3);
    assert_eq!(
        evs[0],
        (wid_a, WindowEvent::ModifiersChanged(Modifiers::from(ModifiersState::SHIFT | ModifiersState::CAPS_LOCK)))
    );
    assert!(matches!(
        &evs[1],
        (w, WindowEvent::KeyboardInput { event, .. })
            if *w == wid_a && event.logical_key == Key::Named(NamedKey::Insert)
    ));
    assert_eq!(
        evs[2],
        (wid_a, WindowEvent::ModifiersChanged(Modifiers::from(ModifiersState::CAPS_LOCK)))
    );
    let st = xkb.state_mut().unwrap();
    assert_eq!(st.serialize_mods(xkb_state_component::XKB_STATE_MODS_DEPRESSED), 0);
    assert_eq!(st.serialize_mods(xkb_state_component::XKB_STATE_MODS_LATCHED), 0);
    assert_eq!(st.serialize_mods(xkb_state_component::XKB_STATE_MODS_LOCKED), u32::from(LOCK));

    // 2. Divergent ev.state clears stuck Ctrl/CapsLock temporarily, decodes shifted `A`, and
    // restores exact depressed/latched/locked XKB masks afterward.
    st.update_mask(u32::from(CTRL), u32::from(SHIFT), u32::from(LOCK), 0, 0, 0);
    push_xkb_key_event_with_state(
        &mut xkb,
        &mut pressed,
        Some(WIN_A),
        &mut sink,
        WIN_A,
        KC_A,
        true,
        SHIFT,
    );
    let evs = drain_window_events(&mut sink);
    assert_eq!(evs.len(), 3);
    assert_eq!(evs[0], (wid_a, WindowEvent::ModifiersChanged(Modifiers::from(ModifiersState::SHIFT))));
    assert!(matches!(
        &evs[1],
        (w, WindowEvent::KeyboardInput { event, .. })
            if *w == wid_a && matches!(&event.logical_key, Key::Character(s) if s.as_str() == "A")
    ));
    assert_eq!(
        evs[2],
        (
            wid_a,
            WindowEvent::ModifiersChanged(Modifiers::from(
                ModifiersState::CONTROL | ModifiersState::SHIFT | ModifiersState::CAPS_LOCK
            ))
        )
    );
    let st = xkb.state_mut().unwrap();
    assert_eq!(st.serialize_mods(xkb_state_component::XKB_STATE_MODS_DEPRESSED), u32::from(CTRL));
    assert_eq!(st.serialize_mods(xkb_state_component::XKB_STATE_MODS_LATCHED), u32::from(SHIFT));
    assert_eq!(st.serialize_mods(xkb_state_component::XKB_STATE_MODS_LOCKED), u32::from(LOCK));

    // 3. Inactive window (`active_window == None`): XKB already matches Shift, host assumed empty.
    st.update_mask(u32::from(SHIFT), 0, 0, 0, 0, 0);
    push_xkb_key_event_with_state(
        &mut xkb,
        &mut pressed,
        None,
        &mut sink,
        WIN_A,
        KC_INS,
        false,
        SHIFT,
    );
    let evs = drain_window_events(&mut sink);
    assert_eq!(evs.len(), 3);
    assert_eq!(evs[0], (wid_a, WindowEvent::ModifiersChanged(Modifiers::from(ModifiersState::SHIFT))));
    assert_eq!(evs[2], (wid_a, WindowEvent::ModifiersChanged(Modifiers::default())));
    assert_eq!(xkb.state_mut().unwrap().modifiers(), ModifiersState::SHIFT);

    // 4. Focused window with matching ev.state emits no extra `ModifiersChanged`.
    push_xkb_key_event_with_state(
        &mut xkb,
        &mut pressed,
        Some(WIN_A),
        &mut sink,
        WIN_A,
        KC_INS,
        true,
        SHIFT,
    );
    let evs = drain_window_events(&mut sink);
    assert_eq!(evs.len(), 1);
    assert!(matches!(
        &evs[0],
        (w, WindowEvent::KeyboardInput { event, .. })
            if *w == wid_a && event.logical_key == Key::Named(NamedKey::Insert)
    ));
}

#[test]
fn x11_key_reconcile_preserves_unknown_initial_group_and_keymap_reload_syncs_modifiers() {
    const TWO_GROUP_KEYMAP: &str = r#"xkb_keymap {
        xkb_keycodes "two_group" {
            minimum = 8;
            maximum = 255;
            <AC01> = 38;
            <LFSH> = 50;
            <CAPS> = 66;
        };
        xkb_types "two_group" {
            type "ONE_LEVEL" {
                modifiers = none;
                level_name[Level1] = "Any";
            };
            type "TWO_LEVEL" {
                modifiers = Shift;
                map[Shift] = Level2;
                level_name[Level1] = "Base";
                level_name[Level2] = "Shift";
            };
        };
        xkb_compat "two_group" {};
        xkb_symbols "two_group" {
            key <AC01> {
                type[group1] = "TWO_LEVEL",
                type[group2] = "TWO_LEVEL",
                symbols[group1] = [ a, A ],
                symbols[group2] = [ b, B ]
            };
            key <LFSH> { [ Shift_L ] };
            key <CAPS> { [ Caps_Lock ] };
            modifier_map Shift { <LFSH> };
            modifier_map Lock { <CAPS> };
        };
    };"#;
    const COMPOSE: &str = "<dead_acute> <a> : \"á\" aacute\n";
    const SHIFT: u16 = 0x01;
    const LOCK: u16 = 0x02;
    const WIN_A: u32 = 10;
    const KC_A: u32 = 38;

    if XkbContext::new().is_none() {
        assert!(
            std::env::var_os("CI").is_none(),
            "libxkbcommon.so must be loadable on Linux CI",
        );
        return;
    }
    let mut xkb = KeyboardContext::from_in_memory(TWO_GROUP_KEYMAP, COMPOSE, "en_US.UTF-8")
        .expect("compile two-group in-memory keymap");
    let mut pressed = FxHashSet::default();
    let mut sink = EventSink::new();
    let wid_a = make_window_id(WIN_A);

    // Simulate `XkbState::new_x11` starting on group 1 (or right after keymap reload) before any
    // `XkbStateNotify` has populated cached layout groups.
    let st = xkb.state_mut().unwrap();
    st.update_mask(0, 0, 0, 0, 0, 1);
    st.clear_cached_layouts_for_test();

    // Baseline: unshifted press decodes from original group 1 (`"b"`).
    push_xkb_key_event_with_state(&mut xkb, &mut pressed, Some(WIN_A), &mut sink, WIN_A, KC_A, true, 0);
    let evs = drain_window_events(&mut sink);
    assert!(matches!(
        &evs[0],
        (_, WindowEvent::KeyboardInput { event, .. })
            if matches!(&event.logical_key, Key::Character(s) if s.as_str() == "b")
    ));

    // Reconcile a divergent `ev.state` carrying `SHIFT` with inferred group 0 (bits 13..14 = 0):
    // it decodes temporarily under group 0 (`"A"`), then restores the untouched group-1 state.
    push_xkb_key_event_with_state(&mut xkb, &mut pressed, Some(WIN_A), &mut sink, WIN_A, KC_A, false, SHIFT);
    let evs = drain_window_events(&mut sink);
    assert_eq!(evs.len(), 3);
    assert!(matches!(
        &evs[1],
        (_, WindowEvent::KeyboardInput { event, .. })
            if matches!(&event.logical_key, Key::Character(s) if s.as_str() == "A")
    ));

    // Subsequent unshifted press still decodes from the untouched original group 1 (`"b"`).
    push_xkb_key_event_with_state(&mut xkb, &mut pressed, Some(WIN_A), &mut sink, WIN_A, KC_A, true, 0);
    let evs = drain_window_events(&mut sink);
    assert_eq!(evs.len(), 1);
    assert!(matches!(
        &evs[0],
        (_, WindowEvent::KeyboardInput { event, .. })
            if matches!(&event.logical_key, Key::Character(s) if s.as_str() == "b")
    ));

    // Keymap-reload modifier sync: no-op without an active window, emits fresh modifiers when active.
    xkb.state_mut().unwrap().update_mask(0, 0, u32::from(LOCK), 0, 0, 0);
    sync_active_window_modifiers(&mut xkb, None, &mut sink);
    assert!(drain_window_events(&mut sink).is_empty());

    sync_active_window_modifiers(&mut xkb, Some(WIN_A), &mut sink);
    assert_eq!(
        drain_window_events(&mut sink),
        vec![(wid_a, WindowEvent::ModifiersChanged(Modifiers::from(ModifiersState::CAPS_LOCK)))],
    );

    // If keymap reload leaves `xkb` without a state, sync resets the active window to empty.
    let mut empty_xkb = KeyboardContext::new().expect("create empty keyboard context");
    sync_active_window_modifiers(&mut empty_xkb, Some(WIN_A), &mut sink);
    assert_eq!(
        drain_window_events(&mut sink),
        vec![(wid_a, WindowEvent::ModifiersChanged(Modifiers::default()))],
    );
}

#[test]
fn keymap_reload_events_match_and_coalesce_without_crossing_key_events() {
    let (events, map_parts) = xkb_select_events_masks();
    assert_eq!(
        events,
        xkb::EventType::NEW_KEYBOARD_NOTIFY
            | xkb::EventType::MAP_NOTIFY
            | xkb::EventType::STATE_NOTIFY,
    );
    assert_eq!(map_parts, xkb::MapPart::ALL);
    assert_ne!(map_parts.0 & xkb::MapPart::KEY_SYMS.0, 0);
    assert_ne!(map_parts.0 & xkb::MapPart::MODIFIER_MAP.0, 0);

    let map_ev = |request| xproto::MappingNotifyEvent { request, ..Default::default() };
    assert!(is_keyboard_mapping_notify(&map_ev(xproto::Mapping::MODIFIER.0)));
    assert!(is_keyboard_mapping_notify(&map_ev(xproto::Mapping::KEYBOARD.0)));
    assert!(!is_keyboard_mapping_notify(&map_ev(xproto::Mapping::POINTER.0)));
    assert!(!is_keyboard_mapping_notify(&map_ev(3)));
    assert!(!is_keyboard_mapping_notify(&map_ev(u8::MAX)));

    let mapping = |request| XrbEvent::MappingNotify(map_ev(request));
    let xkb_map = || XrbEvent::XkbMapNotify(xkb::MapNotifyEvent::default());
    let xkb_nkn = || XrbEvent::XkbNewKeyboardNotify(xkb::NewKeyboardNotifyEvent::default());
    let xkb_state = || XrbEvent::XkbStateNotify(xkb::StateNotifyEvent::default());
    let kp = |detail| XrbEvent::KeyPress(xproto::KeyPressEvent { detail, ..Default::default() });

    assert!(is_keymap_reload_event(&xkb_nkn()));
    assert!(is_keymap_reload_event(&xkb_map()));
    assert!(is_keymap_reload_event(&mapping(xproto::Mapping::KEYBOARD.0)));
    assert!(is_keymap_reload_event(&mapping(xproto::Mapping::MODIFIER.0)));
    assert!(!is_keymap_reload_event(&mapping(xproto::Mapping::POINTER.0)));
    assert!(!is_keymap_reload_event(&xkb_state()));
    assert!(!is_keymap_reload_event(&kp(255)));

    // Consecutive reload notifications coalesce into one synchronous reload before KeyPress.
    let mut burst = VecDeque::from([
        xkb_nkn(),
        xkb_map(),
        mapping(xproto::Mapping::KEYBOARD.0),
        mapping(xproto::Mapping::MODIFIER.0),
        kp(255),
    ]);
    assert_eq!(pop_next_xcb_event(&mut burst), Some(xkb_nkn()));
    assert_eq!(pop_next_xcb_event(&mut burst), Some(kp(255)));
    assert_eq!(pop_next_xcb_event(&mut burst), None);

    // Reloads separated by KeyPress or XkbStateNotify are never merged across them.
    let mut interleaved = VecDeque::from([xkb_map(), kp(255), xkb_map(), kp(254)]);
    assert_eq!(pop_next_xcb_event(&mut interleaved), Some(xkb_map()));
    assert_eq!(pop_next_xcb_event(&mut interleaved), Some(kp(255)));
    assert_eq!(pop_next_xcb_event(&mut interleaved), Some(xkb_map()));
    assert_eq!(pop_next_xcb_event(&mut interleaved), Some(kp(254)));
    assert_eq!(pop_next_xcb_event(&mut interleaved), None);

    let mut with_state = VecDeque::from([
        mapping(xproto::Mapping::KEYBOARD.0),
        xkb_state(),
        mapping(xproto::Mapping::KEYBOARD.0),
    ]);
    assert_eq!(pop_next_xcb_event(&mut with_state), Some(mapping(xproto::Mapping::KEYBOARD.0)));
    assert_eq!(pop_next_xcb_event(&mut with_state), Some(xkb_state()));
    assert_eq!(pop_next_xcb_event(&mut with_state), Some(mapping(xproto::Mapping::KEYBOARD.0)));
    assert_eq!(pop_next_xcb_event(&mut with_state), None);

    // Pointer MappingNotify does not trigger or get swallowed by reload coalescing.
    let mut with_pointer = VecDeque::from([
        mapping(xproto::Mapping::KEYBOARD.0),
        mapping(xproto::Mapping::POINTER.0),
        mapping(xproto::Mapping::KEYBOARD.0),
    ]);
    assert_eq!(pop_next_xcb_event(&mut with_pointer), Some(mapping(xproto::Mapping::KEYBOARD.0)));
    assert_eq!(pop_next_xcb_event(&mut with_pointer), Some(mapping(xproto::Mapping::POINTER.0)));
    assert_eq!(pop_next_xcb_event(&mut with_pointer), Some(mapping(xproto::Mapping::KEYBOARD.0)));
    assert_eq!(pop_next_xcb_event(&mut with_pointer), None);
}

#[test]
fn xim_replayed_key_preserves_event_modifier_state_after_xkb_clears() {
    const KEYMAP: &str = r#"xkb_keymap {
        xkb_keycodes "test" {
            minimum = 8;
            maximum = 255;
            <AE12> = 21;
            <LCTL> = 37;
            <AC01> = 38;
            <LFSH> = 50;
            <AB04> = 55;
            <NMLK> = 77;
        };
        xkb_types "test" {
            type "ONE_LEVEL" {
                modifiers = none;
                level_name[Level1] = "Any";
            };
            type "TWO_LEVEL" {
                modifiers = Shift;
                map[Shift] = Level2;
                level_name[Level1] = "Base";
                level_name[Level2] = "Shift";
            };
        };
        xkb_compat "test" {};
        xkb_symbols "test" {
            key <AE12> { [ dead_acute ] };
            key <LCTL> { [ Control_L ] };
            key <AC01> { type = "TWO_LEVEL", [ a, A ] };
            key <LFSH> { [ Shift_L ] };
            key <AB04> { type = "TWO_LEVEL", [ v, V ] };
            key <NMLK> { [ Num_Lock ] };
            modifier_map Shift { <LFSH> };
            modifier_map Control { <LCTL> };
            modifier_map Mod2 { <NMLK> };
        };
    };"#;
    const COMPOSE: &str = "<dead_acute> <a> : \"á\" aacute\n";
    const SHIFT: u16 = 0x01;
    const CTRL: u16 = 0x04;
    const MOD2: u16 = 0x10;
    const IBUS_HANDLED: u32 = 1 << 24;
    const IBUS_IGNORED: u32 = 1 << 25;
    const WIN: u32 = 42;
    const KC_DEAD: u32 = 21;
    const KC_A: u32 = 38;
    const KC_V: u32 = 55;

    // Upper IM-private bits are masked out; low 16 bits (modifiers + XKB group) remain intact.
    assert_eq!(x11_key_state_from_xlib(0x15 | IBUS_HANDLED | IBUS_IGNORED), SHIFT | CTRL | MOD2);
    assert_eq!(x11_key_state_from_xlib(0x2015 | IBUS_IGNORED), 0x2015);

    if XkbContext::new().is_none() {
        assert!(std::env::var_os("CI").is_none(), "libxkbcommon.so must be loadable on Linux CI");
        return;
    }
    let mut xkb = KeyboardContext::from_in_memory(KEYMAP, COMPOSE, "en_US.UTF-8")
        .expect("compile in-memory keymap");
    let mut pressed = FxHashSet::default();
    let mut composing = FxHashSet::default();
    let wid = make_window_id(WIN);
    // Simulate XTest Ctrl+Shift+V (state = 0x15 with NumLock) replayed by IBus after Shift↑/Ctrl↑
    // already cleared live XKB state back to locked Mod2 (NumLock) only.
    xkb.state_mut().unwrap().update_mask(0, 0, u32::from(MOD2), 0, 0, 0);
    let mut evs = Vec::new();
    dispatch_xim_replayed_key(
        &mut xkb, &mut pressed, &composing, Some(WIN), true, WIN, KC_V, true,
        x11_key_state_from_xlib(0x15 | IBUS_IGNORED), |w, ev| evs.push((w, ev)),
    );
    let chord = ModifiersState::CONTROL | ModifiersState::SHIFT | ModifiersState::NUM_LOCK;
    assert_eq!(evs.len(), 3);
    assert_eq!(evs[0], (wid, WindowEvent::ModifiersChanged(Modifiers::from(chord))));
    assert!(matches!(
        &evs[1],
        (w, WindowEvent::KeyboardInput { event, .. })
            if *w == wid && event.state == ElementState::Pressed
                && matches!(&event.logical_key, Key::Character(s) if s.as_str() == "V")
    ));
    assert_eq!(evs[2], (wid, WindowEvent::ModifiersChanged(Modifiers::from(ModifiersState::NUM_LOCK))));
    let st = xkb.state_mut().unwrap();
    assert_eq!(st.modifiers(), ModifiersState::NUM_LOCK);
    assert_eq!(st.serialize_mods(xkb_state_component::XKB_STATE_MODS_DEPRESSED), 0);
    assert_eq!(st.serialize_mods(xkb_state_component::XKB_STATE_MODS_LOCKED), u32::from(MOD2));

    // Replayed release also brackets with the event's state and releases the key cleanly.
    evs.clear();
    dispatch_xim_replayed_key(&mut xkb, &mut pressed, &composing, Some(WIN), true, WIN, KC_V, false, 0x15, |w, ev| evs.push((w, ev)));
    assert_eq!(evs.len(), 3);
    assert!(!pressed.contains(&KC_V));

    // Without NumLock (live state empty): brackets with Control|Shift and restores empty.
    xkb.state_mut().unwrap().update_mask(0, 0, 0, 0, 0, 0);
    evs.clear();
    dispatch_xim_replayed_key(&mut xkb, &mut pressed, &composing, Some(WIN), true, WIN, KC_V, true, SHIFT | CTRL, |w, ev| evs.push((w, ev)));
    assert_eq!(evs[0], (wid, WindowEvent::ModifiersChanged(Modifiers::from(ModifiersState::CONTROL | ModifiersState::SHIFT))));
    assert_eq!(evs[2], (wid, WindowEvent::ModifiersChanged(Modifiers::default())));
    dispatch_xim_replayed_key(&mut xkb, &mut pressed, &composing, Some(WIN), true, WIN, KC_V, false, SHIFT | CTRL, |_, _| {});

    // Physical key whose live XKB state already matches emits no extra ModifiersChanged.
    xkb.state_mut().unwrap().update_mask(u32::from(SHIFT | CTRL), 0, u32::from(MOD2), 0, 0, 0);
    evs.clear();
    dispatch_xim_replayed_key(&mut xkb, &mut pressed, &composing, Some(WIN), true, WIN, KC_V, true, 0x15, |w, ev| evs.push((w, ev)));
    assert_eq!(evs.len(), 1);
    dispatch_xim_replayed_key(&mut xkb, &mut pressed, &composing, Some(WIN), true, WIN, KC_V, false, 0x15, |_, _| {});

    // Dead-key compose sequence through replayed keys continues to compose cleanly.
    xkb.state_mut().unwrap().update_mask(0, 0, 0, 0, 0, 0);
    evs.clear();
    dispatch_xim_replayed_key(&mut xkb, &mut pressed, &composing, Some(WIN), true, WIN, KC_DEAD, true, 0, |w, ev| evs.push((w, ev)));
    dispatch_xim_replayed_key(&mut xkb, &mut pressed, &composing, Some(WIN), true, WIN, KC_A, true, 0, |w, ev| evs.push((w, ev)));
    assert!(matches!(&evs[0], (_, WindowEvent::KeyboardInput { event, .. }) if matches!(event.logical_key, Key::Dead(_))));
    assert!(matches!(&evs[1], (_, WindowEvent::KeyboardInput { event, .. }) if matches!(&event.logical_key, Key::Character(s) if s.as_str() == "á")));

    // Composing window, missing window, or keycode 0 emits nothing.
    evs.clear();
    dispatch_xim_replayed_key(&mut xkb, &mut pressed, &composing, Some(WIN), false, WIN, KC_V, true, 0x15, |w, ev| evs.push((w, ev)));
    dispatch_xim_replayed_key(&mut xkb, &mut pressed, &composing, Some(WIN), true, WIN, 0, false, 0x15, |w, ev| evs.push((w, ev)));
    composing.insert(WIN);
    dispatch_xim_replayed_key(&mut xkb, &mut pressed, &composing, Some(WIN), true, WIN, KC_V, true, 0x15, |w, ev| evs.push((w, ev)));
    assert!(evs.is_empty());

    // `stamp_key_time` records non-zero X11 timestamps, skips `CurrentTime` (0), and leaves
    // bracketing `ModifiersChanged` events untouched.
    composing.remove(&WIN);
    for (raw, expected) in [(42_u32, Some(std::time::Duration::from_millis(42))), (0_u32, None)] {
        evs.clear();
        dispatch_xim_replayed_key(
            &mut xkb, &mut pressed, &composing, Some(WIN), true, WIN, KC_A, true, SHIFT,
            |w, ev| evs.push((w, super::input::stamp_key_time(ev, raw))),
        );
        assert!(evs.iter().any(|(_, ev)| matches!(ev, WindowEvent::ModifiersChanged(_))));
        assert!(evs.iter().any(|(_, ev)| matches!(ev, WindowEvent::KeyboardInput { time, .. } if *time == expected)));
        dispatch_xim_replayed_key(&mut xkb, &mut pressed, &composing, Some(WIN), true, WIN, KC_A, false, 0, |_, _| {});
    }
}

#[test]
fn translate_ime_event_keeps_next_preedit_after_commit_without_restart() {
    const WIN: u32 = 0x42;
    let mut composing = FxHashSet::default();

    let start = translate_ime_event(&mut composing, WIN, ImeEvent::Start, true, true);
    assert!(matches!(start, Some(WindowEvent::Ime(Ime::Preedit(ref s, Some((0, 0))))) if s.is_empty()));
    assert!(composing.contains(&WIN));

    let first = translate_ime_event(&mut composing, WIN, ImeEvent::Update("간".into(), 3), true, true);
    assert!(matches!(first, Some(WindowEvent::Ime(Ime::Preedit(ref s, Some((3, 3))))) if s == "간"));

    // Simulate `XimDrainedEvent::Commit` clearing `composing_windows` while the IM keeps its
    // preedit callback session open and immediately draws the next Hangul syllable.
    composing.remove(&WIN);
    assert!(translate_ime_event(&mut composing, WIN, ImeEvent::Update(String::new(), 0), true, true).is_none());
    assert!(!composing.contains(&WIN));

    let next = translate_ime_event(&mut composing, WIN, ImeEvent::Update("나".into(), 3), true, true);
    assert!(matches!(next, Some(WindowEvent::Ime(Ime::Preedit(ref s, Some((3, 3))))) if s == "나"));
    assert!(composing.contains(&WIN));

    let end = translate_ime_event(&mut composing, WIN, ImeEvent::End, true, true);
    assert!(matches!(end, Some(WindowEvent::Ime(Ime::Preedit(ref s, None))) if s.is_empty()));
    assert!(!composing.contains(&WIN));

    // Stale-generation or inactive updates must never reopen composition.
    assert!(translate_ime_event(&mut composing, WIN, ImeEvent::Update("다".into(), 3), false, true).is_none());
    assert!(translate_ime_event(&mut composing, WIN, ImeEvent::Update("다".into(), 3), true, false).is_none());
    assert!(!composing.contains(&WIN));
}

#[test]
fn xi2_scroll_valuators_preserve_first_step_across_startup_slave_switch_and_enter() {
    use crate::event::MouseScrollSource;
    use rune_x11::xinput::{
        ChangeReason, DeviceChangedEvent, DeviceClass, DeviceClassData, ScrollClass, ScrollType,
        ValuatorClass, XIDeviceInfo,
    };

    const MASTER_PTR: u16 = 2;
    const POINTER_SLAVE: u16 = 6;
    const WHEEL_SLAVE: u16 = 7;
    const XI_SLAVE_POINTER: u16 = 3;

    let valuator = |sourceid: u16, number: u16, val: i32| DeviceClass {
        type_: 2,
        sourceid,
        data: DeviceClassData::Valuator(ValuatorClass {
            number,
            label: 0,
            min: fp(0),
            max: fp(0),
            value: fp(val),
            resolution: 0,
            mode: 0,
        }),
    };
    let scroll = |sourceid: u16, number: u16, scroll_type: ScrollType, inc: i32| DeviceClass {
        type_: 3,
        sourceid,
        data: DeviceClassData::Scroll(ScrollClass {
            number,
            scroll_type,
            flags: 0,
            increment: fp(inc),
        }),
    };
    let make_infos = |h_val: i32, v_val: i32| {
        vec![
            XIDeviceInfo {
                deviceid: POINTER_SLAVE,
                type_: XI_SLAVE_POINTER,
                attachment: MASTER_PTR,
                enabled: true,
                name: b"xwayland-relative-pointer".to_vec(),
                classes: vec![valuator(POINTER_SLAVE, 0, 0), valuator(POINTER_SLAVE, 1, 0)],
            },
            // Put ScrollClass before ValuatorClass on vertical axis to verify order independence.
            XIDeviceInfo {
                deviceid: WHEEL_SLAVE,
                type_: XI_SLAVE_POINTER,
                attachment: MASTER_PTR,
                enabled: true,
                name: b"xwayland-pointer".to_vec(),
                classes: vec![
                    valuator(WHEEL_SLAVE, 2, h_val),
                    scroll(WHEEL_SLAVE, 2, ScrollType::HORIZONTAL, 15),
                    scroll(WHEEL_SLAVE, 3, ScrollType::VERTICAL, 15),
                    valuator(WHEEL_SLAVE, 3, v_val),
                ],
            },
        ]
    };

    let mut valuators = DeviceValuators::default();
    let candidates = valuators.apply_query_device_infos(&make_infos(0, 120));
    assert_eq!(candidates, vec![(WHEEL_SLAVE, false)]);
    valuators.sources.insert(WHEEL_SLAVE, MouseScrollSource::Wheel);

    // 1. First two wheel steps right after startup: first step must NOT be dropped.
    let v_mask = [1u32 << 3];
    assert_eq!(decode_xi_scroll_valuators(WHEEL_SLAVE, &v_mask, &[fp(135)], &mut valuators), (0.0, -1.0));
    assert_eq!(decode_xi_scroll_valuators(WHEEL_SLAVE, &v_mask, &[fp(150)], &mut valuators), (0.0, -1.0));

    // 2. XWayland pointer move -> slave switch to pointer-only slave, then wheel turn -> slave
    // switch back to wheel slave carrying pre-motion position 150. Neither drops the next step or
    // requires reclassifying the known wheel device.
    let to_pointer = DeviceChangedEvent {
        sequence: 1,
        deviceid: MASTER_PTR,
        time: 10,
        sourceid: POINTER_SLAVE,
        reason: ChangeReason::SLAVE_SWITCH,
        classes: vec![valuator(POINTER_SLAVE, 0, 10), valuator(POINTER_SLAVE, 1, 20)],
    };
    assert_eq!(valuators.apply_device_changed_event(&to_pointer), None);
    assert_eq!(valuators.scroll[&(WHEEL_SLAVE, 3)].last_value, Some(150.0));
    assert_eq!(valuators.source_of(WHEEL_SLAVE), MouseScrollSource::Wheel);

    let to_wheel = DeviceChangedEvent {
        sequence: 2,
        deviceid: MASTER_PTR,
        time: 11,
        sourceid: WHEEL_SLAVE,
        reason: ChangeReason::SLAVE_SWITCH,
        classes: vec![
            valuator(WHEEL_SLAVE, 2, 0),
            scroll(WHEEL_SLAVE, 2, ScrollType::HORIZONTAL, 15),
            valuator(WHEEL_SLAVE, 3, 150),
            scroll(WHEEL_SLAVE, 3, ScrollType::VERTICAL, 15),
        ],
    };
    assert_eq!(valuators.apply_device_changed_event(&to_wheel), None);
    assert_eq!(valuators.source_of(WHEEL_SLAVE), MouseScrollSource::Wheel);
    assert_eq!(decode_xi_scroll_valuators(WHEEL_SLAVE, &v_mask, &[fp(165)], &mut valuators), (0.0, -1.0));
    assert_eq!(decode_xi_scroll_valuators(WHEEL_SLAVE, &v_mask, &[fp(180)], &mut valuators), (0.0, -1.0));

    // 3. Pointer leaves window, user scrolls +50 steps outside (180 -> 930) and +2 horizontal
    // steps (0 -> 30), then pointer re-enters. Syncing from XIQueryDevice prevents both a 51-step
    // jump and dropping the first step after entry.
    valuators.sync_positions_from_infos(&make_infos(30, 930));
    assert_eq!(decode_xi_scroll_valuators(WHEEL_SLAVE, &v_mask, &[fp(945)], &mut valuators), (0.0, -1.0));
    assert_eq!(decode_xi_scroll_valuators(WHEEL_SLAVE, &v_mask, &[fp(960)], &mut valuators), (0.0, -1.0));
    assert_eq!(decode_xi_scroll_valuators(WHEEL_SLAVE, &[1u32 << 2], &[fp(45)], &mut valuators), (-1.0, 0.0));

    // 4. Newly hotplugged scroll device via XI_DeviceChanged requests classification and seeds
    // position immediately; missing device on sync_positions_from_infos clears to None safely.
    let hotplug = DeviceChangedEvent {
        sequence: 3,
        deviceid: MASTER_PTR,
        time: 20,
        sourceid: 9,
        reason: ChangeReason::SLAVE_SWITCH,
        classes: vec![valuator(9, 3, 60), scroll(9, 3, ScrollType::VERTICAL, 15)],
    };
    assert_eq!(valuators.apply_device_changed_event(&hotplug), Some((9, false)));
    assert_eq!(decode_xi_scroll_valuators(9, &v_mask, &[fp(75)], &mut valuators), (0.0, -1.0));
    valuators.sync_positions_from_infos(&make_infos(45, 960));
    assert_eq!(valuators.scroll[&(9, 3)].last_value, None);
    assert_eq!(valuators.scroll[&(WHEEL_SLAVE, 3)].last_value, Some(960.0));
}
