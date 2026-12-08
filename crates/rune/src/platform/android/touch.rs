//! Pure Android `MotionEvent` action-to-phase mapping, W3C Pointer Events Level 3 stylus/touch
//! telemetry conversion, and coordinate/timing conversion helpers.
//!
//! Compiled on every target so host unit tests verify Android touch and stylus translation
//! without a device.

use crate::el::{PointerKind, PointerMetrics, PointerTelemetry};
use crate::TouchPhase;

/// Bitmask extracting the action code from a raw `MotionEvent.getAction()` integer.
pub(crate) const ACTION_MASK: i32 = 0xff;
/// Primary pointer touched the screen (`MotionEvent.ACTION_DOWN`).
pub(crate) const ACTION_DOWN: i32 = 0;
/// Last pointer lifted from the screen (`MotionEvent.ACTION_UP`).
pub(crate) const ACTION_UP: i32 = 1;
/// Active pointer(s) moved (`MotionEvent.ACTION_MOVE`).
pub(crate) const ACTION_MOVE: i32 = 2;
/// Gesture cancelled by Android (`MotionEvent.ACTION_CANCEL`).
pub(crate) const ACTION_CANCEL: i32 = 3;
/// Movement outside the window bounds (`MotionEvent.ACTION_OUTSIDE`); ignored as touch.
#[cfg(test)]
pub(crate) const ACTION_OUTSIDE: i32 = 4;
/// Non-primary pointer touched the screen (`MotionEvent.ACTION_POINTER_DOWN`).
pub(crate) const ACTION_POINTER_DOWN: i32 = 5;
/// Non-primary pointer lifted from the screen (`MotionEvent.ACTION_POINTER_UP`).
pub(crate) const ACTION_POINTER_UP: i32 = 6;
/// Hover move without contact (`MotionEvent.ACTION_HOVER_MOVE`).
pub(crate) const ACTION_HOVER_MOVE: i32 = 7;
/// Non-touch scroll (`MotionEvent.ACTION_SCROLL`); ignored as touch.
#[cfg(test)]
pub(crate) const ACTION_SCROLL: i32 = 8;
/// Hover enter (`MotionEvent.ACTION_HOVER_ENTER`).
pub(crate) const ACTION_HOVER_ENTER: i32 = 9;
/// Hover exit (`MotionEvent.ACTION_HOVER_EXIT`).
pub(crate) const ACTION_HOVER_EXIT: i32 = 10;

/// Android API 33+ `MotionEvent.FLAG_CANCELED` (`0x20`): indicates an `ACTION_UP` or
/// `ACTION_POINTER_UP` ends a gesture cancelled by the system (for example palm rejection or a
/// system gesture), so it must not fire a tap.
pub(crate) const FLAG_CANCELED: i32 = 0x20;

/// `MotionEvent.TOOL_TYPE_UNKNOWN` (0).
#[cfg(test)]
pub(crate) const TOOL_TYPE_UNKNOWN: i32 = 0;
/// `MotionEvent.TOOL_TYPE_FINGER` (1).
pub(crate) const TOOL_TYPE_FINGER: i32 = 1;
/// `MotionEvent.TOOL_TYPE_STYLUS` (2).
pub(crate) const TOOL_TYPE_STYLUS: i32 = 2;
/// `MotionEvent.TOOL_TYPE_MOUSE` (3).
pub(crate) const TOOL_TYPE_MOUSE: i32 = 3;
/// `MotionEvent.TOOL_TYPE_ERASER` (4) — inverted eraser end of a stylus.
pub(crate) const TOOL_TYPE_ERASER: i32 = 4;

/// `MotionEvent.BUTTON_STYLUS_PRIMARY` (`1 << 5` = 32) — primary stylus barrel button.
pub(crate) const BUTTON_STYLUS_PRIMARY: i32 = 1 << 5;

/// Raw hover action decoded from an Android `MotionEvent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HoverAction {
    /// `ACTION_HOVER_ENTER` or `ACTION_HOVER_MOVE`.
    Move,
    /// `ACTION_HOVER_EXIT`.
    Exit,
}

/// Raw stylus/touch telemetry forwarded per Android `MotionEvent` sample over JNI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RawAndroidTouchTelemetry {
    /// `MotionEvent.getToolType(pointerIndex)`.
    pub tool_type: i32,
    /// `MotionEvent.getButtonState()`.
    pub button_state: i32,
    /// `MotionEvent.getPressure` (`< 0.0` or non-finite means unreported).
    pub pressure: f32,
    /// `MotionEvent.AXIS_TILT` in radians (`0` perpendicular, `π/2` flat).
    pub tilt_rad: f32,
    /// `MotionEvent.getOrientation` in radians (`0` pointing up `-Y`, `+π/2` right `+X`).
    pub orientation_rad: f32,
    /// `MotionEvent.getTouchMajor` in physical pixels (`<= 0.0` means unreported).
    pub touch_major_px: f32,
    /// `MotionEvent.getTouchMinor` in physical pixels (`<= 0.0` means unreported).
    pub touch_minor_px: f32,
}

impl Default for RawAndroidTouchTelemetry {
    #[inline]
    fn default() -> Self {
        Self {
            tool_type: TOOL_TYPE_FINGER,
            button_state: 0,
            pressure: -1.0,
            tilt_rad: 0.0,
            orientation_rad: 0.0,
            touch_major_px: 0.0,
            touch_minor_px: 0.0,
        }
    }
}

