//! CLDR formatting for one locale from compact first-party CLDR tables on native and non-browser
//! targets and the browser's `Intl.*` APIs on `wasm32-unknown-unknown`.

#[cfg(feature = "runtime")]
mod datetime;
#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
mod names_data;
#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
mod relative_data;

#[cfg(feature = "runtime")]
pub use datetime::{DateSkeleton, RelativeNumeric, RelativeUnit, TimeZone};

#[cfg(feature = "runtime")]
use rune_core::{
    DateFieldFormat, DateLocaleData, DateLocaleSource, DecimalSymbols, HourCycle, NameWidth,
    Weekday,
};

#[cfg(feature = "runtime")]
use crate::Decimal;

/// A CLDR plural category, in the order the generated plural tables use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PluralCategory {
    Zero,
    One,
    Two,
    Few,
    Many,
    Other,
}

impl PluralCategory {
    pub const ALL: [PluralCategory; 6] = [
        Self::Zero,
        Self::One,
        Self::Two,
        Self::Few,
        Self::Many,
        Self::Other,
    ];

    /// The suffix a catalog key carries for this category (`one` in `files.one`).
    pub const fn suffix(self) -> &'static str {
        match self {
            Self::Zero => "zero",
            Self::One => "one",
            Self::Two => "two",
            Self::Few => "few",
            Self::Many => "many",
            Self::Other => "other",
        }
    }

    #[cfg(feature = "runtime")]
    pub(crate) const fn index(self) -> usize {
        self as usize
    }

}

/// One locale's formatters resolved eagerly into compact static CLDR table indices (zero locks,
/// falling back along CLDR `parentLocales` to the root locale `und`).
#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
pub(crate) struct Formats {
    tag: Box<str>,
    locale: crate::cldr::LocaleId,
    resolved: crate::cldr::Resolved,
}

#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
impl Formats {
    pub(crate) fn new(tag: &str) -> Self {
        let normalized = crate::locale::normalize_tag_sep(tag.trim());
        let locale = crate::cldr::LocaleId::parse_or_und(&normalized);
        let resolved = crate::cldr::Resolved::for_locale(&locale);
        Self {
            tag: normalized.into_owned().into_boxed_str(),
            locale,
            resolved,
        }
    }

    pub(crate) fn root() -> Self {
        Self {
            tag: Box::from("und"),
            locale: crate::cldr::LocaleId::UND,
            resolved: crate::cldr::Resolved::ROOT,
        }
    }

    pub(crate) fn plural(&self, count: u64) -> PluralCategory {
        self.resolved.plural(count)
    }

    pub(crate) fn plural_i64(&self, count: i64) -> PluralCategory {
        self.resolved.plural(count.unsigned_abs())
    }

    pub(crate) fn plural_decimal(&self, count: &Decimal) -> PluralCategory {
        self.resolved.plural_decimal(count)
    }

    /// `n` with the locale's digits and grouping, as `Intl.NumberFormat(locale)` shows an integer.
    pub(crate) fn integer(&self, n: i64) -> String {
        self.resolved.format_decimal(&Decimal::from(n))
    }

    /// `n` rounded half away from zero to at most `max_fraction` digits, trailing zeros dropped,
    /// as `Intl.NumberFormat(locale, { maximumFractionDigits })` shows it.
    pub(crate) fn decimal_to(&self, n: f64, max_fraction: u8) -> String {
        let Ok(mut value) = Decimal::try_from_f64_round_trip(n) else {
            return format!("{n}");
        };
        value.round_half_expand(-i16::from(max_fraction));
        value.trim_end();
        self.resolved.format_decimal(&value)
    }

