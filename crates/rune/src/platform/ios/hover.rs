//! Pure iPadOS hover-gesture state mapping, Apple Pencil vs trackpad/mouse telemetry conversion,
//! zoom coordinate scaling helpers, and `Cursor` -> `UIPointerInteraction` style resolution.
//!
//! Compiled on every target so host unit tests verify `UIHoverGestureRecognizer` transitions,
//! Pencil altitude/azimuth/roll conversion, zoom scaling, and `UIPointerShape` geometry without a
//! device or simulator.

use crate::el::{Cursor, PointerKind, PointerMetrics, PointerTelemetry};
use crate::runtime::PointerTarget;

/// `UIGestureRecognizerStatePossible` (0).
#[cfg(test)]
pub(crate) const UI_GESTURE_STATE_POSSIBLE: isize = 0;
/// `UIGestureRecognizerStateBegan` (1).
pub(crate) const UI_GESTURE_STATE_BEGAN: isize = 1;
/// `UIGestureRecognizerStateChanged` (2).
pub(crate) const UI_GESTURE_STATE_CHANGED: isize = 2;
/// `UIGestureRecognizerStateEnded` (3).
pub(crate) const UI_GESTURE_STATE_ENDED: isize = 3;
/// `UIGestureRecognizerStateCancelled` (4).
pub(crate) const UI_GESTURE_STATE_CANCELLED: isize = 4;
/// `UIGestureRecognizerStateFailed` (5).
#[cfg(test)]
pub(crate) const UI_GESTURE_STATE_FAILED: isize = 5;

/// Default preferred vertical I-beam height in UIKit points when text line height is unavailable.
pub(crate) const DEFAULT_BEAM_LENGTH: f32 = 20.0;
/// Minimum clamped vertical I-beam height in UIKit points.
pub(crate) const MIN_BEAM_LENGTH: f32 = 12.0;
/// Maximum clamped vertical I-beam height in UIKit points.
pub(crate) const MAX_BEAM_LENGTH: f32 = 44.0;
/// Fallback rounded-rect side length in UIKit points for `Cursor::Pointer` when element bounds
/// are unavailable or degenerate.
pub(crate) const FALLBACK_POINTER_RECT_SIZE: f32 = 24.0;
/// Fallback corner radius in UIKit points for `Cursor::Pointer` when element bounds are
/// unavailable or degenerate.
pub(crate) const FALLBACK_POINTER_RADIUS: f32 = 8.0;

/// Action decoded from a `UIHoverGestureRecognizer.state` transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HoverGestureAction {
    /// `Began` or `Changed` — hovering pointer entered or moved over the view.
    Move,
    /// `Ended` or `Cancelled` — hovering pointer left the view or was interrupted.
    Leave,
}

/// Maps UIKit's `UIGestureRecognizerState` raw integer for `UIHoverGestureRecognizer` to a
/// [`HoverGestureAction`]. `Possible`, `Failed`, and unknown states return `None`.
#[inline]
pub(crate) fn gesture_action_from_raw(raw_state: isize) -> Option<HoverGestureAction> {
    match raw_state {
        UI_GESTURE_STATE_BEGAN | UI_GESTURE_STATE_CHANGED => Some(HoverGestureAction::Move),
        UI_GESTURE_STATE_ENDED | UI_GESTURE_STATE_CANCELLED => Some(HoverGestureAction::Leave),
        _ => None,
    }
}

/// Raw telemetry read from one `UIHoverGestureRecognizer` callback on the UIKit main thread.
///
/// Optional fields are `None` on iOS/iPadOS versions whose recognizer does not respond to the
/// corresponding selector (`zOffset` iOS 16.1+, `altitudeAngle` / `azimuthAngleInView:` iOS 16.4+,
/// `rollAngle` iOS 17.5+).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct RawUiHoverTelemetry {
    /// Stable pointer identifier derived from the recognizer address (`0` when unspecified).
    pub id: u64,
    /// `UIHoverGestureRecognizer.zOffset` (`0.0` for trackpad/mouse; `> 0.0` for hovering Pencil).
    pub z_offset: Option<f64>,
    /// `UIHoverGestureRecognizer.altitudeAngle` in radians (`0.0` when unsupported / mouse).
    pub altitude_rad: Option<f64>,
    /// `-[UIHoverGestureRecognizer azimuthAngleInView:]` in radians.
    pub azimuth_rad: Option<f64>,
    /// `UIHoverGestureRecognizer.rollAngle` in radians (Apple Pencil Pro, iOS 17.5+).
    pub roll_rad: Option<f64>,
}

