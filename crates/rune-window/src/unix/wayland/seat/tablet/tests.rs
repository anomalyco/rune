//! Unit tests for `tablet-v2` button mapping, wheel conversion, telemetry, and frame-batching.

use crate::dpi::LogicalPosition;
use crate::event::{MouseButton, MouseScrollDelta};
use crate::platform::stylus::{StylusTelemetry, StylusToolKind};
use crate::window::WindowId;

use super::machine::{
    BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_STYLUS, BTN_STYLUS2, TabletToolMachine, ToolAction,
    tablet_button_to_mouse, tablet_wheel_delta,
};

#[test]
fn stylus_buttons_map_to_pointer_buttons() {
    assert_eq!(tablet_button_to_mouse(BTN_LEFT), MouseButton::Left);
    assert_eq!(tablet_button_to_mouse(BTN_STYLUS), MouseButton::Right);
    assert_eq!(tablet_button_to_mouse(BTN_STYLUS2), MouseButton::Middle);
    assert_eq!(tablet_button_to_mouse(BTN_RIGHT), MouseButton::Right);
    assert_eq!(tablet_button_to_mouse(BTN_MIDDLE), MouseButton::Middle);
    assert_eq!(tablet_button_to_mouse(0x149), MouseButton::Other(0x149));
}

#[test]
fn wheel_delta_prefers_clicks_and_rejects_non_finite_degrees() {
    assert_eq!(tablet_wheel_delta(30.0, 2), Some(MouseScrollDelta::LineDelta(0.0, -2.0)));
    assert_eq!(tablet_wheel_delta(-15.0, -1), Some(MouseScrollDelta::LineDelta(0.0, 1.0)));
    assert_eq!(tablet_wheel_delta(7.5, 0), Some(MouseScrollDelta::LineDelta(0.0, -0.5)));
    assert_eq!(tablet_wheel_delta(0.0, 0), None);
    assert_eq!(tablet_wheel_delta(f64::NAN, 0), None);
    assert_eq!(tablet_wheel_delta(f64::INFINITY, 0), None);
}

#[test]
fn frame_orders_enter_then_motion_then_buttons_then_leave() {
    let w1 = WindowId(1);
    let mut m = TabletToolMachine::default();
    let default_stylus = StylusTelemetry::default();

    // Even if `down` arrives before `motion` in the same frame, `motion` flushes first.
    m.on_proximity_in(10, Some(w1));
    m.on_down(11);
    m.on_motion(42.5, 88.25);
    m.on_up();
    let actions = m.flush_frame(100);
    assert_eq!(
        actions,
        vec![
            ToolAction::Enter { window_id: w1, serial: 10 },
            ToolAction::Motion {
                window_id: w1,
                position: LogicalPosition::new(42.5, 88.25),
                time_ms: 100,
                stylus: default_stylus,
            },
            ToolAction::Button {
                window_id: w1,
                serial: Some(11),
                button: BTN_LEFT,
                pressed: true,
                time_ms: 100,
                stylus: default_stylus,
            },
            ToolAction::Button {
                window_id: w1,
                serial: None,
                button: BTN_LEFT,
                pressed: false,
                time_ms: 100,
                stylus: default_stylus,
            },
        ]
    );
    assert!(!m.has_held_buttons());
    assert_eq!(m.focused_window(), Some((w1, 10)));

    // Barrel button + wheel + release + proximity_out in one frame leaves without lost_capture.
    m.on_button(12, BTN_STYLUS, true);
    m.on_wheel(15.0, 1);
    m.on_button(13, BTN_STYLUS, false);
    m.on_proximity_out();
    let actions = m.flush_frame(120);
    assert_eq!(
        actions,
        vec![
            ToolAction::Button {
                window_id: w1,
                serial: Some(12),
                button: BTN_RIGHT,
                pressed: true,
                time_ms: 120,
                stylus: StylusTelemetry { barrel: true, ..default_stylus },
            },
            ToolAction::Button {
                window_id: w1,
                serial: Some(13),
                button: BTN_RIGHT,
                pressed: false,
                time_ms: 120,
                stylus: default_stylus,
            },
            ToolAction::Wheel {
                window_id: w1,
                delta: MouseScrollDelta::LineDelta(0.0, -1.0),
                time_ms: 120,
            },
            ToolAction::Leave { window_id: w1, lost_capture: false },
        ]
    );
    assert_eq!(m.focused_window(), None);
}

