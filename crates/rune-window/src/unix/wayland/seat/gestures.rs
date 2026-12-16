//! Wayland touchpad pinch/rotation gestures (`zwp_pointer_gestures_v1`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rune_core::linux_wayland::{Connection, Dispatch, QueueHandle};
use rune_core::linux_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gesture_pinch_v1::{
    self, ZwpPointerGesturePinchV1,
};
use rune_core::linux_wayland::wp::pointer_gestures::zv1::client::zwp_pointer_gestures_v1::{
    self, ZwpPointerGesturesV1,
};

use crate::event::{TouchPhase, WindowEvent};
use crate::unix::EventSink;
use crate::window::WindowId;

use super::super::state::WaylandState;
use super::super::window::WaylandWindowState;
use super::super::{WAYLAND_DEVICE_ID, make_window_id};

/// Active or idle state of a `zwp_pointer_gesture_pinch_v1` gesture.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub(crate) enum PinchState {
    #[default]
    Idle,
    Active {
        window_id: WindowId,
        prev_scale: f64,
        rotated: bool,
    },
}

impl PinchState {
    /// Ends any active pinch gesture and returns `(window_id, rotated)`.
    pub(crate) fn take_active(&mut self) -> Option<(WindowId, bool)> {
        match std::mem::take(self) {
            Self::Active { window_id, rotated, .. } => Some((window_id, rotated)),
            Self::Idle => None,
        }
    }
}

/// User data attached to each `ZwpPointerGesturePinchV1`.
#[derive(Debug, Default)]
pub(crate) struct PinchGestureData {
    pub(crate) state: Mutex<PinchState>,
}

impl PinchGestureData {
    pub(crate) fn take_active(&self) -> Option<(WindowId, bool)> {
        self.state.lock().unwrap().take_active()
    }
}

/// Converts Wayland's cumulative pinch `scale` (initially `1.0`) into an incremental magnification
/// delta `scale / prev_scale - 1.0`.
pub(crate) fn pinch_scale_delta(prev_scale: &mut f64, scale: f64) -> Option<f64> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let delta = scale / *prev_scale - 1.0;
    if !delta.is_finite() {
        return None;
    }
    *prev_scale = scale;
    Some(delta)
}

/// Converts Wayland's incremental clockwise rotation in degrees into counterclockwise
/// `RotationGesture` delta in degrees.
pub(crate) fn pinch_rotation_delta(rotation_cw_deg: f64) -> Option<f32> {
    if !rotation_cw_deg.is_finite() || rotation_cw_deg == 0.0 {
        return None;
    }
    let ccw = -(rotation_cw_deg as f32);
    (ccw.is_finite() && ccw != 0.0).then_some(ccw)
}

/// Emits `TouchPhase::Cancelled` for an active pinch (and rotation, if started) when its
/// `wl_pointer` or `wl_seat` disappears mid-gesture.
pub(crate) fn cancel_pinch_gesture(
    events_sink: &mut EventSink,
    windows: &HashMap<WindowId, Arc<Mutex<WaylandWindowState>>>,
    data: &PinchGestureData,
) {
    let Some((window_id, rotated)) = data.take_active() else {
        return;
    };
    if !windows.contains_key(&window_id) {
        return;
    }
    events_sink.push_window_event(
        WindowEvent::PinchGesture {
            device_id: WAYLAND_DEVICE_ID,
            delta: 0.0,
            phase: TouchPhase::Cancelled,
        },
        window_id,
    );
    if rotated {
        events_sink.push_window_event(
            WindowEvent::RotationGesture {
                device_id: WAYLAND_DEVICE_ID,
                delta: 0.0,
                phase: TouchPhase::Cancelled,
            },
            window_id,
        );
    }
}

impl Dispatch<ZwpPointerGesturesV1, ()> for WaylandState {
    fn event(
        _state: &mut Self,
        _proxy: &ZwpPointerGesturesV1,
        _event: zwp_pointer_gestures_v1::Event,
        _data: &(),
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpPointerGesturePinchV1, PinchGestureData> for WaylandState {
    fn event(
        state: &mut Self,
        _proxy: &ZwpPointerGesturePinchV1,
        event: zwp_pointer_gesture_pinch_v1::Event,
        data: &PinchGestureData,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_pointer_gesture_pinch_v1::Event::Begin { surface, .. } => {
                cancel_pinch_gesture(&mut state.events_sink, &state.windows, data);
                let window_id = make_window_id(&surface);
                // Ignore foreign surfaces (such as layer-shell overlays on the shared connection).
                if !state.windows.contains_key(&window_id) {
                    return;
                }
                *data.state.lock().unwrap() =
                    PinchState::Active { window_id, prev_scale: 1.0, rotated: false };
                state.events_sink.push_window_event(
                    WindowEvent::PinchGesture {
                        device_id: WAYLAND_DEVICE_ID,
                        delta: 0.0,
                        phase: TouchPhase::Started,
                    },
                    window_id,
                );
            }
            zwp_pointer_gesture_pinch_v1::Event::Update { scale, rotation, .. } => {
                let mut guard = data.state.lock().unwrap();
                let PinchState::Active { window_id, ref mut prev_scale, ref mut rotated } = *guard
                else {
                    return;
                };
                if !state.windows.contains_key(&window_id) {
                    *guard = PinchState::Idle;
                    return;
                }
                let pinch_delta = pinch_scale_delta(prev_scale, scale);
                let rot_event = pinch_rotation_delta(rotation).map(|delta| {
                    let phase = if !*rotated {
                        *rotated = true;
                        TouchPhase::Started
                    } else {
                        TouchPhase::Moved
                    };
                    (delta, phase)
                });
                drop(guard);

                if let Some(delta) = pinch_delta {
                    state.events_sink.push_window_event(
                        WindowEvent::PinchGesture {
                            device_id: WAYLAND_DEVICE_ID,
                            delta,
                            phase: TouchPhase::Moved,
                        },
                        window_id,
                    );
                }
                if let Some((delta, phase)) = rot_event {
                    state.events_sink.push_window_event(
                        WindowEvent::RotationGesture { device_id: WAYLAND_DEVICE_ID, delta, phase },
                        window_id,
                    );
                }
            }
            zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } => {
                let Some((window_id, rotated)) = data.take_active() else {
                    return;
                };
                if !state.windows.contains_key(&window_id) {
                    return;
                }
                let phase = if cancelled != 0 { TouchPhase::Cancelled } else { TouchPhase::Ended };
                state.events_sink.push_window_event(
                    WindowEvent::PinchGesture { device_id: WAYLAND_DEVICE_ID, delta: 0.0, phase },
                    window_id,
                );
                if rotated {
                    state.events_sink.push_window_event(
                        WindowEvent::RotationGesture {
                            device_id: WAYLAND_DEVICE_ID,
                            delta: 0.0,
                            phase,
                        },
                        window_id,
                    );
                }
            }
            _ => {}
        }
    }
}