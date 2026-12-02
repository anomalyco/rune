//! Native iOS host (`RuneView` over `UIView` + `CAMetalLayer` + `CADisplayLink`).
//!
//! Apps start with `rune::run` / `App::run` (which launches UIKit's `UIApplicationMain` with a
//! full-screen `UIWindow` hosting a `RuneView`), or embed a `RuneView` directly inside an
//! existing UIKit / SwiftUI app via [`view`] / [`view_app`] and the C FFI hooks in `ffi`.
//!
//! The pure lifecycle state machine (`machine`), touch tracker (`touch`), and inset/scale/style
//! conversions (`insets`) compile on every test target so foreground/background Metal safety,
//! idle `CADisplayLink` pausing, safe-area inset ordering, appearance switches, and touch
//! cancellation are verified off-device too.

#[cfg(target_os = "ios")]
mod display_link;
#[cfg(target_os = "ios")]
mod driver;
#[cfg(target_os = "ios")]
pub mod ffi;
#[cfg(target_os = "ios")]
mod host;
pub(crate) mod insets;
#[cfg(test)]
mod insets_tests;
pub(crate) mod machine;
#[cfg(test)]
mod machine_tests;
pub(crate) mod touch;
#[cfg(test)]
mod touch_tests;
#[cfg(target_os = "ios")]
mod view;

#[cfg(target_os = "ios")]
pub(crate) use host::run;
#[cfg(target_os = "ios")]
pub use view::{view, view_app};
