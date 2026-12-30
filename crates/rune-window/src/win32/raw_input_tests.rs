//! Unit tests for Win32 `WM_INPUT` raw mouse decoding, including absolute RDP/VM samples.

use rune_win32::Win32::UI::Input::{
    MOUSE_ATTRIBUTES_CHANGED, MOUSE_MOVE_ABSOLUTE, MOUSE_VIRTUAL_DESKTOP,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{RI_MOUSE_BUTTON_1_UP, RI_MOUSE_WHEEL};

use crate::event::DeviceId;

use super::raw_input::{AbsoluteMouseTracker, decode_raw_mouse_motion};

const DEV_A: DeviceId = DeviceId(1);
const DEV_B: DeviceId = DeviceId(2);

fn assert_close(actual: (f64, f64), expected: (f64, f64)) {
    assert!(
        (actual.0 - expected.0).abs() < 1e-6 && (actual.1 - expected.1).abs() < 1e-6,
        "expected {expected:?}, got {actual:?}"
    );
}

#[test]
fn absolute_mouse_seeds_first_sample_and_reports_primary_and_virtual_deltas() {
    let mut tracker = AbsoluteMouseTracker::new();
    let metrics = |vd: bool| if vd { (3840, 1080) } else { (1920, 1080) };

    // First sample seeds the baseline without jumping from (0, 0).
    let first = decode_raw_mouse_motion(&mut tracker, DEV_A, MOUSE_MOVE_ABSOLUTE, 13107, 13107, 0, metrics);
    assert_eq!(first, None);

    // Identical sample produces no delta.
    let same = decode_raw_mouse_motion(&mut tracker, DEV_A, MOUSE_MOVE_ABSOLUTE, 13107, 13107, 0, metrics);
    assert_eq!(same, None);

    // 13107 / 65535 == 0.2, 26214 / 65535 == 0.4 -> +0.2 of (1920, 1080) = (384, 216).
    let moved = decode_raw_mouse_motion(&mut tracker, DEV_A, MOUSE_MOVE_ABSOLUTE, 26214, 26214, 0, metrics)
        .expect("expected delta");
    assert_close(moved, (384.0, 216.0));

    // Negative movement back by 0.2 of primary width.
    let back = decode_raw_mouse_motion(&mut tracker, DEV_A, MOUSE_MOVE_ABSOLUTE, 13107, 26214, 0, metrics)
        .expect("expected negative x delta");
    assert_close(back, (-384.0, 0.0));

    // Switching to MOUSE_VIRTUAL_DESKTOP re-seeds without jumping, then scales by virtual desktop.
    let vd_flags = MOUSE_MOVE_ABSOLUTE | MOUSE_VIRTUAL_DESKTOP;
    assert_eq!(
        decode_raw_mouse_motion(&mut tracker, DEV_A, vd_flags, 13107, 0, 0, metrics),
        None
    );
    let vd_move = decode_raw_mouse_motion(&mut tracker, DEV_A, vd_flags, 26214, 65535, 0, metrics)
        .expect("expected virtual desktop delta");
    assert_close(vd_move, (768.0, 1080.0));
}

#[test]
fn absolute_mouse_ignores_zero_coord_button_and_wheel_packets_but_allows_real_origin() {
    let mut tracker = AbsoluteMouseTracker::new();
    let metrics = |_: bool| (1000, 500);

    assert_eq!(
        decode_raw_mouse_motion(&mut tracker, DEV_A, MOUSE_MOVE_ABSOLUTE, 13107, 13107, 0, metrics),
        None
    );

    // Button-only and wheel-only (0, 0) packets over RDP must not jump or clobber the baseline.
    assert_eq!(
        decode_raw_mouse_motion(
            &mut tracker,
            DEV_A,
            MOUSE_MOVE_ABSOLUTE,
            0,
            0,
            RI_MOUSE_BUTTON_1_UP,
            metrics,
        ),
        None
    );
    assert_eq!(
        decode_raw_mouse_motion(
            &mut tracker,
            DEV_A,
            MOUSE_MOVE_ABSOLUTE,
            0,
            0,
            RI_MOUSE_WHEEL,
            metrics,
        ),
        None
    );

    // Next motion is still measured from (200, 100), not (0, 0).
    let next = decode_raw_mouse_motion(&mut tracker, DEV_A, MOUSE_MOVE_ABSOLUTE, 26214, 13107, 0, metrics)
        .expect("expected delta from preserved baseline");
    assert_close(next, (200.0, 0.0));

    // A genuine move to (0, 0) with no button flags still reports the delta to the origin.
    let origin = decode_raw_mouse_motion(&mut tracker, DEV_A, MOUSE_MOVE_ABSOLUTE, 0, 0, 0, metrics)
        .expect("expected delta to origin");
    assert_close(origin, (-400.0, -100.0));
}

#[test]
fn absolute_mouse_resets_on_device_resize_attributes_invalid_metrics_and_explicit_reset() {
    let mut tracker = AbsoluteMouseTracker::new();

    assert_eq!(
        decode_raw_mouse_motion(&mut tracker, DEV_A, MOUSE_MOVE_ABSOLUTE, 13107, 13107, 0, |_| (1000, 1000)),
        None
    );
    // Different device re-seeds without jumping.
    assert_eq!(
        decode_raw_mouse_motion(&mut tracker, DEV_B, MOUSE_MOVE_ABSOLUTE, 26214, 26214, 0, |_| (1000, 1000)),
        None
    );
    // Removing an unrelated device keeps DEV_B's baseline.
    tracker.reset_device(DEV_A);
    assert_close(
        decode_raw_mouse_motion(&mut tracker, DEV_B, MOUSE_MOVE_ABSOLUTE, 39321, 26214, 0, |_| (1000, 1000))
            .expect("DEV_B baseline preserved"),
        (200.0, 0.0),
    );
    // Removing DEV_B clears its baseline.
    tracker.reset_device(DEV_B);
    assert_eq!(
        decode_raw_mouse_motion(&mut tracker, DEV_B, MOUSE_MOVE_ABSOLUTE, 13107, 13107, 0, |_| (1000, 1000)),
        None
    );
    // Display resize re-seeds without jumping.
    assert_eq!(
        decode_raw_mouse_motion(&mut tracker, DEV_B, MOUSE_MOVE_ABSOLUTE, 26214, 26214, 0, |_| (2000, 1000)),
        None
    );
    // MOUSE_ATTRIBUTES_CHANGED resets before sampling.
    assert_eq!(
        decode_raw_mouse_motion(
            &mut tracker,
            DEV_B,
            MOUSE_MOVE_ABSOLUTE | MOUSE_ATTRIBUTES_CHANGED,
            39321,
            39321,
            0,
            |_| (2000, 1000),
        ),
        None
    );
    // Non-positive screen metrics (e.g. disconnected RDP) clear the baseline and emit nothing.
    assert_eq!(
        decode_raw_mouse_motion(&mut tracker, DEV_B, MOUSE_MOVE_ABSOLUTE, 52428, 52428, 0, |_| (0, 1000)),
        None
    );
    assert_eq!(
        decode_raw_mouse_motion(&mut tracker, DEV_B, MOUSE_MOVE_ABSOLUTE, 13107, 13107, 0, |_| (2000, 1000)),
        None
    );
    // Explicit reset clears the baseline.
    tracker.reset();
    assert_eq!(
        decode_raw_mouse_motion(&mut tracker, DEV_B, MOUSE_MOVE_ABSOLUTE, 52428, 52428, 0, |_| (2000, 1000)),
        None
    );
}

#[test]
fn relative_mouse_motion_passes_through_without_querying_screen_metrics() {
    let mut tracker = AbsoluteMouseTracker::new();
    let panic_metrics = |_: bool| -> (i32, i32) { panic!("relative motion must not query metrics") };
    assert_eq!(decode_raw_mouse_motion(&mut tracker, DEV_A, 0, 0, 0, 0, panic_metrics), None);
    assert_eq!(
        decode_raw_mouse_motion(&mut tracker, DEV_A, 0, 12, -7, 0, panic_metrics),
        Some((12.0, -7.0))
    );
}
