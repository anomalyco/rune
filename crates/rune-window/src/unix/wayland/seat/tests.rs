//! Deterministic unit tests for Wayland SHM layout bounds, keyboard/pointer focus guards,
//! axis overflow/non-finite sanitization, fallback output scale computation, and pinch reset.

use std::io::ErrorKind;

use rune_wayland::protocol::wl_pointer::AxisSource;

use crate::dpi::PhysicalPosition;
use crate::event::{MouseButton, MouseScrollDelta, MouseScrollSource, TouchPhase};
use crate::keyboard::ModifiersState;
use crate::window::WindowId;

use super::super::shm::checked_shm_layout;
use super::super::state::max_entered_output_scale;
#[cfg(feature = "wayland-full")]
use super::super::state::reset_pinch_for_window;
use super::axis::{AxisFrame, PendingAxisFrame, translate_axis_frame};
#[cfg(feature = "wayland-full")]
use super::gestures::{PinchGestureData, PinchState};
use super::keyboard::{
    enter_modifiers_update, evdev_to_xkb_keycode, keymap_modifiers_update,
    should_clear_keyboard_focus,
};
use super::pointer::{
    record_pointer_button, should_clear_pointer_surface, take_held_pointer_buttons,
    wayland_button_to_mouse,
};

#[test]
fn checked_shm_layout_rejects_non_positive_overflow_and_short_buffers() {
    assert_eq!(checked_shm_layout(4, 3, 48).unwrap(), (16, 48, 48));
    assert_eq!(checked_shm_layout(2, 2, 100).unwrap(), (8, 16, 16));
    assert_eq!(
        checked_shm_layout(16_384, 32_767, 2_147_418_112).unwrap(),
        (65_536, 2_147_418_112, 2_147_418_112)
    );

    for (w, h, len) in [
        (0, 4, 16),
        (4, 0, 16),
        (-1, 4, 16),
        (4, -1, 16),
        (i32::MIN, 1, 16),
        (i32::MAX / 4 + 1, 1, usize::MAX),
        (i32::MAX, 1, usize::MAX),
        (16_384, 32_768, usize::MAX),
        (4, 3, 47),
        (16_384, 32_767, 2_147_418_111),
    ] {
        let err = checked_shm_layout(w, h, len).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput, "expected InvalidInput for ({w}, {h}, {len})");
    }
}

#[test]
fn evdev_to_xkb_keycode_and_leave_focus_guards() {
    assert_eq!(evdev_to_xkb_keycode(0), Some(8));
    assert_eq!(evdev_to_xkb_keycode(30), Some(38));
    assert_eq!(evdev_to_xkb_keycode(u32::MAX - 8), Some(u32::MAX));
    assert_eq!(evdev_to_xkb_keycode(u32::MAX - 7), None);
    assert_eq!(evdev_to_xkb_keycode(u32::MAX), None);

    let win_a = WindowId(1);
    let win_b = WindowId(2);
    let guards: [fn(Option<WindowId>, WindowId, bool) -> bool; 2] =
        [should_clear_pointer_surface, should_clear_keyboard_focus];
    for guard in guards {
        assert!(!guard(None, win_a, false));
        assert!(!guard(None, win_a, true));
        assert!(guard(Some(win_a), win_a, true));
        assert!(guard(Some(win_a), win_a, false));
        assert!(!guard(Some(win_b), win_a, true));
        assert!(guard(Some(win_b), win_a, false));
    }
}

