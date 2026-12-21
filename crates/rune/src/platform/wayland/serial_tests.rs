use super::{CapturedSerial, InputKind, SerialEffect, SerialEvent, SerialState, step};

#[test]
fn seat_capabilities_request_and_release_pointer_touch_and_keyboard_only_when_advertised() {
    let mut s = SerialState::default();
    assert!(step(&mut s, SerialEvent::SeatAdded { seat: 1 }).is_empty());

    // Empty capabilities bind nothing.
    assert!(step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: false, touch: false, keyboard: false }).is_empty());

    // Pointer added.
    assert_eq!(
        step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: false, keyboard: false }),
        vec![SerialEffect::GetPointer { seat: 1 }]
    );
    // Duplicate capability announcement is idempotent.
    assert!(step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: false, keyboard: false }).is_empty());

    // Touch and keyboard added alongside pointer.
    assert_eq!(
        step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: true, keyboard: true }),
        vec![SerialEffect::GetTouch { seat: 1 }, SerialEffect::GetKeyboard { seat: 1 }]
    );

    // Record pointer press, then lose pointer capability -> releases pointer and clears serial.
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 10 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 44, pressed: true });
    assert_eq!(s.latest_for_surface(10), Some(CapturedSerial { seat: 1, serial: 44, kind: InputKind::Pointer }));

    assert_eq!(
        step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: false, touch: true, keyboard: true }),
        vec![SerialEffect::ReleasePointer { seat: 1 }]
    );
    assert_eq!(s.latest_for_surface(10), None);

    // Lose keyboard capability -> releases keyboard.
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 77, pressed: true });
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 1, serial: 77, kind: InputKind::Keyboard }));
    assert_eq!(
        step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: false, touch: true, keyboard: false }),
        vec![SerialEffect::ReleaseKeyboard { seat: 1 }]
    );
    assert_eq!(s.latest_input(), None);

    // Seat removal releases remaining touch.
    assert_eq!(
        step(&mut s, SerialEvent::SeatRemoved { seat: 1 }),
        vec![SerialEffect::ReleaseTouch { seat: 1 }]
    );
}

#[test]
fn multi_seat_touch_pointer_and_keyboard_separate_drag_press_from_selection_serials() {
    let mut s = SerialState::default();
    step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: true, keyboard: true });
    step(&mut s, SerialEvent::Capabilities { seat: 2, pointer: true, touch: false, keyboard: false });

    // Seat 1 presses surface 100 with serial 11.
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 100 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 11, pressed: true });
    // Seat 2 presses surface 200 with serial 22.
    step(&mut s, SerialEvent::PointerEnter { seat: 2, surface: 200 });
    step(&mut s, SerialEvent::PointerButton { seat: 2, serial: 22, pressed: true });

    assert_eq!(s.latest_for_surface(100), Some(CapturedSerial { seat: 1, serial: 11, kind: InputKind::Pointer }));
    assert_eq!(s.latest_for_surface(200), Some(CapturedSerial { seat: 2, serial: 22, kind: InputKind::Pointer }));
    assert_eq!(s.latest_for_surface(300), None);

    // Later touch down on surface 100 supersedes the older pointer press on surface 100.
    step(&mut s, SerialEvent::TouchDown { seat: 1, surface: 100, id: 0, serial: 33 });
    assert_eq!(s.latest_for_surface(100), Some(CapturedSerial { seat: 1, serial: 33, kind: InputKind::Touch }));

    // Button release and keyboard keys update latest_input() for selection requests without
    // overwriting the press-only drag serial.
    step(&mut s, SerialEvent::PointerButton { seat: 2, serial: 23, pressed: false });
    assert_eq!(s.latest_for_surface(200), Some(CapturedSerial { seat: 2, serial: 22, kind: InputKind::Pointer }));
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 2, serial: 23, kind: InputKind::Pointer }));

    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 99, pressed: true });
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 1, serial: 99, kind: InputKind::Keyboard }));
    assert_eq!(s.latest_for_surface(100), Some(CapturedSerial { seat: 1, serial: 33, kind: InputKind::Touch }));

    // Pointer leave clears focus; a lifted or cancelled finger (which used to clear an
    // unbounded per-id map) keeps the last touch-down serial for drag start and changes nothing.
    step(&mut s, SerialEvent::PointerLeave { seat: 2, surface: 200 });
    step(&mut s, SerialEvent::TouchUp { seat: 1, id: 0 });
    step(&mut s, SerialEvent::TouchCancel { seat: 1 });
}

