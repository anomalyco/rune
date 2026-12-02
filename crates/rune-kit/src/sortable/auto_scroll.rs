//! Edge auto-scroll math and viewport scroll tracking for [`SortableList`](super::SortableList).
//!
//! When a pointer drag approaches (or passes) the top or bottom edge of the enclosing scroll
//! viewport, [`compute_auto_scroll`] returns the next clamped scroll offset and velocity, scaling
//! smoothly with edge proximity and stopping immediately once the pointer leaves the edge band or
//! the viewport reaches either scroll limit.

use std::time::Duration;

/// Default distance from a viewport's top or bottom edge where auto-scroll engages, in points.
pub const DEFAULT_EDGE_ZONE: f32 = 48.0;
/// Default maximum auto-scroll speed at or past the viewport edge, in points per second.
pub const DEFAULT_MAX_SPEED: f32 = 600.0;
/// Default minimum auto-scroll speed right inside the edge zone, in points per second.
pub const DEFAULT_MIN_SPEED: f32 = 60.0;
/// Default tick interval between auto-scroll drag repeats (`60 Hz).
pub const DEFAULT_INTERVAL: Duration = Duration::from_micros(16_667);

/// Configuration for edge auto-scroll during a pointer drag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoScrollConfig {
    /// Distance from the top and bottom viewport edges (in points) where auto-scroll engages.
    /// Automatically capped at 40% of the viewport height so the centre stays stationary.
    pub edge_zone: f32,
    /// Maximum scroll speed at or past the viewport edge, in points per second.
    pub max_speed: f32,
    /// Minimum scroll speed just inside the edge zone, in points per second.
    pub min_speed: f32,
    /// Delay between consecutive drag-repeat auto-scroll steps.
    pub interval: Duration,
}

impl Default for AutoScrollConfig {
    fn default() -> Self {
        Self {
            edge_zone: DEFAULT_EDGE_ZONE,
            max_speed: DEFAULT_MAX_SPEED,
            min_speed: DEFAULT_MIN_SPEED,
            interval: DEFAULT_INTERVAL,
        }
    }
}

impl AutoScrollConfig {
    /// Creates an [`AutoScrollConfig`] with sensible desktop defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Disables edge auto-scroll completely.
    pub fn disabled() -> Self {
        Self { edge_zone: 0.0, max_speed: 0.0, min_speed: 0.0, interval: DEFAULT_INTERVAL }
    }

    /// Sets the top/bottom edge activation zone in points (negative values clamp to `0.0`).
    pub fn edge_zone(mut self, points: f32) -> Self {
        self.edge_zone = if points.is_finite() { points.max(0.0) } else { 0.0 };
        self
    }

    /// Sets the maximum scroll speed in points per second (negative values clamp to `0.0`).
    pub fn max_speed(mut self, points_per_sec: f32) -> Self {
        self.max_speed = if points_per_sec.is_finite() { points_per_sec.max(0.0) } else { 0.0 };
        if self.min_speed > self.max_speed {
            self.min_speed = self.max_speed;
        }
        self
    }

    /// Sets the minimum scroll speed just inside the edge zone in points per second.
    pub fn min_speed(mut self, points_per_sec: f32) -> Self {
        let clamped = if points_per_sec.is_finite() { points_per_sec.max(0.0) } else { 0.0 };
        self.min_speed = clamped.min(self.max_speed);
        self
    }

    /// Sets the tick interval between auto-scroll drag repeats (clamped to at least 1 ms).
    pub fn interval(mut self, interval: Duration) -> Self {
        self.interval = interval.max(Duration::from_millis(1));
        self
    }
}

/// One computed auto-scroll step along the vertical axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoScrollStep {
    /// Clamped destination vertical scroll offset in points.
    pub next_offset: f32,
    /// Signed scroll velocity in points per second (negative = up, positive = down).
    pub velocity: f32,
    /// When the drag handler should repeat while the pointer stays in the edge zone.
    pub repeat_after: Duration,
}

/// Computes the vertical auto-scroll step for a pointer at `pointer_y` (window points) relative to
/// a scroll viewport at `viewport_rect` (`[x, y, w, h]` in window points), currently scrolled to
/// `scroll_offset` out of `max_scroll`, advancing by `dt_secs`.
///
/// Returns `None` when auto-scroll is disabled, the pointer is in the centre dead zone, or the
/// viewport is already at the limit in the requested direction.
pub fn compute_auto_scroll(
    config: &AutoScrollConfig,
    pointer_y: f32,
    viewport_rect: [f32; 4],
    scroll_offset: f32,
    max_scroll: f32,
    dt_secs: f32,
) -> Option<AutoScrollStep> {
    let [_vx, vy, _vw, vh] = viewport_rect;
    if !pointer_y.is_finite()
        || !vy.is_finite()
        || !vh.is_finite()
        || !scroll_offset.is_finite()
        || !max_scroll.is_finite()
        || !dt_secs.is_finite()
        || vh <= 0.0
        || max_scroll <= 0.0
        || dt_secs <= 0.0
        || config.max_speed <= 0.0
    {
        return None;
    }

    let zone = config.edge_zone.min(vh * 0.4).max(0.0);
    if zone <= 0.0 {
        return None;
    }

    let min_speed = config.min_speed.clamp(0.0, config.max_speed);
    let max_speed = config.max_speed;
    let dist_top = pointer_y - vy;
    let dist_bottom = (vy + vh) - pointer_y;

    let velocity = if dist_top < zone && scroll_offset > 0.0 {
        let t = ((zone - dist_top) / zone).clamp(0.0, 1.0);
        -(min_speed + (max_speed - min_speed) * t * t)
    } else if dist_bottom < zone && scroll_offset < max_scroll {
        let t = ((zone - dist_bottom) / zone).clamp(0.0, 1.0);
        min_speed + (max_speed - min_speed) * t * t
    } else {
        return None;
    };

    let next_offset = (scroll_offset + velocity * dt_secs).clamp(0.0, max_scroll);
    if (next_offset - scroll_offset).abs() <= f32::EPSILON {
        return None;
    }

    Some(AutoScrollStep { next_offset, velocity, repeat_after: config.interval })
}