/// Classifies a `UIHoverGestureRecognizer` sample as Apple Pencil (`PointerKind::Pen`) or
/// trackpad / mouse (`PointerKind::Mouse`).
///
/// Per UIKit's `UIHoverGestureRecognizer` contract, pointing devices that do not support hover
/// height, altitude, or barrel roll (trackpads and mice) report `0.0` for those properties (or
/// lack the selectors on older iPadOS). Apple Pencil hover reports positive `zOffset`, positive
/// `altitudeAngle`, or non-zero `rollAngle`.
#[inline]
pub(crate) fn hover_kind_from_raw(raw: RawUiHoverTelemetry) -> PointerKind {
    let has_z = raw.z_offset.is_some_and(|z| z.is_finite() && z > 0.0);
    let has_alt = raw.altitude_rad.is_some_and(|a| a.is_finite() && a > 0.0);
    let has_roll = raw.roll_rad.is_some_and(|r| r.is_finite() && r != 0.0);
    if has_z || has_alt || has_roll {
        PointerKind::Pen
    } else {
        PointerKind::Mouse
    }
}

/// Converts a raw `UIHoverGestureRecognizer` snapshot into sanitized [`PointerTelemetry`].
///
/// - Trackpad / mouse hover yields `PointerKind::Mouse` with `metrics: None`.
/// - Apple Pencil hover yields `PointerKind::Pen` with W3C `(tilt_x, tilt_y)` computed from
///   `altitudeAngle` + `azimuthAngleInView:` and `twist` from `rollAngle` when available.
pub(crate) fn raw_hover_to_pointer(raw: RawUiHoverTelemetry) -> PointerTelemetry {
    let kind = hover_kind_from_raw(raw);
    if kind == PointerKind::Mouse {
        return PointerTelemetry::mouse_with_id(raw.id);
    }
    let mut metrics = PointerMetrics::new();
    if let (Some(alt), Some(az)) = (raw.altitude_rad, raw.azimuth_rad)
        && alt.is_finite()
        && az.is_finite()
    {
        let (tx, ty) = crate::el::altitude_azimuth_to_tilt(alt as f32, az as f32);
        metrics = metrics.with_tilt(tx, ty);
    }
    if let Some(roll) = raw.roll_rad
        && roll.is_finite()
    {
        metrics = metrics.with_twist((roll as f32).to_degrees());
    }
    PointerTelemetry {
        kind: PointerKind::Pen,
        id: raw.id,
        metrics: Some(metrics),
    }
    .sanitized()
}

/// Converts a logical UIKit window point `(x, y)` into a logical Rune view point by dividing by
/// `zoom`, matching `RuntimeCore::map_window_point`. Returns `None`
/// for non-finite coordinates or non-positive/non-finite zoom values.
#[inline]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn scale_window_point_by_zoom(x: f32, y: f32, zoom: f32) -> Option<(f32, f32)> {
    if !x.is_finite() || !y.is_finite() || !zoom.is_finite() || zoom <= 0.0 {
        return None;
    }
    let (vx, vy) = (x / zoom, y / zoom);
    (vx.is_finite() && vy.is_finite()).then_some((vx, vy))
}

/// Scales a logical Rune view rect `[x, y, w, h]` and corner radius into UIKit window points by
/// multiplying by `zoom`, clamping corner radius to half the shortest edge.
#[inline]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn scale_view_rect_by_zoom(
    rect: [f32; 4],
    corner_radius: f32,
    zoom: f32,
) -> Option<([f32; 4], f32)> {
    if !zoom.is_finite() || zoom <= 0.0 || !rect.iter().all(|v| v.is_finite()) {
        return None;
    }
    let w = rect[2] * zoom;
    let h = rect[3] * zoom;
    if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()) {
        return None;
    }
    let out_rect = [rect[0] * zoom, rect[1] * zoom, w, h];
    let raw_r = if corner_radius.is_finite() && corner_radius > 0.0 {
        corner_radius * zoom
    } else {
        0.0
    };
    Some((out_rect, raw_r.min(w.min(h) * 0.5)))
}

