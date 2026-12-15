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
//!   locale; [`I18n::set_locale`] switches every later lookup and invalidates dependent scopes.
//! - **Templates** use `{{name}}` placeholders ([`render`], [`parts`]); plurals pick the key for the
//!   CLDR category of an unsigned (`u64`), signed (`i64`), or [`Decimal`] count (`base.one`,
//!   `base.few`, `base.other`, ...).
//! - **Formatting** comes from ICU4X's CLDR data on native targets and the browser's `Intl.*`
//!   APIs on `wasm32-unknown-unknown`, built per locale on first use: plural rules, grouped and
//!   decimal numbers, and conjunction/disjunction lists (available directly via [`LocaleFormats`]
//!   without a catalog, or through [`I18n`]).
//! - **Locale detection**: [`system_languages`] reads the OS's preferred languages and
//!   [`negotiate`] matches them to the supported locales by language, likely script, and region.

#[cfg(any(feature = "runtime", feature = "codegen"))]
mod catalog;
#[cfg(feature = "codegen")]
pub mod codegen;
#[cfg(any(feature = "runtime", feature = "codegen"))]
mod format;
#[cfg(feature = "runtime")]
mod i18n;
#[cfg(feature = "runtime")]
mod locale;
#[cfg(feature = "runtime")]
mod system;
#[cfg(feature = "runtime")]
mod template;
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
#[cfg(all(
    feature = "runtime",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
pub use fixed_decimal::Decimal;
#[cfg(feature = "runtime")]
pub use format::LocaleFormats;
#[cfg(any(feature = "runtime", feature = "codegen"))]
pub use format::PluralCategory;
#[cfg(feature = "runtime")]
pub use i18n::I18n;
#[cfg(feature = "runtime")]
pub use locale::negotiate;
#[cfg(feature = "runtime")]
pub use rune_core::DateFieldFormat;
#[cfg(feature = "runtime")]
pub use rune_core::DateOrder;
#[cfg(feature = "runtime")]
pub use rune_core::DateSep;
#[cfg(feature = "runtime")]
pub use rune_core::DecimalSymbols;
#[cfg(feature = "runtime")]
pub use rune_core::HourCycle;
#[cfg(feature = "runtime")]
pub use rune_core::TrackedToken;
#[cfg(feature = "runtime")]
pub use rune_core::Weekday;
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
#[cfg(all(feature = "runtime", target_arch = "wasm32", target_os = "unknown"))]
pub use web_intl::Decimal;
