use super::*;
use crate::{PointerKind, PointerMetrics};

#[test]
fn decodes_pen_telemetry_with_zoom_scaling_and_flags() {
    let raw = [
        KIND_PEN,
        17.0,
        0.72,
        24.0,
        -18.0,
        395.0,
        6.0,
        4.0,
        -0.35,
        f64::from(FLAG_ERASER | FLAG_BARREL),
    ];
    let tel = decode_web_pointer_telemetry(&raw, 2.0).expect("decoded pen");
    assert_eq!(tel.kind, PointerKind::Pen);
    assert_eq!(tel.id, 17);
    let m = tel.metrics.expect("pen metrics");
    assert!((m.pressure.unwrap() - 0.72).abs() < 1e-6);
    assert_eq!((m.tilt_x, m.tilt_y), (24.0, -18.0));
    assert_eq!(m.twist, 35.0);
    assert_eq!(m.contact_size, Some([3.0, 2.0]));
    assert!((m.tangential_pressure.unwrap() - (-0.35)).abs() < 1e-6);
    assert!(m.eraser);
    assert!(m.barrel);
}

#[test]
fn mouse_drops_synthetic_pressure_and_contact_size() {
    let raw = [KIND_MOUSE, 1.0, 0.5, 10.0, 10.0, 90.0, 1.0, 1.0, 0.2, f64::from(FLAG_BARREL)];
    let tel = decode_web_pointer_telemetry(&raw, 1.0).expect("decoded mouse");
    assert_eq!(tel.kind, PointerKind::Mouse);
    assert_eq!(tel.id, 1);
    assert_eq!(tel.metrics, None);
}

#[test]
fn touch_preserves_pressure_and_scaled_contact_and_drops_empty() {
    let raw = [KIND_TOUCH, 5.0, 0.4, 0.0, 0.0, 0.0, 30.0, 24.0, f64::NAN, 0.0];
    let tel = decode_web_pointer_telemetry(&raw, 1.5).expect("decoded touch");
    assert_eq!(tel.kind, PointerKind::Touch);
    assert_eq!(tel.id, 5);
    assert_eq!(
        tel.metrics,
        Some(PointerMetrics::new().with_pressure(0.4).with_contact_size(20.0, 16.0))
    );

    let empty = [KIND_TOUCH, 6.0, f64::NAN, 0.0, 0.0, 0.0, f64::NAN, f64::NAN, f64::NAN, 0.0];
    let tel_empty = decode_web_pointer_telemetry(&empty, 1.0).expect("empty touch");
    assert_eq!(tel_empty.kind, PointerKind::Touch);
    assert_eq!(tel_empty.id, 6);
    assert_eq!(tel_empty.metrics, None);
}

#[test]
fn non_finite_kind_and_fields_sanitize_safely() {
    let unset = [f64::NAN; TELEMETRY_LEN];
    assert_eq!(decode_web_pointer_telemetry(&unset, 1.0), None);

    let dirty = [KIND_PEN, -4.0, f64::INFINITY, f64::NAN, -150.0, -10.0, -5.0, 4.0, 2.0, -1.0];
    let tel = decode_web_pointer_telemetry(&dirty, 1.0).expect("sanitized pen");
    assert_eq!(tel.id, 0);
    let m = tel.metrics.expect("pen always has metrics");
    assert_eq!(m.pressure, None);
    assert_eq!((m.tilt_x, m.tilt_y), (0.0, -90.0));
    assert_eq!(m.twist, 350.0);
    assert_eq!(m.contact_size, None);
    assert_eq!(m.tangential_pressure, Some(1.0));
    assert!(!m.eraser && !m.barrel);
}