#[test]
fn buffered_press_in_private_queue_supersedes_previous_press_when_drained_before_start_drag() {
    let mut s = SerialState::default();
    step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: false, keyboard: false });
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 55 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 10, pressed: true });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 11, pressed: false });

    assert_eq!(s.latest_for_surface(55), Some(CapturedSerial { seat: 1, serial: 10, kind: InputKind::Pointer }));

    let buffered_private_queue = [
        SerialEvent::PointerButton { seat: 1, serial: 20, pressed: true },
    ];
    let used = s.drain_pending_and_read(55, buffered_private_queue);
    assert_eq!(used, Some(CapturedSerial { seat: 1, serial: 20, kind: InputKind::Pointer }));
}

#[test]
fn buffered_keyboard_and_pointer_release_update_selection_serial_without_overwriting_drag_press() {
    let mut s = SerialState::default();
    step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: false, keyboard: true });
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 70 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 100, pressed: true });
    assert_eq!(s.latest_for_surface(70), Some(CapturedSerial { seat: 1, serial: 100, kind: InputKind::Pointer }));
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 1, serial: 100, kind: InputKind::Pointer }));

    // Pointer release updates latest_input for primary selection while keeping drag press serial 100.
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 101, pressed: false });
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 1, serial: 101, kind: InputKind::Pointer }));
    assert_eq!(s.latest_for_surface(70), Some(CapturedSerial { seat: 1, serial: 100, kind: InputKind::Pointer }));

    // Keyboard press and release (Shift+Arrow / Ctrl+A) advance latest_input without touching drag press.
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 200, pressed: true });
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 1, serial: 200, kind: InputKind::Keyboard }));
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 201, pressed: false });
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 1, serial: 201, kind: InputKind::Keyboard }));
    assert_eq!(s.latest_for_surface(70), Some(CapturedSerial { seat: 1, serial: 100, kind: InputKind::Pointer }));
}

#[test]
fn latest_activation_input_captures_source_surface_for_keyboard_pointer_and_touch() {
    use crate::platform::wayland::activation::InputContext;

    let mut s = SerialState::default();
    step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: true, keyboard: true });
    assert_eq!(s.latest_activation_input(), None);

    // Key press in window A (surface 10) records seat, serial, and window A as requesting surface.
    step(&mut s, SerialEvent::KeyboardEnter { seat: 1, surface: 10 });
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 300, pressed: true });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 300, source_surface: Some(10) })
    );

    // Pointer click in window B (surface 20) supersedes with surface 20.
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 20 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 301, pressed: true });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 301, source_surface: Some(20) })
    );

    // Touch down on surface 30 supersedes with surface 30.
    step(&mut s, SerialEvent::TouchDown { seat: 1, surface: 30, id: 1, serial: 302 });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 302, source_surface: Some(30) })
    );

    // Keyboard leave clears keyboard focus so a later key without enter has source_surface: None.
    step(&mut s, SerialEvent::KeyboardLeave { seat: 1, surface: 10 });
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 303, pressed: true });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 303, source_surface: None })
    );
}

