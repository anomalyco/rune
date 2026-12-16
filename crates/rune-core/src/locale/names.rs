//! Shared localized calendar name widths, [`DateLocaleData`], and [`DateLocaleSource`].
//!
//! Keeps `rune-headless` free of any `rune-i18n` dependency while allowing `rune_i18n::I18n` and
//! `rune_i18n::LocaleFormats` to supply localized month names, weekday names, AM/PM markers, and
//! heading/day formatters directly to `DateLabels::from_locale`.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

/// Thread-safe formatter producing a localized calendar month heading for `(year, month)`
/// (`month` in `1..=12`), e.g. `"2026年1月"` or `"April 2026"`.
pub type LocaleMonthTitleFn = Arc<dyn Fn(i32, u8) -> String + Send + Sync>;

/// Thread-safe formatter producing a localized full accessible day label for `(year, month, day)`,
/// e.g. `"Wednesday, April 15, 2026"` or `"2026年4月15日水曜日"`.
pub type LocaleDayLabelFn = Arc<dyn Fn(i32, u8, u8) -> String + Send + Sync>;

/// Display width for localized month and weekday names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NameWidth {
    /// Full name (e.g. `"January"`, `"Wednesday"`).
    #[default]
    Wide,
    /// Abbreviated name (e.g. `"Jan"`, `"Wed"`).
    Abbreviated,
    /// Single- or two-character narrow form (e.g. `"J"`, `"W"`).
    Narrow,
    /// Compact calendar-header form (e.g. `"Su"`, `"Mo"`, ...; falls back to abbreviated or narrow
    /// where a locale does not distinguish short from abbreviated).
    Short,
}

/// Localized calendar display data passed from a [`DateLocaleSource`] to UI date controls.
///
/// `months` and `months_short` carry standalone (nominative) forms suitable for calendar headings
/// and month pickers (e.g. Polish `"styczeń"`, French `"janvier"`). When a locale uses a distinct
/// inflected (genitive) month form inside full dates (e.g. Polish `"15 kwietnia 2026"`), populate
/// `months_format` so day labels use the format form while headings keep standalone names.
///
/// Backends such as browser `Intl.DateTimeFormat` can populate `format_month_title` and
/// `format_day_label` directly so calendar headings and accessible day labels come verbatim from
/// the host formatter without string-template substitution.
#[derive(Clone)]
pub struct DateLocaleData {
    /// Standalone full month names in January-to-December order (`1..=12`).
    pub months: [Cow<'static, str>; 12],
    /// Standalone abbreviated month names in January-to-December order (`1..=12`).
    pub months_short: [Cow<'static, str>; 12],
    /// Optional inflected (format-context) full month names for full-date day labels (`1..=12`).
    pub months_format: Option<[Cow<'static, str>; 12]>,
    /// Standalone short weekday column headers in Sunday-to-Saturday order (`[Sun..Sat]`).
    pub weekdays_short: [Cow<'static, str>; 7],
    /// Standalone wide weekday names in Sunday-to-Saturday order (`[Sun..Sat]`).
    pub weekdays_full: [Cow<'static, str>; 7],
    /// Morning period label in 12-hour clocks (e.g. `"AM"`, `"午前"`).
    pub am: Cow<'static, str>,
    /// Afternoon/evening period label in 12-hour clocks (e.g. `"PM"`, `"午後"`).
    pub pm: Cow<'static, str>,
    /// Calendar heading template using `{month}`, `{month_short}`, and `{year}`
    /// (e.g. `"{month} {year}"` or `"{year}年{month}"`), used when `format_month_title` is `None`.
    pub month_title_pattern: Cow<'static, str>,
    /// Full accessible day-cell template using `{weekday}`, `{weekday_short}`, `{month}`,
    /// `{month_short}`, `{day}`, and `{year}`, used when `format_day_label` is `None`.
    pub day_label_pattern: Cow<'static, str>,
    /// Optional direct month-heading formatter (takes precedence over `month_title_pattern`).
    pub format_month_title: Option<LocaleMonthTitleFn>,
    /// Optional direct accessible day-label formatter (takes precedence over `day_label_pattern`).
    pub format_day_label: Option<LocaleDayLabelFn>,
}

impl fmt::Debug for DateLocaleData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DateLocaleData")
            .field("months", &self.months)
            .field("months_short", &self.months_short)
            .field("months_format", &self.months_format)
            .field("weekdays_short", &self.weekdays_short)
            .field("weekdays_full", &self.weekdays_full)
            .field("am", &self.am)
            .field("pm", &self.pm)
            .field("month_title_pattern", &self.month_title_pattern)
            .field("day_label_pattern", &self.day_label_pattern)
            .field(
                "format_month_title",
                &self.format_month_title.as_ref().map(|_| ".."),
            )
            .field(
                "format_day_label",
                &self.format_day_label.as_ref().map(|_| ".."),
            )
            .finish()
    }
}

impl Default for DateLocaleData {
    fn default() -> Self {
        Self {
            months: [
                Cow::Borrowed("January"),
                Cow::Borrowed("February"),
                Cow::Borrowed("March"),
                Cow::Borrowed("April"),
                Cow::Borrowed("May"),
                Cow::Borrowed("June"),
                Cow::Borrowed("July"),
                Cow::Borrowed("August"),
                Cow::Borrowed("September"),
                Cow::Borrowed("October"),
                Cow::Borrowed("November"),
                Cow::Borrowed("December"),
            ],
            months_short: [
                Cow::Borrowed("Jan"),
                Cow::Borrowed("Feb"),
                Cow::Borrowed("Mar"),
                Cow::Borrowed("Apr"),
                Cow::Borrowed("May"),
                Cow::Borrowed("Jun"),
                Cow::Borrowed("Jul"),
                Cow::Borrowed("Aug"),
                Cow::Borrowed("Sep"),
                Cow::Borrowed("Oct"),
                Cow::Borrowed("Nov"),
                Cow::Borrowed("Dec"),
            ],
            months_format: None,
            weekdays_short: [
                Cow::Borrowed("Su"),
                Cow::Borrowed("Mo"),
                Cow::Borrowed("Tu"),
                Cow::Borrowed("We"),
                Cow::Borrowed("Th"),
                Cow::Borrowed("Fr"),
                Cow::Borrowed("Sa"),
            ],
            weekdays_full: [
                Cow::Borrowed("Sunday"),
                Cow::Borrowed("Monday"),
                Cow::Borrowed("Tuesday"),
                Cow::Borrowed("Wednesday"),
                Cow::Borrowed("Thursday"),
                Cow::Borrowed("Friday"),
                Cow::Borrowed("Saturday"),
            ],
            am: Cow::Borrowed("AM"),
            pm: Cow::Borrowed("PM"),
            month_title_pattern: Cow::Borrowed("{month} {year}"),
            day_label_pattern: Cow::Borrowed("{weekday}, {month} {day}, {year}"),
            format_month_title: None,
            format_day_label: None,
        }
    }
}

/// Source of localized calendar display names and date patterns for UI controls such as
/// `rune_headless::DateLabels::from_locale`.
pub trait DateLocaleSource {
    /// Returns localized month names, weekday names, day periods, and heading/day formatters.
    fn date_locale_data(&self) -> DateLocaleData;
}

impl DateLocaleSource for DateLocaleData {
    fn date_locale_data(&self) -> DateLocaleData {
        self.clone()
    }
}