//! Zero-dependency cross-platform clocks and RFC 3339 civil date/time utilities.
//!
//! - On native and WASI targets (`not(all(target_arch = "wasm32", target_os = "unknown"))`),
//!   [`Instant`], [`SystemTime`], [`SystemTimeError`], and [`UNIX_EPOCH`] re-export `std::time`
//!   directly with zero overhead.
//! - On `wasm32-unknown-unknown`, [`Instant`], [`SystemTime`], [`SystemTimeError`], and
//!   [`UNIX_EPOCH`] match `std::time` / `web_time` and read pluggable millisecond hooks installed
//!   via `set_clock_hooks` (defaulting to a constant monotonic zero and [`UNIX_EPOCH`] so
//!   standalone Wasm binaries link with zero unresolved JS imports).
//! - [`CivilDateTime`] and the calendar helpers implement Howard Hinnant's proleptic Gregorian
//!   `days_from_civil` / `civil_from_days` arithmetic plus strict RFC 3339 parsing and formatting.

#![forbid(unsafe_code)]

mod civil;
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
#[cfg_attr(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    allow(dead_code)
)]
mod wasm;

pub use civil::CivilDateTime;
pub use civil::CivilError;
pub use civil::MAX_RFC3339_LEN;
pub use civil::MAX_RFC3339_UTC_LEN;
pub use civil::SecondsFormat;
pub use civil::civil_from_days;
pub use civil::days_from_civil;
pub use civil::days_in_month;
pub use civil::format_rfc3339;
pub use civil::format_rfc3339_into;
pub use civil::format_rfc3339_into_with;
pub use civil::format_rfc3339_utc_into;
pub use civil::format_rfc3339_utc_into_with;
pub use civil::format_rfc3339_with;
pub use civil::is_leap_year;
pub use civil::parse_rfc3339;
pub use core::time::Duration;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub use std::time::Instant;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub use std::time::SystemTime;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub use std::time::SystemTimeError;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub use std::time::UNIX_EPOCH;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use wasm::Instant;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use wasm::SystemTime;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use wasm::SystemTimeError;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use wasm::UNIX_EPOCH;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use wasm::set_clock_hooks;