    /// The items joined as the locale's long conjunction (`a, b and c`, `a, b und c`).
    pub(crate) fn list<'a>(&self, items: impl Iterator<Item = &'a str> + Clone) -> String {
        self.resolved.list_and(items)
    }

    /// The items joined as the locale's long disjunction (`a, b, or c`, `a, b oder c`).
    pub(crate) fn list_or<'a>(&self, items: impl Iterator<Item = &'a str> + Clone) -> String {
        self.resolved.list_or(items)
    }

    pub(crate) fn format_decimal(&self, value: &Decimal) -> String {
        self.resolved.format_decimal(value)
    }

    pub(crate) fn decimal_symbols(&self) -> DecimalSymbols {
        self.resolved.decimal_symbols()
    }

    pub(crate) fn date_field_format(&self) -> DateFieldFormat {
        DateFieldFormat::from_locale(&self.tag)
    }

    pub(crate) fn hour_cycle(&self) -> HourCycle {
        rune_core::hour_cycle::from_locale_tag(&self.tag).unwrap_or(HourCycle::H24)
    }

    pub(crate) fn first_day_of_week(&self) -> Weekday {
        Weekday::first_day_from_locale(&self.tag)
    }

    pub(crate) fn ordinal(&self, count: u64) -> PluralCategory {
        self.resolved.ordinal(count)
    }

    pub(crate) fn ordinal_i64(&self, count: i64) -> PluralCategory {
        self.resolved.ordinal(count.unsigned_abs())
    }

    pub(crate) fn date_time(
        &self,
        epoch_ms: i64,
        skeleton: DateSkeleton,
        tz: TimeZone,
    ) -> String {
        datetime::format_date_time(&self.tag, self.hour_cycle(), epoch_ms, skeleton, tz)
    }

    pub(crate) fn relative(
        &self,
        value: i64,
        unit: RelativeUnit,
        numeric: RelativeNumeric,
    ) -> String {
        datetime::format_relative(
            &self.tag,
            value,
            unit,
            numeric,
            |abs| self.plural(abs),
            |abs| self.resolved.format_decimal(&Decimal::from(abs)),
        )
    }

    pub(crate) fn month_names(&self, width: NameWidth) -> [String; 12] {
        datetime::month_names(&self.tag, width)
    }

    pub(crate) fn weekday_names(&self, width: NameWidth) -> [String; 7] {
        datetime::weekday_names(&self.tag, width)
    }

    pub(crate) fn day_periods(&self) -> (String, String) {
        datetime::day_periods(&self.tag)
    }

    pub(crate) fn date_locale_data(&self) -> DateLocaleData {
        datetime::date_locale_data(&self.tag)
    }
}

/// One locale's formatters on browser `wasm32-unknown-unknown`, backed by the host's `Intl.*`
/// APIs via bounded thread-local caches so `Formats` stays `Send + Sync` without embedding ICU4X
/// data tables.
#[cfg(all(feature = "runtime", target_arch = "wasm32", target_os = "unknown"))]
pub(crate) struct Formats {
    locale: Box<str>,
}

#[cfg(all(feature = "runtime", target_arch = "wasm32", target_os = "unknown"))]
impl Formats {
    pub(crate) fn new(tag: &str) -> Self {
        Self {
            locale: crate::web_intl::canonical_tag(tag),
        }
    }

    pub(crate) fn root() -> Self {
        Self {
            locale: Box::from("und"),
        }
    }

    pub(crate) fn plural(&self, count: u64) -> PluralCategory {
        crate::web_intl::plural(&self.locale, count)
    }

    pub(crate) fn plural_i64(&self, count: i64) -> PluralCategory {
        crate::web_intl::plural_i64(&self.locale, count)
    }

    pub(crate) fn plural_decimal(&self, count: &Decimal) -> PluralCategory {
        crate::web_intl::plural_decimal(&self.locale, count)
    }

    pub(crate) fn integer(&self, n: i64) -> String {
        crate::web_intl::integer(&self.locale, n)
    }

    pub(crate) fn decimal_to(&self, n: f64, max_fraction: u8) -> String {
        crate::web_intl::decimal_to(&self.locale, n, max_fraction)
    }

