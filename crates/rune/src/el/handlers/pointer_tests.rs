use std::f32::consts::{FRAC_PI_2, FRAC_PI_3, FRAC_PI_4, FRAC_PI_6, PI};
use std::mem::size_of;

use super::pointer::{
    PointerTelemetry, altitude_azimuth_to_tilt, android_tilt_orientation_to_tilt,
    sanitize_contact_size, sanitize_pressure, sanitize_tangential_pressure, sanitize_tilt,
    sanitize_twist,
};
use crate::{El, PointerEvent, PointerKind, PointerMetrics, Tx};

#[test]
fn sizes_stay_within_budget() {
    assert_eq!(size_of::<El>(), 192);
    assert!(
        size_of::<Tx>() <= 400,
        "size_of::<Tx>() grew to {} (limit 400)",
        size_of::<Tx>()
    );
}

#[test]
fn pointer_event_defaults_to_mouse_with_no_metrics() {
    let ev = PointerEvent::default();
    assert_eq!(ev.pointer_kind(), PointerKind::Mouse);
    assert_eq!(ev.pointer_id(), 0);
    assert_eq!(ev.metrics(), None);
    assert!(!ev.touch());
    assert!(!ev.pressing);
}

#[test]
fn metrics_builders_and_sanitization_clamp_and_strip_non_finite() {
    let m = PointerMetrics::new();
    assert!(m.is_empty());

    let clamped = PointerMetrics::new()
        .with_pressure(1.8)
        .with_tilt(-120.0, 95.0)
        .with_twist(450.0)
        .with_contact_size(-3.0, 12.5)
        .with_tangential_pressure(-2.5)
        .with_eraser(true)
        .with_barrel(true);
    assert!(!clamped.is_empty());
    assert_eq!(clamped.pressure, Some(1.0));
    assert_eq!((clamped.tilt_x, clamped.tilt_y), (-90.0, 90.0));
    assert_eq!(clamped.twist, 90.0);
    assert_eq!(clamped.contact_size, Some([0.0, 12.5]));
    assert_eq!(clamped.tangential_pressure, Some(-1.0));
    assert!(clamped.eraser);
    assert!(clamped.barrel);

    // Non-finite and negative-zero values normalize cleanly.
    let mut dirty = PointerMetrics::new();
    dirty.pressure = Some(f32::NAN);
    dirty.tilt_x = f32::INFINITY;
    dirty.tilt_y = -0.0;
    dirty.twist = f32::NEG_INFINITY;
    dirty.contact_size = Some([f32::NAN, 4.0]);
    dirty.tangential_pressure = Some(f32::INFINITY);
    let clean = dirty.sanitized();
    assert_eq!(clean.pressure, None);
    assert_eq!(clean.tilt_x, 0.0);
    assert_eq!(clean.tilt_y.to_bits(), 0.0_f32.to_bits());
    assert_eq!(clean.twist, 0.0);
    assert_eq!(clean.contact_size, None);
    assert_eq!(clean.tangential_pressure, None);
    assert!(clean.is_empty());

    // Primitive sanitizers.
    assert_eq!(sanitize_pressure(-0.2), Some(0.0));
    assert_eq!(sanitize_pressure(f32::INFINITY), None);
    assert_eq!(sanitize_tilt(f32::NAN), 0.0);
    assert_eq!(sanitize_twist(0.0), 0.0);
    assert_eq!(sanitize_twist(360.0), 0.0);
    assert_eq!(sanitize_twist(-45.0), 315.0);
    // Tiny negative angles wrap strictly below 360.0 in IEEE-754 f32.
    assert_eq!(sanitize_twist(-1e-10), 0.0);
    assert!(sanitize_twist(-1e-6) < 360.0);
    assert_eq!(sanitize_contact_size(4.0, f32::INFINITY), None);
    assert_eq!(sanitize_tangential_pressure(1.5), Some(1.0));
    assert_eq!(sanitize_tangential_pressure(f32::NAN), None);

    // Scale divisor guards zero/NaN and scales positive values.
    let sized = PointerMetrics::new().with_contact_size(24.0, 12.0);
    assert_eq!(sized.div_contact_size(2.0).contact_size, Some([12.0, 6.0]));
    assert_eq!(sized.div_contact_size(0.0).contact_size, Some([24.0, 12.0]));
    assert_eq!(sized.div_contact_size(f32::NAN).contact_size, Some([24.0, 12.0]));
}

