//! Guards for vendored winit's Wayland `zwp_pointer_gestures_v1` pinch & rotation support (#3201).

#[test]
fn vendored_winit_wayland_pinch_gesture_reaches_magnify_and_patch() {
    let gestures_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/wayland/seat/pointer/pointer_gestures.rs"
    ))
    .expect("read vendor/winit Wayland pointer_gestures.rs");

    assert!(
        gestures_rs.contains("ZwpPointerGesturesV1")
            && gestures_rs.contains("ZwpPointerGesturePinchV1")
            && gestures_rs.contains("scale / *prev_scale - 1.0")
            && gestures_rs.contains("WindowEvent::PinchGesture")
            && gestures_rs.contains("WindowEvent::RotationGesture")
            && gestures_rs.contains("if parent_surface != &surface"),
        "pointer_gestures.rs must bind zwp_pointer_gestures_v1, convert cumulative scale via scale / prev_scale - 1.0, negate CW rotation, and ignore non-main surfaces",
    );

    let seat_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/wayland/seat/mod.rs"
    ))
    .expect("read vendor/winit Wayland seat/mod.rs");
    assert!(
        seat_rs.contains("get_pinch_gesture")
            && seat_rs.contains("seat_state.pinch_gesture.take()")
            && seat_rs.contains("pinch_gesture.destroy()"),
        "seat/mod.rs must bind zwp_pointer_gesture_pinch_v1 on Pointer capability and destroy it on capability/seat removal",
    );

    let state_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/wayland/state.rs"
    ))
    .expect("read vendor/winit Wayland state.rs");
    assert!(
        state_rs.contains("PointerGesturesState::new(globals, queue_handle)"),
        "state.rs must bind PointerGesturesState on WinitState::new",
    );

    let patch = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit.patch"
    ))
    .expect("read vendor/winit.patch");
    assert!(
        patch.contains("pointer_gestures.rs")
            && patch.contains("ZwpPointerGesturesV1")
            && patch.contains("get_pinch_gesture"),
        "vendor/winit.patch must record the Wayland zwp_pointer_gestures_v1 pinch support",
    );
}
