//! Zero-dependency, `#![no_std]`, `#![forbid(unsafe_code)]` logging facade compatible with the
//! `log` crate's core surface.
//!
//! # Fast path & stripping
//!
//! - Runtime filtering stores the global [`LevelFilter`] in a single [`AtomicU8`] initialized to
//!   [`LevelFilter::Off`], so disabled call sites perform a single `Relaxed` byte load and never
//!   evaluate their target or format arguments.
//! - Compile-time filtering reads [`STATIC_MAX_LEVEL`] from the `max_level_*` and
//!   `release_max_level_*` features so disabled levels (and their format strings) are eliminated
//!   at compile time.
//! - Under the default `std` feature, [`set_logger`] publishes a `&'static dyn Log` once via
//!   `std::sync::OnceLock`. Under `default-features = false`, the crate stays strictly
//!   `core`-only and [`logger`] returns a built-in no-op logger (Cargo feature unification lets
//!   `no_std` library crates emit logs while the final binary enables `std`).

#![no_std]
#![forbid(unsafe_code)]

#[cfg(feature = "std")]
extern crate std;

mod level;
mod macros;
mod record;

pub use level::Level;
pub use level::LevelFilter;
pub use level::ParseLevelError;
pub use level::STATIC_MAX_LEVEL;
pub use record::Metadata;
pub use record::MetadataBuilder;
pub use record::Record;
pub use record::RecordBuilder;

use core::error::Error;
use core::fmt;
use core::sync::atomic::{AtomicU8, Ordering};
#[cfg(feature = "std")]
use std::sync::OnceLock;

/// Trait encapsulating the operations required of a logger.
pub trait Log: Sync + Send {
    /// Determines whether a log message with the given metadata would be logged.
    fn enabled(&self, metadata: &Metadata<'_>) -> bool;

    /// Logs the [`Record`].
    ///
    /// Logging macros check [`Log::enabled`] before invoking this method; direct callers of
    /// `logger().log(...)` may bypass that check.
    fn log(&self, record: &Record<'_>);

    /// Flushes any buffered records.
    fn flush(&self);
}

struct NopLogger;

impl Log for NopLogger {
    #[inline]
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        false
    }

    #[inline]
    fn log(&self, _record: &Record<'_>) {}

    #[inline]
    fn flush(&self) {}
}

static NOP_LOGGER: NopLogger = NopLogger;

static MAX_LEVEL: AtomicU8 = AtomicU8::new(LevelFilter::Off as u8);

#[cfg(feature = "std")]
static LOGGER: OnceLock<&'static dyn Log> = OnceLock::new();

/// Error returned by [`set_logger`] when the global logger cannot be installed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SetLoggerError(());

impl fmt::Display for SetLoggerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        #[cfg(feature = "std")]
        {
            f.write_str(
                "attempted to set a logger after the logging system was already initialized",
            )
        }
        #[cfg(not(feature = "std"))]
        {
            f.write_str("global logger registration requires the `std` feature")
        }
    }
}

impl Error for SetLoggerError {}

/// Sets the global logger to a `'static` [`Log`] implementation.
///
/// Under the default `std` feature this succeeds at most once; subsequent calls return
/// `Err(SetLoggerError)`. Call [`set_max_level`] to enable emitting records at or below a chosen
/// verbosity level.
#[cfg(feature = "std")]
pub fn set_logger(logger: &'static dyn Log) -> Result<(), SetLoggerError> {
    LOGGER.set(logger).map_err(|_| SetLoggerError(()))
}

/// Sets the global logger to a `'static` [`Log`] implementation.
///
/// Without the `std` feature, `#![forbid(unsafe_code)]` leaves no safe global slot in `core` for
/// a `&'static dyn Log`, so this always returns `Err(SetLoggerError)` and [`logger`] stays on
/// the built-in no-op logger. Enable the `std` feature in the final binary to register a logger.
#[cfg(not(feature = "std"))]
pub fn set_logger(_logger: &'static dyn Log) -> Result<(), SetLoggerError> {
    Err(SetLoggerError(()))
}

/// Returns the installed global logger, or a built-in no-op logger if none has been set.
#[cfg(feature = "std")]
#[must_use]
#[inline]
pub fn logger() -> &'static dyn Log {
    LOGGER.get().copied().unwrap_or(&NOP_LOGGER)
}

/// Returns the built-in no-op logger when compiled without the `std` feature.
#[cfg(not(feature = "std"))]
#[must_use]
#[inline]
pub fn logger() -> &'static dyn Log {
    &NOP_LOGGER
}

/// Sets the global runtime maximum log level.
///
/// Messages more verbose than `level` (or more verbose than [`STATIC_MAX_LEVEL`]) are skipped
/// before evaluating target or format arguments.
#[inline]
pub fn set_max_level(level: LevelFilter) {
    MAX_LEVEL.store(level as u8, Ordering::Relaxed);
}

/// Returns the current global runtime maximum log level (defaults to [`LevelFilter::Off`]).
#[must_use]
#[inline]
pub fn max_level() -> LevelFilter {
    LevelFilter::from_u8(MAX_LEVEL.load(Ordering::Relaxed))
}

#[doc(hidden)]
pub mod __private_api {
    use core::fmt;

    use crate::Level;
    use crate::LevelFilter;
    use crate::Metadata;
    use crate::Record;
    use crate::STATIC_MAX_LEVEL;
    use crate::logger;

    /// Static source location recorded at a logging macro call site.
    #[derive(Clone, Copy, Debug)]
    pub struct Location {
        pub module_path: &'static str,
        pub file: &'static str,
        pub line: u32,
    }

    /// Returns `true` if `level` passes the compile-time [`STATIC_MAX_LEVEL`] cap.
    #[must_use]
    #[inline(always)]
    pub const fn static_enabled(level: Level) -> bool {
        match STATIC_MAX_LEVEL {
            LevelFilter::Off => false,
            LevelFilter::Error => matches!(level, Level::Error),
            LevelFilter::Warn => (level as u8) <= (Level::Warn as u8),
            LevelFilter::Info => (level as u8) <= (Level::Info as u8),
            LevelFilter::Debug => (level as u8) <= (Level::Debug as u8),
            LevelFilter::Trace => true,
        }
    }

    /// Queries the active logger for whether `level` and `target` are enabled.
    #[must_use]
    #[inline]
    pub fn enabled(level: Level, target: &str) -> bool {
        logger().enabled(&Metadata::new(level, target))
    }

    /// Outlined slow path invoked by logging macros after level filtering passes.
    #[cold]
    #[inline(never)]
    pub fn log(args: fmt::Arguments<'_>, level: Level, target: &str, loc: &'static Location) {
        let active = logger();
        let metadata = Metadata::new(level, target);
        if active.enabled(&metadata) {
            let record = Record::from_parts(metadata, args, loc.module_path, loc.file, loc.line);
            active.log(&record);
        }
    }
}
