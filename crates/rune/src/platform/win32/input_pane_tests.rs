use super::{
    ComApartmentState, ComInit, Effect, Event, PaneVisibility, PreInitInputPane,
    RPC_E_CHANGED_MODE_HR, ScreenRect, State, classify_com_init_hr, dpi_to_scale,
    keyboard_inset_from_rects, run_com_guarded, step,
};

#[test]
fn docked_keyboard_overlap_converts_with_dpi_scale() {
    // 1920x1080 maximized window on primary monitor, 450 px docked touch keyboard at bottom.
    let client = ScreenRect::new(0, 32, 1920, 1032);
    let pane = ScreenRect::new(0, 630, 1920, 1080);

    // 100% DPI (96): 1032 - 630 = 402 physical px -> 402.0 logical points.
    assert_eq!(keyboard_inset_from_rects(client, pane, dpi_to_scale(96, 1.0)), 402.0);
    // 125% DPI (120): 402 / 1.25 = 321.6.
    assert!((keyboard_inset_from_rects(client, pane, dpi_to_scale(120, 1.0)) - 321.6).abs() < 1e-4);
    // 150% DPI (144): 402 / 1.5 = 268.0.
    assert_eq!(keyboard_inset_from_rects(client, pane, dpi_to_scale(144, 1.0)), 268.0);
    // 200% DPI (192): 402 / 2.0 = 201.0.
    assert_eq!(keyboard_inset_from_rects(client, pane, dpi_to_scale(192, 1.0)), 201.0);
}

#[test]
fn dpi_to_scale_falls_back_cleanly() {
    assert_eq!(dpi_to_scale(96, 2.0), 1.0);
    assert_eq!(dpi_to_scale(144, 1.0), 1.5);
    assert_eq!(dpi_to_scale(0, 1.75), 1.75);
    assert_eq!(dpi_to_scale(0, 0.0), 1.0);
    assert_eq!(dpi_to_scale(0, -2.0), 1.0);
    assert_eq!(dpi_to_scale(0, f32::NAN), 1.0);
    assert_eq!(dpi_to_scale(0, f32::INFINITY), 1.0);
}

#[test]
fn floating_and_empty_rects_report_zero_overlap() {
    let client = ScreenRect::new(100, 100, 1100, 900);
    // Windows reports an empty RECT {0,0,0,0} when the touch keyboard is floating or hidden.
    assert_eq!(keyboard_inset_from_rects(client, ScreenRect::EMPTY, 1.0), 0.0);
    // Zero-width, zero-height, and inverted rects also report zero.
    assert_eq!(keyboard_inset_from_rects(client, ScreenRect::new(0, 600, 0, 1080), 1.0), 0.0);
    assert_eq!(keyboard_inset_from_rects(client, ScreenRect::new(0, 600, 1920, 600), 1.0), 0.0);
    assert_eq!(keyboard_inset_from_rects(client, ScreenRect::new(500, 800, 200, 600), 1.0), 0.0);
    // Minimized / empty client rect reports zero.
    assert_eq!(keyboard_inset_from_rects(ScreenRect::EMPTY, ScreenRect::new(0, 600, 1920, 1080), 1.0), 0.0);
    // Non-finite or non-positive DPI scale reports zero.
    assert_eq!(keyboard_inset_from_rects(client, ScreenRect::new(0, 600, 1920, 1080), 0.0), 0.0);
    assert_eq!(keyboard_inset_from_rects(client, ScreenRect::new(0, 600, 1920, 1080), -1.5), 0.0);
    assert_eq!(keyboard_inset_from_rects(client, ScreenRect::new(0, 600, 1920, 1080), f32::NAN), 0.0);
}

#[test]
fn split_keyboard_and_non_overlapping_window_edges() {
    // Split keyboard docked on the left half of the bottom edge.
    let split_left = ScreenRect::new(0, 720, 700, 1080);
    // Window spanning the left side overlaps horizontally -> reports bottom inset.
    assert_eq!(keyboard_inset_from_rects(ScreenRect::new(200, 100, 1000, 960), split_left, 1.5), 160.0);
    // Window docked purely on the right half does not intersect the left split -> 0.0.
    assert_eq!(keyboard_inset_from_rects(ScreenRect::new(700, 100, 1800, 960), split_left, 1.5), 0.0);
    // Window sitting strictly above the keyboard (touching edge y == 720) -> 0.0.
    assert_eq!(keyboard_inset_from_rects(ScreenRect::new(0, 100, 1200, 720), split_left, 1.0), 0.0);
    assert_eq!(keyboard_inset_from_rects(ScreenRect::new(0, 100, 1200, 650), split_left, 1.0), 0.0);
}

