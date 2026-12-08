//! Wayland `zwp_pointer_gesture_pinch_v1` cumulative-scale-to-incremental-delta state machine,
//! used by Wayland layer-shell overlays and tested cross-platform to match vendored winit's
//! `pointer_gestures` backend and macOS `NSEvent::magnification` / `rotation` semantics.

use crate::machine::Effects;

/// Active gesture phase for a Wayland `zwp_pointer_gesture_pinch_v1` stream.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum State {
    /// No pinch gesture is in progress.
    #[default]
    Idle,
    /// A pinch gesture has begun with cumulative scale `prev_scale` (initially `1.0`).
    Active { prev_scale: f64, rotated: bool },
}

/// Wire events from `zwp_pointer_gesture_pinch_v1` plus focus/lifecycle resets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Event {
    Begin,
    Update { scale: f64, rotation_cw_deg: f64 },
    End { cancelled: bool },
    /// Pointer left the surface, seat lost pointer capability, or surface drained while hidden.
    Reset,
}

/// Incremental gesture events for Rune's `on_magnify` and `on_rotate` handlers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Effect {
    Pinch { delta: f64, phase: crate::GesturePhase, cancelled: bool },
    Rotate { degrees: f32, phase: crate::GesturePhase, cancelled: bool },
}

/// Converts Wayland's cumulative pinch `scale` (relative to `begin`, initially `1.0`) into an
/// incremental magnification delta `scale / prev_scale - 1.0` matching macOS `PinchGesture`
/// (`new_zoom = zoom * (1.0 + delta)`). Rejects non-finite or non-positive scales without
/// disturbing `prev_scale`.
pub(crate) fn scale_delta(prev_scale: &mut f64, scale: f64) -> Option<f64> {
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

/// Converts Wayland's incremental clockwise rotation in degrees into Rune's counterclockwise
/// `RotateEvent::degrees` (matching winit's `RotationGesture` and macOS).
pub(crate) fn rotation_delta(rotation_cw_deg: f64) -> Option<f32> {
    if !rotation_cw_deg.is_finite() || rotation_cw_deg == 0.0 {
        return None;
    }
    let ccw = -(rotation_cw_deg as f32);
    (ccw.is_finite() && ccw != 0.0).then_some(ccw)
}

/// Advances `state` for one `zwp_pointer_gesture_pinch_v1` or reset event.
pub(crate) fn step(state: &mut State, event: Event) -> Effects<Effect> {
    let mut effects = Effects::none();
    match event {
        Event::Begin => {
            if let State::Active { rotated, .. } = *state {
                effects.push(Effect::Pinch { delta: 0.0, phase: crate::GesturePhase::Ended, cancelled: true });
                if rotated {
                    effects.push(Effect::Rotate { degrees: 0.0, phase: crate::GesturePhase::Ended, cancelled: true });
                }
            }
            *state = State::Active { prev_scale: 1.0, rotated: false };
            effects.push(Effect::Pinch { delta: 0.0, phase: crate::GesturePhase::Began, cancelled: false });
        }
        Event::Update { scale, rotation_cw_deg } => {
            let State::Active { prev_scale, rotated } = state else {
                return effects;
            };
            if let Some(delta) = scale_delta(prev_scale, scale) {
                effects.push(Effect::Pinch { delta, phase: crate::GesturePhase::Moved, cancelled: false });
            }
            if let Some(degrees) = rotation_delta(rotation_cw_deg) {
                let phase = if !*rotated {
                    *rotated = true;
                    crate::GesturePhase::Began
                } else {
                    crate::GesturePhase::Moved
                };
                effects.push(Effect::Rotate { degrees, phase, cancelled: false });
            }
        }
        Event::End { cancelled } => {
            let State::Active { rotated, .. } = *state else {
                return effects;
            };
            *state = State::Idle;
            effects.push(Effect::Pinch { delta: 0.0, phase: crate::GesturePhase::Ended, cancelled });
            if rotated {
                effects.push(Effect::Rotate { degrees: 0.0, phase: crate::GesturePhase::Ended, cancelled });
            }
        }
        Event::Reset => {
            let State::Active { rotated, .. } = *state else {
                return effects;
            };
            *state = State::Idle;
            effects.push(Effect::Pinch { delta: 0.0, phase: crate::GesturePhase::Ended, cancelled: true });
            if rotated {
                effects.push(Effect::Rotate { degrees: 0.0, phase: crate::GesturePhase::Ended, cancelled: true });
            }
        }
    }
    effects
}

#[cfg(test)]
#[path = "pinch_tests.rs"]
mod tests;
