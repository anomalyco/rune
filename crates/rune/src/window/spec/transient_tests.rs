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
    assert!(configured.transient.has_parent());
    assert!(configured.transient.is_modal());

    let app = App::new(spec()).configured_options(configured);
    assert!(matches!(
        app.transient.parent,
        Some(TransientParent::WaylandXdgForeign(ref s)) if s == "tok-1"
    ));
    assert!(app.transient.is_modal());

    // Merging a ConfiguredWindowOptions without transient settings preserves prior transient state.
    let kept = app.configured_options(WindowOptions { transparent: true, ..Default::default() }.into());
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
fn window_options_literal_stays_backwards_compatible() {
    let opts = WindowOptions {
        transparent: false,
        borderless: false,
        click_through: false,
        always_on_top: false,
        visible: false,
        position: None,
        physical_size: None,
        min_size: None,
        max_size: None,
        resizable: true,
    };
    let configured = opts.modal(true).transient_for(TransientParent::x11_window(0x42));
    assert!(matches!(configured.transient.parent, Some(TransientParent::X11Window(0x42))));
    assert!(configured.transient.is_modal());
}
