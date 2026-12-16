//! The app-wide translator over a generated [`Catalog`].

use core::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use rune_core::{
    DateFieldFormat, DateLocaleData, DateLocaleSource, DecimalSymbols, HourCycle, NameWidth,
    Tracked, TrackedToken, Weekday,
};

use crate::Decimal;
use crate::catalog::{Catalog, Key, LocaleInfo, PluralKey};
use crate::format::{
    DateSkeleton, Formats, PluralCategory, RelativeNumeric, RelativeUnit, TimeZone,
};

const ROOT_LOCALE: LocaleInfo = LocaleInfo::new("und", "und", "und", false);

/// A translator: the catalog, the current locale, a reactive tracking cell, and each locale's
/// formatters once used. Apps keep one in a `static` and wrap it in macros that resolve keys at
/// compile time.
///
/// Locale 0 is the source locale: every key has a message there, and a lookup the current locale
/// lacks walks its BCP 47 parent locales in the catalog before falling back to locale 0.
///
/// Reading any locale-dependent method (`locale`, `info`, `text`, `format`, `plural*`, `integer`,
/// `decimal`, `format_decimal`, `list`, `list_or`) inside a `region`, [`rune_core::Selector`], or
/// [`rune_core::tracked_reads`] scope automatically records a reactive dependency on the active
/// locale. Calling [`I18n::set_locale`] with a new valid index atomically bumps the dependency so
/// those scopes invalidate on every thread on the next build. Use [`I18n::invalidate`] to mark
/// scopes dirty after loading runtime catalog messages, and [`I18n::locale_revision`] for direct
/// revision checks.
pub struct I18n {
    catalog: &'static Catalog,
    current: AtomicUsize,
    revision: AtomicU64,
    tracked: OnceLock<Tracked<()>>,
    formats: OnceLock<Box<[Formats]>>,
}

impl I18n {
    pub const fn new(catalog: &'static Catalog) -> Self {
        Self {
            catalog,
            current: AtomicUsize::new(0),
            revision: AtomicU64::new(0),
            tracked: OnceLock::new(),
            formats: OnceLock::new(),
        }
    }

