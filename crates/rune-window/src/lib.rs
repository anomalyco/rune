//! First-party windowing foundation for Rune.
//!
//! Provides pure-data windowing geometry ([`dpi`]), pointer cursors ([`cursor`]), window icons
//! ([`icon`]), keyboard/modifier/scancode tables ([`keyboard`]), lifecycle and input events
//! ([`event`]), monitor descriptors ([`monitor`]), window attributes and handles ([`window`]),
//! event-loop abstractions ([`event_loop`]), OS backend contracts ([`backend`]), and
//! platform-specific extension traits ([`platform`]).

#![cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos"),
        all(target_os = "windows", feature = "windows"),
        all(target_arch = "wasm32", feature = "web"),
        all(
            unix,
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "android",
                target_os = "redox",
            )),
            any(feature = "wayland", feature = "x11"),
        ),
    )),
    forbid(unsafe_code)
)]
#![deny(unsafe_code)]

pub mod backend;
pub mod cursor;
pub mod dpi;
pub mod event;
pub mod event_loop;
pub mod icon;
pub mod keyboard;
#[cfg(all(target_os = "macos", feature = "macos"))]
pub(crate) mod macos;
pub mod monitor;
pub mod platform;
#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "android",
        target_os = "redox",
    )),
    any(feature = "wayland", feature = "x11"),
))]
pub mod unix;
#[cfg(all(target_arch = "wasm32", feature = "web"))]
pub mod web;
#[cfg(all(target_os = "windows", feature = "windows"))]
pub(crate) mod win32;
pub mod window;

pub use raw_window_handle;

/// Returns whether diagnostic logging is enabled via `RUNE_WINDOW_LOG`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn diag_log_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        rune_core::env::var("RUNE_WINDOW_LOG")
            .is_some_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"))
    })
}

/// Env-gated diagnostic logger (`RUNE_WINDOW_LOG`) replacing the external `log` crate.
#[allow(unused_macros)]
macro_rules! diag_log {
    ($level:ident, $($arg:tt)+) => {{
        if $crate::diag_log_enabled() {
            eprintln!("[rune-window {}] {}", stringify!($level), format_args!($($arg)+));
        }
    }};
}
#[allow(unused_imports)]
pub(crate) use diag_log;

/// Compatibility module re-exporting [`ApplicationHandler`](crate::event_loop::ApplicationHandler).
pub mod application {
    pub use crate::event_loop::ApplicationHandler;
}

/// Error types returned by window and event-loop operations.
pub mod error {
    pub use crate::event_loop::{
        EventLoopClosed, EventLoopError, ExternalError, NotSupportedError, OsError,
    };
}

#[cfg(test)]
mod dpi_tests;
#[cfg(test)]
mod event_tests;
#[cfg(test)]
mod keyboard_tests;
#[cfg(test)]
mod window_tests;