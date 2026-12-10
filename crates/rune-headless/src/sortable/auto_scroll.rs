//! Pure edge auto-scroll math shared by [`crate::sortable`], [`crate::tab_strip`], and
//! `rune_kit::sortable`.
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
        Self::new()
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
        Self {
            edge_zone: 0.0,
            max_speed: 0.0,
            min_speed: 0.0,
            interval: DEFAULT_INTERVAL,
        }
    }

    /// Sets the edge activation zone in points (non-finite or negative values clamp to `0.0`).
    pub const fn edge_zone(mut self, points: f32) -> Self {
        self.edge_zone = if points.is_finite() && points > 0.0 {
            points
        } else {
            0.0
        };
        self
    }

    /// Sets the maximum scroll speed in points per second (non-finite or negative values clamp to
    /// `0.0`).
    pub const fn max_speed(mut self, points_per_sec: f32) -> Self {
        self.max_speed = if points_per_sec.is_finite() && points_per_sec > 0.0 {
            points_per_sec
        } else {
            0.0
        };
        if self.min_speed > self.max_speed {
            self.min_speed = self.max_speed;
        }
        self
    }

    /// Sets the minimum scroll speed just inside the edge zone in points per second.
    pub const fn min_speed(mut self, points_per_sec: f32) -> Self {
        let clamped = if points_per_sec.is_finite() && points_per_sec > 0.0 {
            points_per_sec
        } else {
            0.0
        };
        self.min_speed = if clamped > self.max_speed {
            self.max_speed
        } else {
            clamped
        };
        self
    }

    /// Sets the tick interval between auto-scroll drag repeats. Pass [`Duration::ZERO`] (the
    /// default) to advance on every presented display frame.
    pub const fn interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// Steps auto-scroll on every presented display frame (`interval = Duration::ZERO`).
    pub const fn frame_paced(mut self) -> Self {
        self.interval = Duration::ZERO;
        self
    }

    /// Returns `true` when both `edge_zone` and `max_speed` are finite and strictly positive.
    pub fn is_enabled(&self) -> bool {
        self.edge_zone.is_finite()
            && self.max_speed.is_finite()
            && self.edge_zone > 0.0
            && self.max_speed > 0.0
    }

    /// Returns the signed auto-scroll velocity (points/second) along one axis if the pointer sits
    /// inside an active edge band and the viewport has room to scroll in that direction.
    pub fn velocity(
        &self,
        pointer: f32,
        viewport_start: f32,
        viewport_extent: f32,
        scroll_offset: f32,
        max_scroll: f32,
    ) -> Option<f32> {
        if !self.is_enabled()
            || !pointer.is_finite()
            || !viewport_start.is_finite()
            || !viewport_extent.is_finite()
            || !scroll_offset.is_finite()
            || !max_scroll.is_finite()
            || viewport_extent <= 0.0
            || max_scroll <= 0.0
        {
            return None;
        }
        let zone = self.edge_zone.min(viewport_extent * 0.4).max(0.0);
        if zone <= 0.0 {
            return None;
        }
        let velocity = rune::DragAutoScroll::new(zone, self.max_speed)
            .min_speed(self.min_speed)
            .max_zone_fraction(1.0)
            .speed(pointer, viewport_start, viewport_start + viewport_extent);
        if velocity < 0.0 {
            (scroll_offset > 0.0).then_some(velocity)
        } else if velocity > 0.0 {
            (scroll_offset < max_scroll).then_some(velocity)
        } else {
            None
        }
    }

    /// Returns `true` when the pointer is inside an edge band along this axis and the viewport has
    /// room to scroll in that direction.
    pub fn can_scroll_axis(
        &self,
        pointer: f32,
        viewport_start: f32,
        viewport_extent: f32,
        scroll_offset: f32,
        max_scroll: f32,
    ) -> bool {
        self.velocity(
            pointer,
            viewport_start,
            viewport_extent,
            scroll_offset,
            max_scroll,
        )
        .is_some()
    }

    /// Returns `true` when `pointer_y` is inside the vertical edge band of `viewport_rect` and the
    /// viewport has vertical room to scroll in that direction.
    pub fn can_scroll(
        &self,
        pointer_y: f32,
        viewport_rect: [f32; 4],
        scroll_offset: f32,
        max_scroll: f32,
    ) -> bool {
        self.can_scroll_axis(
            pointer_y,
            viewport_rect[1],
            viewport_rect[3],
            scroll_offset,
            max_scroll,
        )
    }

    /// Computes one unclamped-`dt` auto-scroll step along a single axis.
    pub fn step_axis(
        &self,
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
        let velocity = self.velocity(
            pointer,
            viewport_start,
            viewport_extent,
            scroll_offset,
            max_scroll,
        )?;
        let current = scroll_offset.clamp(0.0, max_scroll);
        let next_offset = (current + velocity * dt_secs).clamp(0.0, max_scroll);
        if (next_offset - current).abs() <= f32::EPSILON {
            return None;
        }
        Some(AutoScrollStep {
            next_offset,
            velocity,
            repeat_after: self.interval,
        })
    }

    /// Computes one vertical auto-scroll step against `viewport_rect` (`[x, y, w, h]`).
    pub fn step_vertical(
        &self,
        pointer_y: f32,
        viewport_rect: [f32; 4],
        scroll_offset: f32,
        max_scroll: f32,
        dt_secs: f32,
    ) -> Option<AutoScrollStep> {
        self.step_axis(
            pointer_y,
            viewport_rect[1],
            viewport_rect[3],
            scroll_offset,
            max_scroll,
            dt_secs,
        )
    }
}

/// Output of a single edge auto-scroll step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutoScrollStep {
    /// Next clamped scroll offset in points (`0.0..=max_scroll`).
    pub next_offset: f32,
    /// Signed scroll velocity in points per second (negative = toward start, positive = toward end).
    pub velocity: f32,
    /// Delay before the next drag-repeat step while the pointer stays inside the edge zone.
    pub repeat_after: Duration,
}

/// Computes one clamped edge auto-scroll step along a single axis (horizontal or vertical), capping
/// `dt` at [`MAX_AUTO_SCROLL_DT`].
pub fn compute_auto_scroll_axis(
    pointer: f32,
    viewport_start: f32,
    viewport_extent: f32,
    scroll_offset: f32,
    max_scroll: f32,
    dt: f32,
    config: AutoScrollConfig,
) -> Option<AutoScrollStep> {
    if !dt.is_finite() || dt <= 0.0 {
        return None;
    }
    config.step_axis(
        pointer,
        viewport_start,
        viewport_extent,
        scroll_offset,
        max_scroll,
        dt.min(MAX_AUTO_SCROLL_DT),
    )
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
