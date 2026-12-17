//! Pure decoding of W3C Pointer Events Level 3 telemetry snapshots captured by `web/bridge.js`.
//!
//! Kept in `platform/web_math` (compiled on every target) so host unit tests verify pointer kind,
//! pressure, tilt, twist, contact-size zoom scaling, tangential pressure, eraser/barrel flags,
//! and NaN/Inf sanitization without a browser.

use crate::el::{PointerKind, PointerMetrics, PointerTelemetry};

/// Number of `f64` lanes in the packed JS ↔ WASM pointer telemetry buffer.
pub(crate) const TELEMETRY_LEN: usize = 10;

/// Kind code for `pointerType === 'mouse'` (or unknown).
pub(crate) const KIND_MOUSE: f64 = 0.0;
/// Kind code for `pointerType === 'touch'`.
pub(crate) const KIND_TOUCH: f64 = 1.0;
/// Kind code for `pointerType === 'pen'`.
pub(crate) const KIND_PEN: f64 = 2.0;

/// Bit 0 in `raw[9]`: inverted eraser button (`button === 5` or `buttons & 32`).
pub(crate) const FLAG_ERASER: u32 = 1 << 0;
/// Bit 1 in `raw[9]`: primary stylus barrel button (`pointerType === 'pen'` and `button === 2` or `buttons & 2`).
pub(crate) const FLAG_BARREL: u32 = 1 << 1;

/// Phase code matching any touch sample (used by unfiltered JS helpers).
pub(crate) const TOUCH_PHASE_ANY: u8 = 0;
/// Phase code for `pointerdown` (`TouchPhase::Started`).
pub(crate) const TOUCH_PHASE_DOWN: u8 = 1;
/// Phase code for `pointermove` (`TouchPhase::Moved`).
pub(crate) const TOUCH_PHASE_MOVE: u8 = 2;
/// Phase code for `pointerup` (`TouchPhase::Ended`).
pub(crate) const TOUCH_PHASE_UP: u8 = 3;
/// Phase code for `pointercancel` (`TouchPhase::Cancelled`).
pub(crate) const TOUCH_PHASE_CANCEL: u8 = 4;

/// Number of `f64` lanes in the packed JS <-> WASM Safari `GestureEvent` buffer:
/// `[phase, scale_delta, rotation_ccw_deg, x_css, y_css, cancelled]`.
pub(crate) const WEB_GESTURE_LEN: usize = 6;

/// Safari `GestureEvent` phase code for `gesturestart` (`GesturePhase::Began`).
pub(crate) const GESTURE_PHASE_BEGAN: f64 = 0.0;
/// Safari `GestureEvent` phase code for `gesturechange` (`GesturePhase::Moved`).
pub(crate) const GESTURE_PHASE_CHANGED: f64 = 1.0;
/// Safari `GestureEvent` phase code for `gestureend` / cancel (`GesturePhase::Ended`).
pub(crate) const GESTURE_PHASE_ENDED: f64 = 2.0;

/// Normalizes a signed 32-bit DOM `PointerEvent.pointerId` into an unsigned 32-bit identity
/// widened to `u64`, matching JS `pointerId >>> 0` and preventing iOS Safari sign extension.
#[inline]
pub(crate) const fn normalize_web_pointer_id_i32(raw: i32) -> u64 {
    raw as u32 as u64
}

/// Encodes a Web touch `pointerId` for lookup in `bridge.js` as an exact 32-bit unsigned integer
/// inside IEEE-754 `f64`'s 53-bit significand (matching `rawId >>> 0`).
#[inline]
pub(crate) const fn encode_web_touch_lookup_id(id: u64) -> f64 {
    (id as u32) as f64
}

/// Encodes a winit `TouchPhase` into the `bridge.js` `touchRing` phase tag.
pub(crate) const fn web_touch_phase_code(phase: winit::event::TouchPhase) -> u8 {
    match phase {
        winit::event::TouchPhase::Started => TOUCH_PHASE_DOWN,
        winit::event::TouchPhase::Moved => TOUCH_PHASE_MOVE,
        winit::event::TouchPhase::Ended => TOUCH_PHASE_UP,
        winit::event::TouchPhase::Cancelled => TOUCH_PHASE_CANCEL,
    }
}

