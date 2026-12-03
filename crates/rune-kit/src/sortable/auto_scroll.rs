//! Edge auto-scroll math and viewport scroll tracking for [`SortableList`](super::SortableList).
//!
//! When a pointer drag approaches (or passes) an edge of the enclosing scroll viewport,
//! [`compute_auto_scroll`] (vertical) and [`compute_auto_scroll_axis`] (either axis) return the
//! next clamped scroll offset and velocity, scaling smoothly with edge proximity and stopping
//! immediately once the pointer leaves the edge band or the viewport reaches either scroll limit.
//!
//! By default [`AutoScrollConfig::interval`] is [`Duration::ZERO`], meaning each step wakes on the
//! next presented display frame (`60 Hz`, `120 Hz`, `144 Hz`, …) and advances by actual elapsed
//! frame time (`Tx::clock`), never by raw pointer event rate.

use std::time::Duration;

/// Default distance from a viewport edge where auto-scroll engages, in points.
pub const DEFAULT_EDGE_ZONE: f32 = 48.0;
/// Default maximum auto-scroll speed at or past the viewport edge, in points per second.
pub const DEFAULT_MAX_SPEED: f32 = 600.0;
/// Default minimum auto-scroll speed right inside the edge zone, in points per second.
pub const DEFAULT_MIN_SPEED: f32 = 60.0;
/// Default tick interval between auto-scroll drag repeats: [`Duration::ZERO`] steps on every
/// presented display frame (60 Hz, 120 Hz, 144 Hz, …) using elapsed clock time.
pub const DEFAULT_INTERVAL: Duration = Duration::ZERO;
/// Upper bound on a single auto-scroll step's elapsed time (seconds) when frame-paced, matching
/// the runtime's selection edge-scroll cap so a late frame never teleports the list.
pub const MAX_AUTO_SCROLL_DT: f32 = 0.05;

/// Configuration for edge auto-scroll during a pointer drag.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoScrollConfig {
    /// Distance from viewport edges (in points) where auto-scroll engages.
    /// Automatically capped at 40% of the viewport extent so the centre stays stationary.
    pub edge_zone: f32,
    /// Maximum scroll speed at or past the viewport edge, in points per second.
    pub max_speed: f32,
    /// Minimum scroll speed just inside the edge zone, in points per second.
    pub min_speed: f32,
    /// Delay between consecutive drag-repeat auto-scroll steps. [`Duration::ZERO`] (the default)
    /// wakes on every presented display frame and integrates elapsed frame time.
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
    /// Creates an [`AutoScrollConfig`] with sensible, display-frame-paced desktop defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Disables edge auto-scroll completely.
    pub fn disabled() -> Self {
        Self { edge_zone: 0.0, max_speed: 0.0, min_speed: 0.0, interval: DEFAULT_INTERVAL }
    }

    /// Sets the edge activation zone in points (negative values clamp to `0.0`).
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

    /// Sets the tick interval between auto-scroll drag repeats. Pass [`Duration::ZERO`] (the
    /// default) to advance on every presented display frame.
    pub fn interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// Steps auto-scroll on every presented display frame (`interval = Duration::ZERO`, the
    /// default), advancing by elapsed clock time.
    pub fn frame_paced(mut self) -> Self {
        self.interval = Duration::ZERO;
        self
    }
}

/// One computed auto-scroll step along an axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoScrollStep {
    /// Clamped destination scroll offset in points.
    pub next_offset: f32,
    /// Signed scroll velocity in points per second (negative = toward start, positive = toward end).
    pub velocity: f32,
    /// When the drag handler should repeat while the pointer stays in the edge zone.
    pub repeat_after: Duration,
}

