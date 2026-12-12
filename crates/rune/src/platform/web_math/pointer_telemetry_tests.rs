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

#[test]
fn web_touch_phase_codes_match_bridge_tags_and_stay_distinct_from_any() {
    use winit::event::TouchPhase;
    let codes = [
        web_touch_phase_code(TouchPhase::Started),
        web_touch_phase_code(TouchPhase::Moved),
        web_touch_phase_code(TouchPhase::Ended),
        web_touch_phase_code(TouchPhase::Cancelled),
    ];
    assert_eq!(codes, [TOUCH_PHASE_DOWN, TOUCH_PHASE_MOVE, TOUCH_PHASE_UP, TOUCH_PHASE_CANCEL]);
    assert!(codes.iter().all(|&c| c != TOUCH_PHASE_ANY));
}

#[test]
fn decode_web_gesture_handles_phases_deltas_coordinates_and_sanitization() {
    assert_eq!(decode_web_gesture(&[f64::NAN; WEB_GESTURE_LEN]), None);
    assert_eq!(decode_web_gesture(&[9.0, 0.0, 0.0, 10.0, 20.0, 0.0]), None);

    let began = decode_web_gesture(&[GESTURE_PHASE_BEGAN, 0.0, 0.0, 120.0, 80.0, 1.0])
        .expect("began gesture");
    assert_eq!(
        began,
        WebGestureEvent {
            phase: crate::GesturePhase::Began,
            scale_delta: 0.0,
            rotation_deg: 0.0,
            point: Some((120.0, 80.0)),
            cancelled: false, // cancelled only applies to Ended
        }
    );

    let changed = decode_web_gesture(&[GESTURE_PHASE_CHANGED, 0.25, -12.5, f64::NAN, 80.0, 0.0])
        .expect("changed gesture");
    assert_eq!(
        changed,
        WebGestureEvent {
            phase: crate::GesturePhase::Moved,
            scale_delta: 0.25,
            rotation_deg: -12.5,
            point: None,
            cancelled: false,
        }
    );

    let ended = decode_web_gesture(&[
        GESTURE_PHASE_ENDED,
        f64::INFINITY,
        f64::NEG_INFINITY,
        40.0,
        50.0,
        1.0,
    ])
    .expect("cancelled end");
    assert_eq!(
        ended,
        WebGestureEvent {
            phase: crate::GesturePhase::Ended,
            scale_delta: 0.0,
            rotation_deg: 0.0,
            point: Some((40.0, 50.0)),
            cancelled: true,
        }
    );
}

#[test]
fn web_gesture_dispatches_incremental_scale_and_rotation_phases_and_suppresses_ctrl_wheel() {
    use crate::input::host_events::{web_gesture, web_wheel_suppressed_by_gesture};
    use crate::{Cx, El, Env, GesturePhase, Mods, Runtime, col, el};

    #[derive(Default)]
    struct S {
        magnifies: Vec<(GesturePhase, f32, bool)>,
        rotates: Vec<(GesturePhase, f32, bool)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col().size(200.0, 200.0).child(
            el().key("canvas")
                .size(200.0, 200.0)
                .on_magnify(|s: &mut S, ev, _| {
                    s.magnifies.push((ev.phase, ev.delta, ev.cancelled));
                    true
                })
                .on_rotate(|s: &mut S, ev, _| {
                    s.rotates.push((ev.phase, ev.degrees, ev.cancelled));
                    true
                }),
        )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Without point or pointer, web_gesture does not dispatch.
    assert!(!web_gesture(
        rt.core_mut(),
        WebGestureEvent {
            phase: GesturePhase::Began,
            scale_delta: 0.0,
            rotation_deg: 0.0,
            point: None,
            cancelled: false,
        },
    ));

    // Phased pinch + rotation sequence with point coordinates.
    let pt = Some((100.0, 100.0));
    assert!(web_gesture(
        rt.core_mut(),
        WebGestureEvent { phase: GesturePhase::Began, scale_delta: 0.0, rotation_deg: 0.0, point: pt, cancelled: false },
    ));
    assert!(!web_gesture(
        rt.core_mut(),
        WebGestureEvent { phase: GesturePhase::Moved, scale_delta: 0.0, rotation_deg: 0.0, point: pt, cancelled: false },
    ));
    assert!(web_gesture(
        rt.core_mut(),
        WebGestureEvent { phase: GesturePhase::Moved, scale_delta: 0.25, rotation_deg: -15.0, point: pt, cancelled: false },
    ));
    assert!(web_gesture(
        rt.core_mut(),
        WebGestureEvent { phase: GesturePhase::Moved, scale_delta: 0.0, rotation_deg: 10.0, point: pt, cancelled: false },
    ));
    assert!(web_gesture(
        rt.core_mut(),
        WebGestureEvent { phase: GesturePhase::Ended, scale_delta: 0.0, rotation_deg: 0.0, point: pt, cancelled: false },
    ));
    rt.frame(0.0);

    assert_eq!(
        rt.state.magnifies,
        vec![
            (GesturePhase::Began, 0.0, false),
            (GesturePhase::Moved, 0.25, false),
            (GesturePhase::Ended, 0.0, false),
        ]
    );
    assert_eq!(
        rt.state.rotates,
        vec![
            (GesturePhase::Began, 0.0, false),
            (GesturePhase::Moved, -15.0, false),
            (GesturePhase::Moved, 10.0, false),
            (GesturePhase::Ended, 0.0, false),
        ]
    );

    // Began -> pointer_leave -> cancelled Ended at preserved last coordinates delivers exactly one
    // cancelled Ended to both handlers even when rt.pointer() was cleared by pointer_leave().
    rt.state.magnifies.clear();
    rt.state.rotates.clear();
    rt.pointer_move(100.0, 100.0);
    assert!(web_gesture(
        rt.core_mut(),
        WebGestureEvent { phase: GesturePhase::Began, scale_delta: 0.0, rotation_deg: 0.0, point: pt, cancelled: false },
    ));
    rt.pointer_leave();
    assert_eq!(rt.core().pointer(), None);
    assert!(web_gesture(
        rt.core_mut(),
        WebGestureEvent { phase: GesturePhase::Ended, scale_delta: 0.0, rotation_deg: 0.0, point: pt, cancelled: true },
    ));
    rt.frame(0.0);
    assert_eq!(
        rt.state.magnifies,
        vec![(GesturePhase::Began, 0.0, false), (GesturePhase::Ended, 0.0, true)]
    );
    assert_eq!(
        rt.state.rotates,
        vec![(GesturePhase::Began, 0.0, false), (GesturePhase::Ended, 0.0, true)]
    );

    // Concurrent Ctrl+wheel suppression only applies when gesture_active && Ctrl (without Alt).
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    let ctrl_alt = Mods { ctrl: true, alt: true, ..Mods::default() };
    assert!(web_wheel_suppressed_by_gesture(ctrl, true));
    assert!(!web_wheel_suppressed_by_gesture(ctrl, false));
    assert!(!web_wheel_suppressed_by_gesture(ctrl_alt, true));
    assert!(!web_wheel_suppressed_by_gesture(Mods::default(), true));
}
