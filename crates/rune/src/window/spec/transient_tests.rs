use super::*;
use crate::{App, AppSpec, WindowHandle, WindowOptions, WindowSpec};

#[test]
fn parse_foreign_accepts_wayland_and_x11_portal_handles() {
    match TransientParent::parse_foreign("wayland:abcd-1234-ef56") {
        Some(TransientParent::WaylandXdgForeign(h)) => assert_eq!(h, "abcd-1234-ef56"),
        other => panic!("expected WaylandXdgForeign, got {other:?}"),
    }
    match TransientParent::parse_foreign("x11:1a00003") {
        Some(TransientParent::X11Window(xid)) => assert_eq!(xid, 0x1a00003),
        other => panic!("expected X11Window, got {other:?}"),
    }
    match TransientParent::parse_foreign("x11:0x1A00003") {
        Some(TransientParent::X11Window(xid)) => assert_eq!(xid, 0x1a00003),
        other => panic!("expected X11Window, got {other:?}"),
    }
    match TransientParent::parse_foreign("x11:0XdeadBEEF") {
        Some(TransientParent::X11Window(xid)) => assert_eq!(xid, 0xdeadbeef),
        other => panic!("expected X11Window, got {other:?}"),
    }
}

#[test]
fn parse_foreign_rejects_malformed_or_empty_handles() {
    for bad in [
        "",
        "wayland:",
        "wayland:abc\0def",
        "x11:",
        "x11:0",
        "x11:0x0",
        "x11:0x",
        "x11: 1234",
        "x11:1234 ",
        "x11:xyz",
        "x11:100000000",
        "x11:-1",
        "WAYLAND:abc",
        "X11:123",
        "unknown:abc",
        "12345",
    ] {
        assert!(TransientParent::parse_foreign(bad).is_none(), "expected None for {bad:?}");
    }
}

#[test]
fn transient_outcome_round_trips_through_raw_u8() {
    assert_eq!(TransientOutcome::from_raw(TransientOutcome::to_raw(None)), None);
    for outcome in [
        TransientOutcome::Applied,
        TransientOutcome::ParentGone,
        TransientOutcome::Unsupported,
    ] {
        assert_eq!(TransientOutcome::from_raw(TransientOutcome::to_raw(Some(outcome))), Some(outcome));
    }
    assert_eq!(TransientOutcome::from_raw(99), None);
    assert!(TransientOutcome::Applied.is_applied());
    assert!(!TransientOutcome::ParentGone.is_applied());
    assert!(!TransientOutcome::Unsupported.is_applied());
}

#[test]
fn transient_builders_forward_across_window_options_app_and_window_spec() {
    let spec = || AppSpec::new("Chooser", (640.0, 480.0), || (), |_, _| crate::el());
    let parent_handle = WindowHandle::new("browser");

    let configured = WindowOptions::default()
        .transient_for(TransientParent::wayland_xdg_foreign("tok-1"))
        .modal(true);
    assert!(configured.transient_spec().has_parent());
    assert!(configured.transient_spec().is_modal());

    let app = App::new(spec()).window_options(configured);
    assert!(matches!(
        app.transient.parent,
        Some(TransientParent::WaylandXdgForeign(ref s)) if s == "tok-1"
    ));
    assert!(app.transient.is_modal());

    // Applying WindowOptions without transient settings preserves prior transient state.
    let kept = app.window_options(WindowOptions::default().transparent(true));
    assert!(kept.transient.has_parent());
    assert!(kept.transient.is_modal());

    // Direct App / WindowSpec builders also accept WindowHandle via From<WindowHandle>.
    let via_spec = WindowSpec::new("dialog", spec())
        .transient_for(parent_handle.clone())
        .modal(true);
    assert!(matches!(
        via_spec.app.transient.parent,
        Some(TransientParent::Window(ref h)) if h.key() == "browser"
    ));
    assert!(via_spec.app.transient.is_modal());
    // Replacing plain WindowOptions preserves transient settings.
    let after_opts = via_spec.options(WindowOptions::default());
    assert!(after_opts.app.transient.has_parent());
    assert!(after_opts.app.transient.is_modal());
}