#[test]
fn stale_activation_serials_clear_on_seat_removal_capability_loss_leave_focus_loss_and_surface_destroy() {
    use crate::platform::wayland::activation::InputContext;

    let mut s = SerialState::default();
    step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: true, keyboard: true });
    step(&mut s, SerialEvent::Capabilities { seat: 2, pointer: true, touch: false, keyboard: true });

    // 1. Pointer leave clears that surface's pointer serial.
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 10 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 400, pressed: true });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 400, source_surface: Some(10) })
    );
    step(&mut s, SerialEvent::PointerLeave { seat: 1, surface: 10 });
    assert_eq!(s.latest_activation_input(), None);

    // 2. Keyboard leave clears that surface's keyboard serial.
    step(&mut s, SerialEvent::KeyboardEnter { seat: 1, surface: 10 });
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 401, pressed: true });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 401, source_surface: Some(10) })
    );
    step(&mut s, SerialEvent::KeyboardLeave { seat: 1, surface: 10 });
    assert_eq!(s.latest_activation_input(), None);

    // 3. WindowFocusLost clears keyboard serials even when wl_keyboard.enter was never re-emitted.
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 402, pressed: true });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 402, source_surface: None })
    );
    step(&mut s, SerialEvent::WindowFocusLost { surface: 10 });
    assert_eq!(s.latest_activation_input(), None);

    // 4. Losing seat capability clears the serial of that device kind.
    step(&mut s, SerialEvent::TouchDown { seat: 1, surface: 10, id: 0, serial: 403 });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 403, source_surface: Some(10) })
    );
    step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: false, keyboard: true });
    assert_eq!(s.latest_activation_input(), None);

    // 5. Seat removal clears that seat's serial and falls back to any remaining live seat (or None).
    step(&mut s, SerialEvent::PointerEnter { seat: 2, surface: 20 });
    step(&mut s, SerialEvent::PointerButton { seat: 2, serial: 404, pressed: true });
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 10 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 405, pressed: true });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 1, serial: 405, source_surface: Some(10) })
    );
    step(&mut s, SerialEvent::SeatRemoved { seat: 1 });
    assert_eq!(
        s.latest_activation_input(),
        Some(InputContext { seat: 2, serial: 404, source_surface: Some(20) })
    );
    step(&mut s, SerialEvent::SeatRemoved { seat: 2 });
    assert_eq!(s.latest_activation_input(), None);

    // 6. Surface destruction discards any remaining serial referencing the dead surface.
    step(&mut s, SerialEvent::Capabilities { seat: 3, pointer: true, touch: false, keyboard: false });
    step(&mut s, SerialEvent::PointerEnter { seat: 3, surface: 30 });
    step(&mut s, SerialEvent::PointerButton { seat: 3, serial: 406, pressed: true });
    assert_eq!(s.latest_for_surface(30).map(|c| c.serial), Some(406));
    step(&mut s, SerialEvent::SurfaceDestroyed { surface: 30 });
    assert_eq!(s.latest_activation_input(), None);
    assert_eq!(s.latest_for_surface(30), None);
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[test]
fn serial_wire_tracks_guards_and_records_serials_without_foreign_queue() {
    use crate::window::wayland_wake;

    let display_ptr = 0xfeed_cafeusize;
    let guard = super::wire::attach(display_ptr).expect("attach serial guard");
    assert!(super::wire::has_listeners());

    super::wire::test_record_event(
        display_ptr,
        SerialEvent::PointerEnter { seat: 1, surface: 10 },
    );
    super::wire::test_record_event(
        display_ptr,
        SerialEvent::PointerButton { seat: 1, serial: 777, pressed: true },
    );
    assert_eq!(
        super::wire::latest_press(display_ptr, 10),
        Some(CapturedSerial { seat: 1, serial: 777, kind: InputKind::Pointer }),
    );
    assert_eq!(
        super::wire::latest_input(display_ptr),
        Some(CapturedSerial { seat: 1, serial: 777, kind: InputKind::Pointer }),
    );

    super::wire::test_record_event(
        display_ptr,
        SerialEvent::KeyboardEnter { seat: 1, surface: 10 },
    );
    super::wire::test_record_event(
        display_ptr,
        SerialEvent::KeyboardKey { seat: 1, serial: 888, pressed: true },
    );
    assert_eq!(
        super::wire::latest_input(display_ptr),
        Some(CapturedSerial { seat: 1, serial: 888, kind: InputKind::Keyboard }),
    );
    super::wire::test_record_event(
        display_ptr,
        SerialEvent::KeyboardKey { seat: 1, serial: 889, pressed: false },
    );
    assert_eq!(
        super::wire::latest_selection(display_ptr),
        Some(CapturedSerial { seat: 1, serial: 888, kind: InputKind::Keyboard }),
    );

    // Serial tracking never arms wake_on_wayland_read on its own.
    let mut wake_state = wayland_wake::State::default();
    let effects = wayland_wake::about_to_wait(&mut wake_state, &[], false, false);
    assert!(effects.is_empty());
    assert_eq!(wake_state, wayland_wake::State::Inactive);

    drop(guard);
    assert!(!super::wire::has_listeners());
}