#[test]
fn multi_monitor_negative_coordinates_and_extreme_bounds() {
    // Secondary monitor positioned to the left of primary: [-1920, 0] .. [0, 1080].
    let left_client = ScreenRect::new(-1820, 100, -100, 1000);
    let left_pane = ScreenRect::new(-1920, 700, 0, 1080);
    // Overlap = 1000 - 700 = 300 px at 1.25x -> 240.0 logical points.
    assert_eq!(keyboard_inset_from_rects(left_client, left_pane, 1.25), 240.0);

    // Pane on primary monitor does not affect window on left monitor.
    let primary_pane = ScreenRect::new(0, 700, 1920, 1080);
    assert_eq!(keyboard_inset_from_rects(left_client, primary_pane, 1.0), 0.0);

    // Secondary monitor positioned above primary: [0, -1080] .. [1920, 0].
    let top_client = ScreenRect::new(100, -980, 1500, -40);
    let top_pane = ScreenRect::new(0, -340, 1920, 0);
    // Overlap = -40 - (-340) = 300 px at 2.0x -> 150.0 logical points.
    assert_eq!(keyboard_inset_from_rects(top_client, top_pane, 2.0), 150.0);

    // Extreme i32 coordinates must not overflow.
    let extreme_client = ScreenRect::new(i32::MIN + 100, -500, i32::MIN + 1000, 500);
    let extreme_pane = ScreenRect::new(i32::MIN, 200, i32::MAX, 1000);
    assert_eq!(keyboard_inset_from_rects(extreme_client, extreme_pane, 1.0), 300.0);
}

#[test]
fn full_overlap_and_window_move_resize_clamping() {
    let pane = ScreenRect::new(0, 600, 1920, 1080);

    // Full overlap: small window sits entirely inside the keyboard band -> clamped to client height.
    let small_covered = ScreenRect::new(200, 700, 800, 900);
    assert_eq!(keyboard_inset_from_rects(small_covered, pane, 2.0), 100.0);

    // Pane taller than client (extending above client.top and below client.bottom) clamps cleanly.
    let taller_pane = ScreenRect::new(0, 100, 1920, 1200);
    assert_eq!(keyboard_inset_from_rects(ScreenRect::new(100, 300, 900, 540), taller_pane, 1.5), 160.0);

    // Fullscreen window where docked keyboard ends above taskbar (y=1032) still lifts past pane.top.
    let fullscreen = ScreenRect::new(0, 0, 1920, 1080);
    let above_taskbar_pane = ScreenRect::new(0, 680, 1920, 1032);
    assert_eq!(keyboard_inset_from_rects(fullscreen, above_taskbar_pane, 1.0), 400.0);

    // RTL mirrored corners normalize cleanly.
    let rtl = ScreenRect::from_corners((1200, 100), (200, 900));
    assert_eq!(rtl, ScreenRect::new(200, 100, 1200, 900));
    assert_eq!(keyboard_inset_from_rects(rtl, pane, 1.0), 300.0);

    // Track state across window move up/down and resize shrink/grow while keyboard stays shown.
    let mut s = State::default();
    let show_fx: Vec<_> = step(&mut s, Event::Showing(pane)).into_iter().collect();
    assert_eq!(show_fx, vec![Effect::RequestWake]);

    // Move window down into keyboard.
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncGeometry {
            client: ScreenRect::new(100, 200, 900, 750),
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty());
    assert_eq!(s.inset, 150.0);

    // Shrink window height so it is completely covered -> clamps to new height (80 px).
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncGeometry {
            client: ScreenRect::new(100, 670, 900, 750),
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty());
    assert_eq!(s.inset, 80.0);

    // Move window above the keyboard -> inset drops to 0.0 while pane stays visible.
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncGeometry {
            client: ScreenRect::new(100, 50, 900, 550),
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty());
    assert_eq!(s.inset, 0.0);
    assert!(s.is_visible());

    // Hide clears everything.
    let hide_fx: Vec<_> = step(&mut s, Event::Hiding).into_iter().collect();
    assert_eq!(hide_fx, vec![Effect::RequestWake]);
    assert_eq!(s.inset, 0.0);
    assert_eq!(s.visibility, PaneVisibility::Hidden);
}

