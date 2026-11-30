use super::*;

fn mon(
    bounds: [f64; 4],
    primary: bool,
    names: &[&str],
    outputs: &[u32],
    crtcs: &[u32],
) -> RandrMonitor {
    RandrMonitor {
        bounds,
        primary,
        names: names.iter().map(|s| (*s).into()).collect(),
        outputs: outputs.to_vec(),
        crtcs: crtcs.to_vec(),
    }
}

fn two_monitors() -> Vec<RandrMonitor> {
    vec![
        mon([-1920.0, 0.0, 0.0, 1080.0], false, &["HDMI-A-1"], &[66], &[63]),
        mon([0.0, 0.0, 2560.0, 1440.0], true, &["DP-1"], &[67, 68], &[64]),
    ]
}

#[test]
fn select_monitor_preserves_primary_pointer_and_empty_fallbacks() {
    let monitors = two_monitors();
    assert_eq!(select_monitor(&monitors, None, None, 1.0), Some(1));
    assert_eq!(select_monitor(&monitors, None, Some((-100.0, 50.0)), 1.0), Some(0));
    assert_eq!(select_monitor(&monitors, None, Some((0.0, 50.0)), 1.0), Some(1));
    assert_eq!(select_monitor(&monitors, None, Some((5000.0, 5000.0)), 1.0), Some(1));

    let no_primary = vec![
        mon([0.0, 0.0, 1920.0, 1080.0], false, &["DP-1"], &[66], &[63]),
        mon([1920.0, 0.0, 3840.0, 1080.0], false, &["HDMI-1"], &[67], &[64]),
    ];
    assert_eq!(select_monitor(&no_primary, None, None, 1.0), Some(0));
    assert_eq!(select_monitor(&[], None, None, 1.0), None);
}

#[test]
fn select_monitor_honors_x11_output_and_crtc_and_falls_back_when_disconnected() {
    let monitors = two_monitors();

    // Native X11Output hits non-primary monitor and ignores primary/pointer.
    let out_hint = DisplayHint { native: Some(NativeDisplayId::X11Output(66)), ..DisplayHint::default() };
    assert_eq!(select_monitor(&monitors, Some(&out_hint), Some((500.0, 500.0)), 1.0), Some(0));

    // Secondary output on a multi-output monitor matches that monitor.
    let out2_hint = DisplayHint { native: Some(NativeDisplayId::X11Output(68)), ..DisplayHint::default() };
    assert_eq!(select_monitor(&monitors, Some(&out2_hint), None, 1.0), Some(1));

    // Disconnected X11Output falls back to primary.
    let missing_out = DisplayHint { native: Some(NativeDisplayId::X11Output(999)), ..DisplayHint::default() };
    assert_eq!(select_monitor(&monitors, Some(&missing_out), None, 1.0), Some(1));

    // Native X11Crtc hits non-primary monitor; disconnected CRTC falls back to primary.
    let crtc_hint = DisplayHint { native: Some(NativeDisplayId::X11Crtc(63)), ..DisplayHint::default() };
    assert_eq!(select_monitor(&monitors, Some(&crtc_hint), None, 1.0), Some(0));
    let missing_crtc = DisplayHint { native: Some(NativeDisplayId::X11Crtc(999)), ..DisplayHint::default() };
    assert_eq!(select_monitor(&monitors, Some(&missing_crtc), None, 1.0), Some(1));
}

#[test]
fn select_monitor_honors_wayland_id_by_name_and_geometry_fallback() {
    let monitors = two_monitors();

    // Wayland / DisplayTarget::Id matches by connector name directly.
    let by_name = DisplayHint {
        native: Some(NativeDisplayId::Wayland(12)),
        name: Some("HDMI-A-1".into()),
        ..DisplayHint::default()
    };
    assert_eq!(select_monitor(&monitors, Some(&by_name), None, 1.0), Some(0));

    // Older XWayland names outputs XWAYLAND0 / XWAYLAND1; geometry matches in physical,
    // logical (unscaled XWayland), and Xft.dpi-scaled spaces.
    let unscaled_xwayland = vec![
        mon([0.0, 0.0, 1440.0, 900.0], true, &["XWAYLAND0"], &[70], &[60]),
        mon([1440.0, 0.0, 3360.0, 1080.0], false, &["XWAYLAND1"], &[71], &[61]),
    ];
    let external = DisplayHint {
        native: Some(NativeDisplayId::Wayland(15)),
        name: Some("DP-2".into()),
        physical_bounds: Some([1440.0, 0.0, 3360.0, 1080.0]),
        logical_bounds: Some([1440.0, 0.0, 3360.0, 1080.0]),
    };
    assert_eq!(select_monitor(&unscaled_xwayland, Some(&external), None, 1.0), Some(1));

    let laptop_2x = DisplayHint {
        native: Some(NativeDisplayId::Wayland(14)),
        name: Some("eDP-1".into()),
        physical_bounds: Some([0.0, 0.0, 2880.0, 1800.0]),
        logical_bounds: Some([0.0, 0.0, 1440.0, 900.0]),
    };
    assert_eq!(select_monitor(&unscaled_xwayland, Some(&laptop_2x), None, 1.0), Some(0));

    let scaled_xwayland = vec![
        mon([0.0, 0.0, 2880.0, 1800.0], true, &["XWAYLAND0"], &[70], &[60]),
        mon([2880.0, 0.0, 6720.0, 2160.0], false, &["XWAYLAND1"], &[71], &[61]),
    ];
    assert_eq!(select_monitor(&scaled_xwayland, Some(&external), None, 2.0), Some(1));

    // Secondary HiDPI Wayland monitor via DisplayHint::from_geometry keeps its logical origin
    // unscaled (matching native_bounds_for) so Xft-scaled XWayland coordinates resolve cleanly.
    let hidpi_secondary = DisplayHint::from_geometry(
        Some(NativeDisplayId::Wayland(16)),
        Some("DP-3".into()),
        (1440, 0),
        (3840, 2160),
        2.0,
    );
    assert_eq!(hidpi_secondary.logical_bounds, Some([1440.0, 0.0, 3360.0, 1080.0]));
    assert_eq!(select_monitor(&scaled_xwayland, Some(&hidpi_secondary), None, 2.0), Some(1));

    // Disconnected X11Crtc with a stale connector name does not match a different CRTC.
    let stale_crtc = DisplayHint {
        native: Some(NativeDisplayId::X11Crtc(999)),
        name: Some("HDMI-A-1".into()),
        ..DisplayHint::default()
    };
    assert_eq!(select_monitor(&monitors, Some(&stale_crtc), None, 1.0), Some(1));

    // Foreign platform native IDs never match RandR monitors and fall back to primary.
    let mac = DisplayHint { native: Some(NativeDisplayId::MacOS(1)), ..DisplayHint::default() };
    let win = DisplayHint { native: Some(NativeDisplayId::Windows(1)), ..DisplayHint::default() };
    assert_eq!(select_monitor(&monitors, Some(&mac), None, 1.0), Some(1));
    assert_eq!(select_monitor(&monitors, Some(&win), None, 1.0), Some(1));
}

