//! Browser `Intl.*` formatting and locale negotiation backend for `wasm32-unknown-unknown`.
//!
//! Replaces ICU4X (`icu_decimal`, `icu_list`, `icu_locale`, `icu_plurals`, `icu_provider`,
//! `fixed_decimal`, `writeable`) on browser WebAssembly targets so the `.wasm` module carries zero
//! embedded CLDR tables or `regex-automata`, delegating instead to the host browser's
//! `Intl.PluralRules`, `Intl.NumberFormat`, `Intl.ListFormat`, and `Intl.Locale` APIs.

#![forbid(unsafe_code)]

mod datetime;
mod decimal;
mod symbols;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::thread::LocalKey;

use js_sys::{Array, Function, Intl, Object, Reflect};
use wasm_bindgen::{JsCast, JsValue};

use crate::format::{PluralCategory, join_commas};
use crate::locale::normalize_tag_sep;
pub(crate) use datetime::{
    date_locale_data, day_periods, format_date_time, format_relative, month_names, weekday_names,
};
pub use decimal::Decimal;
pub(crate) use symbols::{date_field_format, decimal_symbols, hour_cycle};
use decimal::{
    format_root_decimal, format_root_f64, format_root_integer, reduce_decimal_for_plural,
};

/// Maximum number of cached `Intl.*` formatter instances per thread-local cache.
const MAX_CACHE_ENTRIES: usize = 32;

/// Largest integer exactly representable as an IEEE-754 `f64` (`Number.MAX_SAFE_INTEGER`).
const MAX_SAFE_INT_U64: u64 = (1u64 << 53) - 1;
const MAX_SAFE_INT_I64: i64 = (1i64 << 53) - 1;

#[derive(Clone)]
pub(super) struct CachedMethod {
    pub(super) instance: JsValue,
    pub(super) method: Function,
}

impl CachedMethod {
    pub(super) fn call(&self, arg: &JsValue) -> Option<String> {
        self.method
            .call1(&self.instance, arg)
            .ok()
            .and_then(|v| v.as_string())
    }
}

pub(super) struct SmallCache<K, V> {
    entries: VecDeque<(K, V)>,
}

