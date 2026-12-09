//! The app-wide translator over a generated [`Catalog`].

use core::fmt::Display;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use fixed_decimal::Decimal;
use rune_core::{Tracked, TrackedToken};

use crate::catalog::{Catalog, Key, LocaleInfo, PluralKey};
use crate::format::{Formats, PluralCategory};

const ROOT_LOCALE: LocaleInfo = LocaleInfo::new("und", "und", "und", false);

/// A translator: the catalog, the current locale, a reactive tracking cell, and each locale's
/// formatters once used. Apps keep one in a `static` and wrap it in macros that resolve keys at
/// compile time.
///
/// Locale 0 is the source locale: every key has a message there, and a lookup the current locale
/// lacks falls back to it.
///
/// Reading any locale-dependent method (`locale`, `info`, `text`, `format`, `plural*`, `integer`,
/// `decimal`, `format_decimal`, `list`, `list_or`) inside a `region`, [`rune_core::Selector`], or
/// [`rune_core::tracked_reads`] scope automatically records a reactive dependency on the active
/// locale. Calling [`I18n::set_locale`] with a new valid index bumps the dependency on the calling
/// thread so those scopes invalidate on the next build. As with [`Tracked`], versions are
/// thread-local to the UI thread; use [`I18n::invalidate`] to mark scopes dirty on the current
/// thread after loading runtime catalog messages or changing the locale from another thread, and
/// [`I18n::locale_revision`] for cross-thread revision checks.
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
        self.revision.load(Ordering::Acquire)
    }

    /// The lightweight [`Copy`] reactive token for this translator's locale cell. Obtaining the
    /// token does not record a read; call [`TrackedToken::record`] inside a scope to subscribe
    /// explicitly, or inspect [`TrackedToken::id`] / [`TrackedToken::version`].
    pub fn locale_token(&self) -> TrackedToken {
        Tracked::token(self.tracked.get_or_init(|| Tracked::new(())))
    }

    /// Increments [`I18n::locale_revision`] and marks this translator's locale cell changed on the
    /// calling thread without altering the active locale index.
    ///
    /// Call this on the UI thread after loading runtime messages for the current locale
    /// ([`Catalog::load_json`] or [`Catalog::load_blob`]), or to propagate a [`I18n::set_locale`]
    /// call made on another thread into this thread's reactive scopes.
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
    /// locales is ignored. When the locale changes, increments [`I18n::locale_revision`] and bumps
    /// the reactive locale cell on the calling thread.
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

    /// The current locale's message for `key`, else the source locale's.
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

    /// The message of plural base `key` for `count`'s CLDR category in the current locale, falling
    /// back through `(current, category)` -> `(current, other)` -> `(source, category)` ->
    /// `(source, other)` -> plural base name. Its placeholders are left for the caller, which
    /// usually passes `count` too.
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

    /// Resolves `category` for plural base `key` in order: `(current, category)` ->
    /// `(current, other)` -> `(source, category)` -> `(source, other)` -> plural base name.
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

    #[inline]
    fn record_read(&self) {
        if rune_core::tracked::is_recording() {
            self.locale_token().record();
        }
    }

    fn plural_form_in(&self, locale: usize, key: PluralKey, category: PluralCategory) -> &'static str {
        let forms = self.catalog.plural_forms(key);
        let pick = |locale: usize, cat: PluralCategory| forms[cat.index()].and_then(|k| self.get_in(locale, k));
        let in_locale = |locale: usize| {
            pick(locale, category)
                .or_else(|| (category != PluralCategory::Other).then(|| pick(locale, PluralCategory::Other)).flatten())
        };
        in_locale(locale)
            .or_else(|| (locale != 0).then(|| in_locale(0)).flatten())
            .unwrap_or_else(|| self.catalog.plural_name(key))
    }

    fn get_in(&self, locale: usize, key: usize) -> Option<&'static str> {
        self.catalog.messages(locale).and_then(|messages| messages.get(key))
    }

    fn get(&self, locale: usize, key: usize) -> Option<&'static str> {
        self.get_in(locale, key).or_else(|| (locale != 0).then(|| self.get_in(0, key)).flatten())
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

fn render_plural(template: &str, count: &dyn Display, args: &[(&str, &dyn Display)]) -> String {
    if args.is_empty() {
        return crate::render(template, &[("count", count)]);
    }
    let mut all: Vec<(&str, &dyn Display)> = Vec::with_capacity(args.len() + 1);
    all.extend_from_slice(args);
    all.push(("count", count));
    crate::render(template, &all)
}

#[cfg(test)]
#[path = "i18n_tests.rs"]
mod tests;
