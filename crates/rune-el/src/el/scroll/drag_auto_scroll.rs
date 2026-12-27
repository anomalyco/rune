//! Edge auto-scroll configuration ([`DragAutoScroll`]) for scroll viewports during drags.

#[cfg(doc)]
use super::super::El;

/// Configuration for edge auto-scroll of a scroll viewport during an in-app or external drag
/// ([`El::scroll_drag_auto_scroll`]).
///
/// By default every scroll viewport ([`El::scroll`], [`El::scroll_x`], [`El::scroll_xy`])
/// auto-scrolls while an active in-app payload drag ([`El::on_drag_payload`] /
/// [`El::drag_payload`]) or an external OS drag (files, text, handles, or MIME offers) holds the
/// pointer inside its edge band:
///
/// - **Edge zone**: `min(edge_zone, extent * max_zone_fraction)` points along each scroll axis
///   (default `48.0` points, capped at `1/3` of the viewport's visible extent so the center stays
///   stationary).
/// - **Speed curve**: `min_speed + (max_speed - min_speed) * (depth / zone)^2` points per second
///   (default `0.0` min speed, `900.0` points/second max speed), reaching full `max_speed` at or
///   past the edge.
/// - **Held `on_drag` presses**: off by default so sliders, scrubbers, and custom drag controls
///   are unaffected; opt in per viewport with [`DragAutoScroll::on_pointer_drag`].
///
/// Pass [`DragAutoScroll::disabled`] to [`El::scroll_drag_auto_scroll`] to turn edge auto-scroll
/// off on a specific viewport, or call [`DragAutoScroll::speed`] directly from custom drag logic
/// to share the exact same edge-zone and quadratic ramp curve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DragAutoScroll {
    edge_zone: f32,
    max_speed: f32,
    min_speed: f32,
    max_zone_fraction: f32,
    on_pointer_drag: bool,
}

