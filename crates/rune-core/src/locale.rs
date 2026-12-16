//! Shared locale formatting primitives: civil [`Weekday`] and CLDR first-day-of-week rules,
//! short numeric [`DateOrder`] / [`DateSep`] / [`DateFieldFormat`], and [`DecimalSymbols`].
//!
//! Zero external dependencies and zero heap allocations for metadata lookups, shared across
//! `rune`, `rune-i18n`, `rune-headless`, and `rune-kit-core`.

mod date;
mod names;
mod number;
mod tag;
mod week;

pub use date::{DateFieldFormat, DateOrder, DateSep};
pub use names::{DateLocaleData, DateLocaleSource, LocaleDayLabelFn, LocaleMonthTitleFn, NameWidth};
pub use number::DecimalSymbols;
pub use week::Weekday;

#[cfg(test)]
#[path = "locale_tests.rs"]
mod tests;