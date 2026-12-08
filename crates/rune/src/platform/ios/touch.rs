//! Pure UIKit `UITouch` phase mapping, W3C Pointer Events Level 3 telemetry conversion,
//! coordinate sanitization, and active-contact tracking.
//!
//! Compiled on every target so host unit tests verify touch/Pencil translation, deduplication,
//! and background cancellation without a device or simulator.

use crate::el::{PointerKind, PointerMetrics, PointerTelemetry};
use crate::TouchPhase;

/// `UITouchPhaseBegan` (0).
pub(crate) const UI_TOUCH_PHASE_BEGAN: isize = 0;
/// `UITouchPhaseMoved` (1).
pub(crate) const UI_TOUCH_PHASE_MOVED: isize = 1;
/// `UITouchPhaseStationary` (2) — finger did not move; skipped so Rune avoids redundant moves.
pub(crate) const UI_TOUCH_PHASE_STATIONARY: isize = 2;
/// `UITouchPhaseEnded` (3).
pub(crate) const UI_TOUCH_PHASE_ENDED: isize = 3;
/// `UITouchPhaseCancelled` (4).
pub(crate) const UI_TOUCH_PHASE_CANCELLED: isize = 4;

/// `UITouchTypeDirect` (0) — direct finger contact on the display.
pub(crate) const UI_TOUCH_TYPE_DIRECT: isize = 0;
/// `UITouchTypeIndirect` (1) — indirect touch (e.g. Apple TV remote).
#[cfg(test)]
pub(crate) const UI_TOUCH_TYPE_INDIRECT: isize = 1;
/// `UITouchTypePencil` / `UITouchTypeStylus` (2) — Apple Pencil or third-party stylus.
pub(crate) const UI_TOUCH_TYPE_PENCIL: isize = 2;
/// `UITouchTypeIndirectPointer` (3) — iPadOS trackpad / mouse pointer.
pub(crate) const UI_TOUCH_TYPE_INDIRECT_POINTER: isize = 3;

/// Maximum simultaneous active touches tracked by one `RuneView` (iPad supports up to 11).
pub(crate) const MAX_ACTIVE_TOUCHES: usize = 16;

/// Raw telemetry read from one UIKit `UITouch` object on the main thread.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RawUiTouchTelemetry {
    /// `UITouch.type` (`UITouchType`).
    pub raw_type: isize,
    /// `UITouch.force` (`CGFloat`).
    pub force: f64,
    /// `UITouch.maximumPossibleForce` (`CGFloat`; `0.0` when force is unsupported).
    pub max_force: f64,
    /// `UITouch.altitudeAngle` in radians (`0` flat, `π/2` perpendicular), for Pencil.
    pub altitude_rad: Option<f64>,
    /// `-[UITouch azimuthAngleInView:]` in radians (`0` along `+X`, `π/2` along `+Y`), for Pencil.
    pub azimuth_rad: Option<f64>,
    /// `UITouch.rollAngle` in radians (iOS 17.5+ Apple Pencil Pro barrel roll), if supported.
    pub roll_rad: Option<f64>,
    /// `UITouch.majorRadius` in logical view points (`0.0` when unreported).
    pub major_radius: f64,
}

impl Default for RawUiTouchTelemetry {
    #[inline]
    fn default() -> Self {
        Self {
            raw_type: UI_TOUCH_TYPE_DIRECT,
            force: 0.0,
            max_force: 0.0,
            altitude_rad: None,
            azimuth_rad: None,
            roll_rad: None,
            major_radius: 0.0,
        }
    }
}

/// Maps UIKit's `UITouchType` raw integer to a Rune [`PointerKind`].
#[inline]
pub(crate) fn touch_kind_from_raw(raw_type: isize) -> PointerKind {
    match raw_type {
        UI_TOUCH_TYPE_PENCIL => PointerKind::Pen,
        UI_TOUCH_TYPE_INDIRECT_POINTER => PointerKind::Mouse,
        _ => PointerKind::Touch,
    }
}

