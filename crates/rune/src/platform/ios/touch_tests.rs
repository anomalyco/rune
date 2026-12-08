use crate::TouchPhase;
use super::touch::*;

#[test]
fn phase_from_raw_maps_uikit_touch_phases() {
    assert_eq!(phase_from_raw(UI_TOUCH_PHASE_BEGAN), Some(TouchPhase::Started));
    assert_eq!(phase_from_raw(UI_TOUCH_PHASE_MOVED), Some(TouchPhase::Moved));
    assert_eq!(phase_from_raw(UI_TOUCH_PHASE_STATIONARY), None);
    assert_eq!(phase_from_raw(UI_TOUCH_PHASE_ENDED), Some(TouchPhase::Ended));
    assert_eq!(phase_from_raw(UI_TOUCH_PHASE_CANCELLED), Some(TouchPhase::Cancelled));
    assert_eq!(phase_from_raw(5), None);
    assert_eq!(phase_from_raw(-1), None);
}

#[test]
fn sanitize_point_and_timestamp_guard_non_finite_values() {
    assert_eq!(sanitize_point(120.5, 340.25), Some((120.5, 340.25)));
    assert_eq!(sanitize_point(-10.0, 5.0), Some((-10.0, 5.0)));
    assert_eq!(sanitize_point(f32::NAN, 10.0), None);
    assert_eq!(sanitize_point(10.0, f32::INFINITY), None);

    assert_eq!(sanitize_timestamp(1234.5), 1234.5);
    assert_eq!(sanitize_timestamp(0.0), 0.0);
    assert_eq!(sanitize_timestamp(-1.0), 0.0);
    assert_eq!(sanitize_timestamp(f64::NAN), 0.0);
    assert_eq!(sanitize_timestamp(f64::INFINITY), 0.0);
}

#[test]
fn touch_tracker_filters_stray_events_and_cancels_active_contacts() {
    let mut tracker = TouchTracker::default();

    // Stray move/end for an unknown touch are ignored.
    assert!(!tracker.record(1, TouchPhase::Moved));
    assert!(!tracker.record(1, TouchPhase::Ended));
    assert_eq!(tracker.active_count(), 0);

    // Normal start -> move -> end sequence.
    assert!(tracker.record(1, TouchPhase::Started));
    assert!(!tracker.record(1, TouchPhase::Started), "duplicate start ignored");
    assert!(tracker.record(1, TouchPhase::Moved));
    assert_eq!(tracker.active_count(), 1);
    assert!(tracker.record(1, TouchPhase::Ended));
    assert!(!tracker.record(1, TouchPhase::Ended), "duplicate end ignored");
    assert_eq!(tracker.active_count(), 0);

    // Multi-touch cancel_all drains every live contact cleanly.
    assert!(tracker.record(10, TouchPhase::Started));
    assert!(tracker.record(20, TouchPhase::Started));
    assert_eq!(tracker.active_count(), 2);
    assert_eq!(tracker.cancel_all(), vec![10, 20]);
    assert_eq!(tracker.active_count(), 0);
    assert!(tracker.cancel_all().is_empty());
}

#[test]
fn touch_tracker_caps_simultaneous_touches() {
    let mut tracker = TouchTracker::default();
    for id in 1..=(MAX_ACTIVE_TOUCHES as u64) {
        assert!(tracker.record(id, TouchPhase::Started));
    }
    assert!(!tracker.record(999, TouchPhase::Started));
    assert_eq!(tracker.active_count(), MAX_ACTIVE_TOUCHES);
}

#[test]
fn touch_id_preserves_pointer_bits() {
    assert_eq!(touch_id_from_ptr(0x1_0040_2200), 0x1_0040_2200);
}

#[test]
fn raw_telemetry_maps_pencil_direct_touch_and_indirect_pointer() {
    use std::f64::consts::{FRAC_PI_2, FRAC_PI_3};
    use crate::PointerKind;

    assert_eq!(touch_kind_from_raw(UI_TOUCH_TYPE_DIRECT), PointerKind::Touch);
    assert_eq!(touch_kind_from_raw(UI_TOUCH_TYPE_INDIRECT), PointerKind::Touch);
    assert_eq!(touch_kind_from_raw(UI_TOUCH_TYPE_PENCIL), PointerKind::Pen);
    assert_eq!(touch_kind_from_raw(UI_TOUCH_TYPE_INDIRECT_POINTER), PointerKind::Mouse);

    // Apple Pencil with calibrated force, altitude/azimuth, rollAngle (iOS 17.5+), and majorRadius.
    let pencil = raw_telemetry_to_pointer(
        7,
        RawUiTouchTelemetry {
            raw_type: UI_TOUCH_TYPE_PENCIL,
            force: 2.0,
            max_force: 4.0,
            altitude_rad: Some(FRAC_PI_3),
            azimuth_rad: Some(0.0),
            roll_rad: Some(FRAC_PI_2),
            major_radius: 1.5,
        },
    );
    assert_eq!(pencil.kind, PointerKind::Pen);
    assert_eq!(pencil.id, 7);
    let pm = pencil.metrics.expect("pencil metrics");
    assert_eq!(pm.pressure, Some(0.5));
    assert!((pm.tilt_x - 30.0).abs() < 1e-2);
    assert!(pm.tilt_y.abs() < 1e-2);
    assert!((pm.twist - 90.0).abs() < 1e-2);
    assert_eq!(pm.contact_size, Some([3.0, 3.0]));

    // Direct touch without force support reports pressure: None.
    let finger = raw_telemetry_to_pointer(
        8,
        RawUiTouchTelemetry {
            raw_type: UI_TOUCH_TYPE_DIRECT,
            force: 0.0,
            max_force: 0.0,
            major_radius: 10.0,
            ..Default::default()
        },
    );
    assert_eq!(finger.kind, PointerKind::Touch);
    let fm = finger.metrics.expect("finger radius");
    assert_eq!(fm.pressure, None);
    assert_eq!(fm.contact_size, Some([20.0, 20.0]));

    // Indirect pointer reports Mouse with None metrics.
    let mouse = raw_telemetry_to_pointer(
        9,
        RawUiTouchTelemetry {
            raw_type: UI_TOUCH_TYPE_INDIRECT_POINTER,
            force: 1.0,
            max_force: 1.0,
            ..Default::default()
        },
    );
    assert_eq!(mouse.kind, PointerKind::Mouse);
    assert_eq!(mouse.metrics, None);

    // TouchTracker preserves PointerKind on cancel_all_with_kind.
    let mut tracker = TouchTracker::default();
    assert!(tracker.record_with_kind(1, PointerKind::Touch, TouchPhase::Started));
    assert!(tracker.record_with_kind(2, PointerKind::Pen, TouchPhase::Started));
    assert_eq!(
        tracker.cancel_all_with_kind(),
        vec![(1, PointerKind::Touch), (2, PointerKind::Pen)]
    );
}
