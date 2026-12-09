//! Pure, clock-injected presentation pacing state machines: macOS `DisplayLink` queue drain and
//! core pacing, iOS `CADisplayLink` target-timestamp/watchdog pacing, and cross-platform
//! `Steering` / `FrameCap` rate-limiting policy.

pub mod display_link;
pub mod drain;
pub mod frame_cap;
pub mod ios;