/// Decoded Safari/WebKit trackpad `GestureEvent` sample ready for host dispatch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WebGestureEvent {
    pub phase: crate::GesturePhase,
    pub scale_delta: f32,
    pub rotation_deg: f32,
    pub point: Option<(f32, f32)>,
    pub cancelled: bool,
}

/// Decodes a 6-lane Safari `GestureEvent` buffer captured in `web/bridge.js`.
///
/// Returns `None` when `raw[0]` (the phase code) is non-finite or unrecognized. Non-finite deltas
/// sanitize to `0.0`, non-finite coordinates become `None` (falling back to `rt.pointer()`), and
/// `cancelled` only applies to [`crate::GesturePhase::Ended`].
pub(crate) fn decode_web_gesture(raw: &[f64; WEB_GESTURE_LEN]) -> Option<WebGestureEvent> {
    if !raw[0].is_finite() {
        return None;
    }
    let phase = match raw[0] as i32 {
        0 => crate::GesturePhase::Began,
        1 => crate::GesturePhase::Moved,
        2 => crate::GesturePhase::Ended,
        _ => return None,
    };
    let clean = |v: f64| {
        let f = v as f32;
        if f.is_finite() && f != 0.0 { f } else { 0.0 }
    };
    let (px, py) = (raw[3] as f32, raw[4] as f32);
    let point = (px.is_finite() && py.is_finite()).then_some((px, py));
    let cancelled = phase == crate::GesturePhase::Ended && raw[5].is_finite() && raw[5] != 0.0;
    Some(WebGestureEvent {
        phase,
        scale_delta: clean(raw[1]),
        rotation_deg: clean(raw[2]),
        point,
        cancelled,
    })
}

/// Decodes a 10-lane W3C `PointerEvent` telemetry buffer into a sanitized [`PointerTelemetry`],
/// dividing CSS-pixel contact dimensions by `zoom` into logical view points.
///
/// Returns `None` when `raw[0]` (the kind code) is non-finite (buffer unset).
pub(crate) fn decode_web_pointer_telemetry(
    raw: &[f64; TELEMETRY_LEN],
    zoom: f32,
) -> Option<PointerTelemetry> {
    if !raw[0].is_finite() {
        return None;
    }
    let kind = match raw[0] as i32 {
        1 => PointerKind::Touch,
        2 => PointerKind::Pen,
        _ => PointerKind::Mouse,
    };
    let id = if raw[1].is_finite() && raw[1] >= 0.0 {
        raw[1].trunc() as u64
    } else {
        0
    };
    if kind == PointerKind::Mouse {
        return Some(PointerTelemetry::mouse_with_id(id));
    }
    let flags = if raw[9].is_finite() && raw[9] >= 0.0 {
        raw[9].trunc() as u32
    } else {
        0
    };
    let mut metrics = PointerMetrics::new()
        .with_eraser((flags & FLAG_ERASER) != 0)
        .with_barrel(kind == PointerKind::Pen && (flags & FLAG_BARREL) != 0);
    if raw[2].is_finite() {
        metrics = metrics.with_pressure(raw[2] as f32);
    }
    if kind == PointerKind::Pen {
        let tx = if raw[3].is_finite() { raw[3] as f32 } else { 0.0 };
        let ty = if raw[4].is_finite() { raw[4] as f32 } else { 0.0 };
        metrics = metrics.with_tilt(tx, ty);
        if raw[5].is_finite() {
            metrics = metrics.with_twist(raw[5] as f32);
        }
        if raw[8].is_finite() {
            metrics = metrics.with_tangential_pressure(raw[8] as f32);
        }
    }
    if raw[6].is_finite() && raw[7].is_finite() && raw[6] > 0.0 && raw[7] > 0.0 {
        metrics = metrics
            .with_contact_size(raw[6] as f32, raw[7] as f32)
            .div_contact_size(zoom);
    }
    let opt = if kind == PointerKind::Pen || !metrics.is_empty() {
        Some(metrics)
    } else {
        None
    };
    Some(PointerTelemetry { kind, id, metrics: opt }.sanitized())
}

#[cfg(test)]
#[path = "pointer_telemetry_tests.rs"]
mod tests;