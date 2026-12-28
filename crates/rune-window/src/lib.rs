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
            any(feature = "wayland", feature = "wayland-core", feature = "x11"),
        ),
    )),
    forbid(unsafe_code)
)]
#![deny(unsafe_code)]

// Ignore closed-pipe stderr errors (EPIPE / ERROR_NO_DATA) so runtime diagnostics never panic.
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($arg:tt)*) => { ::rune_core::eprintln_lossy!($($arg)*) };
}

pub mod backend;
pub mod cursor;
pub mod dpi;
pub mod event;
pub mod event_loop;
pub mod icon;
pub mod keyboard;
#[cfg(all(target_os = "macos", feature = "macos"))]
pub(crate) mod macos;
#[cfg(all(test, not(all(target_os = "macos", feature = "macos"))))]
#[allow(dead_code)]
#[path = "macos/ime.rs"]
mod macos_ime;
#[cfg(all(test, not(all(target_os = "macos", feature = "macos"))))]
#[path = "macos/ime_unmark_tests.rs"]
mod macos_ime_unmark_tests;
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
    any(feature = "wayland", feature = "wayland-core", feature = "x11"),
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

/// Formats a bitmask body matching `bitflags` 2's `Debug` output (`A | B`, `A | 0x80`, or `0x0`).
pub(crate) fn fmt_flags_body(
    f: &mut ::core::fmt::Formatter<'_>,
    raw: u64,
    iter: impl Iterator<Item = (&'static str, u64)>,
) -> ::core::fmt::Result {
    let mut written = false;
    let mut remaining = raw;
    for (flag, bits) in iter {
        if written {
            f.write_str(" | ")?;
        }
        f.write_str(flag)?;
        remaining &= !bits;
        written = true;
    }
    if !written || remaining != 0 {
        if written {
            f.write_str(" | ")?;
        }
        write!(f, "{remaining:#x}")?;
    }
    Ok(())
}

macro_rules! impl_flags_debug {
    ($($ty:ident),+ $(,)?) => {
        $(
            impl ::core::fmt::Debug for $ty {
                fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                    struct Body($ty);
                    impl ::core::fmt::Debug for Body {
                        fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                            $crate::fmt_flags_body(
                                f,
                                u64::from(self.0.bits()),
                                self.0.iter_names().map(|(n, b)| (n, u64::from(b.bits()))),
                            )
                        }
                    }
                    f.debug_tuple(::core::stringify!($ty)).field(&Body(*self)).finish()
                }
            }
        )+
    };
}
pub(crate) use impl_flags_debug;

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