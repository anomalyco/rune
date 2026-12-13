//! Pure, clock-injected presentation pacing state machines: macOS `DisplayLink` queue drain and
//! core pacing, iOS `CADisplayLink` target-timestamp/watchdog pacing, and cross-platform
//! `Steering` / `FrameCap` rate-limiting policy.

#[doc(hidden)]
pub mod compositor_clock;
#[doc(hidden)]
pub mod display_link;
#[doc(hidden)]
pub mod drain;
#[doc(hidden)]
pub mod frame_cap;
pub mod ios;
