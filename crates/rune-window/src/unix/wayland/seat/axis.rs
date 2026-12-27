//! Wayland pointer wheel / touchpad axis translation (`wl_seat` v1..=9, `AxisValue120`).

use rune_wayland::protocol::wl_pointer::AxisSource;

use crate::dpi::{LogicalPosition, validate_scale_factor};
use crate::event::{MouseScrollDelta, MouseScrollSource, TouchPhase};

/// Per-axis accumulated data for a single `wl_pointer` frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct AxisFrame {
    pub(crate) absolute: f64,
    pub(crate) discrete: i32,
    pub(crate) value120: i32,
    pub(crate) stop: bool,
}

impl AxisFrame {
    pub(crate) fn add_absolute(&mut self, v: f64) {
        if !v.is_finite() {
            return;
        }
        let sum = self.absolute + v;
        self.absolute = if sum.is_finite() { sum } else { 0.0 };
    }

    pub(crate) fn add_discrete(&mut self, d: i32) {
        self.discrete = self.discrete.saturating_add(d);
    }

    pub(crate) fn add_value120(&mut self, v: i32) {
        self.value120 = self.value120.saturating_add(v);
    }

    pub(crate) fn has_motion(self) -> bool {
        self.value120 != 0
            || self.discrete != 0
            || (self.absolute.is_finite() && self.absolute != 0.0)
    }
}

/// Pending axis events accumulated until `wl_pointer.frame`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PendingAxisFrame {
    pub(crate) horizontal: AxisFrame,
    pub(crate) vertical: AxisFrame,
    pub(crate) source: Option<AxisSource>,
}

/// Converts a Wayland `wl_pointer::axis_value120` delta into `LineDelta` detents.
///
/// Wayland's sign convention is inverted (positive scrolls down/right). Multiples of `120` divide
/// exactly without rounding error, while fractional detents (`15`, `30`, `60`) preserve exact
/// proportional scaling; wheel easing is determined separately from [`MouseScrollSource`].
#[inline]
pub(crate) fn value120_to_lines(value120: i32) -> f32 {
    if value120 == 0 {
        0.0
    } else if value120 % 120 == 0 {
        -(value120 / 120) as f32
    } else {
        -(f64::from(value120) / 120.0) as f32
    }
}

/// Translates one Wayland `wl_pointer` axis frame into
/// `(MouseScrollDelta, TouchPhase, MouseScrollSource)`, updating `stored_phase` in place.
///
/// Returns `None` when the frame carries no motion and does not terminate an active phased scroll.
pub(crate) fn translate_axis_frame(
    frame: PendingAxisFrame,
    scale_factor: f64,
    framed: bool,
    stored_phase: &mut TouchPhase,
) -> Option<(MouseScrollDelta, TouchPhase, MouseScrollSource)> {
    // Match GTK4 (`MAGIC_SCROLL_FACTOR`) and Chromium's `WaylandUnscaledTouchpadScrolling` (2.5)
    // instead of the legacy 120/10 (12.0) wheel-tick multiplier, which made two-finger touchpad
    // scrolling far too fast and pegged coast velocity on modest flicks.
    const FINGER_POINTS_PER_AXIS_UNIT: f64 = 2.5;

    let clean = |v: f32| if v == 0.0 { 0.0 } else { v };
    let (h, v) = (frame.horizontal, frame.vertical);
    let has_value120 = h.value120 != 0 || v.value120 != 0;
    let has_discrete = h.discrete != 0 || v.discrete != 0;
    let any_stop = h.stop || v.stop;
    let all_moving_stopped =
        any_stop && (!h.has_motion() || h.stop) && (!v.has_motion() || v.stop);
    let active = matches!(*stored_phase, TouchPhase::Started | TouchPhase::Moved);

    // Prefer `axis_value120` (v8+), then `axis_discrete` (v5..=v7), then continuous `axis`.
    // Never double-count `axis` when `axis_value120` or `axis_discrete` is present in the frame.
    let (delta, moved) = if has_value120 {
        (
            MouseScrollDelta::LineDelta(
                value120_to_lines(h.value120),
                value120_to_lines(v.value120),
            ),
            true,
        )
    } else if has_discrete {
        (
            MouseScrollDelta::LineDelta(
                clean((-i64::from(h.discrete)) as f32),
                clean((-i64::from(v.discrete)) as f32),
            ),
            true,
        )
    } else {
        let gain = match frame.source {
            Some(AxisSource::Finger | AxisSource::Continuous) => FINGER_POINTS_PER_AXIS_UNIT,
            _ => 1.0,
        };
        let h_abs = if h.absolute.is_finite() { h.absolute } else { 0.0 };
        let v_abs = if v.absolute.is_finite() { v.absolute } else { 0.0 };
        let scale = if validate_scale_factor(scale_factor) { scale_factor } else { 1.0 };
        let dx = -h_abs * gain;
        let dy = -v_abs * gain;
        if !dx.is_finite() || !dy.is_finite() {
            return None;
        }
        let phys = LogicalPosition::new(dx, dy).to_physical::<f64>(scale);
        if !phys.x.is_finite() || !phys.y.is_finite() {
            return None;
        }
        let moved = dx != 0.0 || dy != 0.0;
        (MouseScrollDelta::PixelDelta(phys), moved)
    };

    if !moved && (!all_moving_stopped || !active) {
        if all_moving_stopped {
            *stored_phase = TouchPhase::Ended;
        }
        return None;
    }

    // Wayland never emits `axis_stop` for `Wheel` / `WheelTilt`, nor for unframed (< v5)
    // pointers, so keep wheel frames unphased (`Moved` emitted, `stored_phase` idle as `Ended`).
    let phased = framed
        && !has_value120
        && !has_discrete
        && !matches!(frame.source, Some(AxisSource::Wheel | AxisSource::WheelTilt));

    let phase = if !phased {
        *stored_phase = TouchPhase::Ended;
        TouchPhase::Moved
    } else if all_moving_stopped {
        *stored_phase = TouchPhase::Ended;
        TouchPhase::Ended
    } else if active {
        *stored_phase = TouchPhase::Moved;
        TouchPhase::Moved
    } else {
        *stored_phase = TouchPhase::Started;
        TouchPhase::Started
    };

    let source = if matches!(frame.source, Some(AxisSource::Finger | AxisSource::Continuous)) {
        MouseScrollSource::Touchpad
    } else if has_value120
        || has_discrete
        || matches!(frame.source, Some(AxisSource::Wheel | AxisSource::WheelTilt))
    {
        MouseScrollSource::Wheel
    } else {
        MouseScrollSource::Unknown
    };

    Some((delta, phase, source))
}