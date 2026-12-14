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