#[test]
fn xft_dpi_that_is_not_a_positive_finite_number_scales_by_one() {
    assert_eq!(parse_xft_scale("Xft.dpi: NaN\n"), 1.0);
    assert_eq!(parse_xft_scale("Xft.dpi: nan"), 1.0);
    assert_eq!(parse_xft_scale("Xft.dpi: inf"), 1.0);
    assert_eq!(parse_xft_scale("Xft.dpi: -inf"), 1.0);
    assert_eq!(parse_xft_scale("Xft.dpi: -96"), 1.0);
    assert_eq!(parse_xft_scale("Xft.dpi: 0"), 1.0);
    assert_eq!(parse_xft_scale("Xft.dpi: nonsense"), 1.0);
    assert_eq!(parse_xft_scale(""), 1.0);
    assert_eq!(parse_xft_scale("Xft.antialias: 1\n"), 1.0);
    assert!(parse_xft_scale("Xft.dpi: NaN\nXft.dpi: 192").is_finite());

    // Real values keep dev's mapping: dpi / 96, clamped to 1..=4.
    assert_eq!(parse_xft_scale("Xft.dpi: 96\n"), 1.0);
    assert_eq!(parse_xft_scale("Xft.dpi: 144\n"), 1.5);
    assert_eq!(parse_xft_scale("Xft.dpi: 192\n"), 2.0);
    assert_eq!(parse_xft_scale("Xft.dpi: 48\n"), 1.0);
    assert_eq!(parse_xft_scale("Xft.dpi: 960\n"), 4.0);
    assert_eq!(parse_xft_scale("Xft.antialias: 1\nXft.dpi: 120\n"), 1.25);
    assert_eq!(parse_xft_scale("Xft.dpi: 1e400"), 1.0);
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod x11_input_tests {
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{ButtonPressEvent, KeyButMask, LeaveNotifyEvent, MotionNotifyEvent};

    use super::super::native::pointer_input;
    use crate::platform::layer_shell::Input;

    fn read(event: Event) -> Vec<String> {
        let mut input = Vec::new();
        pointer_input(event, 2.0, (200, 100), &mut input);
        input.iter().map(|i| match i {
            Input::Move(x, y) => format!("move {x} {y}"),
            Input::Leave => "leave".into(),
            Input::Button(down) => format!("button {down}"),
            Input::Secondary(down) => format!("secondary {down}"),
            _ => "other".into(),
        }).collect()
    }

    fn button(detail: u8, x: i16, y: i16) -> ButtonPressEvent {
        ButtonPressEvent { detail, event_x: x, event_y: y, ..Default::default() }
    }

    #[test]
    fn pixels_become_points_and_buttons_follow_a_move() {
        assert_eq!(read(Event::MotionNotify(MotionNotifyEvent { event_x: 40, event_y: 20, ..Default::default() })), ["move 20 10"]);
        assert_eq!(read(Event::ButtonPress(button(1, 40, 20))), ["move 20 10", "button true"]);
        assert_eq!(read(Event::ButtonRelease(button(3, 40, 20))), ["move 20 10", "secondary false"]);
        assert!(read(Event::ButtonPress(button(4, 40, 20))).is_empty(), "scrolling isn't a click");
    }

    #[test]
    fn a_held_button_keeps_the_pointer_until_its_release() {
        let held = LeaveNotifyEvent { state: KeyButMask::BUTTON1, ..Default::default() };
        assert!(read(Event::LeaveNotify(held)).is_empty());
        assert_eq!(read(Event::LeaveNotify(LeaveNotifyEvent::default())), ["leave"]);
        assert_eq!(read(Event::ButtonRelease(button(1, 260, 20))), ["move 130 10", "button false", "leave"]);
    }
}
