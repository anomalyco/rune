//! Clocks. Native clock types remain unchanged; browsers read the page's `performance.now()`
//! (`page_clock`). [`LocalTime`] reads an instant off the user's wall clock.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub use std::time::Instant;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use page_clock::Instant;
/// The wall clock: the system's natively (and on WASI), the page's `Date.now()` in a browser
/// (where the standard library's has no clock and panics).
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use web_time::{SystemTime, UNIX_EPOCH};

mod local;
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[cfg_attr(not(all(target_arch = "wasm32", target_os = "unknown")), allow(dead_code))]
mod page_clock;

pub use local::LocalTime;

/// Current monotonic instant: `std::time::Instant::now()` natively, the page's
/// `performance.now()` in a browser.
#[inline]
#[allow(clippy::disallowed_methods)]
pub fn now() -> Instant { Instant::now() }

/// Current wall-clock instant: `std::time::SystemTime::now()` natively, the page's `Date.now()`
/// in a browser.
#[inline]
#[allow(clippy::disallowed_methods)]
pub fn system_now() -> SystemTime { SystemTime::now() }

/// How long the page has existed, from the start of its navigation: what a browser has for a
/// process's age (`rune::process_age` there).
#[doc(hidden)]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn page_age() -> Option<std::time::Duration> { page_clock::page_age() }

/// The same moment on winit's clock, for `ControlFlow::WaitUntil`.
#[doc(hidden)]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub fn for_winit(at: Instant) -> Instant { at }
#[doc(hidden)]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub fn for_winit(at: Instant) -> web_time::Instant { at.to_web_time() }

/// Raw `performance.now()` millisecond reading for a browser [`Instant`], allowing callers that
/// already captured an `Instant` on the current event to avoid a redundant JS FFI crossing.
#[doc(hidden)]
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
#[inline]
pub fn instant_page_ms(at: Instant) -> Option<f64> { at.as_raw_page_ms() }
#[doc(hidden)]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[inline]
pub fn instant_page_ms(_at: Instant) -> Option<f64> { None }
