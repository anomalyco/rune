//! Edge auto-scroll re-exports and viewport helpers over [`crate::headless::sortable`].

pub use crate::headless::sortable::{
    AutoScrollConfig, AutoScrollStep, DEFAULT_EDGE_ZONE, DEFAULT_INTERVAL, DEFAULT_MAX_SPEED, DEFAULT_MIN_SPEED,
    MAX_AUTO_SCROLL_DT,
};

/// Returns the signed auto-scroll velocity (points/second) along one axis when the pointer is
/// inside an active edge band and the viewport has room to scroll in that direction.
pub fn auto_scroll_velocity(
    config: &AutoScrollConfig,
    pointer: f32,
    viewport_start: f32,
    viewport_extent: f32,
    scroll_offset: f32,
    max_scroll: f32,
) -> Option<f32> {
    config.velocity(pointer, viewport_start, viewport_extent, scroll_offset, max_scroll)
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
    config.can_scroll_axis(pointer, viewport_start, viewport_extent, scroll_offset, max_scroll)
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
    config.can_scroll(pointer_y, viewport_rect, scroll_offset, max_scroll)
}

/// Computes an auto-scroll step along a single axis advancing by `dt_secs`.
pub fn compute_auto_scroll_axis(
    config: &AutoScrollConfig,
    pointer: f32,
    viewport_start: f32,
    viewport_extent: f32,
    scroll_offset: f32,
    max_scroll: f32,
    dt_secs: f32,
) -> Option<AutoScrollStep> {
    config.step_axis(pointer, viewport_start, viewport_extent, scroll_offset, max_scroll, dt_secs)
}

/// Computes the vertical auto-scroll step against `viewport_rect` (`[x, y, w, h]`) advancing by
/// `dt_secs`.
pub fn compute_auto_scroll(
    config: &AutoScrollConfig,
    pointer_y: f32,
    viewport_rect: [f32; 4],
    scroll_offset: f32,
    max_scroll: f32,
    dt_secs: f32,
) -> Option<AutoScrollStep> {
    config.step_vertical(pointer_y, viewport_rect, scroll_offset, max_scroll, dt_secs)
}
