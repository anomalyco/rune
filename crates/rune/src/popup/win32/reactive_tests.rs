use super::*;
use crate::popup::{PopupAnchorRect, PopupId, PopupPlacement};

#[test]
fn plan_parent_move_keeps_reactive_chains_and_dismisses_others_topmost_first() {
    assert!(!PopupPlacement::at_point(40.0, 40.0, (200.0, 100.0)).is_reactive());

    let r1 = PopupId::from_raw(1);
    let r1_child_reactive = PopupId::from_raw(2);
    let r1_child_static = PopupId::from_raw(3);
    let s1 = PopupId::from_raw(4);
    let s1_child_reactive = PopupId::from_raw(5);

    let default_only = plan_win32_parent_move(&[
        Win32ParentMoveEntry { id: r1, parent_popup: None, reactive: false },
        Win32ParentMoveEntry { id: r1_child_static, parent_popup: Some(r1), reactive: false },
    ]);
    assert!(default_only.reposition.is_empty());
    assert_eq!(default_only.dismiss, vec![r1_child_static, r1]);

    let plan = plan_win32_parent_move(&[
        Win32ParentMoveEntry { id: r1, parent_popup: None, reactive: true },
        Win32ParentMoveEntry { id: r1_child_reactive, parent_popup: Some(r1), reactive: true },
        Win32ParentMoveEntry { id: r1_child_static, parent_popup: Some(r1), reactive: false },
        Win32ParentMoveEntry { id: s1, parent_popup: None, reactive: false },
        Win32ParentMoveEntry { id: s1_child_reactive, parent_popup: Some(s1), reactive: true },
    ]);

    assert_eq!(plan.reposition, vec![r1, r1_child_reactive]);
    assert_eq!(plan.dismiss, vec![s1_child_reactive, s1, r1_child_static]);
}

#[test]
fn step_reactive_move_translates_without_reconfigure_and_reconfigures_on_logical_or_scale_change() {
    let mut state = Win32PopupState::Closed;
    let logical = PopupAnchorRect::new(40.0, 40.0, 200.0, 100.0);
    let _ = step_lifecycle(
        &mut state,
        Win32PopupEvent::BeginOpen {
            physical_rect: PhysicalRect::new(340, 240, 200, 100),
            logical_rect: logical,
            scale_factor: 1.0,
            configure_serial: 1,
            grab_attached: true,
        },
    );
    let _ = step_lifecycle(&mut state, Win32PopupEvent::FramePresented { configure_serial: 1 });

    // Pure translation moves the HWND without emitting a redundant Configured event.
    let moved_phys = PhysicalRect::new(240, 180, 200, 100);
    let eff: Vec<_> = step_reactive_move(&mut state, moved_phys, logical, 1.0, 0)
        .into_iter()
        .collect();
    assert_eq!(eff, vec![Win32PopupEffect::MoveResizeNoActivate { rect: moved_phys }]);
    assert_eq!(state.physical_rect(), Some(moved_phys));
    assert_eq!(state.logical_rect(), Some(logical));
    assert!(state.grab_attached());

    // Identical geometry is a no-op (e.g. WM_ENTERSIZEMOVE before the window moves).
    assert!(step_reactive_move(&mut state, moved_phys, logical, 1.0, 0).is_empty());

    // Flip/slide/resize near a monitor work-area edge updates logical_rect and emits Configured.
    let flipped_phys = PhysicalRect::new(240, 20, 200, 80);
    let flipped_logical = PopupAnchorRect::new(40.0, -80.0, 200.0, 80.0);
    let flip_eff: Vec<_> = step_reactive_move(&mut state, flipped_phys, flipped_logical, 1.0, 2)
        .into_iter()
        .collect();
    assert_eq!(
        flip_eff,
        vec![
            Win32PopupEffect::MoveResizeNoActivate { rect: flipped_phys },
            Win32PopupEffect::EmitConfigured { rect: flipped_logical, serial: 2 },
        ]
    );
    assert_eq!(state.logical_rect(), Some(flipped_logical));

    // Crossing onto a monitor with a different DPI emits PreferredScale + Configured even when
    // logical_rect stays unchanged.
    let scaled_phys = PhysicalRect::new(1980, 30, 300, 120);
    let scale_eff: Vec<_> = step_reactive_move(&mut state, scaled_phys, flipped_logical, 1.5, 3)
        .into_iter()
        .collect();
    assert_eq!(
        scale_eff,
        vec![
            Win32PopupEffect::MoveResizeNoActivate { rect: scaled_phys },
            Win32PopupEffect::EmitPreferredScale { scale_factor: 1.5 },
            Win32PopupEffect::EmitConfigured { rect: flipped_logical, serial: 3 },
        ]
    );
    assert_eq!(state.scale_factor(), Some(1.5));
    assert!(state.grab_attached());
}

#[test]
fn step_reactive_move_updates_opening_popup_and_ignores_closed_states() {
    let mut closed = Win32PopupState::Closed;
    let logical = PopupAnchorRect::new(10.0, 20.0, 100.0, 60.0);
    assert!(
        step_reactive_move(&mut closed, PhysicalRect::new(0, 0, 100, 60), logical, 1.0, 1)
            .is_empty()
    );

    let mut opening = Win32PopupState::Closed;
    let _ = step_lifecycle(
        &mut opening,
        Win32PopupEvent::BeginOpen {
            physical_rect: PhysicalRect::new(100, 100, 100, 60),
            logical_rect: logical,
            scale_factor: 1.0,
            configure_serial: 1,
            grab_attached: false,
        },
    );
    // Pure translation keeps configure_serial = 1 so the initial frame still reveals the popup.
    let eff: Vec<_> = step_reactive_move(
        &mut opening,
        PhysicalRect::new(50, 60, 100, 60),
        logical,
        1.0,
        0,
    )
    .into_iter()
    .collect();
    assert_eq!(
        eff,
        vec![Win32PopupEffect::MoveResizeNoActivate {
            rect: PhysicalRect::new(50, 60, 100, 60),
        }]
    );
    let reveal_eff: Vec<_> = step_lifecycle(
        &mut opening,
        Win32PopupEvent::FramePresented { configure_serial: 1 },
    )
    .into_iter()
    .collect();
    assert_eq!(reveal_eff, vec![Win32PopupEffect::RevealNoActivate]);

    // Closing popup ignores reactive moves.
    let _ = step_lifecycle(&mut opening, Win32PopupEvent::BeginClose);
    assert!(
        step_reactive_move(&mut opening, PhysicalRect::new(10, 10, 100, 60), logical, 1.0, 3)
            .is_empty()
    );
}