#[test]
fn axis_frame_saturates_drops_non_finite_and_sanitizes_scale_factor() {
    let mut frame = AxisFrame::default();
    frame.add_discrete(i32::MAX);
    frame.add_discrete(10);
    assert_eq!(frame.discrete, i32::MAX);
    frame.discrete = i32::MIN;
    frame.add_discrete(-10);
    assert_eq!(frame.discrete, i32::MIN);

    frame.add_value120(i32::MAX);
    frame.add_value120(120);
    assert_eq!(frame.value120, i32::MAX);
    frame.value120 = i32::MIN;
    frame.add_value120(-120);
    assert_eq!(frame.value120, i32::MIN);

    frame.add_absolute(2.5);
    frame.add_absolute(f64::NAN);
    frame.add_absolute(f64::INFINITY);
    frame.add_absolute(f64::NEG_INFINITY);
    assert_eq!(frame.absolute, 2.5);

    let mut overflow = AxisFrame { absolute: f64::MAX, ..AxisFrame::default() };
    overflow.add_absolute(f64::MAX);
    assert_eq!(overflow.absolute, 0.0);

    assert!(!AxisFrame { absolute: f64::NAN, ..AxisFrame::default() }.has_motion());
    assert!(!AxisFrame { absolute: f64::INFINITY, ..AxisFrame::default() }.has_motion());
    assert!(!AxisFrame::default().has_motion());
    assert!(AxisFrame { absolute: 0.5, ..AxisFrame::default() }.has_motion());

    let mut phase = TouchPhase::Started;
    let nan_frame = PendingAxisFrame {
        horizontal: AxisFrame::default(),
        vertical: AxisFrame { absolute: f64::NAN, ..AxisFrame::default() },
        source: Some(AxisSource::Finger),
    };
    assert_eq!(translate_axis_frame(nan_frame, 2.0, true, &mut phase), None);
    assert_eq!(phase, TouchPhase::Started);

    let gain_overflow = PendingAxisFrame {
        horizontal: AxisFrame::default(),
        vertical: AxisFrame { absolute: f64::MAX, ..AxisFrame::default() },
        source: Some(AxisSource::Finger),
    };
    assert_eq!(translate_axis_frame(gain_overflow, 1.0, true, &mut phase), None);
    assert_eq!(phase, TouchPhase::Started);

    let scale_overflow = PendingAxisFrame {
        horizontal: AxisFrame::default(),
        vertical: AxisFrame { absolute: 2.0, ..AxisFrame::default() },
        source: None,
    };
    phase = TouchPhase::Moved;
    assert_eq!(translate_axis_frame(scale_overflow, f64::MAX, true, &mut phase), None);
    assert_eq!(phase, TouchPhase::Moved);

    for bad_scale in [0.0, -2.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::MIN_POSITIVE / 2.0]
    {
        let mut s_phase = TouchPhase::Ended;
        let (delta, out_phase, source) =
            translate_axis_frame(scale_overflow, bad_scale, true, &mut s_phase).unwrap();
        assert_eq!(delta, MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -2.0)));
        assert_eq!(out_phase, TouchPhase::Started);
        assert_eq!(source, MouseScrollSource::Unknown);
    }

    let mut tilt_phase = TouchPhase::Ended;
    let tilt = PendingAxisFrame {
        horizontal: AxisFrame { value120: 15, ..AxisFrame::default() },
        vertical: AxisFrame::default(),
        source: Some(AxisSource::WheelTilt),
    };
    let (tilt_delta, _, tilt_src) =
        translate_axis_frame(tilt, 1.0, true, &mut tilt_phase).unwrap();
    assert_eq!(tilt_delta, MouseScrollDelta::LineDelta(-0.125, 0.0));
    assert_eq!(tilt_src, MouseScrollSource::Wheel);

    let mut cont_phase = TouchPhase::Ended;
    let cont = PendingAxisFrame {
        horizontal: AxisFrame::default(),
        vertical: AxisFrame { absolute: 1.0, ..AxisFrame::default() },
        source: Some(AxisSource::Continuous),
    };
    let (cont_delta, _, cont_src) =
        translate_axis_frame(cont, 1.0, true, &mut cont_phase).unwrap();
    assert_eq!(cont_delta, MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -2.5)));
    assert_eq!(cont_src, MouseScrollSource::Touchpad);

    let mut finger_v120_phase = TouchPhase::Ended;
    let finger_v120 = PendingAxisFrame {
        horizontal: AxisFrame::default(),
        vertical: AxisFrame { value120: 15, ..AxisFrame::default() },
        source: Some(AxisSource::Finger),
    };
    assert_eq!(
        translate_axis_frame(finger_v120, 1.0, true, &mut finger_v120_phase).unwrap().2,
        MouseScrollSource::Touchpad,
    );
}

