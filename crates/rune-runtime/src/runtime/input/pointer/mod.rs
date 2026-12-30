//! Pointer press, drag, drag-out, cursor and wheel/fling input entry.

use super::*;

#[doc(hidden)] pub mod claim;
#[doc(hidden)] pub mod cursor;
#[cfg(any(target_os = "ios", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use telemetry::PointerTarget;
#[doc(hidden)] pub mod drag;
#[doc(hidden)] pub mod map;
#[doc(hidden)] pub mod observe;
#[doc(hidden)] pub mod press;
#[doc(hidden)] pub mod pressing;
#[doc(hidden)] pub mod release;
#[doc(hidden)] pub mod scroll_drag;
#[doc(hidden)] pub mod telemetry;
#[doc(hidden)] pub use telemetry::TelemetryState;
#[doc(hidden)] pub mod velocity;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub mod warmup;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[doc(hidden)] pub use warmup::InputWarmupScratch;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use warmup::WarmupStage;
#[doc(hidden)] pub mod wheel;

/// How far (points, per axis) a mouse or pen press may travel and still count as a click
/// (unless its element sets `El::click_slop`), and how far successive clicks may land apart
/// and still pair into a multi-click.
#[doc(hidden)] pub const CLICK_SLOP: f32 = 4.0;

/// How far (points, Euclidean distance) successive touch taps may land apart and still pair into
/// a double- or triple-tap (5× `TOUCH_SLOP`, matching platform touch double-tap slop).
#[doc(hidden)] pub const TOUCH_MULTI_TAP_SLOP: f32 = 40.0;
