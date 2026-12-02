//! Native iOS host (`RuneView` over `UIView` + `CAMetalLayer` + `CADisplayLink`).
//!
//! Apps start with `rune::run` / `App::run` (which launches UIKit's `UIApplicationMain` with a
//! full-screen `UIWindow` hosting a `RuneView`), or embed a `RuneView` directly inside an
//! existing UIKit / SwiftUI app via [`view`] / [`view_app`] and the C FFI hooks in `ffi`.
//!
//! The pure lifecycle state machine (`machine`), lifetime/reentrancy and Dynamic Type helpers
//! (`lifecycle`), `CADisplayLink` target-timestamp pacer and simulator fallback watchdog
//! (`pacing`), UIKit haptic mapping (`haptics`), hardware keyboard mapper and repeat state
//! machine (`keys`), tint conversion (`tint`), touch tracker (`touch`), and inset/scale/style
//! conversions (`insets`) compile on every test target so foreground/background Metal safety, idle
//! `CADisplayLink` pausing, target-timestamp pacing, simulator 60 Hz fallback pacing, haptic
//! dispatch mapping, safe-area inset ordering, appearance/tint/accessibility switches, memory
//! warnings, status-bar scroll-to-top, touch cancellation, wake-slot liveness, reentrant teardown,
//! and hardware keyboard
//! mapping/repeat are verified off-device too.

#[cfg(all(target_os = "ios", feature = "accessibility"))]
mod accessibility;
#[cfg(target_os = "ios")]
mod display_link;
#[cfg(target_os = "ios")]
mod driver;
pub(crate) mod edit_actions;
#[cfg(test)]
mod edit_actions_tests;
#[cfg(target_os = "ios")]
pub mod ffi;
pub(crate) mod haptics;
#[cfg(test)]
mod haptics_tests;
#[cfg(target_os = "ios")]
mod host;
pub(crate) mod insets;
#[cfg(test)]
mod insets_tests;
pub(crate) mod keys;
#[cfg(test)]
mod keys_tests;
pub(crate) mod lifecycle;
#[cfg(test)]
mod lifecycle_tests;
pub(crate) mod machine;
#[cfg(test)]
mod machine_tests;
pub(crate) mod pacing;
#[cfg(test)]
mod pacing_tests;
#[cfg(target_os = "ios")]
mod presses;
#[cfg(test)]
mod scroll_top_tests;
pub(crate) mod tint;
#[cfg(test)]
mod tint_tests;
pub(crate) mod touch;
#[cfg(test)]
mod touch_tests;
#[cfg(target_os = "ios")]
mod view;

#[cfg(target_os = "ios")]
pub(crate) use host::run;
#[cfg(target_os = "ios")]
pub use view::{view, view_app};