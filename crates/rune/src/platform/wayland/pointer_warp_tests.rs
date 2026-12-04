//! Guards for vendored winit's Wayland `wp_pointer_warp_v1` cursor positioning support (#3529).

#[test]
fn vendored_winit_wayland_pointer_warp_guards_and_patch() {
    let pointer_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/wayland/seat/pointer/mod.rs"
    ))
    .expect("read vendor/winit Wayland seat/pointer/mod.rs");
    assert!(
        pointer_rs.contains("WpPointerWarpV1")
            && pointer_rs.contains("pub struct PointerWarpState")
            && pointer_rs.contains("delegate_dispatch!(WinitState: [WpPointerWarpV1: GlobalData] => PointerWarpState)"),
        "seat/pointer/mod.rs must bind WpPointerWarpV1 in PointerWarpState and register Dispatch",
    );

    let state_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/wayland/state.rs"
    ))
    .expect("read vendor/winit Wayland state.rs");
    assert!(
        state_rs.contains("PointerWarpState::new(globals, queue_handle)"),
        "state.rs must bind PointerWarpState during WinitState::new",
    );

    let window_state_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/wayland/window/state.rs"
    ))
    .expect("read vendor/winit Wayland window/state.rs");
    assert!(
        window_state_rs.contains("if self.cursor_grab_mode.current_grab_mode == CursorGrabMode::Locked")
            && window_state_rs.contains("data.set_locked_cursor_position(position.x, position.y)")
            && window_state_rs.contains("position_within_surface(position, self.size)")
            && window_state_rs.contains("data.pointer_data().latest_enter_serial()")
            && window_state_rs.contains("pointer_warp.warp_pointer(")
            && window_state_rs.contains("self.connection.flush()"),
        "window/state.rs must preserve locked-pointer hints, check surface bounds and pointer focus/enter serial, warp via wp_pointer_warp_v1, and flush",
    );

    let window_mod_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/wayland/window/mod.rs"
    ))
    .expect("read vendor/winit Wayland window/mod.rs");
    assert!(
        window_mod_rs.contains("let needs_redraw = self.window_state.lock().unwrap().set_cursor_position(position)?;")
            && window_mod_rs.contains("if needs_redraw"),
        "window/mod.rs must request a redraw only for double-buffered locked-pointer hints",
    );

    let patch = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit.patch"
    ))
    .expect("read vendor/winit.patch");
    assert!(
        patch.contains("PointerWarpState")
            && patch.contains("WpPointerWarpV1")
            && patch.contains("pointer_warp.warp_pointer("),
        "vendor/winit.patch must record Wayland wp_pointer_warp_v1 support",
    );
}
