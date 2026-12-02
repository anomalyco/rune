//! Touchpad pointer gestures (`zwp_pointer_gestures_v1`).

use std::ops::Deref;
use std::sync::{Arc, Mutex};

use ahash::AHashMap;
use sctk::compositor::SurfaceData;
use sctk::globals::GlobalData;
use sctk::reexports::client::globals::{BindError, GlobalList};
use sctk::reexports::client::{delegate_dispatch, Connection, Dispatch, Proxy, QueueHandle};
use sctk::reexports::protocols::wp::pointer_gestures::zv1::client::{
    zwp_pointer_gesture_pinch_v1::{self, ZwpPointerGesturePinchV1},
    zwp_pointer_gestures_v1::ZwpPointerGesturesV1,
};

use crate::event::{TouchPhase, WindowEvent};
use crate::platform_impl::wayland::event_loop::sink::EventSink;
use crate::platform_impl::wayland::state::WinitState;
use crate::platform_impl::wayland::window::WindowState;
use crate::platform_impl::wayland::{self, DeviceId, WindowId};

/// Wrapper around the Wayland `zwp_pointer_gestures_v1` global.
pub struct PointerGesturesState {
    manager: ZwpPointerGesturesV1,
}

impl PointerGesturesState {
    /// Bind `zwp_pointer_gestures_v1` (v1..=v3).
    pub fn new(
        globals: &GlobalList,
        queue_handle: &QueueHandle<WinitState>,
    ) -> Result<Self, BindError> {
        let manager = globals.bind(queue_handle, 1..=3, GlobalData)?;
        Ok(Self { manager })
    }
}

impl Deref for PointerGesturesState {
    type Target = ZwpPointerGesturesV1;

    fn deref(&self) -> &Self::Target {
        &self.manager
    }
}

impl Drop for PointerGesturesState {
    fn drop(&mut self) {
        if self.manager.version() >= 2 {
            self.manager.release();
        }
    }
}

#[derive(Debug, Default)]
enum PinchState {
    #[default]
    Idle,
    Active {
        window_id: WindowId,
        prev_scale: f64,
        rotated: bool,
    },
}

/// Per-pointer pinch gesture state attached as user data on `ZwpPointerGesturePinchV1`.
#[derive(Debug, Default)]
pub struct PinchGestureData {
    state: Mutex<PinchState>,
}

impl PinchGestureData {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ends any active pinch gesture and returns `(window_id, rotated)`.
    pub fn take_active(&self) -> Option<(WindowId, bool)> {
        match std::mem::take(&mut *self.state.lock().unwrap()) {
            PinchState::Active { window_id, rotated, .. } => Some((window_id, rotated)),
            PinchState::Idle => None,
        }
    }
}

/// Converts Wayland's cumulative pinch `scale` (relative to `begin`, initially `1.0`) into an
/// incremental magnification delta `scale / prev_scale - 1.0` matching macOS `PinchGesture`.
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

/// Converts Wayland's incremental clockwise rotation in degrees into winit's counterclockwise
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
    windows: &AHashMap<WindowId, Arc<Mutex<WindowState>>>,
    pinch_gesture: &ZwpPointerGesturePinchV1,
) {
    let Some(data) = pinch_gesture.data::<PinchGestureData>() else {
        return;
    };
    let Some((window_id, rotated)) = data.take_active() else {
        return;
    };
    if !windows.contains_key(&window_id) {
        return;
    }
    let device_id = crate::event::DeviceId(crate::platform_impl::DeviceId::Wayland(DeviceId));
    events_sink.push_window_event(
        WindowEvent::PinchGesture { device_id, delta: 0.0, phase: TouchPhase::Cancelled },
        window_id,
    );
    if rotated {
        events_sink.push_window_event(
            WindowEvent::RotationGesture { device_id, delta: 0.0, phase: TouchPhase::Cancelled },
            window_id,
        );
    }
}

impl Dispatch<ZwpPointerGesturesV1, GlobalData, WinitState> for PointerGesturesState {
    fn event(
        _state: &mut WinitState,
        _proxy: &ZwpPointerGesturesV1,
        _event: <ZwpPointerGesturesV1 as Proxy>::Event,
        _data: &GlobalData,
        _conn: &Connection,
        _qhandle: &QueueHandle<WinitState>,
    ) {
    }
}