impl<K, V> SmallCache<K, V> {
    pub(super) const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
        }
    }

    pub(super) fn get_by(&self, mut pred: impl FnMut(&K) -> bool) -> Option<&V> {
        self.entries.iter().find(|(k, _)| pred(k)).map(|(_, v)| v)
    }

    pub(super) fn insert(&mut self, key: K, value: V) {
        if self.entries.len() >= MAX_CACHE_ENTRIES {
            self.entries.pop_front();
        }
        self.entries.push_back((key, value));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NumberFormatKind {
    Integer,
    MaxFraction(u8),
    ExactFraction {
        scale: u8,
        min_integer_digits: u8,
        explicit_plus: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListKind {
    Conjunction,
    Disjunction,
}

type MethodCache<K> = RefCell<SmallCache<(Box<str>, K), Option<CachedMethod>>>;

thread_local! {
    static PLURAL_CACHE: MethodCache<(u8, bool)> = const { RefCell::new(SmallCache::new()) };
    static NUMBER_CACHE: MethodCache<NumberFormatKind> = const { RefCell::new(SmallCache::new()) };
    static LIST_CACHE: MethodCache<ListKind> = const { RefCell::new(SmallCache::new()) };
}

fn cached_method<K: Copy + Eq + 'static>(
    cell: &'static LocalKey<MethodCache<K>>,
    tag: &str,
    kind: K,
    make: impl FnOnce() -> Option<CachedMethod>,
) -> Option<CachedMethod> {
    let hit = cell.with_borrow(|c| c.get_by(|(t, k)| *k == kind && &**t == tag).cloned());
    if let Some(entry) = hit {
        return entry;
    }
    let created = make();
    cell.with_borrow_mut(|c| c.insert((Box::from(tag), kind), created.clone()));
    created
}

fn intl_constructor(name: &str) -> Option<Function> {
    let intl = Reflect::get(&js_sys::global(), &JsValue::from_str("Intl")).ok()?;
    if !intl.is_object() {
        return None;
    }
    Reflect::get(&intl, &JsValue::from_str(name))
        .ok()?
        .dyn_into::<Function>()
        .ok()
}

fn is_root_tag(tag: &str) -> bool {
    tag.is_empty()
        || tag.eq_ignore_ascii_case("und")
        || tag
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("und-") || p.eq_ignore_ascii_case("und_"))
}

fn supports_locale(ctor: &Function, tag: &str) -> bool {
    if is_root_tag(tag) {
        return false;
    }
    let Ok(func) = Reflect::get(ctor.as_ref(), &JsValue::from_str("supportedLocalesOf"))
        .and_then(JsCast::dyn_into::<Function>)
    else {
        return false;
    };
    let locales = Array::of1(&JsValue::from_str(tag));
    func.call1(ctor.as_ref(), locales.as_ref())
        .ok()
        .and_then(|v| v.dyn_into::<Array>().ok())
        .is_some_and(|arr| arr.length() > 0)
}

pub(super) fn intl_ctor_for(name: &str, tag: &str) -> Option<Function> {
    let ctor = intl_constructor(name)?;
    supports_locale(&ctor, tag).then_some(ctor)
}

pub(super) fn construct_intl(ctor: &Function, tag: &str, options: &Object) -> Option<JsValue> {
    let args = Array::of2(&JsValue::from_str(tag), options.as_ref());
    Reflect::construct(ctor, &args).ok()
}

pub(super) fn extract_method(instance: JsValue, name: &str) -> Option<CachedMethod> {
    let method = Reflect::get(&instance, &JsValue::from_str(name))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    Some(CachedMethod { instance, method })
}

pub(super) fn set_str_opt(options: &Object, key: &str, value: &str) -> Option<()> {
    Reflect::set(
        options.as_ref(),
        &JsValue::from_str(key),
        &JsValue::from_str(value),
    )
    .is_ok()
    .then_some(())
}

pub(super) fn set_bool_opt(options: &Object, key: &str, value: bool) -> Option<()> {
    Reflect::set(
        options.as_ref(),
        &JsValue::from_str(key),
        &JsValue::from_bool(value),
    )
    .is_ok()
    .then_some(())
}

pub(super) fn set_u8_opt(options: &Object, key: &str, value: u8) -> Option<()> {
    Reflect::set(
        options.as_ref(),
        &JsValue::from_str(key),
        &JsValue::from_f64(f64::from(value)),
    )
    .is_ok()
    .then_some(())
}

/// Validates and canonicalizes `tag` via `Intl.Locale`, falling back to `"und"` on empty or
/// malformed tags (matching ICU4X's `Locale::try_from_str(tag).unwrap_or(Locale::UNKNOWN)`).
pub(crate) fn canonical_tag(tag: &str) -> Box<str> {
    if tag.is_empty() {
        return Box::from("und");
    }
    let normalized = normalize_tag_sep(tag);
    if let Ok(locale) = Intl::Locale::new(&normalized) {
        return String::from(Object::to_string(&Object::from(locale))).into_boxed_str();
    }
    if intl_constructor("Locale").is_none() && parse_bcp47_fallback(&normalized).is_some() {
        return normalized.into_owned().into_boxed_str();
    }
    Box::from("und")
}

/// Raw and likely-subtag-maximized components of a BCP 47 tag for [`crate::negotiate`].
pub(crate) struct MaximizedTag {
    pub(crate) raw_language: Box<str>,
    pub(crate) raw_region: Option<Box<str>>,
    pub(crate) variants: Box<[Box<str>]>,
    pub(crate) max_language: Box<str>,
    pub(crate) max_script: Option<Box<str>>,
    pub(crate) max_region: Option<Box<str>>,
}

fn is_script_subtag(subtag: &str) -> bool {
    subtag.len() == 4 && subtag.bytes().all(|b| b.is_ascii_alphabetic())
}

fn is_region_subtag(subtag: &str) -> bool {
    (subtag.len() == 2 && subtag.bytes().all(|b| b.is_ascii_alphabetic()))
        || (subtag.len() == 3 && subtag.bytes().all(|b| b.is_ascii_digit()))
}

fn is_variant_subtag(subtag: &str) -> bool {
    match subtag.len() {
        5..=8 => subtag.bytes().all(|b| b.is_ascii_alphanumeric()),
        4 => {
            subtag.as_bytes()[0].is_ascii_digit()
                && subtag.bytes().all(|b| b.is_ascii_alphanumeric())
        }
        _ => false,
    }
}

fn extension_singleton_bit(byte: u8) -> Option<u64> {
    let shift = match byte.to_ascii_lowercase() {
        b'0'..=b'9' => byte - b'0',
        lower @ b'a'..=b'z' => 10 + (lower - b'a'),
        _ => return None,
    };
    Some(1u64 << shift)
}

/// Extracts canonical (ASCII-lowercase, sorted, deduplicated) RFC 5646 variant subtags from a
/// normalized BCP 47 tag, stopping at the first extension or private-use singleton (`-u-`, `-t-`,
/// `-x-`, etc.) so extension subtags such as `-u-va-posix` are never treated as variants.
fn extract_variants_from_tag(tag: &str) -> Box<[Box<str>]> {
    let mut parts = tag.split('-');
    let Some(lang) = parts.next() else {
        return Box::default();
    };
    if lang.len() == 1 {
        return Box::default();
    }
    let mut parts = parts.peekable();
    if parts.peek().is_some_and(|s| is_script_subtag(s)) {
        parts.next();
    }
    if parts.peek().is_some_and(|s| is_region_subtag(s)) {
        parts.next();
    }
    let mut variants: Vec<Box<str>> = Vec::new();
    for subtag in parts {
        if subtag.len() == 1 {
            break;
        }
        if is_variant_subtag(subtag) {
            variants.push(subtag.to_ascii_lowercase().into_boxed_str());
        }
    }
    if variants.is_empty() {
        return Box::default();
    }
    variants.sort_unstable();
    variants.dedup();
    variants.into_boxed_slice()
}

/// Parses `tag` with `new Intl.Locale(tag)` and expands likely subtags with `.maximize()`.
/// Returns `None` on malformed tags.
pub(crate) fn parse_maximized_tag(tag: &str) -> Option<MaximizedTag> {
    if tag.is_empty() {
        return None;
    }
    let normalized = normalize_tag_sep(tag);
    if let Ok(raw) = Intl::Locale::new(&normalized) {
        let max = raw.maximize();
        return Some(MaximizedTag {
            raw_language: String::from(raw.language()).into_boxed_str(),
            raw_region: raw.region().map(|s| String::from(s).into_boxed_str()),
            variants: extract_variants_from_tag(&normalized),
            max_language: String::from(max.language()).into_boxed_str(),
            max_script: max.script().map(|s| String::from(s).into_boxed_str()),
            max_region: max.region().map(|s| String::from(s).into_boxed_str()),
        });
    }
    if intl_constructor("Locale").is_some() {
        return None;
    }
    parse_bcp47_fallback(&normalized)
}

/// Lightweight BCP 47 subtag parser used only when `Intl.Locale` is absent from the JS runtime.
fn parse_bcp47_fallback(tag: &str) -> Option<MaximizedTag> {
    let mut parts = tag.split('-');
    let lang = parts.next()?;
    if !(matches!(lang.len(), 2..=3 | 5..=8) && lang.bytes().all(|b| b.is_ascii_alphabetic())) {
        return None;
    }
    let language = lang.to_ascii_lowercase().into_boxed_str();
    let mut script: Option<Box<str>> = None;
    let mut region: Option<Box<str>> = None;
    let mut variants: Vec<Box<str>> = Vec::new();
    let mut seen_extensions: u64 = 0;
    let mut in_extension = false;
    let mut in_private_use = false;
    let mut expecting_ext_subtag = false;

    for subtag in parts {
        if subtag.is_empty() || !subtag.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        if subtag.len() == 1 && !in_private_use {
            if expecting_ext_subtag {
                return None;
            }
            in_extension = true;
            if subtag.eq_ignore_ascii_case("x") {
                in_private_use = true;
            } else {
                let bit = extension_singleton_bit(subtag.as_bytes()[0])?;
                if seen_extensions & bit != 0 {
                    return None;
                }
                seen_extensions |= bit;
            }
            expecting_ext_subtag = true;
            continue;
        }
        if in_extension {
            if subtag.len() > 8 || (!in_private_use && subtag.len() < 2) {
                return None;
            }
            expecting_ext_subtag = false;
            continue;
        }
        if script.is_none()
            && region.is_none()
            && variants.is_empty()
            && is_script_subtag(subtag)
        {
            let mut s = subtag.to_ascii_lowercase();
            s[..1].make_ascii_uppercase();
            script = Some(s.into_boxed_str());
        } else if region.is_none() && variants.is_empty() && is_region_subtag(subtag) {
            region = Some(subtag.to_ascii_uppercase().into_boxed_str());
        } else if is_variant_subtag(subtag) {
            let lower = subtag.to_ascii_lowercase().into_boxed_str();
            if variants.contains(&lower) {
                return None;
            }
            variants.push(lower);
        } else {
            return None;
        }
    }
    if expecting_ext_subtag {
        return None;
    }
    variants.sort_unstable();
    let variants = if variants.is_empty() {
        Box::default()
    } else {
        variants.into_boxed_slice()
    };

    let (max_script, max_region) = if &*language == "zh" {
        let inferred_script = script.or_else(|| {
            Some(Box::from(match region.as_deref() {
                Some("TW" | "HK" | "MO") => "Hant",
                _ => "Hans",
            }))
        });
        let inferred_region = region.clone().or_else(|| {
            Some(Box::from(match inferred_script.as_deref() {
                Some("Hant") => "TW",
                _ => "CN",
            }))
        });
        (inferred_script, inferred_region)
    } else {
        (script, region.clone())
    };

    Some(MaximizedTag {
        raw_language: language.clone(),
        raw_region: region,
        variants,
        max_language: language,
        max_script,
        max_region,
    })
}

fn make_plural_rules(tag: &str, fraction_digits: u8, is_ordinal: bool) -> Option<CachedMethod> {
    let ctor = intl_ctor_for("PluralRules", tag)?;
    let options = Object::new();
    set_str_opt(
        &options,
        "type",
        if is_ordinal { "ordinal" } else { "cardinal" },
    )?;
    if fraction_digits > 0 {
        set_u8_opt(&options, "minimumFractionDigits", fraction_digits)?;
        set_u8_opt(&options, "maximumFractionDigits", fraction_digits)?;
    }
    extract_method(construct_intl(&ctor, tag, &options)?, "select")
}

fn parse_plural_category(name: &str) -> PluralCategory {
    match name {
        "zero" => PluralCategory::Zero,
        "one" => PluralCategory::One,
        "two" => PluralCategory::Two,
        "few" => PluralCategory::Few,
        "many" => PluralCategory::Many,
        _ => PluralCategory::Other,
    }
}

fn select_plural(tag: &str, fraction_digits: u8, is_ordinal: bool, value: f64) -> PluralCategory {
    let key = (fraction_digits, is_ordinal);
    let Some(rules) = cached_method(&PLURAL_CACHE, tag, key, || {
        make_plural_rules(tag, fraction_digits, is_ordinal)
    }) else {
        return PluralCategory::Other;
    };
    rules
        .call(&JsValue::from_f64(value))
        .map_or(PluralCategory::Other, |name| parse_plural_category(&name))
}

fn reduce_u64_for_plural(count: u64) -> f64 {
    if count <= MAX_SAFE_INT_U64 {
        count as f64
    } else {
        (1_000_000 + (count % 1_000_000)) as f64
    }
}

pub(crate) fn plural(tag: &str, count: u64) -> PluralCategory {
    select_plural(tag, 0, false, reduce_u64_for_plural(count))
}

pub(crate) fn plural_i64(tag: &str, count: i64) -> PluralCategory {
    plural(tag, count.unsigned_abs())
}

pub(crate) fn plural_decimal(tag: &str, count: &Decimal) -> PluralCategory {
    let (_, unsigned) = count.split_sign();
    let (value, fraction_digits) = reduce_decimal_for_plural(unsigned);
    select_plural(tag, fraction_digits, false, value)
}

pub(crate) fn ordinal(tag: &str, count: u64) -> PluralCategory {
    select_plural(tag, 0, true, reduce_u64_for_plural(count))
}

pub(crate) fn ordinal_i64(tag: &str, count: i64) -> PluralCategory {
    ordinal(tag, count.unsigned_abs())
}

fn construct_max_fraction(ctor: &Function, tag: &str, max_fraction: u8) -> Option<JsValue> {
    let options = Object::new();
    set_u8_opt(&options, "maximumFractionDigits", max_fraction)?;
    set_str_opt(&options, "roundingMode", "halfExpand")?;
    construct_intl(ctor, tag, &options).or_else(|| {
        let fallback = Object::new();
        set_u8_opt(&fallback, "maximumFractionDigits", max_fraction)?;
        construct_intl(ctor, tag, &fallback)
    })
}

fn construct_exact_fraction(
    ctor: &Function,
    tag: &str,
    scale: u8,
    min_integer_digits: u8,
    explicit_plus: bool,
) -> Option<JsValue> {
    let options = Object::new();
    if min_integer_digits > 1 {
        set_u8_opt(&options, "minimumIntegerDigits", min_integer_digits)?;
    }
    set_u8_opt(&options, "minimumFractionDigits", scale)?;
    set_u8_opt(&options, "maximumFractionDigits", scale)?;
    if explicit_plus {
        set_str_opt(&options, "signDisplay", "always")?;
    }
    construct_intl(ctor, tag, &options)
}

fn make_number_format(tag: &str, kind: NumberFormatKind) -> Option<CachedMethod> {
    let ctor = intl_ctor_for("NumberFormat", tag)?;
    let instance = match kind {
        NumberFormatKind::Integer => {
            let options = Object::new();
            set_u8_opt(&options, "maximumFractionDigits", 0)?;
            construct_intl(&ctor, tag, &options)?
        }
        NumberFormatKind::MaxFraction(max_fraction) => {
            construct_max_fraction(&ctor, tag, max_fraction).or_else(|| {
                (max_fraction > 20)
                    .then(|| construct_max_fraction(&ctor, tag, 20))
                    .flatten()
            })?
        }
        NumberFormatKind::ExactFraction {
            scale,
            min_integer_digits,
            explicit_plus,
        } => construct_exact_fraction(&ctor, tag, scale, min_integer_digits, explicit_plus)
            .or_else(|| {
                (scale > 20)
                    .then(|| {
                        construct_exact_fraction(&ctor, tag, 20, min_integer_digits, explicit_plus)
                    })
                    .flatten()
            })?,
    };
    extract_method(instance, "format")
}

pub(crate) fn integer(tag: &str, n: i64) -> String {
    let Some(fmt) = cached_method(&NUMBER_CACHE, tag, NumberFormatKind::Integer, || {
        make_number_format(tag, NumberFormatKind::Integer)
    }) else {
        return format_root_integer(n);
    };
    let arg = if (-MAX_SAFE_INT_I64..=MAX_SAFE_INT_I64).contains(&n) {
        JsValue::from_f64(n as f64)
    } else {
        JsValue::from(n)
    };
    if let Some(out) = fmt.call(&arg) {
        return out;
    }
    let text = n.to_string();
    fmt.call(&JsValue::from_str(&text))
        .unwrap_or_else(|| format_root_integer(n))
}

pub(crate) fn decimal_to(tag: &str, n: f64, max_fraction: u8) -> String {
    if !n.is_finite() {
        return format!("{n}");
    }
    let kind = NumberFormatKind::MaxFraction(max_fraction.min(100));
    let Some(fmt) = cached_method(&NUMBER_CACHE, tag, kind, || make_number_format(tag, kind))
    else {
        return format_root_f64(n, max_fraction);
    };
    fmt.call(&JsValue::from_f64(n))
        .unwrap_or_else(|| format_root_f64(n, max_fraction))
}

pub(crate) fn format_decimal(tag: &str, value: &Decimal) -> String {
    let (sign, unsigned) = value.split_sign();
    let (int_part, _) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let leading_zero_pad = int_part.len() > 1 && int_part.starts_with('0');
    if value.fraction_digits() > 100 || (leading_zero_pad && int_part.len() > 21) {
        return format_root_decimal(value);
    }
    let kind = NumberFormatKind::ExactFraction {
        scale: value.fraction_digits() as u8,
        min_integer_digits: if leading_zero_pad {
            int_part.len() as u8
        } else {
            1
        },
        explicit_plus: sign == Some('+'),
    };
    let Some(fmt) = cached_method(&NUMBER_CACHE, tag, kind, || make_number_format(tag, kind))
    else {
        return format_root_decimal(value);
    };
    let input = value.as_str().strip_prefix('+').unwrap_or(value.as_str());
    if let Some(out) = fmt.call(&JsValue::from_str(input))
        && !out.contains('∞')
        && !out.contains("Infinity")
    {
        return out;
    }
    if let Ok(num) = input.parse::<f64>()
        && num.is_finite()
        && let Some(out) = fmt.call(&JsValue::from_f64(num))
        && !out.contains('∞')
        && !out.contains("Infinity")
    {
        return out;
    }
    format_root_decimal(value)
}

fn make_list_format(tag: &str, kind: ListKind) -> Option<CachedMethod> {
    let ctor = intl_ctor_for("ListFormat", tag)?;
    let options = Object::new();
    set_str_opt(&options, "style", "long")?;
    set_str_opt(
        &options,
        "type",
        match kind {
            ListKind::Conjunction => "conjunction",
            ListKind::Disjunction => "disjunction",
        },
    )?;
    extract_method(construct_intl(&ctor, tag, &options)?, "format")
}

pub(crate) fn list<'a>(tag: &str, items: impl Iterator<Item = &'a str> + Clone) -> String {
    format_list(tag, ListKind::Conjunction, items)
}

