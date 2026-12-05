use super::{
    UrlCallbackDelivery, decide_url_callback_delivery, resolve_open_token,
    take_startup_activation_token_from,
};
use crate::app::{SharedCore, WindowRequest};
use crate::window::WindowHandle;

#[test]
fn resolve_open_token_prefers_explicit_then_env_then_handed() {
    // Explicit pre-queued token wins over both process env and handed-on token without consuming handed.
    let mut handed_called = false;
    let tok = resolve_open_token(
        Some("queued-token".into()),
        Some("env-token".into()),
        || {
            handed_called = true;
            Some("handed-token".into())
        },
    );
    assert_eq!(tok.as_deref(), Some("queued-token"));
    assert!(!handed_called);

    // When no explicit token was queued, process env fallback still applies without consuming handed.
    let mut handed_called = false;
    let tok = resolve_open_token(None, Some("env-token".into()), || {
        handed_called = true;
        Some("handed-token".into())
    });
    assert_eq!(tok.as_deref(), Some("env-token"));
    assert!(!handed_called);

    // Empty explicit token falls back to env; empty env falls back to handed.
    let tok = resolve_open_token(Some(String::new()), Some("env-token".into()), || Some("handed".into()));
    assert_eq!(tok.as_deref(), Some("env-token"));
    let tok = resolve_open_token(None, Some(String::new()), || Some("handed-token".into()));
    assert_eq!(tok.as_deref(), Some("handed-token"));

    // No token anywhere returns None.
    assert_eq!(resolve_open_token(None, None, || None), None);
}

#[test]
fn take_startup_activation_token_from_respects_visibility_and_preserves_other_requests() {
    let shared = SharedCore::default();
    let handle = WindowHandle::new("doc");
    shared.activate("dbus-token".into());
    shared.set_position((40, 50));

    // Hidden launch creation (visible: false on X11/Windows/macOS) must leave Open(Some(token))
    // queued so startup drain() maps and activates the window instead of leaving it hidden.
    assert_eq!(take_startup_activation_token_from(false, &shared, &handle), None);
    let mut still_queued = shared.take_window();
    assert_eq!(still_queued.window.take(), Some(WindowRequest::Open(Some("dbus-token".into()))));
    assert_eq!(still_queued.position, Some((40, 50)));

    // Visible launch creation extracts the token once and keeps unrelated queued requests intact.
    shared.activate("dbus-token".into());
    shared.set_position((60, 70));
    assert_eq!(
        take_startup_activation_token_from(true, &shared, &handle).as_deref(),
        Some("dbus-token"),
    );
    assert_eq!(take_startup_activation_token_from(true, &shared, &handle), None);
    let rest = shared.take_window();
    assert_eq!(rest.window, None);
    assert_eq!(rest.position, Some((60, 70)));
}

#[test]
fn host_resume_passes_pre_queued_activation_token_to_open_before_create_window() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let events = std::fs::read_to_string(manifest.join("src/window/host/events/mod.rs")).unwrap();
    assert!(
        events.contains("let token = self.take_startup_activation_token();")
            && events.contains("self.open(event_loop, token);"),
        "Host::resume must pass pre-queued activation tokens into Host::open before initial create_window",
    );
}

#[test]
fn url_callback_delivery_handles_covered_minimized_hidden_drawable_and_terminal_loss() {
    // Finished or terminally GPU-lost windows never request a redraw.
    assert_eq!(
        decide_url_callback_delivery(true, false, true, false, false, false),
        UrlCallbackDelivery::Skip,
    );
    assert_eq!(
        decide_url_callback_delivery(false, true, true, false, false, false),
        UrlCallbackDelivery::Skip,
    );

    // Hidden windows deliver via hidden_input without drawing.
    assert_eq!(
        decide_url_callback_delivery(false, false, false, false, false, false),
        UrlCallbackDelivery::Hidden,
    );

    // Covered, minimized, or backing-off shown windows deliver immediately via covered_frame.
    assert_eq!(
        decide_url_callback_delivery(false, false, true, true, false, false),
        UrlCallbackDelivery::CoveredFrame,
    );
    assert_eq!(
        decide_url_callback_delivery(false, false, true, false, true, false),
        UrlCallbackDelivery::CoveredFrame,
    );
    assert_eq!(
        decide_url_callback_delivery(false, false, true, false, false, true),
        UrlCallbackDelivery::CoveredFrame,
    );

    // Shown drawable windows (focused or unfocused) request a redraw with a stall-bounded
    // covered_wake fallback in case Wayland withholds wl_surface.frame while physically covered.
    assert_eq!(
        decide_url_callback_delivery(false, false, true, false, false, false),
        UrlCallbackDelivery::RedrawWithStallFallback,
    );
}

#[test]
fn vendored_winit_win32_unminimize_preserves_maximized_placement_and_patch() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let window_state_rs = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/windows/window_state.rs"),
    )
    .expect("read vendor/winit windows/window_state.rs");

    for needle in [
        "fn plan_show_commands(self, new: WindowFlags) -> ShowPlan",
        "diff.contains(WindowFlags::VISIBLE) && new.contains(WindowFlags::VISIBLE)",
        "diff.contains(WindowFlags::MAXIMIZED)",
        "SW_SHOWNA",
        "let show_plan = self.plan_show_commands(new);",
    ] {
        assert!(
            window_state_rs.contains(needle),
            "vendor/winit windows/window_state.rs must contain `{needle}` so unminimizing never precedes SW_RESTORE with SW_SHOWNOACTIVATE/SW_SHOW",
        );
    }

    assert!(
        !window_state_rs.contains("if diff.contains(WindowFlags::MAXIMIZED) || new.contains(WindowFlags::MAXIMIZED)"),
        "vendor/winit windows/window_state.rs must not re-issue maximize/restore commands when MAXIMIZED did not change",
    );

    let patch = std::fs::read_to_string(manifest.join("../../vendor/winit.patch"))
        .expect("read vendor/winit.patch");

    for needle in [
        "fn plan_show_commands(self, new: WindowFlags) -> ShowPlan",
        "diff.contains(WindowFlags::VISIBLE) && new.contains(WindowFlags::VISIBLE)",
        "SW_SHOWNA",
    ] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves the fix",
        );
    }
}