#[test]
fn telemetry_batches_axes_stationary_ramps_and_high_hz_bursts() {
    let w1 = WindowId(1);
    let mut m = TabletToolMachine::with_pointer_id(7);
    m.on_tool_kind(StylusToolKind::Eraser);

    // Axis events arriving after `down` in the same frame still apply to both motion and down.
    m.on_proximity_in(1, Some(w1));
    m.on_down(2);
    m.on_motion(10.0, 20.0);
    m.on_pressure(65_535);
    m.on_tilt(30.0, -15.0);
    m.on_rotation(-45.0);
    m.on_slider(65_535);
    let expected = StylusTelemetry {
        pointer_id: 7,
        tool: StylusToolKind::Eraser,
        pressure: Some(1.0),
        tilt_x: 30.0,
        tilt_y: -15.0,
        twist: 315.0,
        tangential_pressure: Some(1.0),
        barrel: false,
    };
    assert_eq!(
        m.flush_frame(10),
        vec![
            ToolAction::Enter { window_id: w1, serial: 1 },
            ToolAction::Motion {
                window_id: w1,
                position: LogicalPosition::new(10.0, 20.0),
                time_ms: 10,
                stylus: expected,
            },
            ToolAction::Button {
                window_id: w1,
                serial: Some(2),
                button: BTN_LEFT,
                pressed: true,
                time_ms: 10,
                stylus: expected,
            },
        ]
    );

    // Stationary pressure/tilt update emits a Motion at the last known position; duplicate does not.
    m.on_pressure(0);
    let stationary = m.flush_frame(12);
    assert_eq!(
        stationary,
        vec![ToolAction::Motion {
            window_id: w1,
            position: LogicalPosition::new(10.0, 20.0),
            time_ms: 12,
            stylus: StylusTelemetry { pressure: Some(0.0), ..expected },
        }]
    );
    m.on_pressure(0);
    assert!(m.flush_frame(13).is_empty());

    // 4+ hardware frames inside one 16.6 ms display frame flush in exact order with distinct axes.
    let mut burst = Vec::new();
    for (i, raw_p) in [10_000u32, 25_000, 40_000, 65_535].into_iter().enumerate() {
        m.on_motion(11.0 + i as f64, 20.0);
        m.on_pressure(raw_p);
        burst.extend(m.flush_frame(14 + i as u32 * 2));
    }
    assert_eq!(burst.len(), 4);
    let pressures: Vec<Option<f32>> = burst
        .iter()
        .map(|a| match a {
            ToolAction::Motion { stylus, .. } => stylus.pressure,
            _ => None,
        })
        .collect();
    assert!(pressures.windows(2).all(|w| w[0] < w[1]), "pressures must increase: {pressures:?}");

    // Literal BTN_RIGHT does not set `barrel`; tip `up` zeroes reported pressure.
    m.on_button(3, BTN_RIGHT, true);
    m.on_button(4, BTN_RIGHT, false);
    m.on_up();
    m.on_proximity_out();
    let end = m.flush_frame(24);
    assert!(matches!(end[0], ToolAction::Button { stylus, .. } if !stylus.barrel));
    assert!(matches!(end[2], ToolAction::Button { button: BTN_LEFT, pressed: false, stylus, .. } if stylus.pressure == Some(0.0)));

    // Re-entering proximity keeps the static Eraser kind while resetting transient axes.
    m.on_proximity_in(5, Some(w1));
    m.on_motion(5.0, 6.0);
    let reenter = m.flush_frame(40);
    assert_eq!(
        reenter[1],
        ToolAction::Motion {
            window_id: w1,
            position: LogicalPosition::new(5.0, 6.0),
            time_ms: 40,
            stylus: StylusTelemetry {
                pointer_id: 7,
                tool: StylusToolKind::Eraser,
                ..Default::default()
            },
        }
    );
}

#[test]
fn proximity_out_and_removed_report_lost_capture_when_held() {
    let w1 = WindowId(1);
    let w2 = WindowId(2);
    let mut m = TabletToolMachine::default();

    m.on_proximity_in(1, Some(w1));
    m.on_motion(10.0, 20.0);
    m.on_down(2);
    let _ = m.flush_frame(10);
    assert!(m.has_held_buttons());

    // Same-frame proximity_out -> proximity_in to another window leaves w1 with lost_capture.
    m.on_proximity_out();
    m.on_proximity_in(3, Some(w2));
    m.on_motion(f64::NAN, 5.0);
    m.on_motion(30.0, 40.0);
    let actions = m.flush_frame(20);
    assert_eq!(
        actions,
        vec![
            ToolAction::Leave { window_id: w1, lost_capture: true },
            ToolAction::Enter { window_id: w2, serial: 3 },
            ToolAction::Motion {
                window_id: w2,
                position: LogicalPosition::new(30.0, 40.0),
                time_ms: 20,
                stylus: StylusTelemetry::default(),
            },
        ]
    );
    assert!(!m.has_held_buttons());

    // Entering a foreign surface clears focus on w2 and suppresses subsequent input.
    m.on_proximity_in(4, None);
    m.on_down(5);
    assert_eq!(m.flush_frame(30), vec![ToolAction::Leave { window_id: w2, lost_capture: false }]);
    assert_eq!(m.focused_window(), None);

    // `removed` without a trailing `frame` clears focus and reports lost_capture.
    m.on_proximity_in(6, Some(w1));
    m.on_button(7, BTN_STYLUS2, true);
    let _ = m.flush_frame(40);
    assert_eq!(m.on_removed(), Some((w1, true)));
    assert_eq!(m.focused_window(), None);
    assert!(m.flush_frame(50).is_empty());
}

#[test]
fn window_closed_clears_active_and_pending_focus() {
    let w1 = WindowId(1);
    let mut m = TabletToolMachine::default();
    m.on_proximity_in(1, Some(w1));
    m.on_down(2);
    m.on_window_closed(w1);
    assert!(m.flush_frame(10).is_empty());

    m.on_proximity_in(3, Some(w1));
    let _ = m.flush_frame(20);
    m.on_window_closed(w1);
    assert_eq!(m.focused_window(), None);
    m.on_motion(5.0, 6.0);
    assert!(m.flush_frame(30).is_empty());
}
