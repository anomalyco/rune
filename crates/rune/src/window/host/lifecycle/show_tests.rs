use super::{
    UnminimizeMethod, UrlCallbackDelivery, decide_unminimize, decide_url_callback_delivery,
    resolve_open_token, take_startup_activation_token_from,
};
use crate::app::{SharedCore, WindowRequest};
use crate::window::WindowHandle;
use crate::window::state::macos_reveal_draws_synchronously;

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

    // Covered or minimized shown windows deliver immediately via covered_frame (even if also backing off).
    assert_eq!(
        decide_url_callback_delivery(false, false, true, true, false, false),
        UrlCallbackDelivery::CoveredFrame,
    );
    assert_eq!(
        decide_url_callback_delivery(false, false, true, false, true, false),
        UrlCallbackDelivery::CoveredFrame,
    );
    assert_eq!(
        decide_url_callback_delivery(false, false, true, true, false, true),
        UrlCallbackDelivery::CoveredFrame,
    );
    assert_eq!(
        decide_url_callback_delivery(false, false, true, false, true, true),
        UrlCallbackDelivery::CoveredFrame,
    );

    // Uncovered, non-minimized shown windows pacing in backing_off use BackoffWake instead of
    // CoveredFrame so live_visible is not cleared while delivering the callback.
    assert_eq!(
        decide_url_callback_delivery(false, false, true, false, false, true),
        UrlCallbackDelivery::BackoffWake,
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

#[test]
fn macos_reveal_draws_synchronously_truth_table_keeps_cached_launchers_zero_redraw() {
    let cases = [
        // (cached, ordered_in, restored_hidden, expected)
        (false, false, false, false),
        (false, false, true, true),
        // Ordered in after a resize while hidden moved HiddenDrawable Shrunk -> Full.
        (false, true, false, true),
        (false, true, true, true),
        (true, false, false, false),
        (true, false, true, true),
        // Reveal::Cached launcher panels must stay zero-redraw unless a shrunk drawable was restored.
        (true, true, false, false),
        (true, true, true, true),
    ];
    for (cached, ordered_in, restored_hidden, expected) in cases {
        assert_eq!(
            macos_reveal_draws_synchronously(cached, ordered_in, restored_hidden),
            expected,
            "cached={cached}, ordered_in={ordered_in}, restored_hidden={restored_hidden}",
        );
    }
}

#[test]
fn macos_reveal_flushes_presented_transaction_and_land_frame_syncs_surface() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));

    let show = std::fs::read_to_string(manifest.join("../rune-host/src/window/host/lifecycle/show.rs"))
        .expect("read show.rs");
    let reveal_body = show
        .split("pub fn reveal(")
        .nth(1)
        .and_then(|s| s.split("fn startup_token(").next())
        .expect("Host::reveal body");
    assert!(
        reveal_body.contains("ordered_in |= !self.life.shown() || !w.is_visible_native();"),
        "RevealEffect::OrderIn must set ordered_in only when ordering in a hidden/non-visible window",
    );
    let redraw_arm = reveal_body
        .split("RevealEffect::Redraw =>")
        .nth(1)
        .and_then(|s| s.split("RevealEffect::RedrawIfMoving =>").next())
        .expect("RevealEffect::Redraw arm");
    assert!(
        redraw_arm.contains("macos_reveal_draws_synchronously(false, ordered_in, restored_hidden)"),
        "RevealEffect::Redraw must gate trigger_macos_launch_redraw on macos_reveal_draws_synchronously(false, ...)",
    );
    let cached_arm = reveal_body
        .split("RevealEffect::RedrawIfMoving =>")
        .nth(1)
        .expect("RevealEffect::RedrawIfMoving arm");
    assert!(
        cached_arm.contains("macos_reveal_draws_synchronously(true, ordered_in, restored_hidden)"),
        "RevealEffect::RedrawIfMoving must keep cached launcher reveals gated on macos_reveal_draws_synchronously(true, ...)",
    );

    let first_frame = std::fs::read_to_string(manifest.join("../rune-host/src/window/host/create/first_frame.rs"))
        .expect("read first_frame.rs");
    let trigger_body = first_frame
        .split("fn trigger_macos_launch_redraw(")
        .nth(1)
        .and_then(|s| s.split("pub fn maybe_detach_macos_launch_hook(").next())
        .expect("Host::trigger_macos_launch_redraw body");
    let snapshot_pos = trigger_body
        .find("let presents = self.meter.totals().presents;")
        .expect("presents snapshot before redraw");
    let redraw_pos = trigger_body.find("self.redraw();").expect("self.redraw() call");
    let gate_pos = trigger_body
        .find("self.meter.totals().presents > presents")
        .expect("presents delta gate before flush");
    let flush_pos = trigger_body
        .find("crate::platform::macos::flush_present_transaction();")
        .expect("flush_present_transaction() call");
    let shell_pos = trigger_body.find("self.shell(event_loop);").expect("self.shell(event_loop) call");
    assert!(
        snapshot_pos < redraw_pos && redraw_pos < gate_pos && gate_pos < flush_pos && flush_pos < shell_pos,
        "trigger_macos_launch_redraw must snapshot presents, redraw, flush_present_transaction when presents grew, then call shell",
    );
    assert!(
        !trigger_body.contains("flush_launch_transaction("),
        "trigger_macos_launch_redraw must use flush_present_transaction rather than emitting a first-frame launch mark",
    );

    let stepping = std::fs::read_to_string(manifest.join("../rune-host/src/window/host/stepping.rs"))
        .expect("read stepping.rs");
    let land_body = stepping
        .split("pub fn land_frame(")
        .nth(1)
        .and_then(|s| s.split("const fn should_hold_wayland_clipboard(").next())
        .expect("Host::land_frame body");
    let did_land_pos = land_body
        .find("let did_land = moving.is_some();")
        .expect("did_land captured before consuming moving");
    let sync_origin_pos = land_body.find("self.sync_origin();").expect("self.sync_origin() call");
    let sync_guard_pos = land_body.find("if did_land").expect("if did_land guard");
    let sync_surface_pos = land_body
        .find("self.sync_surface_size();")
        .expect("self.sync_surface_size() call");
    assert!(
        did_land_pos < sync_origin_pos && sync_origin_pos < sync_guard_pos && sync_guard_pos < sync_surface_pos,
        "Host::land_frame must record did_land, call sync_origin, then call sync_surface_size when did_land is true",
    );
}
