//! Font registration, family slots, OS discovery, fallback routing, tracking, locale collation,
//! WOFF2 decoding, and bundled default fonts for Rune.

// Ignore closed-pipe stderr errors (EPIPE / ERROR_NO_DATA) so runtime diagnostics never panic.
#[allow(unused_macros)]
macro_rules! eprintln {
    ($($arg:tt)*) => { ::rune_core::eprintln_lossy!($($arg)*) };
}

#[doc(hidden)]
pub mod fonts;

#[doc(hidden)]
pub use fonts::*;