/// Maps an Android `MotionEvent.TOOL_TYPE_*` integer to `(PointerKind, eraser)`.
#[inline]
pub(crate) fn tool_type_to_kind(tool_type: i32) -> (PointerKind, bool) {
    match tool_type {
        TOOL_TYPE_STYLUS => (PointerKind::Pen, false),
        TOOL_TYPE_ERASER => (PointerKind::Pen, true),
        TOOL_TYPE_MOUSE => (PointerKind::Mouse, false),
        _ => (PointerKind::Touch, false),
    }
}

/// Converts raw Android `MotionEvent` telemetry into sanitized [`PointerTelemetry`], scaling
/// `touchMajor` / `touchMinor` ellipse axes from physical pixels into logical dp via `scale`.
pub(crate) fn raw_telemetry_to_pointer(
    id: u64,
    raw: RawAndroidTouchTelemetry,
    scale: f32,
) -> PointerTelemetry {
    let (kind, eraser) = tool_type_to_kind(raw.tool_type);
    if kind == PointerKind::Mouse {
        return PointerTelemetry::mouse_with_id(id);
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let mut metrics = PointerMetrics::new()
        .with_eraser(eraser)
        .with_barrel(kind == PointerKind::Pen && (raw.button_state & BUTTON_STYLUS_PRIMARY) != 0);
    if raw.pressure.is_finite() && raw.pressure >= 0.0 {
        metrics = metrics.with_pressure(raw.pressure);
    }
    if kind == PointerKind::Pen {
        let (tx, ty) =
            crate::el::android_tilt_orientation_to_tilt(raw.tilt_rad, raw.orientation_rad);
        metrics = metrics.with_tilt(tx, ty);
    }
    if raw.touch_major_px.is_finite() && raw.touch_major_px > 0.0 {
        let major = raw.touch_major_px / s;
        let minor = if raw.touch_minor_px.is_finite() && raw.touch_minor_px > 0.0 {
            raw.touch_minor_px / s
        } else {
            major
        };
        let (w, h) = if raw.orientation_rad.is_finite() {
            let (sin_o, cos_o) = raw.orientation_rad.sin_cos();
            ((major * sin_o).hypot(minor * cos_o), (major * cos_o).hypot(minor * sin_o))
        } else {
            (minor, major)
        };
        metrics = metrics.with_contact_size(w, h);
    }
    let opt = if kind == PointerKind::Pen || !metrics.is_empty() {
        Some(metrics)
    } else {
        None
    };
    PointerTelemetry { kind, id, metrics: opt }.sanitized()
}

/// Maps an Android `MotionEvent` action (masked or unmasked with pointer index bits) and event
/// flags to a Rune [`TouchPhase`]. Returns `None` for non-touch actions.
#[inline]
pub(crate) fn action_to_phase(action: i32, flags: i32) -> Option<TouchPhase> {
    match action & ACTION_MASK {
        ACTION_DOWN | ACTION_POINTER_DOWN => Some(TouchPhase::Started),
        ACTION_MOVE => Some(TouchPhase::Moved),
        ACTION_UP | ACTION_POINTER_UP => {
            if (flags & FLAG_CANCELED) != 0 {
                Some(TouchPhase::Cancelled)
            } else {
                Some(TouchPhase::Ended)
            }
        }
        ACTION_CANCEL => Some(TouchPhase::Cancelled),
        _ => None,
    }
}

/// Maps an Android hover action (`ACTION_HOVER_ENTER`, `ACTION_HOVER_MOVE`, `ACTION_HOVER_EXIT`)
/// to a [`HoverAction`]. Returns `None` for non-hover actions.
#[inline]
pub(crate) fn action_to_hover(action: i32) -> Option<HoverAction> {
    match action & ACTION_MASK {
        ACTION_HOVER_ENTER | ACTION_HOVER_MOVE => Some(HoverAction::Move),
        ACTION_HOVER_EXIT => Some(HoverAction::Exit),
        _ => None,
    }
}

/// Converts an Android `MotionEvent.getPointerId()` integer into a collision-free `u64`.
#[inline]
pub(crate) fn pointer_id_to_u64(pointer_id: i32) -> u64 {
    u64::from(pointer_id as u32)
}

/// Converts Android's `MotionEvent` millisecond timestamp (`SystemClock.uptimeMillis`) to seconds.
#[inline]
pub(crate) fn event_time_ms_to_secs(time_ms: i64) -> f64 {
    (time_ms as f64) * 1e-3
}

/// Converts `ViewConfiguration.getLongPressTimeout()` milliseconds into seconds.
/// Non-positive values return `None` so Rune keeps its default delay.
#[inline]
pub(crate) fn long_press_ms_to_secs(timeout_ms: i32) -> Option<f64> {
    (timeout_ms > 0).then(|| f64::from(timeout_ms) * 1e-3)
}

/// Converts a physical pixel coordinate `(x_px, y_px)` into logical dp using `scale`.
/// Returns `None` if either coordinate is non-finite.
#[inline]
pub(crate) fn px_to_dp_point(x_px: f32, y_px: f32, scale: f32) -> Option<(f32, f32)> {
    if !x_px.is_finite() || !y_px.is_finite() {
        return None;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    Some((x_px / s, y_px / s))
}