//! Unit tests for `tablet-v2` button mapping, wheel conversion, and frame-batching state machine.

use crate::dpi::LogicalPosition;
use crate::event::{MouseButton, MouseScrollDelta};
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
            },
            ToolAction::Button {
                window_id: w1,
                serial: Some(11),
                button: BTN_LEFT,
                pressed: true,
                time_ms: 100,
            },
            ToolAction::Button {
                window_id: w1,
                serial: None,
                button: BTN_LEFT,
                pressed: false,
                time_ms: 100,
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
            },
            ToolAction::Button {
                window_id: w1,
                serial: Some(13),
                button: BTN_RIGHT,
                pressed: false,
                time_ms: 120,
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