    pub(crate) fn list<'a>(&self, items: impl Iterator<Item = &'a str> + Clone) -> String {
        crate::web_intl::list(&self.locale, items)
    }

    pub(crate) fn list_or<'a>(&self, items: impl Iterator<Item = &'a str> + Clone) -> String {
        crate::web_intl::list_or(&self.locale, items)
    }

    pub(crate) fn format_decimal(&self, value: &Decimal) -> String {
        crate::web_intl::format_decimal(&self.locale, value)
    }

    pub(crate) fn decimal_symbols(&self) -> DecimalSymbols {
        crate::web_intl::decimal_symbols(&self.locale)
    }

    pub(crate) fn date_field_format(&self) -> DateFieldFormat {
        crate::web_intl::date_field_format(&self.locale)
    }

    pub(crate) fn hour_cycle(&self) -> HourCycle {
        crate::web_intl::hour_cycle(&self.locale)
    }

    pub(crate) fn ordinal(&self, count: u64) -> PluralCategory {
        crate::web_intl::ordinal(&self.locale, count)
    }

    pub(crate) fn ordinal_i64(&self, count: i64) -> PluralCategory {
        crate::web_intl::ordinal_i64(&self.locale, count)
    }

    pub(crate) fn date_time(
        &self,
        epoch_ms: i64,
        skeleton: DateSkeleton,
        tz: TimeZone,
    ) -> String {
        crate::web_intl::format_date_time(&self.locale, epoch_ms, skeleton, tz)
    }

    pub(crate) fn relative(
        &self,
        value: i64,
        unit: RelativeUnit,
        numeric: RelativeNumeric,
    ) -> String {
        crate::web_intl::format_relative(&self.locale, value, unit, numeric)
    }

    pub(crate) fn month_names(&self, width: NameWidth) -> [String; 12] {
        crate::web_intl::month_names(&self.locale, width)
    }

    pub(crate) fn weekday_names(&self, width: NameWidth) -> [String; 7] {
        crate::web_intl::weekday_names(&self.locale, width)
    }

    pub(crate) fn day_periods(&self) -> (String, String) {
        crate::web_intl::day_periods(&self.locale)
    }

    pub(crate) fn date_locale_data(&self) -> DateLocaleData {
        crate::web_intl::date_locale_data(&self.locale)
    }

    pub(crate) fn first_day_of_week(&self) -> Weekday {
        Weekday::first_day_from_locale(&self.locale)
    }
}

#[cfg(all(feature = "runtime", target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn join_commas<'a>(items: impl Iterator<Item = &'a str> + Clone) -> String {
    let mut count = 0usize;
    let mut bytes = 0usize;
    for item in items.clone() {
        count += 1;
        bytes += item.len();
    }
    if count == 0 {
        return String::new();
    }
    let mut out = String::with_capacity(bytes + (count - 1) * 2);
    for (i, item) in items.enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(item);
    }
    out
}

/// CLDR plural selection, number formatting, and list formatting for one BCP 47 locale tag,
/// usable without a generated [`Catalog`](crate::Catalog).
///
/// Backed by compact static CLDR tables on native and non-browser targets (and browser `Intl.*`
/// on `wasm32-unknown-unknown`). An empty or invalid tag falls back to the CLDR root locale
/// (`und`).
#[cfg(feature = "runtime")]
pub struct LocaleFormats(Formats);

#[cfg(feature = "runtime")]
impl core::fmt::Debug for LocaleFormats {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LocaleFormats")
            .field("locale", &self.0.locale)
            .finish()
    }
}

#[cfg(feature = "runtime")]
impl LocaleFormats {
    /// Formatters for the BCP 47 locale tag `tag`, falling back to the root locale (`und`) if
    /// `tag` is empty or invalid.
    pub fn new(tag: &str) -> Self {
        Self(Formats::new(tag))
    }

    /// The CLDR cardinal plural category for `count` in this locale.
    pub fn plural(&self, count: u64) -> PluralCategory {
        self.0.plural(count)
    }

    /// The CLDR cardinal plural category for signed integer `count` in this locale (uses
    /// `count.unsigned_abs()`, so negative values including `i64::MIN` never overflow).
    pub fn plural_i64(&self, count: i64) -> PluralCategory {
        self.0.plural_i64(count)
    }

    /// The CLDR cardinal plural category for `count` in this locale, preserving visible fractional
    /// digits and trailing zeros (CLDR `v`/`w`/`f`/`t` operands, so `1.0` differs from `1` where
    /// the locale's plural rules distinguish them).
    pub fn plural_decimal(&self, count: &Decimal) -> PluralCategory {
        self.0.plural_decimal(count)
    }

    /// `n` with this locale's digits and grouping (`1,234`, `1.234`, `१,२३४`).
    pub fn integer(&self, n: i64) -> String {
        self.0.integer(n)
    }

    /// `n` rounded half away from zero to at most `max_fraction` fraction digits in this locale,
    /// with trailing fractional zeros dropped (`1.5`, `1,5`).
    pub fn decimal(&self, n: f64, max_fraction: u8) -> String {
        self.0.decimal_to(n, max_fraction)
    }

    /// `value` formatted with this locale's digits, grouping, and decimal separator, keeping its
    /// exact scale and trailing fractional zeros.
    pub fn format_decimal(&self, value: &Decimal) -> String {
        self.0.format_decimal(value)
    }

