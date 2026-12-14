//! CLDR formatting for one locale from ICU4X's compiled data on native targets and the browser's
//! `Intl.*` APIs on `wasm32-unknown-unknown`, each formatter built on first use.

#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use std::sync::OnceLock;

#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use fixed_decimal::{Decimal, FloatPrecision, SignedRoundingMode, UnsignedRoundingMode};
#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use icu_decimal::DecimalFormatter;
#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use icu_decimal::options::DecimalFormatterOptions;
#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use icu_list::ListFormatter;
#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use icu_list::options::{ListFormatterOptions, ListLength};
#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use icu_locale::Locale;
#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use icu_plurals::{PluralOperands, PluralRules};
#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use writeable::Writeable;

#[cfg(all(feature = "runtime", target_arch = "wasm32", target_os = "unknown"))]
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

    #[cfg(all(
        feature = "runtime",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    fn from_icu(category: icu_plurals::PluralCategory) -> Self {
        match category {
            icu_plurals::PluralCategory::Zero => Self::Zero,
            icu_plurals::PluralCategory::One => Self::One,
            icu_plurals::PluralCategory::Two => Self::Two,
            icu_plurals::PluralCategory::Few => Self::Few,
            icu_plurals::PluralCategory::Many => Self::Many,
            icu_plurals::PluralCategory::Other => Self::Other,
        }
    }
}

/// One locale's formatters. A formatter whose data is missing for the locale falls back to the
/// root locale's; without either, plurals read `other`, numbers show ASCII digits and lists join
/// with commas.
#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
pub(crate) struct Formats {
    locale: Locale,
    plurals: OnceLock<Option<PluralRules>>,
    decimal: OnceLock<Option<DecimalFormatter>>,
    list: OnceLock<Option<ListFormatter>>,
    list_or: OnceLock<Option<ListFormatter>>,
}

#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
impl Formats {
    pub(crate) fn new(tag: &str) -> Self {
        Self {
            locale: Locale::try_from_str(tag).unwrap_or(Locale::UNKNOWN),
            plurals: OnceLock::new(),
            decimal: OnceLock::new(),
            list: OnceLock::new(),
            list_or: OnceLock::new(),
        }
    }

    pub(crate) fn root() -> Self {
        Self {
            locale: Locale::UNKNOWN,
            plurals: OnceLock::new(),
            decimal: OnceLock::new(),
            list: OnceLock::new(),
            list_or: OnceLock::new(),
        }
    }

    pub(crate) fn plural(&self, count: u64) -> PluralCategory {
        self.plural_operands(count)
    }

    pub(crate) fn plural_i64(&self, count: i64) -> PluralCategory {
        self.plural_operands(count.unsigned_abs())
    }

    pub(crate) fn plural_decimal(&self, count: &Decimal) -> PluralCategory {
        self.plural_operands(count)
    }

    fn plural_operands(&self, operands: impl Into<PluralOperands>) -> PluralCategory {
        let rules = self.plurals.get_or_init(|| {
            PluralRules::try_new_cardinal((&self.locale).into())
                .or_else(|_| PluralRules::try_new_cardinal(Locale::UNKNOWN.into()))
                .ok()
        });
        rules.as_ref().map_or(PluralCategory::Other, |rules| {
            PluralCategory::from_icu(rules.category_for(operands))
        })
    }

    /// `n` with the locale's digits and grouping, as `Intl.NumberFormat(locale)` shows an integer.
    pub(crate) fn integer(&self, n: i64) -> String {
        self.format(&Decimal::from(n))
    }

    /// `n` rounded half away from zero to at most `max_fraction` digits, trailing zeros dropped,
    /// as `Intl.NumberFormat(locale, { maximumFractionDigits })` shows it.
    pub(crate) fn decimal_to(&self, n: f64, max_fraction: u8) -> String {
        let Ok(mut value) = Decimal::try_from_f64(n, FloatPrecision::RoundTrip) else {
            return format!("{n}");
        };
        value.round_with_mode(
            -i16::from(max_fraction),
            SignedRoundingMode::Unsigned(UnsignedRoundingMode::HalfExpand),
        );
        value.absolute.trim_end();
        self.format(&value)
    }

    /// The items joined as the locale's long conjunction (`a, b and c`, `a, b und c`).
    pub(crate) fn list<'a>(&self, items: impl Iterator<Item = &'a str> + Clone) -> String {
        let formatter = self.list.get_or_init(|| {
            let options = ListFormatterOptions::default().with_length(ListLength::Wide);
            ListFormatter::try_new_and((&self.locale).into(), options)
                .or_else(|_| ListFormatter::try_new_and(Locale::UNKNOWN.into(), options))
                .ok()
        });
        match formatter {
            Some(formatter) => formatter.format(items).write_to_string().into_owned(),
            None => join_commas(items),
        }
    }

    /// The items joined as the locale's long disjunction (`a, b, or c`, `a, b oder c`).
    pub(crate) fn list_or<'a>(&self, items: impl Iterator<Item = &'a str> + Clone) -> String {
        let formatter = self.list_or.get_or_init(|| {
            let options = ListFormatterOptions::default().with_length(ListLength::Wide);
            ListFormatter::try_new_or((&self.locale).into(), options)
                .or_else(|_| ListFormatter::try_new_or(Locale::UNKNOWN.into(), options))
                .ok()
        });
        match formatter {
            Some(formatter) => formatter.format(items).write_to_string().into_owned(),
            None => join_commas(items),
        }
    }

    pub(crate) fn format_decimal(&self, value: &Decimal) -> String {
        self.format(value)
    }

    fn format(&self, value: &Decimal) -> String {
        let formatter = self.decimal.get_or_init(|| {
            DecimalFormatter::try_new((&self.locale).into(), DecimalFormatterOptions::default())
                .or_else(|_| {
                    DecimalFormatter::try_new(
                        Locale::UNKNOWN.into(),
                        DecimalFormatterOptions::default(),
                    )
                })
                .ok()
        });
        match formatter {
            Some(formatter) => formatter.format(value).write_to_string().into_owned(),
            None => value.to_string(),
        }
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
}

#[cfg(feature = "runtime")]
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
/// Each underlying ICU4X formatter is built on first use. An empty or invalid tag falls back to
/// the CLDR root locale (`und`).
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
}

#[cfg(all(test, feature = "runtime"))]
#[path = "format_tests.rs"]
mod tests;