#[test]
fn window_options_transient_builders_chain_in_any_order() {
    let configured = WindowOptions::default()
        .visible(false)
        .modal(true)
        .transient_for(TransientParent::x11_window(0x42));
    assert!(!configured.visible);
    assert!(matches!(configured.transient_spec().parent, Some(TransientParent::X11Window(0x42))));
    assert!(configured.transient_spec().is_modal());
}

#[test]
fn child_content_rect_in_appkit_flips_from_parent_content_top_left() {
    use crate::window::handle::transient::child_content_rect_in_appkit;

    // Parent content at top-down (100, 50, 800, 600) on a 1000 pt primary screen -> bottom-up y = 350.
    let parent = [100.0, 350.0, 800.0, 600.0];
    assert_eq!(
        child_content_rect_in_appkit(parent, [20.0, 10.0, 200.0, 100.0]),
        Some([120.0, 840.0, 200.0, 100.0]),
    );
    // Negative offsets (overhanging left/top edge) and secondary displays below/left of primary.
    assert_eq!(
        child_content_rect_in_appkit([-1440.0, -200.0, 800.0, 600.0], [-16.0, -8.0, 120.0, 40.0]),
        Some([-1456.0, 368.0, 120.0, 40.0]),
    );
    // Reject non-finite values and zero/negative sizes.
    for bad in [
        [f32::NAN, 0.0, 10.0, 10.0],
        [0.0, f32::INFINITY, 10.0, 10.0],
        [0.0, 0.0, 0.0, 10.0],
        [0.0, 0.0, 10.0, -5.0],
        [0.0, 0.0, f32::NEG_INFINITY, 10.0],
    ] {
        assert_eq!(child_content_rect_in_appkit(parent, bad), None, "bad={bad:?}");
    }
    assert_eq!(
        child_content_rect_in_appkit([0.0, f64::NAN, 100.0, 100.0], [0.0, 0.0, 10.0, 10.0]),
        None,
    );
}

#[test]
fn pick_top_sibling_window_number_prefers_frontmost_visible_sibling() {
    use crate::window::handle::transient::pick_top_sibling_window_number;

    // Unrelated window 99 is frontmost, followed by sibling 42, then sibling 17, then parent 10.
    assert_eq!(
        pick_top_sibling_window_number(&[99, 42, 17, 10], &[17, 42], 10),
        Some(42),
    );
    // Falls back to the last positive sibling when windowNumbersWithOptions has not listed it yet.
    assert_eq!(
        pick_top_sibling_window_number(&[99, 10], &[17, 42, 0], 10),
        Some(42),
    );
    // Falls back to parent when there are no visible siblings, or None when parent has no number.
    assert_eq!(pick_top_sibling_window_number(&[99, 10], &[], 10), Some(10));
    assert_eq!(pick_top_sibling_window_number(&[], &[-1, 0], 0), None);
}

