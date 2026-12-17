use super::{
    UnminimizeMethod, UrlCallbackDelivery, decide_unminimize, decide_url_callback_delivery,
    resolve_open_token, take_startup_activation_token_from,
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
    let events = std::fs::read_to_string(manifest.join("../rune-host/src/window/host/events/mod.rs")).unwrap();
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
fn decide_unminimize_uses_single_win32_restore_on_windows_and_skips_non_minimized() {
    // Windows: minimized from maximized or normal routes through Win32 ShowWindow(SW_RESTORE)
    // instead of winit's set_minimized(false) so WPF_RESTORETOMAXIMIZED is preserved.
    assert_eq!(
        decide_unminimize(true, false, true, true),
        UnminimizeMethod::Win32ShowWindow { restore_maximized: true },
    );
    assert_eq!(
        decide_unminimize(true, false, true, false),
        UnminimizeMethod::Win32ShowWindow { restore_maximized: false },
    );
    // Hidden+minimized-from-maximized reopen where OrderIn already cleared IsIconic.
    assert_eq!(
        decide_unminimize(true, false, false, true),
        UnminimizeMethod::Win32ShowWindow { restore_maximized: true },
    );
    // Non-minimized (normal or maximized) windows do not trigger any restore command.
    assert_eq!(decide_unminimize(true, false, false, false), UnminimizeMethod::None);

    // Non-Windows platforms continue delegating to winit::Window::set_minimized(false).
    assert_eq!(decide_unminimize(false, false, true, false), UnminimizeMethod::WinitSetMinimizedFalse);
    assert_eq!(decide_unminimize(false, false, true, true), UnminimizeMethod::WinitSetMinimizedFalse);
    assert_eq!(decide_unminimize(false, false, false, false), UnminimizeMethod::None);
    assert_eq!(decide_unminimize(false, false, false, true), UnminimizeMethod::None);

    // Adopted macOS panels never unminimize on any platform.
    assert_eq!(decide_unminimize(true, true, true, true), UnminimizeMethod::None);
    assert_eq!(decide_unminimize(false, true, true, false), UnminimizeMethod::None);
}

#[test]
fn show_and_focus_route_all_unminimize_paths_through_unminimize_window() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let show = std::fs::read_to_string(manifest.join("../rune-host/src/window/host/lifecycle/show.rs")).unwrap();
    // Only the non-Windows branch inside unminimize_window may call set_minimized(false).
    let call_sites = show
        .lines()
        .filter(|line| !line.trim_start().starts_with("//") && line.contains("set_minimized(false)"))
        .count();
    assert_eq!(call_sites, 1);
    assert!(show.contains("unminimize_window(w, true, restore_maximized);"));
    assert!(show.contains("unminimize_window(w, w.is_minimized_native(), false);"));
}