#[test]
fn altitude_azimuth_converts_to_w3c_tilt_degrees() {
    let approx = |a: f32, b: f32| (a - b).abs() < 1e-2;
    // Perpendicular stylus.
    let (tx, ty) = altitude_azimuth_to_tilt(FRAC_PI_2, 0.0);
    assert!(approx(tx, 0.0) && approx(ty, 0.0), "got ({tx}, {ty})");
    // Tilted 30° from vertical toward +X (altitude 60°, azimuth 0).
    let (tx, ty) = altitude_azimuth_to_tilt(FRAC_PI_3, 0.0);
    assert!(approx(tx, 30.0) && approx(ty, 0.0), "got ({tx}, {ty})");
    // Tilted 30° from vertical toward +Y (altitude 60°, azimuth π/2).
    let (tx, ty) = altitude_azimuth_to_tilt(FRAC_PI_3, FRAC_PI_2);
    assert!(approx(tx, 0.0) && approx(ty, 30.0), "got ({tx}, {ty})");
    // Tilted 30° from vertical toward -X (azimuth π).
    let (tx, ty) = altitude_azimuth_to_tilt(FRAC_PI_3, PI);
    assert!(approx(tx, -30.0) && approx(ty, 0.0), "got ({tx}, {ty})");
    // Flat on surface along +X and 45°.
    let (tx, ty) = altitude_azimuth_to_tilt(0.0, 0.0);
    assert!(approx(tx, 90.0) && approx(ty, 0.0), "got ({tx}, {ty})");
    let (tx, ty) = altitude_azimuth_to_tilt(0.0, FRAC_PI_4);
    assert!(approx(tx, 90.0) && approx(ty, 90.0), "got ({tx}, {ty})");
    // Non-finite yields (0, 0).
    assert_eq!(altitude_azimuth_to_tilt(f32::NAN, 0.0), (0.0, 0.0));
    assert_eq!(altitude_azimuth_to_tilt(FRAC_PI_3, f32::INFINITY), (0.0, 0.0));
}

#[test]
fn android_tilt_orientation_converts_to_w3c_tilt_degrees() {
    let approx = |a: f32, b: f32| (a - b).abs() < 1e-2;
    let (tx, ty) = android_tilt_orientation_to_tilt(0.0, 0.0);
    assert!(approx(tx, 0.0) && approx(ty, 0.0));
    // 30° right (+π/2).
    let (tx, ty) = android_tilt_orientation_to_tilt(FRAC_PI_6, FRAC_PI_2);
    assert!(approx(tx, 30.0) && approx(ty, 0.0), "got ({tx}, {ty})");
    // 30° up (0 -> negative Y).
    let (tx, ty) = android_tilt_orientation_to_tilt(FRAC_PI_6, 0.0);
    assert!(approx(tx, 0.0) && approx(ty, -30.0), "got ({tx}, {ty})");
    // 30° down (π -> positive Y).
    let (tx, ty) = android_tilt_orientation_to_tilt(FRAC_PI_6, PI);
    assert!(approx(tx, 0.0) && approx(ty, 30.0), "got ({tx}, {ty})");
    // 30° left (-π/2).
    let (tx, ty) = android_tilt_orientation_to_tilt(FRAC_PI_6, -FRAC_PI_2);
    assert!(approx(tx, -30.0) && approx(ty, 0.0), "got ({tx}, {ty})");
    assert_eq!(android_tilt_orientation_to_tilt(f32::NAN, 0.0), (0.0, 0.0));
}

#[test]
fn with_touch_preserves_pen_and_with_mouse_resets_to_mouse() {
    let pen_metrics = PointerMetrics::new().with_pressure(0.6).with_tilt(15.0, -10.0);
    let ev = PointerEvent {
        telemetry: PointerTelemetry::pen(9, Some(pen_metrics)),
        ..PointerEvent::default()
    };
    let still_pen = ev.with_touch(false);
    assert_eq!(still_pen.pointer_kind(), PointerKind::Pen);
    assert_eq!(still_pen.pointer_id(), 9);
    assert_eq!(still_pen.metrics(), Some(pen_metrics));
    assert!(!still_pen.touch());

    let as_mouse = still_pen.with_mouse();
    assert_eq!(as_mouse.pointer_kind(), PointerKind::Mouse);
    assert_eq!(as_mouse.pointer_id(), 0);
    assert_eq!(as_mouse.metrics(), None);

    // Mouse telemetry always strips metrics on sanitize.
    let stripped = PointerTelemetry {
        kind: PointerKind::Mouse,
        id: 1,
        metrics: Some(pen_metrics),
    }
    .sanitized();
    assert_eq!(stripped.kind, PointerKind::Mouse);
    assert_eq!(stripped.id, 1);
    assert_eq!(stripped.metrics, None);
}