pub(crate) fn list_or<'a>(tag: &str, items: impl Iterator<Item = &'a str> + Clone) -> String {
    format_list(tag, ListKind::Disjunction, items)
}

fn format_list<'a>(
    tag: &str,
    kind: ListKind,
    items: impl Iterator<Item = &'a str> + Clone,
) -> String {
    let mut probe = items.clone();
    let Some(first) = probe.next() else {
        return String::new();
    };
    let Some(second) = probe.next() else {
        return first.to_owned();
    };
    let Some(fmt) = cached_method(&LIST_CACHE, tag, kind, || make_list_format(tag, kind)) else {
        return join_commas(items);
    };
    let array = Array::new();
    array.push(&JsValue::from_str(first));
    array.push(&JsValue::from_str(second));
    for item in probe {
        array.push(&JsValue::from_str(item));
    }
    fmt.call(array.as_ref())
        .unwrap_or_else(|| join_commas(items))
}

#[cfg(test)]
mod tests {
    use super::{extract_variants_from_tag, parse_bcp47_fallback};

    fn as_strs(variants: &[Box<str>]) -> Vec<&str> {
        variants.iter().map(|s| &**s).collect()
    }

    #[test]
    fn extract_variants_stops_at_extension_singletons() {
        assert!(extract_variants_from_tag("en-US-u-va-posix").is_empty());
        assert!(extract_variants_from_tag("en-US-t-en-valencia").is_empty());
        assert!(extract_variants_from_tag("en-US-x-valencia").is_empty());
        assert_eq!(
            as_strs(&extract_variants_from_tag("ca-ES-VALENCIA-u-nu-latn")),
            ["valencia"]
        );
        assert_eq!(
            as_strs(&extract_variants_from_tag("sl-SI-rozaj-biske-1994")),
            ["1994", "biske", "rozaj"]
        );
    }

    #[test]
    fn fallback_rejects_malformed_extensions_and_duplicates() {
        assert!(parse_bcp47_fallback("en-a-foo-a-bar").is_none());
        assert!(parse_bcp47_fallback("en-a-foo-A-bar").is_none());
        assert!(parse_bcp47_fallback("en-u-123456789").is_none());
        assert!(parse_bcp47_fallback("en-x-123456789").is_none());
        assert!(parse_bcp47_fallback("en-u-a").is_none());
        assert!(parse_bcp47_fallback("ca-valencia-ES").is_none());
        assert!(parse_bcp47_fallback("ca-ES-valencia-valencia").is_none());

        let posix_ext = parse_bcp47_fallback("en-US-u-va-posix").expect("valid extension tag");
        assert!(posix_ext.variants.is_empty());

        let priv_use = parse_bcp47_fallback("en-x-a-b").expect("valid private-use tag");
        assert!(priv_use.variants.is_empty());

        let valencia = parse_bcp47_fallback("ca-ES-VALENCIA-t-es-m0-iso")
            .expect("valid variant with transform extension");
        assert_eq!(as_strs(&valencia.variants), ["valencia"]);
    }
}
