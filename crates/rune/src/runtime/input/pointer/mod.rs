//! Pointer press, drag, drag-out, cursor and wheel/fling input entry.

use super::*;

pub(in crate::runtime) mod claim;
mod cursor;
#[cfg(any(target_os = "ios", test))]
pub(crate) use telemetry::PointerTarget;
mod drag;
mod map;
mod press;
mod pressing;
mod telemetry;
pub(in crate::runtime) use telemetry::TelemetryState;
pub(in crate::runtime) mod velocity;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(in crate::runtime) mod warmup;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) use warmup::InputWarmupScratch;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(crate) use warmup::WarmupStage;
mod wheel;

/// How far (points, per axis) a mouse or pen press may travel and still count as a click
/// (unless its element sets `El::click_slop`), and how far successive clicks may land apart
/// and still pair into a multi-click.
pub(in crate::runtime) const CLICK_SLOP: f32 = 4.0;

/// How far (points, Euclidean distance) successive touch taps may land apart and still pair into
/// a double- or triple-tap (5× `TOUCH_SLOP`, matching platform touch double-tap slop).
pub(in crate::runtime) const TOUCH_MULTI_TAP_SLOP: f32 = 40.0;

#[cfg(test)]
mod click_slop_tests;
#[cfg(test)]
mod control_click_presses_tests;
#[cfg(test)]
mod event_time_tests;
#[cfg(test)]
mod map_tests;
#[cfg(test)]
mod modified_press_tests;
#[cfg(test)]
mod pressing_change_tests;
#[cfg(test)]
mod telemetry_tests;
#[cfg(test)]
mod warmup_tests;