#[test]
fn latest_selection_prefers_press_over_release_and_clears_on_leave_or_destroy() {
    let mut s = SerialState::default();
    step(&mut s, SerialEvent::Capabilities { seat: 1, pointer: true, touch: true, keyboard: true });
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 10 });

    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 50, pressed: false });
    assert_eq!(s.latest_selection(), Some(CapturedSerial { seat: 1, serial: 50, kind: InputKind::Pointer }));

    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 100, pressed: true });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 101, pressed: false });
    assert_eq!(s.latest_selection(), Some(CapturedSerial { seat: 1, serial: 100, kind: InputKind::Pointer }));
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 1, serial: 101, kind: InputKind::Pointer }));

    step(&mut s, SerialEvent::KeyboardEnter { seat: 1, surface: 10 });
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 200, pressed: true });
    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 201, pressed: false });
    assert_eq!(s.latest_selection(), Some(CapturedSerial { seat: 1, serial: 200, kind: InputKind::Keyboard }));
    assert_eq!(s.latest_input(), Some(CapturedSerial { seat: 1, serial: 201, kind: InputKind::Keyboard }));

    step(&mut s, SerialEvent::TouchDown { seat: 1, surface: 10, id: 0, serial: 300 });
    step(&mut s, SerialEvent::TouchUp { seat: 1, id: 0 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 301, pressed: false });
    assert_eq!(s.latest_selection(), Some(CapturedSerial { seat: 1, serial: 300, kind: InputKind::Touch }));

    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 400, pressed: true });
    assert_eq!(s.latest_selection(), Some(CapturedSerial { seat: 1, serial: 400, kind: InputKind::Pointer }));

    step(&mut s, SerialEvent::PointerLeave { seat: 1, surface: 10 });
    assert_eq!(s.latest_selection(), None);

    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 500, pressed: true });
    step(&mut s, SerialEvent::SurfaceDestroyed { surface: 10 });
    assert_eq!(s.latest_selection(), None);

    // Entering a different surface without Leave clears stale press/input serials for that device.
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 10 });
    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 600, pressed: true });
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 20 });
    assert_eq!(s.latest_selection(), None);
    assert_eq!(s.latest_input(), None);

    step(&mut s, SerialEvent::PointerButton { seat: 1, serial: 610, pressed: true });
    step(&mut s, SerialEvent::PointerEnter { seat: 1, surface: 20 });
    step(&mut s, SerialEvent::KeyboardEnter { seat: 1, surface: 30 });
    assert_eq!(s.latest_selection().map(|c| c.serial), Some(610));

    step(&mut s, SerialEvent::KeyboardKey { seat: 1, serial: 620, pressed: true });
    step(&mut s, SerialEvent::KeyboardEnter { seat: 1, surface: 40 });
    assert_eq!(s.latest_selection(), None);
}