/// Converts a raw UIKit `UITouch` telemetry snapshot into sanitized [`PointerTelemetry`].
///
/// - `force / maximumPossibleForce` populates `pressure` only when `maximumPossibleForce > 0.0`.
/// - `altitudeAngle` and `azimuthAngleInView:` convert to W3C `(tilt_x, tilt_y)` in degrees.
/// - `rollAngle` (Apple Pencil Pro, iOS 17.5+) converts from radians to `twist` in `[0.0, 360.0)`.
/// - `majorRadius` (points) doubles to `[diameter, diameter]` contact size when `> 0.0`.
/// - `UITouchTypeIndirectPointer` returns `PointerKind::Mouse` with `metrics: None`.
pub(crate) fn raw_telemetry_to_pointer(id: u64, raw: RawUiTouchTelemetry) -> PointerTelemetry {
    let kind = touch_kind_from_raw(raw.raw_type);
    if kind == PointerKind::Mouse {
        return PointerTelemetry::mouse_with_id(id);
    }
    let mut metrics = PointerMetrics::new();
    if raw.force.is_finite() && raw.max_force.is_finite() && raw.max_force > 0.0 {
        metrics = metrics.with_pressure((raw.force / raw.max_force) as f32);
    }
    if let (Some(alt), Some(az)) = (raw.altitude_rad, raw.azimuth_rad) {
        let (tx, ty) = crate::el::altitude_azimuth_to_tilt(alt as f32, az as f32);
        metrics = metrics.with_tilt(tx, ty);
    }
    if let Some(roll) = raw.roll_rad
        && roll.is_finite()
    {
        metrics = metrics.with_twist((roll as f32).to_degrees());
    }
    if raw.major_radius.is_finite() && raw.major_radius > 0.0 {
        let diameter = (raw.major_radius * 2.0) as f32;
        metrics = metrics.with_contact_size(diameter, diameter);
    }
    let opt = if kind == PointerKind::Pen || !metrics.is_empty() {
        Some(metrics)
    } else {
        None
    };
    PointerTelemetry { kind, id, metrics: opt }.sanitized()
}

/// Maps UIKit's `UITouchPhase` raw integer to a Rune [`TouchPhase`].
/// Stationary and hover/region phases return `None`.
#[inline]
pub(crate) fn phase_from_raw(raw: isize) -> Option<TouchPhase> {
    match raw {
        UI_TOUCH_PHASE_BEGAN => Some(TouchPhase::Started),
        UI_TOUCH_PHASE_MOVED => Some(TouchPhase::Moved),
        UI_TOUCH_PHASE_ENDED => Some(TouchPhase::Ended),
        UI_TOUCH_PHASE_CANCELLED => Some(TouchPhase::Cancelled),
        UI_TOUCH_PHASE_STATIONARY => None,
        _ => None,
    }
}

/// Converts a live `UITouch *` pointer address into a stable Rune touch identifier.
/// UIKit reuses the same `UITouch` object for the entire lifetime of one contact.
#[inline]
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) fn touch_id_from_ptr(ptr: usize) -> u64 {
    ptr as u64
}

/// Sanitizes a UIKit `CGPoint` in logical view points. Rejects non-finite coordinates.
#[inline]
pub(crate) fn sanitize_point(x: f32, y: f32) -> Option<(f32, f32)> {
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

/// Sanitizes a `UITouch.timestamp` (`NSTimeInterval` in seconds since boot).
#[inline]
pub(crate) fn sanitize_timestamp(time_secs: f64) -> f64 {
    if time_secs.is_finite() && time_secs >= 0.0 {
        time_secs
    } else {
        0.0
    }
}

/// Tracks active contacts on a `RuneView` (fingers, Apple Pencil, indirect pointers) so stray
/// moves/ends are dropped and every live contact cancels cleanly with its original [`PointerKind`]
/// when the view detaches or the app enters the background.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TouchTracker {
    active: Vec<(u64, PointerKind)>,
}

impl TouchTracker {
    /// Records one touch transition with default [`PointerKind::Touch`].
    #[cfg(test)]
    pub(crate) fn record(&mut self, id: u64, phase: TouchPhase) -> bool {
        self.record_with_kind(id, PointerKind::Touch, phase)
    }

    /// Records one contact transition carrying `kind` and returns `true` when it should be
    /// forwarded to Rune.
    pub(crate) fn record_with_kind(
        &mut self,
        id: u64,
        kind: PointerKind,
        phase: TouchPhase,
    ) -> bool {
        match phase {
            TouchPhase::Started => {
                if self.active.iter().any(|&(t, _)| t == id) {
                    return false;
                }
                if self.active.len() >= MAX_ACTIVE_TOUCHES {
                    return false;
                }
                self.active.push((id, kind));
                true
            }
            TouchPhase::Moved => self.active.iter().any(|&(t, _)| t == id),
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if let Some(pos) = self.active.iter().position(|&(t, _)| t == id) {
                    self.active.swap_remove(pos);
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Drains every currently active touch ID in registration order.
    #[cfg(test)]
    pub(crate) fn cancel_all(&mut self) -> Vec<u64> {
        self.cancel_all_with_kind().into_iter().map(|(id, _)| id).collect()
    }

    /// Drains every currently active `(id, kind)` pair in registration order so background/detach
    /// cancellation routes each contact through the matching finger or pen path.
    pub(crate) fn cancel_all_with_kind(&mut self) -> Vec<(u64, PointerKind)> {
        std::mem::take(&mut self.active)
    }

    /// Number of currently active contacts.
    #[cfg(test)]
    #[inline]
    pub(crate) fn active_count(&self) -> usize {
        self.active.len()
    }
}