use super::*;
use crate::popup::{PopupAnchorRect, PopupId};

#[test]
fn lifecycle_maps_only_after_first_frame_and_drops_surface_before_window() {
    let mut state = X11PopupState::Closed;
    let phys = X11Rect::new(100, 120, 220, 140);
    let logical = PopupAnchorRect::new(10.0, 20.0, 220.0, 140.0);

    let open_eff: Vec<_> = step_lifecycle(
        &mut state,
        X11PopupEvent::BeginOpen {
            physical_rect: phys,
            logical_rect: logical,
            scale_factor: 1.0,
            configure_serial: 1,
            grab_attached: true,
            passive: false,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        open_eff,
        vec![X11PopupEffect::EmitConfigured {
            rect: logical,
            serial: 1,
        }]
    );
    assert!(state.is_live() && !state.is_open());

    // Wrong configure serial must NOT reveal the popup prematurely.
    assert!(
        step_lifecycle(
            &mut state,
            X11PopupEvent::FramePresented {
                configure_serial: 99,
            }
        )
        .is_empty()
    );
    assert!(!state.is_open());

    // Matching first frame maps & raises the override_redirect popup.
    let map_eff: Vec<_> = step_lifecycle(
        &mut state,
        X11PopupEvent::FramePresented {
            configure_serial: 1,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(map_eff, vec![X11PopupEffect::MapAndRaise]);
    assert!(state.is_open());

    // Reposition updates geometry and emits Repositioned + Configured.
    let phys2 = X11Rect::new(140, 80, 200, 100);
    let logical2 = PopupAnchorRect::new(50.0, -20.0, 200.0, 100.0);
    let repo_eff: Vec<_> = step_lifecycle(
        &mut state,
        X11PopupEvent::Reposition {
            physical_rect: phys2,
            logical_rect: logical2,
            scale_factor: 1.0,
            token: 7,
            configure_serial: 2,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        repo_eff,
        vec![
            X11PopupEffect::ConfigureGeometry { rect: phys2 },
            X11PopupEffect::EmitRepositioned { token: 7 },
            X11PopupEffect::EmitConfigured {
                rect: logical2,
                serial: 2,
            },
        ]
    );

    // Teardown strictly unmaps + drops GPU surface BEFORE DestroyWindow.
    let close_eff: Vec<_> = step_lifecycle(&mut state, X11PopupEvent::BeginClose)
        .into_iter()
        .collect();
    assert_eq!(
        close_eff,
        vec![X11PopupEffect::UnmapWindow, X11PopupEffect::DropGpuSurface]
    );
    // WindowDestroyed before SurfaceDropped is ignored!
    assert!(step_lifecycle(&mut state, X11PopupEvent::WindowDestroyed).is_empty());

    let drop_eff: Vec<_> = step_lifecycle(&mut state, X11PopupEvent::SurfaceDropped)
        .into_iter()
        .collect();
    assert_eq!(drop_eff, vec![X11PopupEffect::DestroyWindow]);
    assert!(step_lifecycle(&mut state, X11PopupEvent::WindowDestroyed).is_empty());
    assert_eq!(state, X11PopupState::Closed);
}

#[test]
fn external_destroy_drops_gpu_surface_without_redundant_destroy_window() {
    let mut state = X11PopupState::Opening {
        physical_rect: X11Rect::new(0, 0, 100, 80),
        logical_rect: PopupAnchorRect::new(0.0, 0.0, 100.0, 80.0),
        scale_factor: 1.0,
        configure_serial: 1,
        grab_attached: false,
        passive: false,
    };
    let eff: Vec<_> = step_lifecycle(&mut state, X11PopupEvent::ExternalDestroyed)
        .into_iter()
        .collect();
    assert_eq!(eff, vec![X11PopupEffect::DropGpuSurface]);
    let after_drop: Vec<_> = step_lifecycle(&mut state, X11PopupEvent::SurfaceDropped)
        .into_iter()
        .collect();
    assert!(after_drop.is_empty());
    assert_eq!(state, X11PopupState::Closed);
}

#[test]
fn grab_stack_transfers_focus_across_nested_popups_and_ungrabs_on_root_close() {
    let mut grab = X11GrabState::Ungrabbed;
    let root = PopupId::from_raw(1);
    let child = PopupId::from_raw(2);

    let e1: Vec<_> = step_grab(
        &mut grab,
        X11GrabEvent::Acquire {
            id: root,
            window: 0x100,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        e1,
        vec![
            X11GrabEffect::GrabInput { window: 0x100 },
            X11GrabEffect::EmitKeyboardFocus {
                id: root,
                focused: true,
            },
        ]
    );

    let e2: Vec<_> = step_grab(
        &mut grab,
        X11GrabEvent::Acquire {
            id: child,
            window: 0x200,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        e2,
        vec![
            X11GrabEffect::EmitKeyboardFocus {
                id: root,
                focused: false,
            },
            X11GrabEffect::GrabInput { window: 0x200 },
            X11GrabEffect::EmitKeyboardFocus {
                id: child,
                focused: true,
            },
        ]
    );
    assert_eq!(grab.owner(), Some(child));

    // Dismissing child transfers grab & focus back to root.
    let e3: Vec<_> = step_grab(
        &mut grab,
        X11GrabEvent::ReleaseForPopup {
            id: child,
            next_grab: Some((root, 0x100)),
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        e3,
        vec![
            X11GrabEffect::GrabInput { window: 0x100 },
            X11GrabEffect::EmitKeyboardFocus {
                id: root,
                focused: true,
            },
        ]
    );

    // Dismissing root ungrabs input cleanly.
    let e4: Vec<_> = step_grab(
        &mut grab,
        X11GrabEvent::ReleaseForPopup {
            id: root,
            next_grab: None,
        },
    )
    .into_iter()
    .collect();
    assert_eq!(e4, vec![X11GrabEffect::UngrabInput]);
    assert_eq!(grab, X11GrabState::Ungrabbed);
}

#[test]
fn root_hit_testing_prefers_topmost_interactive_popup_and_detects_outside_clicks() {
    let windows = [
        X11HitWindow {
            id: PopupId::from_raw(1),
            rect: X11Rect::new(100, 100, 200, 200),
            passive: false,
            scale: 2.0,
        },
        X11HitWindow {
            id: PopupId::from_raw(2),
            rect: X11Rect::new(200, 150, 150, 120),
            passive: false,
            scale: 2.0,
        },
        X11HitWindow {
            id: PopupId::from_raw(3),
            rect: X11Rect::new(200, 150, 150, 120),
            passive: true,
            scale: 2.0,
        },
    ];

    // Overlap point hits popup 2 (skipping passive popup 3 above it).
    assert_eq!(
        hit_test_root_point(240, 190, &windows),
        X11PointerHit::InsidePopup {
            id: PopupId::from_raw(2),
            local_x: 20.0,
            local_y: 20.0,
        }
    );
    // Point only inside popup 1 hits popup 1.
    assert_eq!(
        hit_test_root_point(120, 130, &windows),
        X11PointerHit::InsidePopup {
            id: PopupId::from_raw(1),
            local_x: 10.0,
            local_y: 15.0,
        }
    );
    // Point outside every popup reports OutsideAllPopups.
    assert_eq!(
        hit_test_root_point(50, 50, &windows),
        X11PointerHit::OutsideAllPopups
    );

    // X11 button decoding covers buttons + vertical/horizontal wheel + Shift-wheel swap.
    assert_eq!(
        decode_x11_button(1, Mods::default()),
        Some(X11ButtonAction::Pointer(PointerButton::Primary))
    );
    assert_eq!(
        decode_x11_button(3, Mods::default()),
        Some(X11ButtonAction::Pointer(PointerButton::Secondary))
    );
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    match decode_x11_button(4, shift) {
        Some(X11ButtonAction::Wheel(w)) => {
            assert_eq!(w.dx, X11_WHEEL_LINE_POINTS);
            assert_eq!(w.dy, 0.0);
            assert_eq!(w.ticks, Some(1.0));
            assert_eq!(w.ticks_x, Some(0.0));
            assert_eq!(w.unrouted_dy, Some(X11_WHEEL_LINE_POINTS));
        }
        other => panic!("expected shifted wheel, got {other:?}"),
    }
    match decode_x11_button(6, Mods::default()) {
        Some(X11ButtonAction::Wheel(w)) => {
            assert_eq!(w.dx, X11_WHEEL_LINE_POINTS);
            assert_eq!(w.dy, 0.0);
            assert_eq!(w.ticks, Some(0.0));
            assert_eq!(w.ticks_x, Some(1.0));
            assert_eq!(w.unrouted_dy, None);
        }
        other => panic!("expected horizontal left wheel (button 6), got {other:?}"),
    }
    match decode_x11_button(7, shift) {
        Some(X11ButtonAction::Wheel(w)) => {
            assert_eq!(w.dx, -X11_WHEEL_LINE_POINTS);
            assert_eq!(w.dy, 0.0);
            assert_eq!(w.ticks, Some(0.0));
            assert_eq!(w.ticks_x, Some(-1.0));
            assert_eq!(w.unrouted_dy, None);
        }
        other => panic!("expected horizontal right wheel (button 7), got {other:?}"),
    }
}

#[test]
fn x11_captured_popup_receives_off_popup_drag_motion_and_release_then_reconciles_hover() {
    let a = PopupId::from_raw(10);
    let b = PopupId::from_raw(20);
    let win_a = X11HitWindow {
        id: a,
        rect: X11Rect::new(100, 100, 200, 160),
        passive: false,
        scale: 2.0,
    };
    let win_b = X11HitWindow {
        id: b,
        rect: X11Rect::new(400, 100, 160, 160),
        passive: false,
        scale: 2.0,
    };
    let windows = [win_a, win_b];
    let mut hovered = Some(a);

    // All five standard pointer buttons and extra buttons are distinct and non-empty.
    let sample_buttons = [
        PointerButton::Primary,
        PointerButton::Secondary,
        PointerButton::Middle,
        PointerButton::Back,
        PointerButton::Forward,
        PointerButton::Other(0),
        PointerButton::Other(1),
        PointerButton::Other(10),
        PointerButton::Other(12),
        PointerButton::Other(13),
        PointerButton::Other(255),
        PointerButton::Other(256),
        PointerButton::Other(u16::MAX),
    ];
    for (i, &btn) in sample_buttons.iter().enumerate() {
        let single = X11CapturedButtons::single(btn);
        assert!(!single.is_empty());
        for &other in &sample_buttons[i + 1..] {
            assert_ne!(single, X11CapturedButtons::single(other));
        }
    }

    // Invalid scales fall back to 1.0 without NaN or Inf.
    for bad_scale in [0.0, -2.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let (x, y) = project_root_to_popup(130, 80, win_a.rect, bad_scale);
        assert_eq!((x, y), (30.0, -20.0));
        assert!(x.is_finite() && y.is_finite());
    }

    // 1. Initial press inside popup A acquires capture.
    let primary = X11CapturedButtons::single(PointerButton::Primary);
    let secondary = X11CapturedButtons::single(PointerButton::Secondary);
    let mut both = primary.clone();
    assert!(both.insert(PointerButton::Secondary));
    let press_eff: Vec<_> = route_x11_pointer_button(
        X11ButtonAction::Pointer(PointerButton::Primary),
        true,
        120,
        140,
        &windows,
        None,
        &mut hovered,
    )
    .into_iter()
    .collect();
    assert_eq!(
        press_eff,
        vec![
            X11PointerEffect::SetCapture {
                id: a,
                buttons: primary.clone(),
            },
            X11PointerEffect::Button {
                id: a,
                button: PointerButton::Primary,
                pressed: true,
                x: 10.0,
                y: 20.0,
            },
        ]
    );
    assert_eq!(hovered, Some(a));

    // 2. Dragging outside popup A (negative local coords) stays routed to A with hover pinned.
    let cap_a1 = Some(X11PointerCapture {
        window: win_a,
        buttons: primary,
    });
    let drag_out: Vec<_> =
        route_x11_pointer_motion(80, 70, &windows, cap_a1.as_ref(), &mut hovered)
            .into_iter()
            .collect();
    assert_eq!(
        drag_out,
        vec![X11PointerEffect::Motion {
            id: a,
            x: -10.0,
            y: -15.0,
        }]
    );
    assert_eq!(hovered, Some(a));

    // 3. Dragging over popup B and chording Secondary keeps ownership on A (no dual capture).
    let drag_over_b: Vec<_> =
        route_x11_pointer_motion(420, 140, &windows, cap_a1.as_ref(), &mut hovered)
            .into_iter()
            .collect();
    assert_eq!(
        drag_over_b,
        vec![X11PointerEffect::Motion {
            id: a,
            x: 160.0,
            y: 20.0,
        }]
    );
    let chord_eff: Vec<_> = route_x11_pointer_button(
        X11ButtonAction::Pointer(PointerButton::Secondary),
        true,
        420,
        140,
        &windows,
        cap_a1.as_ref(),
        &mut hovered,
    )
    .into_iter()
    .collect();
    assert_eq!(
        chord_eff,
        vec![
            X11PointerEffect::SetCapture {
                id: a,
                buttons: both.clone(),
            },
            X11PointerEffect::Button {
                id: a,
                button: PointerButton::Secondary,
                pressed: true,
                x: 160.0,
                y: 20.0,
            },
        ]
    );
    assert_eq!(hovered, Some(a));

    // 4. Releasing Primary while Secondary remains held keeps capture and hover on A.
    let cap_a2 = Some(X11PointerCapture {
        window: win_a,
        buttons: both,
    });
    let rel_primary: Vec<_> = route_x11_pointer_button(
        X11ButtonAction::Pointer(PointerButton::Primary),
        false,
        420,
        140,
        &windows,
        cap_a2.as_ref(),
        &mut hovered,
    )
    .into_iter()
    .collect();
    assert_eq!(
        rel_primary,
        vec![
            X11PointerEffect::SetCapture {
                id: a,
                buttons: secondary.clone(),
            },
            X11PointerEffect::Button {
                id: a,
                button: PointerButton::Primary,
                pressed: false,
                x: 160.0,
                y: 20.0,
            },
        ]
    );
    assert_eq!(hovered, Some(a));

    // 5. Releasing Secondary over B delivers release to A, then leaves A and enters B.
    let cap_a_sec = Some(X11PointerCapture {
        window: win_a,
        buttons: secondary,
    });
    let rel_sec: Vec<_> = route_x11_pointer_button(
        X11ButtonAction::Pointer(PointerButton::Secondary),
        false,
        420,
        140,
        &windows,
        cap_a_sec.as_ref(),
        &mut hovered,
    )
    .into_iter()
    .collect();
    assert_eq!(
        rel_sec,
        vec![
            X11PointerEffect::SetCapture {
                id: a,
                buttons: X11CapturedButtons::EMPTY,
            },
            X11PointerEffect::Button {
                id: a,
                button: PointerButton::Secondary,
                pressed: false,
                x: 160.0,
                y: 20.0,
            },
            X11PointerEffect::Leave { id: a },
            X11PointerEffect::Enter {
                id: b,
                x: 10.0,
                y: 20.0,
            },
        ]
    );
    assert_eq!(hovered, Some(b));

    // 6. Releasing Back on B outside all popups emits Leave(B) and clears hover.
    let cap_b_back = X11PointerCapture {
        window: win_b,
        buttons: X11CapturedButtons::single(PointerButton::Back),
    };
    let rel_outside: Vec<_> = route_x11_pointer_button(
        X11ButtonAction::Pointer(PointerButton::Back),
        false,
        10,
        10,
        &windows,
        Some(&cap_b_back),
        &mut hovered,
    )
    .into_iter()
    .collect();
    assert_eq!(
        rel_outside,
        vec![
            X11PointerEffect::SetCapture {
                id: b,
                buttons: X11CapturedButtons::EMPTY,
            },
            X11PointerEffect::Button {
                id: b,
                button: PointerButton::Back,
                pressed: false,
                x: -195.0,
                y: -45.0,
            },
            X11PointerEffect::Leave { id: b },
        ]
    );
    assert_eq!(hovered, None);

    // 7. Releasing still inside A emits no redundant Leave/Enter; uncaptured outside press emits OutsidePress.
    hovered = Some(a);
    let rel_inside: Vec<_> = route_x11_pointer_button(
        X11ButtonAction::Pointer(PointerButton::Primary),
        false,
        120,
        140,
        &windows,
        cap_a1.as_ref(),
        &mut hovered,
    )
    .into_iter()
    .collect();
    assert_eq!(
        rel_inside,
        vec![
            X11PointerEffect::SetCapture {
                id: a,
                buttons: X11CapturedButtons::EMPTY,
            },
            X11PointerEffect::Button {
                id: a,
                button: PointerButton::Primary,
                pressed: false,
                x: 10.0,
                y: 20.0,
            },
        ]
    );
    assert_eq!(hovered, Some(a));

    let outside_press: Vec<_> = route_x11_pointer_button(
        X11ButtonAction::Pointer(PointerButton::Primary),
        true,
        10,
        10,
        &windows,
        None,
        &mut hovered,
    )
    .into_iter()
    .collect();
    assert_eq!(outside_press, vec![X11PointerEffect::OutsidePress]);
}

#[test]
fn x11_extra_buttons_do_not_collide_and_uncaptured_release_syncs_hover() {
    let a = PopupId::from_raw(10);
    let b = PopupId::from_raw(20);
    let win_a = X11HitWindow {
        id: a,
        rect: X11Rect::new(100, 100, 200, 160),
        passive: false,
        scale: 2.0,
    };
    let win_b = X11HitWindow {
        id: b,
        rect: X11Rect::new(400, 100, 160, 160),
        passive: false,
        scale: 2.0,
    };
    let windows = [win_a, win_b];
    let mut hovered = Some(a);

    // Insertion order and duplicates do not affect equality; Primary and Other(1) stay distinct.
    let mut set_ab = X11CapturedButtons::single(PointerButton::Other(12));
    assert!(!set_ab.insert(PointerButton::Other(12)));
    assert!(set_ab.insert(PointerButton::Other(13)));
    let mut set_ba = X11CapturedButtons::single(PointerButton::Other(13));
    assert!(set_ba.insert(PointerButton::Other(12)));
    assert_eq!(set_ab, set_ba);
    let mut prim_and_o1 = X11CapturedButtons::single(PointerButton::Primary);
    assert!(prim_and_o1.insert(PointerButton::Other(1)));
    assert!(prim_and_o1.remove(PointerButton::Primary));
    assert_eq!(prim_and_o1, X11CapturedButtons::single(PointerButton::Other(1)));

    // Releasing Other(12) while Other(13) is held over B keeps capture and hover on A.
    let cap_both = X11PointerCapture { window: win_a, buttons: set_ab };
    let rel_12: Vec<_> = route_x11_pointer_button(
        X11ButtonAction::Pointer(PointerButton::Other(12)),
        false,
        420,
        140,
        &windows,
        Some(&cap_both),
        &mut hovered,
    )
    .into_iter()
    .collect();
    let only_13 = X11CapturedButtons::single(PointerButton::Other(13));
    assert_eq!(
        rel_12,
        vec![
            X11PointerEffect::SetCapture { id: a, buttons: only_13.clone() },
            X11PointerEffect::Button {
                id: a,
                button: PointerButton::Other(12),
                pressed: false,
                x: 160.0,
                y: 20.0,
            },
        ]
    );
    assert_eq!(hovered, Some(a));

    // Releasing unheld Other(14) emits no SetCapture; releasing Other(13) reconciles hover to B.
    let cap_13 = X11PointerCapture { window: win_a, buttons: only_13 };
    let rel_14: Vec<_> = route_x11_pointer_button(
        X11ButtonAction::Pointer(PointerButton::Other(14)),
        false,
        420,
        140,
        &windows,
        Some(&cap_13),
        &mut hovered,
    )
    .into_iter()
    .collect();
    assert_eq!(
        rel_14,
        vec![X11PointerEffect::Button {
            id: a,
            button: PointerButton::Other(14),
            pressed: false,
            x: 160.0,
            y: 20.0,
        }]
    );
    let rel_13: Vec<_> = route_x11_pointer_button(
        X11ButtonAction::Pointer(PointerButton::Other(13)),
        false,
        420,
        140,
        &windows,
        Some(&cap_13),
        &mut hovered,
    )
    .into_iter()
    .collect();
    assert_eq!(
        rel_13,
        vec![
            X11PointerEffect::SetCapture { id: a, buttons: X11CapturedButtons::EMPTY },
            X11PointerEffect::Button {
                id: a,
                button: PointerButton::Other(13),
                pressed: false,
                x: 160.0,
                y: 20.0,
            },
            X11PointerEffect::Leave { id: a },
            X11PointerEffect::Enter { id: b, x: 10.0, y: 20.0 },
        ]
    );
    assert_eq!(hovered, Some(b));

    // High u16 button codes (255 vs 256) remain independent.
    let mut high = X11CapturedButtons::single(PointerButton::Other(255));
    assert!(high.insert(PointerButton::Other(256)));
    assert!(high.remove(PointerButton::Other(255)));
    assert_eq!(high, X11CapturedButtons::single(PointerButton::Other(256)));

    // Uncaptured release over another popup emits Leave(old) + Enter(target) before Button.
    hovered = Some(a);
    let stray_other: Vec<_> = route_x11_pointer_button(
        X11ButtonAction::Pointer(PointerButton::Primary),
        false,
        420,
        140,
        &windows,
        None,
        &mut hovered,
    )
    .into_iter()
    .collect();
    assert_eq!(
        stray_other,
        vec![
            X11PointerEffect::Leave { id: a },
            X11PointerEffect::Enter { id: b, x: 10.0, y: 20.0 },
            X11PointerEffect::Button {
                id: b,
                button: PointerButton::Primary,
                pressed: false,
                x: 10.0,
                y: 20.0,
            },
        ]
    );
    assert_eq!(hovered, Some(b));

    // Uncaptured release from None emits Enter(target) before Button; same popup emits only Button.
    hovered = None;
    let stray_none: Vec<_> = route_x11_pointer_button(
        X11ButtonAction::Pointer(PointerButton::Primary),
        false,
        120,
        140,
        &windows,
        None,
        &mut hovered,
    )
    .into_iter()
    .collect();
    assert_eq!(
        stray_none,
        vec![
            X11PointerEffect::Enter { id: a, x: 10.0, y: 20.0 },
            X11PointerEffect::Button {
                id: a,
                button: PointerButton::Primary,
                pressed: false,
                x: 10.0,
                y: 20.0,
            },
        ]
    );
    assert_eq!(hovered, Some(a));

    let stray_same: Vec<_> = route_x11_pointer_button(
        X11ButtonAction::Pointer(PointerButton::Primary),
        false,
        120,
        140,
        &windows,
        None,
        &mut hovered,
    )
    .into_iter()
    .collect();
    assert_eq!(
        stray_same,
        vec![X11PointerEffect::Button {
            id: a,
            button: PointerButton::Primary,
            pressed: false,
            x: 10.0,
            y: 20.0,
        }]
    );
}

#[test]
fn x11_capture_preserves_across_reposition_and_clears_on_close_and_release_all() {
    let open_popup = || {
        let mut state = X11PopupState::Closed;
        state.set_captured_buttons(X11CapturedButtons::single(PointerButton::Primary));
        assert!(state.captured_buttons().is_empty());
        let _ = step_lifecycle(
            &mut state,
            X11PopupEvent::BeginOpen {
                physical_rect: X11Rect::new(100, 100, 200, 120),
                logical_rect: PopupAnchorRect::new(0.0, 0.0, 200.0, 120.0),
                scale_factor: 1.0,
                configure_serial: 1,
                grab_attached: true,
                passive: false,
            },
        );
        state.set_captured_buttons(X11CapturedButtons::single(PointerButton::Primary));
        assert!(state.captured_buttons().is_empty());
        let _ = step_lifecycle(
            &mut state,
            X11PopupEvent::FramePresented {
                configure_serial: 1,
            },
        );
        assert!(state.is_open());
        assert!(state.captured_buttons().is_empty());
        state
    };

    let mut held_buttons = X11CapturedButtons::single(PointerButton::Primary);
    held_buttons.insert(PointerButton::Secondary);
    let mut state = open_popup();
    state.set_captured_buttons(held_buttons.clone());
    assert_eq!(state.captured_buttons(), &held_buttons);

    // Reposition preserves captured_buttons and updates geometry for subsequent projection.
    let _ = step_lifecycle(
        &mut state,
        X11PopupEvent::Reposition {
            physical_rect: X11Rect::new(200, 150, 400, 240),
            logical_rect: PopupAnchorRect::new(100.0, 50.0, 200.0, 120.0),
            scale_factor: 2.0,
            token: 1,
            configure_serial: 2,
        },
    );
    assert_eq!(state.captured_buttons(), &held_buttons);
    assert_eq!(
        project_root_to_popup(
            240,
            190,
            state.physical_rect().unwrap(),
            state.scale_factor().unwrap(),
        ),
        (20.0, 20.0)
    );

    // ScaleChanged and SyncPhysicalSize preserve captured_buttons.
    let _ = step_lifecycle(
        &mut state,
        X11PopupEvent::ScaleChanged {
            physical_rect: X11Rect::new(200, 150, 300, 180),
            scale_factor: 1.5,
        },
    );
    assert_eq!(state.captured_buttons(), &held_buttons);

    let _ = step_lifecycle(
        &mut state,
        X11PopupEvent::SyncPhysicalSize {
            width: 320,
            height: 200,
        },
    );
    assert_eq!(state.captured_buttons(), &held_buttons);

    // BeginClose and ExternalDestroyed drop captured_buttons naturally.
    let _ = step_lifecycle(&mut state, X11PopupEvent::BeginClose);
    assert!(state.captured_buttons().is_empty());

    let mut external = open_popup();
    external.set_captured_buttons(X11CapturedButtons::single(PointerButton::Primary));
    let _ = step_lifecycle(&mut external, X11PopupEvent::ExternalDestroyed);
    assert!(external.captured_buttons().is_empty());

    // ReleaseAll clears captured_buttons across open popups and leaves suppressed hover only when captured.
    let root = PopupId::from_raw(1);
    let child = PopupId::from_raw(2);
    let mut sticky = open_popup();
    let mut idle = open_popup();
    sticky.set_captured_buttons(held_buttons);
    let mut hovered = Some(root);
    let leave_eff: Vec<_> = clear_x11_pointer_capture([&mut sticky, &mut idle], &mut hovered)
        .into_iter()
        .collect();
    assert!(sticky.captured_buttons().is_empty());
    assert!(idle.captured_buttons().is_empty());
    assert_eq!(hovered, None);
    assert_eq!(leave_eff, vec![X11PointerEffect::Leave { id: root }]);

    hovered = Some(child);
    assert!(clear_x11_pointer_capture([&mut sticky, &mut idle], &mut hovered).is_empty());
    assert_eq!(hovered, Some(child));

    // Grab modifier tracking deduplicates, preserves held_mod_sides across handoff, and resets on ReleaseAll.
    let mut grab = X11GrabState::Ungrabbed;
    assert_eq!(grab.held_mod_sides_mut(), None);
    let _ = step_grab(&mut grab, X11GrabEvent::Acquire { id: root, window: 1 });
    *grab.held_mod_sides_mut().unwrap() = 0b0000_0011;
    let none = (Mods::default(), KeyModifierState::default());
    let shift = (
        Mods {
            shift: true,
            ..Mods::default()
        },
        KeyModifierState::default(),
    );
    assert!(!grab.update_modifiers(root, none));
    assert!(grab.update_modifiers(root, shift));
    assert!(!grab.update_modifiers(root, shift));
    let _ = step_grab(&mut grab, X11GrabEvent::Acquire { id: child, window: 2 });
    assert_eq!(grab.held_mod_sides_mut().copied(), Some(0b0000_0011));
    assert!(grab.update_modifiers(child, shift));
    let _ = step_grab(
        &mut grab,
        X11GrabEvent::ReleaseForPopup {
            id: child,
            next_grab: Some((root, 1)),
        },
    );
    assert_eq!(grab.held_mod_sides_mut().copied(), Some(0b0000_0011));
    assert!(grab.update_modifiers(root, none));
    assert!(!grab.update_modifiers(root, none));

    let _ = step_grab(&mut grab, X11GrabEvent::ReleaseAll);
    assert_eq!(grab, X11GrabState::Ungrabbed);
    assert_eq!(grab.held_mod_sides_mut(), None);
    let _ = step_grab(&mut grab, X11GrabEvent::Acquire { id: root, window: 1 });
    assert_eq!(grab.held_mod_sides_mut().copied(), Some(0));
}

#[test]
fn x11_input_serials_capture_first_parent_press_and_block_pre_bind_or_pre_close_resurrection() {
    use crate::popup::PopupInputKind;

    let mut serials = X11InputSerials::new();
    assert_eq!(serials.peek(), None);
    assert_eq!(serials.latest_with_parent(None), None);

    // Pre-bind baseline on a newly attached parent must not satisfy a grab before a fresh press.
    serials.reset_for_parent(Some((10, PopupInputKind::Pointer)));
    assert_eq!(serials.peek(), None);
    assert_eq!(serials.latest_with_parent(Some((10, PopupInputKind::Pointer))), None);

    // First parent pointer/keyboard/touch press after bind yields a fresh seat-1 grab serial.
    assert_eq!(
        serials.latest_with_parent(Some((11, PopupInputKind::Pointer))),
        Some((1, 1, PopupInputKind::Pointer))
    );
    assert_eq!(
        serials.latest_with_parent(Some((11, PopupInputKind::Pointer))),
        Some((1, 1, PopupInputKind::Pointer))
    );

    // Popup press advances ahead of the unchanged parent press so nested submenus grab cleanly.
    assert_eq!(serials.alloc(PopupInputKind::Keyboard), 2);
    assert_eq!(
        serials.latest_with_parent(Some((11, PopupInputKind::Pointer))),
        Some((1, 2, PopupInputKind::Keyboard))
    );

    // Parent deactivation/close clears active serial and refuses to resurrect pre-close parent press.
    serials.clear_active();
    assert_eq!(serials.peek(), None);
    assert_eq!(serials.latest_with_parent(Some((11, PopupInputKind::Pointer))), None);
    assert_eq!(serials.latest_with_parent(None), None);

    // A genuinely new post-close/refocus parent press (touch or keyboard) produces a fresh serial.
    assert_eq!(
        serials.latest_with_parent(Some((12, PopupInputKind::Touch))),
        Some((1, 3, PopupInputKind::Touch))
    );
    assert_eq!(
        serials.latest_with_parent(Some((13, PopupInputKind::Keyboard))),
        Some((1, 4, PopupInputKind::Keyboard))
    );
}