#[test]
fn max_entered_output_scale_and_pinch_reset_for_closed_window() {
    assert_eq!(max_entered_output_scale([0i32; 0]), None);
    assert_eq!(max_entered_output_scale([0, -4]), Some(1.0));
    assert_eq!(max_entered_output_scale([2]), Some(2.0));
    assert_eq!(max_entered_output_scale([1, 3, 2]), Some(3.0));

    #[cfg(feature = "wayland-full")]
    {
        let pdata = PinchGestureData::default();
        let w1 = WindowId(10);
        let w2 = WindowId(20);
        let active = PinchState::Active { window_id: w1, prev_scale: 1.5, rotated: true };
        *pdata.state.lock().unwrap() = active;

        reset_pinch_for_window(&pdata, w2);
        assert_eq!(*pdata.state.lock().unwrap(), active);

        reset_pinch_for_window(&pdata, w1);
        assert_eq!(*pdata.state.lock().unwrap(), PinchState::Idle);
        assert_eq!(pdata.take_active(), None);

        reset_pinch_for_window(&pdata, w1);
        assert_eq!(*pdata.state.lock().unwrap(), PinchState::Idle);
    }
}

#[test]
fn wayland_button_to_mouse_maps_side_extra_back_and_forward() {
    assert_eq!(wayland_button_to_mouse(0x110), MouseButton::Left);
    assert_eq!(wayland_button_to_mouse(0x111), MouseButton::Right);
    assert_eq!(wayland_button_to_mouse(0x112), MouseButton::Middle);
    assert_eq!(wayland_button_to_mouse(0x113), MouseButton::Back);
    assert_eq!(wayland_button_to_mouse(0x114), MouseButton::Forward);
    assert_eq!(wayland_button_to_mouse(0x115), MouseButton::Forward);
    assert_eq!(wayland_button_to_mouse(0x116), MouseButton::Back);
    assert_eq!(wayland_button_to_mouse(0x117), MouseButton::Other(0x117));
}

#[test]
fn keyboard_modifier_sync_across_leave_enter_and_keymap_reload() {
    let empty = ModifiersState::empty();
    let ctrl = ModifiersState::CONTROL;

    // Leave clears cached modifiers; re-entering while XKB still holds Ctrl re-emits Ctrl.
    let mut cached = empty;
    let mut pending = false;
    assert_eq!(enter_modifiers_update(&mut cached, &mut pending, ctrl), Some(ctrl));
    assert_eq!(cached, ctrl);
    assert!(!pending);

    // Re-entering with matching empty modifiers emits nothing.
    cached = empty;
    assert_eq!(enter_modifiers_update(&mut cached, &mut pending, empty), None);

    // Keymap reload while focused emits only when effective modifiers actually change.
    cached = ModifiersState::ALT_GRAPH;
    assert_eq!(keymap_modifiers_update(&mut cached, &mut pending, empty, true), Some(empty));
    assert_eq!(keymap_modifiers_update(&mut cached, &mut pending, empty, true), None);

    // Keymap reload while unfocused marks pending; subsequent Enter delivers the updated state.
    assert_eq!(keymap_modifiers_update(&mut cached, &mut pending, ctrl, false), None);
    assert!(pending);
    assert_eq!(enter_modifiers_update(&mut cached, &mut pending, ctrl), Some(ctrl));
    assert!(!pending);
}

#[test]
fn held_pointer_buttons_track_and_drain_on_capture_loss() {
    let mut held = Vec::new();
    assert!(!take_held_pointer_buttons(&mut held));

    record_pointer_button(&mut held, 0x110, true);
    record_pointer_button(&mut held, 0x110, true);
    record_pointer_button(&mut held, 0x111, true);
    assert_eq!(held, vec![0x110, 0x111]);

    record_pointer_button(&mut held, 0x110, false);
    assert_eq!(held, vec![0x111]);
    assert!(take_held_pointer_buttons(&mut held));
    assert!(held.is_empty());
    assert!(!take_held_pointer_buttons(&mut held));

    record_pointer_button(&mut held, 0x110, true);
    record_pointer_button(&mut held, 0x110, false);
    assert!(!take_held_pointer_buttons(&mut held));
}
