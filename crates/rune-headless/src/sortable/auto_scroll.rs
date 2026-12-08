//! Pure edge auto-scroll math shared by [`crate::sortable`] and [`crate::tab_strip`].
//!
//! Callers advance auto-scroll using explicit elapsed frame time (`dt` in seconds, capped at
//! [`MAX_AUTO_SCROLL_DT`]) so movement is deterministic and free of `Instant::now` or
//! `thread_local!` state.

use std::time::Duration;

/// Default distance from a viewport edge where auto-scroll engages, in points.
pub const DEFAULT_EDGE_ZONE: f32 = 48.0;
/// Default maximum auto-scroll speed at or past the viewport edge, in points per second.
pub const DEFAULT_MAX_SPEED: f32 = 600.0;
/// Default minimum auto-scroll speed just inside the edge zone, in points per second.
pub const DEFAULT_MIN_SPEED: f32 = 60.0;
/// Default tick interval between auto-scroll drag repeats: [`Duration::ZERO`] steps on every
/// presented display frame using elapsed clock time.
pub const DEFAULT_INTERVAL: Duration = Duration::ZERO;
/// Upper bound on a single auto-scroll step's elapsed time (seconds) so a late frame never
/// teleports the scroll position.
pub const MAX_AUTO_SCROLL_DT: f32 = 0.05;

/// Configuration for edge auto-scroll during a pointer drag.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AutoScrollConfig {
    /// Distance from viewport edges (in points) where auto-scroll engages. Automatically capped at
    /// 40% of the viewport extent so the centre stays stationary.
    pub edge_zone: f32,
    /// Maximum scroll speed at or past the viewport edge, in points per second.
    pub max_speed: f32,
    /// Minimum scroll speed just inside the edge zone, in points per second.
    pub min_speed: f32,
    /// Delay between consecutive drag-repeat steps (`Duration::ZERO` = every display frame).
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
    /// Creates an [`AutoScrollConfig`] with frame-paced desktop defaults.
    pub const fn new() -> Self {
        Self {
            edge_zone: DEFAULT_EDGE_ZONE,
            max_speed: DEFAULT_MAX_SPEED,
            min_speed: DEFAULT_MIN_SPEED,
            interval: DEFAULT_INTERVAL,
        }
    }

    /// Disables edge auto-scroll completely.
    pub const fn disabled() -> Self {
        Self { edge_zone: 0.0, max_speed: 0.0, min_speed: 0.0, interval: Duration::ZERO }
    }

    /// Returns `true` when both `edge_zone` and `max_speed` are finite and strictly positive.
    pub fn is_enabled(&self) -> bool {
        self.edge_zone.is_finite()
            && self.max_speed.is_finite()
            && self.edge_zone > 0.0
            && self.max_speed > 0.0
    }
}

/// Output of a single edge auto-scroll step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoScrollStep {
    /// Next clamped scroll offset in points (`0.0..=max_scroll`).
    pub next_offset: f32,
    /// Signed scroll velocity in points per second (negative = toward start, positive = toward end).
    pub velocity: f32,
}

/// Computes one clamped edge auto-scroll step along a single axis (horizontal or vertical).
///
/// Returns `None` when auto-scroll is disabled, `viewport_extent <= 0`, `max_scroll <= 0`, `dt`
/// is non-positive/non-finite, the pointer is outside both edge bands, or the scroll offset is
/// already pinned at the limit in the requested direction.
pub fn compute_auto_scroll_axis(
    pointer: f32,
    viewport_start: f32,
    viewport_extent: f32,
    scroll_offset: f32,
    max_scroll: f32,
    dt: f32,
    config: AutoScrollConfig,
) -> Option<AutoScrollStep> {
    if !config.is_enabled()
        || !pointer.is_finite()
        || !viewport_start.is_finite()
        || !viewport_extent.is_finite()
        || !scroll_offset.is_finite()
        || !max_scroll.is_finite()
        || !dt.is_finite()
        || viewport_extent <= 0.0
        || max_scroll <= 0.0
        || dt <= 0.0
    {
        return None;
    }

    let zone = config.edge_zone.min(viewport_extent * 0.4);
    if zone <= 0.0 {
        return None;
    }

    let local = pointer - viewport_start;
    let dist_end = viewport_extent - local;
    let (dir, ratio) = if local < zone {
        (-1.0_f32, ((zone - local) / zone).clamp(0.0, 1.0))
    } else if dist_end < zone {
        (1.0_f32, ((zone - dist_end) / zone).clamp(0.0, 1.0))
    } else {
        return None;
    };

    let min_v = if config.min_speed.is_finite() { config.min_speed.max(0.0) } else { 0.0 };
    let max_v = config.max_speed.max(min_v);
    // Smooth quadratic ramp from `min_v` just inside the band to `max_v` at/past the edge.
    let speed = min_v + (max_v - min_v) * (ratio * ratio);
    let velocity = dir * speed;
    let clamped_dt = dt.min(MAX_AUTO_SCROLL_DT);
    let current = scroll_offset.clamp(0.0, max_scroll);
    let next_offset = (current + velocity * clamped_dt).clamp(0.0, max_scroll);
    if (next_offset - current).abs() <= f32::EPSILON {
        return None;
    }
    Some(AutoScrollStep { next_offset, velocity })
}

/// Vertical convenience wrapper around [`compute_auto_scroll_axis`].
pub fn compute_auto_scroll(
    pointer_y: f32,
    viewport_top: f32,
    viewport_height: f32,
    scroll_offset: f32,
    max_scroll: f32,
    dt: f32,
    config: AutoScrollConfig,
) -> Option<AutoScrollStep> {
    compute_auto_scroll_axis(
        pointer_y,
        viewport_top,
        viewport_height,
        scroll_offset,
        max_scroll,
        dt,
        config,
    )
}