/// Returns the signed auto-scroll velocity (points/second) along one axis if the pointer is inside
/// an active edge band and the viewport has room to scroll in that direction.
pub fn auto_scroll_velocity(
    config: &AutoScrollConfig,
    pointer: f32,
    viewport_start: f32,
    viewport_extent: f32,
    scroll_offset: f32,
    max_scroll: f32,
) -> Option<f32> {
    if !pointer.is_finite()
        || !viewport_start.is_finite()
        || !viewport_extent.is_finite()
        || !scroll_offset.is_finite()
        || !max_scroll.is_finite()
        || viewport_extent <= 0.0
        || max_scroll <= 0.0
        || config.max_speed <= 0.0
    {
        return None;
    }

    let zone = config.edge_zone.min(viewport_extent * 0.4).max(0.0);
    if zone <= 0.0 {
        return None;
    }

    let min_speed = config.min_speed.clamp(0.0, config.max_speed);
    let max_speed = config.max_speed;
    let dist_start = pointer - viewport_start;
    let dist_end = (viewport_start + viewport_extent) - pointer;

    if dist_start < zone && scroll_offset > 0.0 {
        let t = ((zone - dist_start) / zone).clamp(0.0, 1.0);
        Some(-(min_speed + (max_speed - min_speed) * t * t))
    } else if dist_end < zone && scroll_offset < max_scroll {
        let t = ((zone - dist_end) / zone).clamp(0.0, 1.0);
        Some(min_speed + (max_speed - min_speed) * t * t)
    } else {
        None
    }
}

/// Returns `true` when the pointer is inside an edge band along this axis and the viewport still
/// has room to scroll in that direction.
pub fn can_auto_scroll_axis(
    config: &AutoScrollConfig,
    pointer: f32,
    viewport_start: f32,
    viewport_extent: f32,
    scroll_offset: f32,
    max_scroll: f32,
) -> bool {
    auto_scroll_velocity(config, pointer, viewport_start, viewport_extent, scroll_offset, max_scroll)
        .is_some()
}

/// Returns `true` when `pointer_y` is inside the vertical edge band of `viewport_rect` and the
/// viewport still has vertical room to scroll in that direction.
pub fn can_auto_scroll(
    config: &AutoScrollConfig,
    pointer_y: f32,
    viewport_rect: [f32; 4],
    scroll_offset: f32,
    max_scroll: f32,
) -> bool {
    can_auto_scroll_axis(
        config,
        pointer_y,
        viewport_rect[1],
        viewport_rect[3],
        scroll_offset,
        max_scroll,
    )
}

/// Computes an auto-scroll step along a single axis spanning `viewport_start..viewport_start +
/// viewport_extent`, currently scrolled to `scroll_offset` out of `max_scroll`, advancing by
/// `dt_secs`.
///
/// Returns `None` when `dt_secs <= 0.0`, auto-scroll is disabled, the pointer is in the centre
/// dead zone, or the viewport is already at the scroll bound in the requested direction.
pub fn compute_auto_scroll_axis(
    config: &AutoScrollConfig,
    pointer: f32,
    viewport_start: f32,
    viewport_extent: f32,
    scroll_offset: f32,
    max_scroll: f32,
    dt_secs: f32,
) -> Option<AutoScrollStep> {
    if !dt_secs.is_finite() || dt_secs <= 0.0 {
        return None;
    }
    let velocity = auto_scroll_velocity(
        config,
        pointer,
        viewport_start,
        viewport_extent,
        scroll_offset,
        max_scroll,
    )?;

    let next_offset = (scroll_offset + velocity * dt_secs).clamp(0.0, max_scroll);
    if (next_offset - scroll_offset).abs() <= f32::EPSILON {
        return None;
    }

    Some(AutoScrollStep { next_offset, velocity, repeat_after: config.interval })
}

/// Computes the vertical auto-scroll step for a pointer at `pointer_y` (window points) relative to
/// a scroll viewport at `viewport_rect` (`[x, y, w, h]` in window points), currently scrolled to
/// `scroll_offset` out of `max_scroll`, advancing by `dt_secs`.
///
/// Returns `None` when `dt_secs <= 0.0`, auto-scroll is disabled, the pointer is in the centre
/// dead zone, or the viewport is already at the limit in the requested direction.
pub fn compute_auto_scroll(
    config: &AutoScrollConfig,
    pointer_y: f32,
    viewport_rect: [f32; 4],
    scroll_offset: f32,
    max_scroll: f32,
    dt_secs: f32,
) -> Option<AutoScrollStep> {
    compute_auto_scroll_axis(
        config,
        pointer_y,
        viewport_rect[1],
        viewport_rect[3],
        scroll_offset,
        max_scroll,
        dt_secs,
    )
}