/// UIKit `UIPointerInteraction` style resolved from a Rune [`Cursor`] and hovered element bounds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PointerStyleKind {
    /// System default pointer (`nil` from `UIPointerInteractionDelegate`).
    SystemDefault,
    /// Vertical I-beam (`UIPointerShape.beamWithPreferredLength:axis:`) for `Cursor::Text`.
    Beam {
        preferred_length: f32,
    },
    /// Rounded-rect pointer shape (`UIPointerShape.shapeWithRoundedRect:cornerRadius:`) for
    /// `Cursor::Pointer`.
    RoundedRect {
        rect: [f32; 4],
        corner_radius: f32,
    },
    /// Hidden system pointer (`UIPointerStyle.hiddenPointerStyle`) for `Cursor::Hidden`.
    Hidden,
}

/// Maps a hovered [`PointerTarget`] and UIKit window `location` to its [`PointerStyleKind`].
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) fn pointer_style_for_target(
    target: PointerTarget,
    location: (f32, f32),
) -> PointerStyleKind {
    match target.cursor {
        Cursor::Text => {
            let preferred_length = target
                .beam_length
                .filter(|v| v.is_finite() && *v > 0.0)
                .map_or(DEFAULT_BEAM_LENGTH, |v| {
                    v.clamp(MIN_BEAM_LENGTH, MAX_BEAM_LENGTH)
                });
            PointerStyleKind::Beam { preferred_length }
        }
        Cursor::Pointer => {
            let (rect, corner_radius) =
                sanitize_pointer_rect(target.rect, target.corner_radius, location);
            PointerStyleKind::RoundedRect {
                rect,
                corner_radius,
            }
        }
        Cursor::Hidden => PointerStyleKind::Hidden,
        _ => PointerStyleKind::SystemDefault,
    }
}

/// Sanitizes an element's `[x, y, w, h]` UIKit window rect and corner radius for
/// `UIPointerShape.shapeWithRoundedRect:cornerRadius:`, falling back to a centered rounded rect
/// around `location` when element bounds are absent or degenerate.
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) fn sanitize_pointer_rect(
    rect: Option<[f32; 4]>,
    corner_radius: f32,
    location: (f32, f32),
) -> ([f32; 4], f32) {
    if let Some([x, y, w, h]) = rect
        && x.is_finite()
        && y.is_finite()
        && w.is_finite()
        && h.is_finite()
        && w >= 1.0
        && h >= 1.0
    {
        let max_r = w.min(h) * 0.5;
        let r = if corner_radius.is_finite() && corner_radius > 0.0 {
            corner_radius.min(max_r)
        } else {
            0.0
        };
        return ([x, y, w, h], r);
    }
    let lx = if location.0.is_finite() { location.0 } else { 0.0 };
    let ly = if location.1.is_finite() { location.1 } else { 0.0 };
    let half = FALLBACK_POINTER_RECT_SIZE * 0.5;
    (
        [
            lx - half,
            ly - half,
            FALLBACK_POINTER_RECT_SIZE,
            FALLBACK_POINTER_RECT_SIZE,
        ],
        FALLBACK_POINTER_RADIUS,
    )
}

/// Resolves the `UIPointerRegion` bounding rect in UIKit window points for `target` at
/// `location`, or `None` when the interaction should return `nil` (system default cursor).
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) fn pointer_region_rect(
    target: PointerTarget,
    location: (f32, f32),
) -> Option<[f32; 4]> {
    match pointer_style_for_target(target, location) {
        PointerStyleKind::SystemDefault => None,
        PointerStyleKind::RoundedRect { rect, .. } => Some(rect),
        PointerStyleKind::Beam { .. } | PointerStyleKind::Hidden => {
            if let Some([x, y, w, h]) = target.rect
                && x.is_finite()
                && y.is_finite()
                && w.is_finite()
                && h.is_finite()
                && w >= 1.0
                && h >= 1.0
            {
                Some([x, y, w, h])
            } else {
                let lx = if location.0.is_finite() { location.0 } else { 0.0 };
                let ly = if location.1.is_finite() { location.1 } else { 0.0 };
                Some([lx - 1.0, ly - 1.0, 2.0, 2.0])
            }
        }
    }
}