#[test]
fn touch_invocation_guards_mouse_keyboard_hardware_and_visibility() {
    let client = ScreenRect::new(0, 0, 1920, 1080);
    let pane = ScreenRect::new(0, 680, 1920, 1080);
    let mut s = State::default();

    // 1. Mouse click or keyboard Tab focus (`field_tap = false`) never invokes the touch keyboard.
    assert!(!s.needs_live_location_probe(true, true, false));
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncFocus {
            window_focused: true,
            editable: true,
            field_tap: false,
            live_pane_rect: None,
            client,
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty());
    assert_eq!(s.visibility, PaneVisibility::Hidden);

    // 2. Non-editable / `InputMode::None` (`editable = false`) never invokes even on touch tap.
    assert!(!s.needs_live_location_probe(true, false, true));
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncFocus {
            window_focused: true,
            editable: false,
            field_tap: true,
            live_pane_rect: None,
            client,
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty());

    // 3. Unfocused window never invokes.
    assert!(!s.needs_live_location_probe(false, true, true));

    // 4. Touch tap on focused editable field with hidden pane invokes `TogglePane` once.
    assert!(s.needs_live_location_probe(true, true, true));
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncFocus {
            window_focused: true,
            editable: true,
            field_tap: true,
            live_pane_rect: Some(ScreenRect::EMPTY),
            client,
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(fx, vec![Effect::TogglePane]);
    assert_eq!(s.visibility, PaneVisibility::ShowPending);

    // 5. Rapid second touch tap while `ShowPending` does NOT emit a second `TogglePane`.
    assert!(!s.needs_live_location_probe(true, true, true));
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncFocus {
            window_focused: true,
            editable: true,
            field_tap: true,
            live_pane_rect: None,
            client,
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty());

    // 6. `Showing` confirms `Visible { invoked_by_rune: true }`.
    let fx: Vec<_> = step(&mut s, Event::Showing(pane)).into_iter().collect();
    assert_eq!(fx, vec![Effect::RequestWake]);
    assert_eq!(
        s.visibility,
        PaneVisibility::Visible {
            invoked_by_rune: true
        }
    );

    // 7. Re-tapping while already visible does NOT toggle (would hide the keyboard).
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncFocus {
            window_focused: true,
            editable: true,
            field_tap: true,
            live_pane_rect: Some(pane),
            client,
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty());

    // 8. Window focus loss does NOT toggle the pane off.
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncFocus {
            window_focused: false,
            editable: false,
            field_tap: false,
            live_pane_rect: None,
            client,
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty());
    assert_eq!(
        s.visibility,
        PaneVisibility::Visible {
            invoked_by_rune: true
        }
    );

    // 9. Leaving editable focus inside our focused window dismisses the Rune-invoked pane when
    //    live `Location()` confirms it is still shown.
    assert!(s.needs_live_location_probe(true, false, false));
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncFocus {
            window_focused: true,
            editable: false,
            field_tap: false,
            live_pane_rect: Some(pane),
            client,
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(fx, vec![Effect::TogglePane]);
    assert_eq!(s.visibility, PaneVisibility::HidePending);

    // 10. `Hiding` settles to `Hidden` and resets inset to `0.0`.
    let fx: Vec<_> = step(&mut s, Event::Hiding).into_iter().collect();
    assert_eq!(fx, vec![Effect::RequestWake]);
    assert_eq!(s.visibility, PaneVisibility::Hidden);
    assert_eq!(s.inset, 0.0);
}

#[test]
fn hardware_keyboard_suppresses_auto_invoke_until_tablet_mode_or_manual_show() {
    let client = ScreenRect::new(0, 0, 1920, 1080);
    let pane = ScreenRect::new(0, 680, 1920, 1080);
    let mut s = State::default();

    // Hardware key while pane is hidden marks hardware keyboard active.
    let fx: Vec<_> = step(&mut s, Event::HardwareKeyPressed).into_iter().collect();
    assert!(fx.is_empty());
    assert!(s.hardware_keyboard_active);

    // Touch tap does not pop up the touch keyboard while hardware keyboard is driving input.
    assert!(!s.needs_live_location_probe(true, true, true));
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncFocus {
            window_focused: true,
            editable: true,
            field_tap: true,
            live_pane_rect: None,
            client,
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty());
    assert_eq!(s.visibility, PaneVisibility::Hidden);

    // Entering tablet posture clears hardware-keyboard suppression.
    let fx: Vec<_> = step(&mut s, Event::TabletModeEntered).into_iter().collect();
    assert!(fx.is_empty());
    assert!(!s.hardware_keyboard_active);
    assert!(s.needs_live_location_probe(true, true, true));

    // Keys typed while the touch keyboard IS visible do not trigger hardware-keyboard suppression.
    let fx: Vec<_> = step(&mut s, Event::Showing(pane)).into_iter().collect();
    assert_eq!(fx, vec![Effect::RequestWake]);
    let fx: Vec<_> = step(&mut s, Event::HardwareKeyPressed).into_iter().collect();
    assert!(fx.is_empty());
    assert!(!s.hardware_keyboard_active);
    assert_eq!(
        s.visibility,
        PaneVisibility::Visible {
            invoked_by_rune: false
        }
    );

    // Manually opened touch keyboard (`invoked_by_rune: false`) is NOT auto-dismissed on blur.
    assert!(!s.needs_live_location_probe(true, false, false));
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncFocus {
            window_focused: true,
            editable: false,
            field_tap: false,
            live_pane_rect: None,
            client,
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty());
}

#[test]
fn live_location_prevents_toggle_inversion_and_recovers_from_failures() {
    let client = ScreenRect::new(0, 0, 1920, 1080);
    let pane = ScreenRect::new(0, 680, 1920, 1080);
    let mut s = State::default();

    // Even if `Showing` hasn't arrived yet, a non-empty live `Location()` skips `Toggle` and
    // updates the inset immediately.
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncFocus {
            window_focused: true,
            editable: true,
            field_tap: true,
            live_pane_rect: Some(pane),
            client,
            dpi_scale: 2.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty());
    assert_eq!(s.inset, 200.0);
    assert!(s.is_visible());

    // Simulate Rune-invoked visible pane whose live `Location()` is already empty (user closed it
    // before `Hiding` arrived): leaving focus clears to `Hidden` WITHOUT calling `TogglePane`.
    s.visibility = PaneVisibility::Visible {
        invoked_by_rune: true,
    };
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncFocus {
            window_focused: true,
            editable: false,
            field_tap: false,
            live_pane_rect: Some(ScreenRect::EMPTY),
            client,
            dpi_scale: 2.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty());
    assert_eq!(s.visibility, PaneVisibility::Hidden);
    assert_eq!(s.inset, 0.0);

    // `ToggleFailed` rolls back `ShowPending -> Hidden` and `HidePending -> Visible`.
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncFocus {
            window_focused: true,
            editable: true,
            field_tap: true,
            live_pane_rect: Some(ScreenRect::EMPTY),
            client,
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(fx, vec![Effect::TogglePane]);
    let fx: Vec<_> = step(&mut s, Event::ToggleFailed).into_iter().collect();
    assert!(fx.is_empty());
    assert_eq!(s.visibility, PaneVisibility::Hidden);

    s.visibility = PaneVisibility::HidePending;
    let fx: Vec<_> = step(&mut s, Event::ToggleFailed).into_iter().collect();
    assert!(fx.is_empty());
    assert_eq!(
        s.visibility,
        PaneVisibility::Visible {
            invoked_by_rune: true
        }
    );

    // `WindowDestroyed` resets inset and visibility.
    s.inset = 320.0;
    s.pane_rect = pane;
    let fx: Vec<_> = step(&mut s, Event::WindowDestroyed).into_iter().collect();
    assert!(fx.is_empty());
    assert_eq!(s.visibility, PaneVisibility::Hidden);
    assert_eq!(s.pane_rect, ScreenRect::EMPTY);
    assert_eq!(s.inset, 0.0);
}

#[test]
fn failed_location_probe_skips_toggle_in_both_directions() {
    let client = ScreenRect::new(0, 0, 1920, 1080);
    let pane = ScreenRect::new(0, 680, 1920, 1080);
    let mut s = State::default();

    // When `Location()` fails (`live_pane_rect: None`), tapping an editable field must fail safely
    // by skipping `TogglePane` so an already-visible touch keyboard is never accidentally hidden.
    assert!(s.needs_live_location_probe(true, true, true));
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncFocus {
            window_focused: true,
            editable: true,
            field_tap: true,
            live_pane_rect: None,
            client,
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty());
    assert_eq!(s.visibility, PaneVisibility::Hidden);

    // Likewise, blurring a Rune-invoked visible pane when `Location()` fails skips `TogglePane`
    // so an already-dismissed keyboard is never accidentally re-opened.
    s.visibility = PaneVisibility::Visible {
        invoked_by_rune: true,
    };
    s.pane_rect = pane;
    s.inset = 400.0;
    assert!(s.needs_live_location_probe(true, false, false));
    let fx: Vec<_> = step(
        &mut s,
        Event::SyncFocus {
            window_focused: true,
            editable: false,
            field_tap: false,
            live_pane_rect: None,
            client,
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty());
    assert_eq!(
        s.visibility,
        PaneVisibility::Visible {
            invoked_by_rune: true
        }
    );
    assert_eq!(s.inset, 400.0);
}

#[test]
fn com_apartment_classification_and_panic_guard() {
    assert_eq!(classify_com_init_hr(0), ComInit::NeedsUninit); // S_OK
    assert_eq!(classify_com_init_hr(1), ComInit::NeedsUninit); // S_FALSE
    assert_eq!(classify_com_init_hr(RPC_E_CHANGED_MODE_HR), ComInit::WrongApartment);
    assert_eq!(classify_com_init_hr(-2147467259), ComInit::Failed); // E_FAIL

    let mut apt = ComApartmentState::initialized();
    assert!(apt.take_uninit());
    assert!(!apt.take_uninit());

    assert!(run_com_guarded(|| {}));
    assert!(!run_com_guarded(|| panic!("synthetic COM callback panic")));
}

#[test]
fn pre_init_hardware_key_replays_on_install_and_suppresses_touch_toggle() {
    let client = ScreenRect::new(0, 0, 1280, 720);
    let mut pre = PreInitInputPane::default();
    pre.note_hardware_key();

    let mut hidden_state = State::default();
    pre.replay_into(&mut hidden_state);
    assert!(hidden_state.hardware_keyboard_active);
    let fx: Vec<_> = step(
        &mut hidden_state,
        Event::SyncFocus {
            window_focused: true,
            editable: true,
            field_tap: true,
            live_pane_rect: Some(ScreenRect::EMPTY),
            client,
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert!(fx.is_empty(), "latched hardware key must suppress TogglePane on install");

    // If the touch keyboard was already visible when installed, replaying preserves active touch mode.
    let mut visible_state = State::default();
    for _effect in step(&mut visible_state, Event::Showing(ScreenRect::new(0, 400, 1280, 720))) {}
    pre.replay_into(&mut visible_state);
    assert!(!visible_state.hardware_keyboard_active);
}

#[test]
fn pre_init_tablet_mode_clears_latched_hardware_key_before_install() {
    let client = ScreenRect::new(0, 0, 1280, 720);
    let mut pre = PreInitInputPane::default();
    pre.note_hardware_key();
    pre.note_tablet_mode_entered();

    let mut state = State::default();
    pre.replay_into(&mut state);
    assert!(!state.hardware_keyboard_active);
    let fx: Vec<_> = step(
        &mut state,
        Event::SyncFocus {
            window_focused: true,
            editable: true,
            field_tap: true,
            live_pane_rect: Some(ScreenRect::EMPTY),
            client,
            dpi_scale: 1.0,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(fx, vec![Effect::TogglePane]);
}
