//! # rune-i18n
//!
//! Message catalogs for Rune apps, laid out for lookups that cost an index:
//!
//! - **Catalogs are data generated at build time.** An app keeps its catalogs as flat JSON files,
//!   one per locale and layer, and its build script runs `codegen::generate` (feature
//!   `codegen`). Each locale becomes one text blob plus a span table that `include_str!` and
//!   `include_bytes!` embed, so nothing parses, allocates or relocates at launch, and a locale
//!   added to the folder is in the next build.
//! - **Keys are checked at compile time.** [`Key::named`] and [`PluralKey::named`] are `const fn`s
//!   that binary-search the generated key list, so an app macro turns a key name into an index in a
//!   `const` and a typo fails the build.
//! - **[`I18n`]** holds the current locale in an atomic with automatic [`rune_core::Tracked`]
//!   invalidation: [`I18n::text`] reads a slice of the locale's blob (recording a reactive read
//!   inside `region`, `Selector`, or `tracked_reads` scopes) and falls back to the first (source)
//!   locale; [`I18n::set_locale`] switches every later lookup and invalidates dependent scopes,
//!   and publishing a runtime locale into [`Catalog`] invalidates readers automatically.
//! - **Templates & ICU MessageFormat**: `{{name}}` placeholders ([`render`], [`parts`]), plural
//!   key families (`base.one`, `base.few`, `base.other`, ...), and full ICU MessageFormat via
//!   [`I18n::format_args`] (`plural`, `selectordinal`, `select`, `=N`, `offset:N`, `#`, nesting).
//! - **Formatting** comes from compact first-party CLDR tables on native and non-browser targets,
//!   and the browser's `Intl.*` APIs on `wasm32-unknown-unknown` (`0 B` of CLDR tables on web):
//!   cardinal/ordinal plurals, numbers, lists, dates/times, relative time, and standalone/format
//!   calendar names (directly via [`LocaleFormats`] or reactively via [`I18n`]).
//! - **Locale detection & lazy loading**: [`system_languages`] reads the OS's preferred languages,
//!   [`negotiate`] matches them to supported locales (excluding `en-XA`/`ar-XB` pseudo-locales),
//!   and [`LocaleLoader`] fetches missing fallback-chain blobs before flipping [`I18n::set_locale`].

#[cfg(any(feature = "runtime", feature = "codegen"))]
mod catalog;
#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
mod cldr;
#[cfg(feature = "codegen")]
pub mod codegen;
#[cfg(feature = "runtime")]
mod decimal;
#[cfg(any(feature = "runtime", feature = "codegen"))]
mod format;
#[cfg(feature = "runtime")]
mod i18n;
#[cfg(any(feature = "runtime", feature = "codegen"))]
mod icu;
#[cfg(feature = "runtime")]
mod loader;
#[cfg(feature = "runtime")]
mod locale;
#[cfg(any(feature = "runtime", feature = "codegen"))]
mod packed_keys;
#[cfg(feature = "runtime")]
mod system;
#[cfg(feature = "runtime")]
mod template;
#[cfg(feature = "runtime")]
mod tz;
#[cfg(all(feature = "runtime", target_arch = "wasm32", target_os = "unknown"))]
mod web_intl;

#[cfg(feature = "runtime")]
pub use catalog::Catalog;
#[cfg(feature = "runtime")]
pub use catalog::Key;
#[cfg(feature = "runtime")]
pub use catalog::LocaleInfo;
#[cfg(feature = "runtime")]
pub use catalog::Messages;
#[cfg(feature = "runtime")]
pub use catalog::PluralKey;
#[cfg(feature = "runtime")]
pub use catalog::find;
#[cfg(feature = "runtime")]
pub use decimal::Decimal;
#[cfg(feature = "runtime")]
pub use decimal::DecimalParseError;
#[cfg(feature = "runtime")]
pub use decimal::FloatPrecision;
#[cfg(feature = "runtime")]
pub use decimal::Sign;
#[cfg(feature = "runtime")]
pub use format::DateSkeleton;
#[cfg(feature = "runtime")]
pub use format::LocaleFormats;
#[cfg(any(feature = "runtime", feature = "codegen"))]
pub use format::PluralCategory;
#[cfg(feature = "runtime")]
pub use format::RelativeNumeric;
#[cfg(feature = "runtime")]
pub use format::RelativeUnit;
#[cfg(feature = "runtime")]
pub use format::TimeZone;
#[cfg(feature = "runtime")]
pub use i18n::I18n;
#[cfg(feature = "runtime")]
pub use icu::Arg;
#[cfg(any(feature = "runtime", feature = "codegen"))]
pub use icu::validate_icu;
#[cfg(feature = "runtime")]
pub use loader::LocaleFetchTarget;
#[cfg(feature = "runtime")]
pub use loader::LocaleFetcher;
#[cfg(feature = "runtime")]
pub use loader::LocaleLoader;
#[cfg(feature = "runtime")]
pub use locale::negotiate;
#[cfg(feature = "runtime")]
pub use packed_keys::PackedKeys;
#[cfg(feature = "runtime")]
pub use rune_core::DateFieldFormat;
#[cfg(feature = "runtime")]
pub use rune_core::DateLocaleData;
#[cfg(feature = "runtime")]
pub use rune_core::DateLocaleSource;
#[cfg(feature = "runtime")]
pub use rune_core::DateOrder;
#[cfg(feature = "runtime")]
pub use rune_core::DateSep;
#[cfg(feature = "runtime")]
pub use rune_core::DecimalSymbols;
#[cfg(feature = "runtime")]
pub use rune_core::HourCycle;
#[cfg(feature = "runtime")]
pub use rune_core::NameWidth;
#[cfg(feature = "runtime")]
pub use rune_core::TrackedToken;
#[cfg(feature = "runtime")]
pub use rune_core::Weekday;
#[cfg(feature = "runtime")]
pub use rune_time::CivilDateTime;
#[cfg(feature = "runtime")]
pub use rune_time::CivilError;
#[cfg(feature = "runtime")]
pub use system::posix_languages;
#[cfg(feature = "runtime")]
pub use system::system_languages;
#[cfg(feature = "runtime")]
pub use template::Part;
#[cfg(feature = "runtime")]
pub use template::parts;
#[cfg(feature = "runtime")]
pub use template::render;
#[cfg(feature = "runtime")]
pub use tz::Disambiguation;
#[cfg(feature = "runtime")]
pub use tz::IanaTimeZone;
#[cfg(feature = "runtime")]
pub use tz::LocalMapping;
#[cfg(feature = "runtime")]
pub use tz::TimeZoneError;