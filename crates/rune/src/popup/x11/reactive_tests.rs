use super::*;
use crate::popup::{PopupAnchorRect, PopupId};

#[test]
fn plan_parent_move_keeps_reactive_chains_and_dismisses_others_topmost_first() {
    let r1 = PopupId::from_raw(1);
    let r1_child_reactive = PopupId::from_raw(2);
    let r1_child_static = PopupId::from_raw(3);
    let s1 = PopupId::from_raw(4);
    let s1_child_reactive = PopupId::from_raw(5);

    let plan = plan_x11_parent_move(&[
        X11ParentMoveEntry { id: r1, parent_popup: None, reactive: true },
        X11ParentMoveEntry { id: r1_child_reactive, parent_popup: Some(r1), reactive: true },
        X11ParentMoveEntry { id: r1_child_static, parent_popup: Some(r1), reactive: false },
        X11ParentMoveEntry { id: s1, parent_popup: None, reactive: false },
        X11ParentMoveEntry { id: s1_child_reactive, parent_popup: Some(s1), reactive: true },
    ]);

    assert_eq!(plan.reposition, vec![r1, r1_child_reactive]);
    assert_eq!(plan.dismiss, vec![s1_child_reactive, s1, r1_child_static]);
}

#[test]
fn step_reactive_move_translates_without_reconfigure_and_reconfigures_on_logical_change() {
    let mut state = X11PopupState::Closed;
    let logical = PopupAnchorRect::new(20.0, 70.0, 200.0, 100.0);
    let _ = step_lifecycle(
        &mut state,
        X11PopupEvent::BeginOpen {
            physical_rect: X11Rect::new(310, 298, 200, 100),
            logical_rect: logical,
            scale_factor: 1.0,
            configure_serial: 1,
            grab_attached: false,
            passive: false,
        },
    );
    let _ = step_lifecycle(&mut state, X11PopupEvent::FramePresented { configure_serial: 1 });
    let held = X11CapturedButtons::single(PointerButton::Primary);
    state.set_captured_buttons(held.clone());

    // Pure translation moves the X11 window without emitting a redundant Configured event.
    let moved_phys = X11Rect::new(211, 170, 200, 100);
    let eff: Vec<_> = step_reactive_move(&mut state, moved_phys, logical, 1.0, 0)
        .into_iter()
        .collect();
    assert_eq!(eff, vec![X11PopupEffect::ConfigureGeometry { rect: moved_phys }]);
    assert_eq!(state.physical_rect(), Some(moved_phys));
    assert_eq!(state.logical_rect(), Some(logical));
    assert_eq!(state.captured_buttons(), &held);

    // Identical geometry is a no-op.
    assert!(step_reactive_move(&mut state, moved_phys, logical, 1.0, 0).is_empty());

    // Flip/slide/resize near a work-area edge updates logical_rect and emits Configured.
    let flipped_phys = X11Rect::new(211, 20, 200, 80);
    let flipped_logical = PopupAnchorRect::new(20.0, -80.0, 200.0, 80.0);
    let flip_eff: Vec<_> = step_reactive_move(&mut state, flipped_phys, flipped_logical, 1.0, 2)
        .into_iter()
        .collect();
    assert_eq!(
        flip_eff,
        vec![
            X11PopupEffect::ConfigureGeometry { rect: flipped_phys },
            X11PopupEffect::EmitConfigured { rect: flipped_logical, serial: 2 },
        ]
    );
    assert_eq!(state.captured_buttons(), &held);
}

#[test]
fn step_reactive_move_updates_opening_popup_and_ignores_closed_states() {
    let mut closed = X11PopupState::Closed;
    let logical = PopupAnchorRect::new(10.0, 20.0, 100.0, 60.0);
    assert!(step_reactive_move(&mut closed, X11Rect::new(0, 0, 100, 60), logical, 1.0, 1).is_empty());

    let mut opening = X11PopupState::Closed;
    let _ = step_lifecycle(
        &mut opening,
        X11PopupEvent::BeginOpen {
            physical_rect: X11Rect::new(100, 100, 100, 60),
            logical_rect: logical,
            scale_factor: 1.0,
            configure_serial: 1,
            grab_attached: false,
            passive: false,
        },
    );
    // Pure translation keeps configure_serial = 1 so the initial frame still maps the popup.
    let eff: Vec<_> = step_reactive_move(&mut opening, X11Rect::new(50, 60, 100, 60), logical, 1.0, 0)
        .into_iter()
        .collect();
    assert_eq!(eff, vec![X11PopupEffect::ConfigureGeometry { rect: X11Rect::new(50, 60, 100, 60) }]);
    let map_eff: Vec<_> = step_lifecycle(&mut opening, X11PopupEvent::FramePresented { configure_serial: 1 })
        .into_iter()
        .collect();
    assert_eq!(map_eff, vec![X11PopupEffect::MapAndRaise]);

    // Closing popup ignores reactive moves.
    let _ = step_lifecycle(&mut opening, X11PopupEvent::BeginClose);
    assert!(step_reactive_move(&mut opening, X11Rect::new(10, 10, 100, 60), logical, 1.0, 3).is_empty());
}