/// Returns `true` when `next` differs meaningfully from `prev` and `UIPointerInteraction` should
/// be invalidated so UIKit refreshes its region and cursor style.
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) fn pointer_target_changed(prev: &PointerTarget, next: &PointerTarget) -> bool {
    if prev.cursor != next.cursor || prev.target_id != next.target_id {
        return true;
    }
    match (prev.rect, next.rect) {
        (Some(a), Some(b)) => {
            if (a[0] - b[0]).abs() > 0.5
                || (a[1] - b[1]).abs() > 0.5
                || (a[2] - b[2]).abs() > 0.5
                || (a[3] - b[3]).abs() > 0.5
            {
                return true;
            }
        }
        (None, None) => {}
        _ => return true,
    }
    if (prev.corner_radius - next.corner_radius).abs() > 0.25 {
        return true;
    }
    if next.cursor == Cursor::Text {
        match (prev.beam_length, next.beam_length) {
            (Some(a), Some(b)) if (a - b).abs() > 0.5 => return true,
            (Some(_), None) | (None, Some(_)) => return true,
            _ => {}
        }
    }
    false
}

/// Number of recent `UIPointerRegion` entries retained so interleaved or delayed
/// `pointerInteraction:styleForRegion:` callbacks resolve the exact target for their region.
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) const POINTER_REGION_RING_CAPACITY: usize = 16;

#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
const POINTER_REGION_ID_PREFIX: &str = "rune:ptr:";

#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq)]
struct PointerRegionEntry {
    id: u64,
    target: PointerTarget,
    location: (f32, f32),
}

/// Fixed-capacity ring associating each unique monotonic `UIPointerRegion` identifier with its
/// exact [`PointerTarget`] and window location.
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
#[derive(Clone, Debug)]
pub(crate) struct PointerRegionRing {
    next_id: u64,
    write_idx: usize,
    entries: [Option<PointerRegionEntry>; POINTER_REGION_RING_CAPACITY],
}

impl Default for PointerRegionRing {
    fn default() -> Self {
        Self {
            next_id: 1,
            write_idx: 0,
            entries: [None; POINTER_REGION_RING_CAPACITY],
        }
    }
}

#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
impl PointerRegionRing {
    /// Records `(target, location)` under a fresh monotonic non-zero identifier, evicting the
    /// oldest entry once the ring reaches capacity.
    pub(crate) fn record(&mut self, target: PointerTarget, location: (f32, f32)) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }
        self.entries[self.write_idx] = Some(PointerRegionEntry {
            id,
            target,
            location,
        });
        self.write_idx = (self.write_idx + 1) % POINTER_REGION_RING_CAPACITY;
        id
    }

    /// Resolves the exact `(PointerTarget, location)` recorded for `id`, or `None` when `id` is
    /// zero, unknown, or evicted from the ring.
    pub(crate) fn lookup(&self, id: u64) -> Option<(PointerTarget, (f32, f32))> {
        if id == 0 {
            return None;
        }
        self.entries
            .iter()
            .flatten()
            .find(|entry| entry.id == id)
            .map(|entry| (entry.target, entry.location))
    }
}

/// Formats a monotonic region identifier for `UIPointerRegion.identifier`.
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) fn format_region_identifier(id: u64) -> String {
    format!("{POINTER_REGION_ID_PREFIX}{id}")
}

/// Parses a `UIPointerRegion.identifier` string produced by [`format_region_identifier`].
#[cfg_attr(not(any(test, target_os = "ios")), allow(dead_code))]
pub(crate) fn parse_region_identifier(raw: &str) -> Option<u64> {
    let id = raw.strip_prefix(POINTER_REGION_ID_PREFIX)?.parse::<u64>().ok()?;
    (id != 0).then_some(id)
}