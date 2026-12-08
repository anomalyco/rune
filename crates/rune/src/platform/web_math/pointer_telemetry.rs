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