    pub fn catalog(&self) -> &'static Catalog {
        self.catalog
    }

    pub fn locales(&self) -> &'static [LocaleInfo] {
        self.catalog.locales()
    }

    /// The current locale's index into [`I18n::locales`], recording a reactive read when called
    /// inside a `region`, [`rune_core::Selector`], or [`rune_core::tracked_reads`] scope.
    pub fn locale(&self) -> usize {
        self.record_read();
        self.locale_untracked()
    }

    /// The current locale's index into [`I18n::locales`] without recording a reactive read: for
    /// event handlers, polls, and logging outside a reactive scope.
    pub fn locale_untracked(&self) -> usize {
        self.current.load(Ordering::Acquire)
    }

    /// A monotonic revision counter incremented whenever [`I18n::set_locale`] changes the active
    /// locale or [`I18n::invalidate`] is called. Does not record a reactive read.
    pub fn locale_revision(&self) -> u64 {
        self.revision
            .load(Ordering::Acquire)
            .wrapping_add(self.catalog.revision())
    }

    /// The lightweight [`Copy`] reactive token for this translator's locale cell. Obtaining the
    /// token does not record a read; call [`TrackedToken::record`] inside a scope to subscribe
    /// explicitly, or inspect [`TrackedToken::id`] / [`TrackedToken::version`].
    pub fn locale_token(&self) -> TrackedToken {
        Tracked::token(self.tracked.get_or_init(|| Tracked::new(())))
    }

    /// Increments [`I18n::locale_revision`] and atomically marks this translator's locale cell
    /// changed across all threads without altering the active locale index.
    ///
    /// Call this after loading runtime messages for the current locale ([`Catalog::load_json`] or
    /// [`Catalog::load_blob`]) so reading scopes rebuild on the next frame.
    pub fn invalidate(&self) {
        self.revision.fetch_add(1, Ordering::Release);
        if let Some(cell) = self.tracked.get() {
            Tracked::touch(cell);
        }
    }

    pub fn info(&self) -> LocaleInfo {
        self.locales().get(self.locale()).or_else(|| self.locales().first()).copied().unwrap_or(ROOT_LOCALE)
    }

    /// The index of the locale whose id is `id`.
    pub fn find_locale(&self, id: &str) -> Option<usize> {
        self.locales().iter().position(|locale| locale.id() == id)
    }

    /// Makes `locale` current for every later lookup. Returns whether it changed; an index past the
    /// locales is ignored. When the locale changes, increments [`I18n::locale_revision`] and
    /// atomically bumps the reactive locale cell across all threads.
    pub fn set_locale(&self, locale: usize) -> bool {
        if locale >= self.locales().len() {
            return false;
        }
        if self.current.swap(locale, Ordering::AcqRel) == locale {
            return false;
        }
        self.invalidate();
        true
    }

    /// The supported locale that best matches `preferred` (see [`crate::negotiate`]), or the source
    /// locale.
    pub fn negotiate<'a>(&self, preferred: impl IntoIterator<Item = &'a str>) -> usize {
        let tags: Vec<&str> = self.locales().iter().map(LocaleInfo::tag).collect();
        crate::negotiate(preferred, &tags).unwrap_or(0)
    }

    /// The current locale's message for `key`, walking its BCP 47 parent locales to the source
    /// locale.
    pub fn text(&self, key: Key) -> &'static str {
        self.text_in(self.locale(), key)
    }

    pub fn text_in(&self, locale: usize, key: Key) -> &'static str {
        self.get(locale, key.index()).unwrap_or_else(|| self.catalog.keys().get(key.index()).copied().unwrap_or(""))
    }

    /// The message for `key` with its `{{name}}` placeholders filled from `args`.
    pub fn format(&self, key: Key, args: &[(&str, &dyn Display)]) -> String {
        crate::render(self.text(key), args)
    }

    /// The message of plural base `key` for `count`'s CLDR category in the current locale, walking
    /// its BCP 47 parent chain to the source locale and trying `(locale, category)` ->
    /// `(locale, other)` at each step before falling back to the plural base name. Its
    /// placeholders are left for the caller, which usually passes `count` too.
    pub fn plural(&self, key: PluralKey, count: u64) -> &'static str {
        let locale = self.locale();
        let category = self.formats_for(locale).plural(count);
        self.plural_form_in(locale, key, category)
    }

    /// As [`I18n::plural`], for a signed integer `count` (uses `count.unsigned_abs()`, so negative
    /// values including `i64::MIN` never overflow).
    pub fn plural_i64(&self, key: PluralKey, count: i64) -> &'static str {
        let locale = self.locale();
        let category = self.formats_for(locale).plural_i64(count);
        self.plural_form_in(locale, key, category)
    }

    /// As [`I18n::plural`], for a [`Decimal`] `count`, preserving visible fractional digits and
    /// trailing zeros (CLDR `v`/`w`/`f`/`t` operands, so `1.0` differs from `1` where the locale's
    /// plural rules distinguish them).
    pub fn plural_decimal(&self, key: PluralKey, count: &Decimal) -> &'static str {
        let locale = self.locale();
        let category = self.formats_for(locale).plural_decimal(count);
        self.plural_form_in(locale, key, category)
    }

    /// Resolves `category` for plural base `key`, walking the current locale's BCP 47 parent
    /// chain to the source locale and checking `(locale, category)` -> `(locale, other)` at each
    /// step before falling back to the plural base name.
    pub fn plural_form(&self, key: PluralKey, category: PluralCategory) -> &'static str {
        self.plural_form_in(self.locale(), key, category)
    }

    /// The plural message for `count` with `{{count}}` and `args` filled in.
    pub fn plural_format(&self, key: PluralKey, count: u64, args: &[(&str, &dyn Display)]) -> String {
        render_plural(self.plural(key, count), &count, args)
    }

    /// The plural message for signed `count` with `{{count}}` and `args` filled in. Pass a custom
    /// `"count"` entry in `args` (such as [`I18n::integer`]) to override the default display.
    pub fn plural_format_i64(&self, key: PluralKey, count: i64, args: &[(&str, &dyn Display)]) -> String {
        render_plural(self.plural_i64(key, count), &count, args)
    }

    /// The plural message for [`Decimal`] `count` with `{{count}}` and `args` filled in. Pass a
    /// custom `"count"` entry in `args` (such as [`I18n::format_decimal`]) to override the default
    /// display.
    pub fn plural_format_decimal(&self, key: PluralKey, count: &Decimal, args: &[(&str, &dyn Display)]) -> String {
        render_plural(self.plural_decimal(key, count), count, args)
    }

    pub fn plural_category(&self, count: u64) -> PluralCategory {
        self.formats().plural(count)
    }

    /// The CLDR cardinal plural category for signed integer `count` in the current locale (uses
    /// `count.unsigned_abs()`, so negative values including `i64::MIN` never overflow).
    pub fn plural_category_i64(&self, count: i64) -> PluralCategory {
        self.formats().plural_i64(count)
    }

    /// The CLDR cardinal plural category for [`Decimal`] `count` in the current locale, preserving
    /// visible fractional digits and trailing zeros (CLDR `v`/`w`/`f`/`t` operands).
    pub fn plural_category_decimal(&self, count: &Decimal) -> PluralCategory {
        self.formats().plural_decimal(count)
    }

    /// `n` with the current locale's digits and grouping (`1,234`, `1.234`, `१,२३४`).
    pub fn integer(&self, n: i64) -> String {
        self.formats().integer(n)
    }

    /// `n` with at most `max_fraction` fraction digits in the current locale (`1.5`, `1,5`).
    pub fn decimal(&self, n: f64, max_fraction: u8) -> String {
        self.formats().decimal_to(n, max_fraction)
    }

    /// `value` formatted with the current locale's digits, grouping, and decimal separator, keeping
    /// its exact scale and trailing fractional zeros.
    pub fn format_decimal(&self, value: &Decimal) -> String {
        self.formats().format_decimal(value)
    }

    /// `items` as the current locale's long conjunction list (`a, b, and c`, `a, b und c`).
    pub fn list<S: AsRef<str>>(&self, items: &[S]) -> String {
        self.formats().list(items.iter().map(AsRef::as_ref))
    }

    /// `items` as the current locale's long disjunction list (`a, b, or c`, `a, b oder c`).
    pub fn list_or<S: AsRef<str>>(&self, items: &[S]) -> String {
        self.formats().list_or(items.iter().map(AsRef::as_ref))
    }

    /// Decimal and thousands-grouping separators for the current locale.
    pub fn decimal_symbols(&self) -> DecimalSymbols {
        self.formats().decimal_symbols()
    }

    /// Short numeric date segment order, separators, and padding rules for the current locale.
    pub fn date_field_format(&self) -> DateFieldFormat {
        self.formats().date_field_format()
    }

    /// Default 12-hour vs. 24-hour clock cycle for the current locale (honoring `-u-hc-*`).
    pub fn hour_cycle(&self) -> HourCycle {
        self.formats().hour_cycle()
    }

    /// The message for `key` evaluated as ICU MessageFormat (also supporting `{{name}}`) with
    /// typed [`crate::Arg`] arguments (`plural`, `selectordinal`, `select`, `#`, nesting).
    pub fn format_args(&self, key: Key, args: &[(&str, crate::icu::Arg<'_>)]) -> String {
        let locale = self.locale();
        let template = self.text_in(locale, key);
        crate::icu::render(template, self.formats_for(locale), args)
    }

    /// The CLDR ordinal plural category for `count` in the current locale.
    pub fn ordinal(&self, count: u64) -> PluralCategory {
        self.formats().ordinal(count)
    }

    /// The CLDR ordinal plural category for signed integer `count` in the current locale (uses
    /// `count.unsigned_abs()` so `i64::MIN` never overflows).
    pub fn ordinal_i64(&self, count: i64) -> PluralCategory {
        self.formats().ordinal_i64(count)
    }

    /// Formats `epoch_ms` as a localized date according to `skeleton` in `tz` (reactive to locale
    /// changes).
    pub fn date(&self, epoch_ms: i64, skeleton: DateSkeleton, tz: TimeZone) -> String {
        self.formats().date_time(epoch_ms, skeleton, tz)
    }

    /// Formats `epoch_ms` as a localized time according to `skeleton` in `tz` (reactive to locale
    /// changes).
    pub fn time(&self, epoch_ms: i64, skeleton: DateSkeleton, tz: TimeZone) -> String {
        self.formats().date_time(epoch_ms, skeleton, tz)
    }

    /// Formats `epoch_ms` as a localized date/time according to `skeleton` in `tz` (reactive to
    /// locale changes).
    pub fn date_time(&self, epoch_ms: i64, skeleton: DateSkeleton, tz: TimeZone) -> String {
        self.formats().date_time(epoch_ms, skeleton, tz)
    }

    /// Formats a relative offset `value` in `unit` in the current locale (reactive to locale
    /// changes).
    pub fn relative(&self, value: i64, unit: RelativeUnit, numeric: RelativeNumeric) -> String {
        self.formats().relative(value, unit, numeric)
    }

    /// Standalone (nominative) month names (`January..December`) at `width` in the current locale
    /// (reactive to locale changes).
    pub fn month_names(&self, width: NameWidth) -> [String; 12] {
        self.formats().month_names(width)
    }

    /// Standalone weekday names (`Sunday..Saturday`) at `width` in the current locale (reactive to
    /// locale changes).
    pub fn weekday_names(&self, width: NameWidth) -> [String; 7] {
        self.formats().weekday_names(width)
    }

    /// Localized 12-hour day-period markers `(AM, PM)` in the current locale (reactive to locale
    /// changes).
    pub fn day_periods(&self) -> (String, String) {
        self.formats().day_periods()
    }

    /// First day of the week for the current locale (honoring `-u-fw-*` and CLDR `weekData`).
    pub fn first_day_of_week(&self) -> Weekday {
        self.formats().first_day_of_week()
    }

    #[inline]
    fn record_read(&self) {
        if rune_core::tracked::is_recording() {
            self.locale_token().record();
            self.catalog.token().record();
        }
    }

    fn plural_form_in(&self, locale: usize, key: PluralKey, category: PluralCategory) -> &'static str {
        let forms = self.catalog.plural_forms(key);
        let req_rtl = self.catalog.is_rtl(locale);
        let pick = |anc: usize, cat: PluralCategory| {
            forms[cat.index()].and_then(|k| self.get_in_for(req_rtl, anc, k))
        };
        let in_locale = |anc: usize| {
            pick(anc, category)
                .or_else(|| (category != PluralCategory::Other).then(|| pick(anc, PluralCategory::Other)).flatten())
        };
        self.catalog
            .fallback_chain(locale)
            .find_map(in_locale)
            .unwrap_or_else(|| self.catalog.plural_name(key))
    }

    fn get_in_for(&self, req_rtl: bool, anc: usize, key: usize) -> Option<&'static str> {
        let messages = self.catalog.messages(anc)?;
        if req_rtl && !self.catalog.is_rtl(anc) {
            messages.get_isolated(key)
        } else {
            messages.get(key)
        }
    }

    fn get(&self, locale: usize, key: usize) -> Option<&'static str> {
        let req_rtl = self.catalog.is_rtl(locale);
        self.catalog
            .fallback_chain(locale)
            .find_map(|anc| self.get_in_for(req_rtl, anc, key))
    }

    fn formats(&self) -> &Formats {
        self.formats_for(self.locale())
    }

    fn formats_for(&self, locale: usize) -> &Formats {
        static ROOT: OnceLock<Formats> = OnceLock::new();
        let all = self.formats.get_or_init(|| self.locales().iter().map(|locale| Formats::new(locale.tag())).collect());
        all.get(locale).or_else(|| all.first()).unwrap_or_else(|| ROOT.get_or_init(Formats::root))
    }
}

impl DateLocaleSource for I18n {
    fn date_locale_data(&self) -> DateLocaleData {
        self.formats().date_locale_data()
    }
}

fn render_plural(template: &str, count: &dyn Display, args: &[(&str, &dyn Display)]) -> String {
    crate::template::render_with_fallback(template, args, Some(("count", count)))
}

#[cfg(test)]
#[path = "i18n_tests.rs"]
mod tests;