#[inline]
fn clamp_non_neg_finite(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

macro_rules! drag_auto_scroll_getters {
    ($( $(#[$m:meta])* $f:ident : $T:ty => $field:ident; )*) => {
        $(
            $(#[$m])*
            #[inline]
            pub const fn $f(&self) -> $T {
                self.$field
            }
        )*
    };
}

impl DragAutoScroll {
    /// Default distance from a viewport's edge where drag auto-scroll engages, in points.
    pub const DEFAULT_EDGE_ZONE: f32 = 48.0;
    /// Default maximum auto-scroll speed at or past the viewport edge, in points per second.
    pub const DEFAULT_MAX_SPEED: f32 = 900.0;
    /// Default cap on each edge zone as a fraction of the viewport's visible extent (`1/3`).
    pub const DEFAULT_MAX_ZONE_FRACTION: f32 = 1.0 / 3.0;

    /// Creates a drag auto-scroll configuration with the given `edge_zone` (points) and
    /// `max_speed` (points per second). Non-finite or negative values clamp to `0.0`.
    pub fn new(edge_zone: f32, max_speed: f32) -> Self {
        Self {
            edge_zone: clamp_non_neg_finite(edge_zone),
            max_speed: clamp_non_neg_finite(max_speed),
            min_speed: 0.0,
            max_zone_fraction: Self::DEFAULT_MAX_ZONE_FRACTION,
            on_pointer_drag: false,
        }
    }

    /// Disables drag edge auto-scroll on the scroll viewport.
    pub const fn disabled() -> Self {
        Self {
            edge_zone: 0.0,
            max_speed: 0.0,
            min_speed: 0.0,
            max_zone_fraction: 0.0,
            on_pointer_drag: false,
        }
    }

    /// Sets the edge activation zone width in points (non-finite or negative values clamp to `0.0`).
    pub fn edge_zone(mut self, points: f32) -> Self {
        self.edge_zone = clamp_non_neg_finite(points);
        self
    }

    /// Sets the maximum scroll speed at or past the viewport edge, in points per second.
    pub fn max_speed(mut self, points_per_sec: f32) -> Self {
        self.max_speed = clamp_non_neg_finite(points_per_sec);
        if self.min_speed > self.max_speed {
            self.min_speed = self.max_speed;
        }
        self
    }

    /// Sets the minimum scroll speed right inside the edge zone, in points per second (clamped to
    /// `[0.0, max_speed]`).
    pub fn min_speed(mut self, points_per_sec: f32) -> Self {
        self.min_speed = clamp_non_neg_finite(points_per_sec).min(self.max_speed);
        self
    }

    /// Caps each edge zone to at most `fraction` of the viewport's visible extent along that axis
    /// (clamped to `[0.0, 0.5]`; default `1/3`).
    pub fn max_zone_fraction(mut self, fraction: f32) -> Self {
        self.max_zone_fraction = if fraction.is_finite() {
            fraction.clamp(0.0, 0.5)
        } else {
            0.0
        };
        self
    }

    /// Also auto-scrolls this viewport while any [`El::on_drag`] pointer press is held inside its
    /// edge zone (off by default).
    pub const fn on_pointer_drag(mut self, enabled: bool) -> Self {
        self.on_pointer_drag = enabled;
        self
    }

    /// Whether edge auto-scroll is enabled (positive edge zone, speed, and zone fraction).
    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.edge_zone > 0.0 && self.max_speed > 0.0 && self.max_zone_fraction > 0.0
    }

    drag_auto_scroll_getters! {
        /// Whether held [`El::on_drag`] presses may also drive edge auto-scroll on this viewport.
        allows_pointer_drag: bool => on_pointer_drag;
        /// Configured edge activation zone width in points.
        edge_zone_points: f32 => edge_zone;
        /// Configured maximum scroll speed in points per second.
        max_speed_points: f32 => max_speed;
        /// Configured minimum scroll speed in points per second.
        min_speed_points: f32 => min_speed;
        /// Configured maximum fraction of the viewport extent each edge zone may occupy.
        max_zone_fraction_value: f32 => max_zone_fraction;
    }

    /// Computes the signed auto-scroll speed (points per second) along one axis for a pointer at
    /// `pointer` relative to visible viewport edges `edge_start..edge_end`.
    ///
    /// Negative speeds scroll toward `edge_start` (up / left); positive speeds scroll toward
    /// `edge_end` (down / right). Returns `0.0` when disabled, invalid, or in the stationary
    /// center dead zone.
    pub fn speed(&self, pointer: f32, edge_start: f32, edge_end: f32) -> f32 {
        if !self.is_enabled()
            || !pointer.is_finite()
            || !edge_start.is_finite()
            || !edge_end.is_finite()
        {
            return 0.0;
        }
        let extent = edge_end - edge_start;
        if extent <= 0.0 {
            return 0.0;
        }
        let zone = self.edge_zone.min(extent * self.max_zone_fraction);
        if zone <= 0.0 {
            return 0.0;
        }
        let min_speed = self.min_speed.clamp(0.0, self.max_speed);
        let max_speed = self.max_speed;
        if pointer < edge_start + zone {
            let t = ((edge_start + zone - pointer) / zone).clamp(0.0, 1.0);
            -(min_speed + (max_speed - min_speed) * t * t)
        } else if pointer > edge_end - zone {
            let t = ((pointer - (edge_end - zone)) / zone).clamp(0.0, 1.0);
            min_speed + (max_speed - min_speed) * t * t
        } else {
            0.0
        }
    }
}

impl Default for DragAutoScroll {
    fn default() -> Self {
        Self {
            edge_zone: Self::DEFAULT_EDGE_ZONE,
            max_speed: Self::DEFAULT_MAX_SPEED,
            min_speed: 0.0,
            max_zone_fraction: Self::DEFAULT_MAX_ZONE_FRACTION,
            on_pointer_drag: false,
        }
    }
}