    /// `items` joined as this locale's long conjunction list (`a, b, and c`, `a, b und c`).
    pub fn list<S: AsRef<str>>(&self, items: &[S]) -> String {
        self.0.list(items.iter().map(AsRef::as_ref))
    }

    /// `items` joined as this locale's long disjunction list (`a, b, or c`, `a, b oder c`).
    pub fn list_or<S: AsRef<str>>(&self, items: &[S]) -> String {
        self.0.list_or(items.iter().map(AsRef::as_ref))
    }

    /// Decimal and thousands-grouping separators for this locale.
    pub fn decimal_symbols(&self) -> DecimalSymbols {
        self.0.decimal_symbols()
    }

    /// Short numeric date segment order, separators, and padding rules for this locale.
    pub fn date_field_format(&self) -> DateFieldFormat {
        self.0.date_field_format()
    }

    /// Default 12-hour vs. 24-hour clock cycle for this locale (honoring `-u-hc-*`).
    pub fn hour_cycle(&self) -> HourCycle {
        self.0.hour_cycle()
    }

    /// The CLDR ordinal plural category for `count` in this locale (`1st` -> `One`, `2nd` -> `Two`,
    /// `3rd` -> `Few`, `4th` -> `Other` in English).
    pub fn ordinal(&self, count: u64) -> PluralCategory {
        self.0.ordinal(count)
    }

    /// The CLDR ordinal plural category for signed integer `count` in this locale (uses
    /// `count.unsigned_abs()` so `i64::MIN` never overflows).
    pub fn ordinal_i64(&self, count: i64) -> PluralCategory {
        self.0.ordinal_i64(count)
    }

    /// Formats an ICU MessageFormat `template` (also accepting Rune `{{name}}` placeholders) using
    /// this locale's cardinal/ordinal plural rules and number formatting.
    pub fn format_icu(&self, template: &str, args: &[(&str, crate::icu::Arg<'_>)]) -> String {
        crate::icu::render(template, &self.0, args)
    }

    /// Formats `epoch_ms` as a localized date according to `skeleton` in `tz`.
    pub fn date(&self, epoch_ms: i64, skeleton: DateSkeleton, tz: TimeZone) -> String {
        self.0.date_time(epoch_ms, skeleton, tz)
    }

    /// Formats `epoch_ms` as a localized time according to `skeleton` in `tz`.
    pub fn time(&self, epoch_ms: i64, skeleton: DateSkeleton, tz: TimeZone) -> String {
        self.0.date_time(epoch_ms, skeleton, tz)
    }

    /// Formats `epoch_ms` as a localized date/time according to `skeleton` in `tz`.
    pub fn date_time(&self, epoch_ms: i64, skeleton: DateSkeleton, tz: TimeZone) -> String {
        self.0.date_time(epoch_ms, skeleton, tz)
    }

    /// Formats a relative offset `value` in `unit` (negative = past, positive = future) using
    /// `numeric` (`Auto` prefers words like `"yesterday"` / `"昨日"`, `Always` uses numeric form).
    pub fn relative(&self, value: i64, unit: RelativeUnit, numeric: RelativeNumeric) -> String {
        self.0.relative(value, unit, numeric)
    }

    /// Standalone (nominative) month names (`January..December`) at `width` in this locale.
    pub fn month_names(&self, width: NameWidth) -> [String; 12] {
        self.0.month_names(width)
    }

    /// Standalone weekday names (`Sunday..Saturday`) at `width` in this locale.
    pub fn weekday_names(&self, width: NameWidth) -> [String; 7] {
        self.0.weekday_names(width)
    }

    /// Localized 12-hour day-period markers `(AM, PM)` for this locale.
    pub fn day_periods(&self) -> (String, String) {
        self.0.day_periods()
    }

    /// First day of the week for this locale (honoring `-u-fw-*` and CLDR `weekData`).
    pub fn first_day_of_week(&self) -> Weekday {
        self.0.first_day_of_week()
    }
}

#[cfg(feature = "runtime")]
impl DateLocaleSource for LocaleFormats {
    fn date_locale_data(&self) -> DateLocaleData {
        self.0.date_locale_data()
    }
}

#[cfg(all(test, feature = "runtime"))]
#[path = "format_tests.rs"]
mod tests;

#[cfg(all(test, feature = "runtime"))]
#[path = "format_datetime_tests.rs"]
mod datetime_tests;
