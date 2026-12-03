use super::*;

#[test]
fn matching_clicks_come_out_in_order() {
    let mut clicks = VecDeque::from([(true, (1.0, 2.0)), (false, (3.0, 4.0))]);
    assert_eq!(take_click(&mut clicks, true), Some((1.0, 2.0)));
    assert_eq!(take_click(&mut clicks, false), Some((3.0, 4.0)));
    assert!(clicks.is_empty());
    assert_eq!(take_click(&mut clicks, true), None);
    assert_eq!(take_click(&mut clicks, false), None);
}

#[test]
fn a_mismatched_dispatch_keeps_the_queued_click() {
    let mut clicks = VecDeque::from([(true, (1.0, 2.0)), (false, (3.0, 4.0))]);
    assert_eq!(take_click(&mut clicks, false), None);
    assert_eq!(clicks, VecDeque::from([(true, (1.0, 2.0)), (false, (3.0, 4.0))]));
    assert_eq!(take_click(&mut clicks, true), Some((1.0, 2.0)));
    assert_eq!(take_click(&mut clicks, true), None);
    assert_eq!(clicks, VecDeque::from([(false, (3.0, 4.0))]));
    assert_eq!(take_click(&mut clicks, false), Some((3.0, 4.0)));
    assert!(clicks.is_empty());
}

#[test]
fn vendored_winit_handles_win32_double_click_messages_and_patch() {
    let event_loop_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/windows/event_loop.rs"
    ))
    .expect("read vendor/winit windows/event_loop.rs");

    for arm in [
        "WM_LBUTTONDOWN | WM_LBUTTONDBLCLK =>",
        "WM_RBUTTONDOWN | WM_RBUTTONDBLCLK =>",
        "WM_MBUTTONDOWN | WM_MBUTTONDBLCLK =>",
        "WM_XBUTTONDOWN | WM_XBUTTONDBLCLK =>",
    ] {
        assert!(
            event_loop_rs.contains(arm),
            "vendor/winit windows/event_loop.rs must match `{arm}` so CS_DBLCLKS never drops clicks",
        );
    }

    let patch = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit.patch"
    ))
    .expect("read vendor/winit.patch");

    for needle in [
        "WM_LBUTTONDOWN | WM_LBUTTONDBLCLK =>",
        "WM_RBUTTONDOWN | WM_RBUTTONDBLCLK =>",
        "WM_MBUTTONDOWN | WM_MBUTTONDBLCLK =>",
        "WM_XBUTTONDOWN | WM_XBUTTONDBLCLK =>",
    ] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves the fix",
        );
    }
}