#[test]
fn visibility_fence_suppresses_stale_queued_events_after_sync_transitions() {
    use crate::app::WindowRequest;
    use crate::window::handle::transient::{VisibilityAction, VisibilityFence};

    // Unfenced windows pass every queued event through unchanged.
    let mut fence = VisibilityFence::default();
    fence.record_queued_hide();
    fence.record_queued_show();
    assert_eq!(fence.decide(&WindowRequest::Hide), VisibilityAction::Hide);
    assert_eq!(fence.decide(&WindowRequest::Show), VisibilityAction::Show);

    // Late queued hide must not clobber a newer synchronous place_in_parent(Some(_)).
    fence.record_queued_hide();
    fence.record_sync_placed_show();
    assert_eq!(fence.decide(&WindowRequest::Hide), VisibilityAction::Skip);
    assert_eq!(fence.decide(&WindowRequest::Show), VisibilityAction::PlacedShow);
    assert!(fence.take_placed_frame_dirty());
    assert!(!fence.take_placed_frame_dirty());

    // Late queued show/open must not clobber a newer synchronous hide_now / place_in_parent(None).
    fence.record_queued_show();
    fence.record_queued_open();
    fence.record_sync_hide();
    assert!(!fence.take_placed_frame_dirty());
    assert_eq!(fence.decide(&WindowRequest::Show), VisibilityAction::Skip);
    assert_eq!(fence.decide(&WindowRequest::Open(None)), VisibilityAction::Skip);
    assert_eq!(fence.decide(&WindowRequest::Hide), VisibilityAction::Hide);
    assert_eq!(fence.decide(&WindowRequest::Hide), VisibilityAction::Skip);

    // Rapid hide -> place(Some) -> place(None) -> place(Some) coalesces to a single PlacedShow.
    fence.record_queued_hide();
    fence.record_sync_placed_show();
    fence.record_sync_hide();
    fence.record_sync_placed_show();
    assert_eq!(fence.decide(&WindowRequest::Hide), VisibilityAction::Skip);
    assert_eq!(fence.decide(&WindowRequest::Show), VisibilityAction::PlacedShow);
    assert_eq!(fence.decide(&WindowRequest::Hide), VisibilityAction::Skip);
    assert_eq!(fence.decide(&WindowRequest::Show), VisibilityAction::Skip);

    // A subsequent async show/open/hide still executes, and Close is never suppressed.
    fence.record_queued_hide();
    assert_eq!(fence.decide(&WindowRequest::Hide), VisibilityAction::Hide);
    fence.record_queued_hide();
    fence.record_host_applied(&WindowRequest::Show);
    assert_eq!(fence.decide(&WindowRequest::Hide), VisibilityAction::Skip);
    fence.record_sync_placed_show();
    fence.record_queued_open();
    assert_eq!(fence.decide(&WindowRequest::Open(None)), VisibilityAction::Open);
    assert!(fence.take_placed_frame_dirty());
    fence.record_sync_hide();
    assert_eq!(fence.decide(&WindowRequest::Close), VisibilityAction::Close);
}

#[test]
fn place_in_parent_returns_false_without_live_window_or_parent() {
    let handle = WindowHandle::new("palette");
    assert!(!handle.place_in_parent(Some([10.0, 20.0, 300.0, 200.0])));
    assert!(!handle.place_in_parent(None));
    assert!(!handle.headless_pending());
}

#[test]
fn needs_child_attach_skips_only_visible_child_attached_to_same_parent() {
    use crate::window::handle::transient::needs_child_attach;

    assert!(!needs_child_attach(true, true));
    assert!(needs_child_attach(false, true));
    assert!(needs_child_attach(true, false));
    assert!(needs_child_attach(false, false));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn macos_place_and_show_keeps_already_attached_visible_child_without_reattaching() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read_to_string(
        manifest.join("../rune-host/src/platform/macos/transient.rs"),
    )
    .expect("read platform/macos/transient.rs");
    let place_body = src
        .split("pub fn place_and_show(")
        .nth(1)
        .and_then(|s| s.split("pub fn hide_now(").next())
        .expect("place_and_show body");
    assert!(
        place_body.contains("ensure_attached_ns(&child_ns, &parent_ns)"),
        "place_and_show must reuse ensure_attached_ns so moving a visible attached child does not detach or reorder it",
    );
    assert!(
        !place_body.contains("attach_and_order_above_ns("),
        "place_and_show must not unconditionally call attach_and_order_above_ns",
    );
    let raise_body = src
        .split("pub fn raise_without_focus(")
        .nth(1)
        .and_then(|s| s.split("pub fn current_content_size(").next())
        .expect("raise_without_focus body");
    assert!(
        raise_body.contains("attach_and_order_above_ns(&w, &parent)"),
        "raise_without_focus must continue reordering a visible attached child above siblings",
    );
}