impl Dispatch<ZwpPointerGesturePinchV1, PinchGestureData, WinitState> for PointerGesturesState {
    fn event(
        state: &mut WinitState,
        _proxy: &ZwpPointerGesturePinchV1,
        event: <ZwpPointerGesturePinchV1 as Proxy>::Event,
        data: &PinchGestureData,
        _conn: &Connection,
        _qhandle: &QueueHandle<WinitState>,
    ) {
        let device_id = crate::event::DeviceId(crate::platform_impl::DeviceId::Wayland(DeviceId));
        match event {
            zwp_pointer_gesture_pinch_v1::Event::Begin { surface, .. } => {
                if let Some((prev_window_id, rotated)) = data.take_active() {
                    if state.windows.get_mut().contains_key(&prev_window_id) {
                        state.events_sink.push_window_event(
                            WindowEvent::PinchGesture {
                                device_id,
                                delta: 0.0,
                                phase: TouchPhase::Cancelled,
                            },
                            prev_window_id,
                        );
                        if rotated {
                            state.events_sink.push_window_event(
                                WindowEvent::RotationGesture {
                                    device_id,
                                    delta: 0.0,
                                    phase: TouchPhase::Cancelled,
                                },
                                prev_window_id,
                            );
                        }
                    }
                }

                // Only deliver gestures targeting a live winit main window surface (ignoring
                // foreign surfaces sharing the display and CSD decoration subsurfaces).
                let parent_surface = match surface.data::<SurfaceData>() {
                    Some(surface_data) => surface_data.parent_surface().unwrap_or(&surface),
                    None => return,
                };
                if parent_surface != &surface {
                    return;
                }
                let window_id = wayland::make_wid(&surface);
                if !state.windows.get_mut().contains_key(&window_id) {
                    return;
                }

                *data.state.lock().unwrap() =
                    PinchState::Active { window_id, prev_scale: 1.0, rotated: false };
                state.events_sink.push_window_event(
                    WindowEvent::PinchGesture { device_id, delta: 0.0, phase: TouchPhase::Started },
                    window_id,
                );
            },
            zwp_pointer_gesture_pinch_v1::Event::Update { scale, rotation, .. } => {
                let mut guard = data.state.lock().unwrap();
                let PinchState::Active { window_id, ref mut prev_scale, ref mut rotated } = *guard
                else {
                    return;
                };
                if !state.windows.get_mut().contains_key(&window_id) {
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
                        WindowEvent::PinchGesture { device_id, delta, phase: TouchPhase::Moved },
                        window_id,
                    );
                }
                if let Some((delta, phase)) = rot_event {
                    state.events_sink.push_window_event(
                        WindowEvent::RotationGesture { device_id, delta, phase },
                        window_id,
                    );
                }
            },
            zwp_pointer_gesture_pinch_v1::Event::End { cancelled, .. } => {
                let Some((window_id, rotated)) = data.take_active() else {
                    return;
                };
                if !state.windows.get_mut().contains_key(&window_id) {
                    return;
                }
                let phase = if cancelled != 0 { TouchPhase::Cancelled } else { TouchPhase::Ended };
                state.events_sink.push_window_event(
                    WindowEvent::PinchGesture { device_id, delta: 0.0, phase },
                    window_id,
                );
                if rotated {
                    state.events_sink.push_window_event(
                        WindowEvent::RotationGesture { device_id, delta: 0.0, phase },
                        window_id,
                    );
                }
            },
            _ => (),
        }
    }
}

delegate_dispatch!(WinitState: [ZwpPointerGesturesV1: GlobalData] => PointerGesturesState);
delegate_dispatch!(WinitState: [ZwpPointerGesturePinchV1: PinchGestureData] => PointerGesturesState);

#[cfg(test)]
mod tests {
    use super::{pinch_rotation_delta, pinch_scale_delta};

    #[test]
    fn pinch_scale_delta_telescopes_and_ignores_invalid_scales() {
        let mut prev = 1.0;
        let d1 = pinch_scale_delta(&mut prev, 1.5).unwrap();
        assert!((d1 - 0.5).abs() < 1e-12);
        let d2 = pinch_scale_delta(&mut prev, 2.0).unwrap();
        assert!((d2 - (2.0 / 1.5 - 1.0)).abs() < 1e-12);
        // Invalid scale values must be ignored without corrupting prev_scale.
        assert!(pinch_scale_delta(&mut prev, 0.0).is_none());
        assert!(pinch_scale_delta(&mut prev, -0.5).is_none());
        assert!(pinch_scale_delta(&mut prev, f64::NAN).is_none());
        assert!(pinch_scale_delta(&mut prev, f64::INFINITY).is_none());
        assert_eq!(prev, 2.0);
        let d3 = pinch_scale_delta(&mut prev, 1.0).unwrap();
        assert!((d3 - (-0.5)).abs() < 1e-12);
        let total = (1.0 + d1) * (1.0 + d2) * (1.0 + d3);
        assert!((total - 1.0).abs() < 1e-12);
    }

    #[test]
    fn pinch_rotation_delta_negates_cw_to_ccw_and_skips_zero_or_non_finite() {
        assert_eq!(pinch_rotation_delta(0.0), None);
        assert_eq!(pinch_rotation_delta(f64::NAN), None);
        assert_eq!(pinch_rotation_delta(f64::INFINITY), None);
        assert_eq!(pinch_rotation_delta(12.5), Some(-12.5));
        assert_eq!(pinch_rotation_delta(-7.25), Some(7.25));
    }
}
