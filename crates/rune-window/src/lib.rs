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