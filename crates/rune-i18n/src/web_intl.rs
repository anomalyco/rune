//! Browser `Intl.*` formatting and locale negotiation backend for `wasm32-unknown-unknown`.
//!
//! Replaces ICU4X (`icu_decimal`, `icu_list`, `icu_locale`, `icu_plurals`, `icu_provider`,
//! `fixed_decimal`, `writeable`) on browser WebAssembly targets so the `.wasm` module carries zero
//! embedded CLDR tables or `regex-automata`, delegating instead to the host browser's
//! `Intl.PluralRules`, `Intl.NumberFormat`, `Intl.ListFormat`, and `Intl.Locale` APIs.

#![forbid(unsafe_code)]

use core::fmt::{self, Write as _};
use core::str::FromStr;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::thread::LocalKey;

use js_sys::{Array, Function, Intl, Object, Reflect};
use wasm_bindgen::{JsCast, JsValue};

use crate::format::{PluralCategory, join_commas};
use crate::locale::normalize_tag_sep;

/// Maximum number of cached `Intl.*` formatter instances per thread-local cache.
const MAX_CACHE_ENTRIES: usize = 32;

/// Largest integer exactly representable as an IEEE-754 `f64` (`Number.MAX_SAFE_INTEGER`).
const MAX_SAFE_INT_U64: u64 = (1u64 << 53) - 1;
const MAX_SAFE_INT_I64: i64 = (1i64 << 53) - 1;

/// Maximum exponent magnitude accepted when parsing scientific-notation decimals, bounding output
/// string allocation against pathological inputs.
const MAX_DECIMAL_EXPONENT: i32 = 1000;

/// Error returned when parsing a string into a [`Decimal`] fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecimalParseError;

impl fmt::Display for DecimalParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid decimal syntax")
    }
}

impl std::error::Error for DecimalParseError {}

/// A decimal number preserving sign, exact scale, and trailing fractional zeros on browser
/// `wasm32-unknown-unknown` targets (lightweight counterpart to `fixed_decimal::Decimal`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Decimal {
    text: Box<str>,
    fraction_digits: u16,
}

impl Default for Decimal {
    fn default() -> Self {
        Self::from(0i32)
    }
}

impl fmt::Display for Decimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl Decimal {
    /// Parses a decimal string (`"-1234.50"`, `"1.0"`, `"1e3"`, `".5"`), preserving sign and
    /// trailing fractional zeros.
    pub fn try_from_str(s: &str) -> Result<Self, DecimalParseError> {
        parse_decimal_str(s)
    }

    /// Parses UTF-8 decimal bytes into a [`Decimal`].
    pub fn try_from_utf8(input: &[u8]) -> Result<Self, DecimalParseError> {
        let s = core::str::from_utf8(input).map_err(|_| DecimalParseError)?;
        parse_decimal_str(s)
    }

    /// Returns `true` if every digit in this decimal is zero.
    pub fn is_zero(&self) -> bool {
        self.text
            .bytes()
            .all(|b| matches!(b, b'0' | b'.' | b'-' | b'+'))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

    pub(crate) fn fraction_digits(&self) -> u16 {
        self.fraction_digits
    }

    fn unsigned_str(&self) -> &str {
        self.text
            .strip_prefix('-')
            .or_else(|| self.text.strip_prefix('+'))
            .unwrap_or(&self.text)
    }
}

impl FromStr for Decimal {
    type Err = DecimalParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_from_str(s)
    }
}

macro_rules! impl_decimal_from_int {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl From<$ty> for Decimal {
                fn from(value: $ty) -> Self {
                    Self { text: value.to_string().into_boxed_str(), fraction_digits: 0 }
                }
            }
        )+
    };
}

impl_decimal_from_int!(
    i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, i128, u128
);

fn parse_decimal_str(input: &str) -> Result<Decimal, DecimalParseError> {
    if input.is_empty() {
        return Err(DecimalParseError);
    }
    let (sign, rest) = match input.as_bytes()[0] {
        b'-' => (Some('-'), &input[1..]),
        b'+' => (Some('+'), &input[1..]),
        _ => (None, input),
    };
    if rest.is_empty() {
        return Err(DecimalParseError);
    }

    let (mantissa, exp) = match rest.find(['e', 'E']) {
        Some(idx) => (&rest[..idx], parse_exponent(&rest[idx + 1..])?),
        None => (rest, 0i32),
    };
    if mantissa.is_empty() {
        return Err(DecimalParseError);
    }

    let (int_raw, frac_raw) = match mantissa.split_once('.') {
        Some((int_part, frac_part)) => {
            if frac_part.is_empty() || frac_part.contains('.') {
                return Err(DecimalParseError);
            }
            (int_part, frac_part)
        }
        None => (mantissa, ""),
    };

    if !int_raw.bytes().all(|b| b.is_ascii_digit())
        || !frac_raw.bytes().all(|b| b.is_ascii_digit())
        || (int_raw.is_empty() && frac_raw.is_empty())
    {
        return Err(DecimalParseError);
    }

    if exp == 0 {
        return build_decimal(sign, trim_leading_zeros(int_raw), frac_raw);
    }

    let mut digits = String::with_capacity(int_raw.len() + frac_raw.len());
    digits.push_str(int_raw);
    digits.push_str(frac_raw);
    let point = i32::try_from(int_raw.len()).map_err(|_| DecimalParseError)?;
    let new_point = point.checked_add(exp).ok_or(DecimalParseError)?;
    let digits_len = i32::try_from(digits.len()).map_err(|_| DecimalParseError)?;

    if new_point <= 0 {
        let pad_zeros = usize::try_from(-new_point).map_err(|_| DecimalParseError)?;
        let mut frac = String::with_capacity(pad_zeros + digits.len());
        for _ in 0..pad_zeros {
            frac.push('0');
        }
        frac.push_str(&digits);
        build_decimal(sign, "0", &frac)
    } else if new_point >= digits_len {
        let pad_zeros = usize::try_from(new_point - digits_len).map_err(|_| DecimalParseError)?;
        let mut int = String::with_capacity(digits.len() + pad_zeros);
        int.push_str(&digits);
        for _ in 0..pad_zeros {
            int.push('0');
        }
        build_decimal(sign, trim_leading_zeros(&int), "")
    } else {
        let split = usize::try_from(new_point).map_err(|_| DecimalParseError)?;
        build_decimal(sign, trim_leading_zeros(&digits[..split]), &digits[split..])
    }
}

fn build_decimal(
    sign: Option<char>,
    int_part: &str,
    frac_part: &str,
) -> Result<Decimal, DecimalParseError> {
    let fraction_digits = u16::try_from(frac_part.len()).map_err(|_| DecimalParseError)?;
    let extra = if frac_part.is_empty() {
        0
    } else {
        1 + frac_part.len()
    };
    let mut out = String::with_capacity(usize::from(sign.is_some()) + int_part.len() + extra);
    if let Some(ch) = sign {
        out.push(ch);
    }
    out.push_str(int_part);
    if !frac_part.is_empty() {
        out.push('.');
        out.push_str(frac_part);
    }
    Ok(Decimal {
        text: out.into_boxed_str(),
        fraction_digits,
    })
}

fn parse_exponent(s: &str) -> Result<i32, DecimalParseError> {
    if s.is_empty() {
        return Err(DecimalParseError);
    }
    let (neg, digits) = match s.as_bytes()[0] {
        b'-' => (true, &s[1..]),
        b'+' => (false, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(DecimalParseError);
    }
    let mut val = 0i32;
    for b in digits.bytes() {
        val = val.saturating_mul(10).saturating_add(i32::from(b - b'0'));
        if val > MAX_DECIMAL_EXPONENT {
            return Err(DecimalParseError);
        }
    }
    Ok(if neg { -val } else { val })
}

fn trim_leading_zeros(digits: &str) -> &str {
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() { "0" } else { trimmed }
}

#[derive(Clone)]
struct CachedMethod {
    instance: JsValue,
    method: Function,
}

impl CachedMethod {
    fn call(&self, arg: &JsValue) -> Option<String> {
        self.method
            .call1(&self.instance, arg)
            .ok()
            .and_then(|v| v.as_string())
    }
}

struct SmallCache<K, V> {
    entries: VecDeque<(K, V)>,
}

impl<K, V> SmallCache<K, V> {
    const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
        }
    }

    fn get_by(&self, mut pred: impl FnMut(&K) -> bool) -> Option<&V> {
        self.entries.iter().find(|(k, _)| pred(k)).map(|(_, v)| v)
    }

    fn insert(&mut self, key: K, value: V) {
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
    ExactFraction { scale: u8, explicit_plus: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListKind {
    Conjunction,
    Disjunction,
}

type MethodCache<K> = RefCell<SmallCache<(Box<str>, K), Option<CachedMethod>>>;

thread_local! {
    static PLURAL_CACHE: MethodCache<u8> = const { RefCell::new(SmallCache::new()) };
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

fn construct_intl(ctor: &Function, tag: &str, options: &Object) -> Option<JsValue> {
    let args = Array::of2(&JsValue::from_str(tag), options.as_ref());
    Reflect::construct(ctor, &args).ok().or_else(|| {
        if tag != "und" {
            let fallback = Array::of2(&JsValue::from_str("und"), options.as_ref());
            Reflect::construct(ctor, &fallback).ok()
        } else {
            None
        }
    })
}

fn extract_method(instance: JsValue, name: &str) -> Option<CachedMethod> {
    let method = Reflect::get(&instance, &JsValue::from_str(name))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    Some(CachedMethod { instance, method })
}

fn set_str_opt(options: &Object, key: &str, value: &str) -> Option<()> {
    Reflect::set(
        options.as_ref(),
        &JsValue::from_str(key),
        &JsValue::from_str(value),
    )
    .is_ok()
    .then_some(())
}

fn set_u8_opt(options: &Object, key: &str, value: u8) -> Option<()> {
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
    pub(crate) max_language: Box<str>,
    pub(crate) max_script: Option<Box<str>>,
    pub(crate) max_region: Option<Box<str>>,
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
    let mut in_extension = false;

    for subtag in parts {
        if subtag.is_empty() || !subtag.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        if subtag.len() == 1 {
            in_extension = true;
            continue;
        }
        if in_extension {
            continue;
        }
        if script.is_none()
            && region.is_none()
            && subtag.len() == 4
            && subtag.bytes().all(|b| b.is_ascii_alphabetic())
        {
            let mut s = subtag.to_ascii_lowercase();
            s[..1].make_ascii_uppercase();
            script = Some(s.into_boxed_str());
        } else if region.is_none()
            && ((subtag.len() == 2 && subtag.bytes().all(|b| b.is_ascii_alphabetic()))
                || (subtag.len() == 3 && subtag.bytes().all(|b| b.is_ascii_digit())))
        {
            region = Some(subtag.to_ascii_uppercase().into_boxed_str());
        }
    }

    Some(MaximizedTag {
        raw_language: language.clone(),
        raw_region: region.clone(),
        max_language: language,
        max_script: script,
        max_region: region,
    })
}

fn make_plural_rules(tag: &str, fraction_digits: u8) -> Option<CachedMethod> {
    let ctor = intl_constructor("PluralRules")?;
    let options = Object::new();
    set_str_opt(&options, "type", "cardinal")?;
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

fn select_plural(
    tag: &str,
    fraction_digits: u8,
    value: f64,
    fallback_is_one: bool,
) -> PluralCategory {
    let fallback = if fallback_is_one {
        PluralCategory::One
    } else {
        PluralCategory::Other
    };
    let Some(rules) = cached_method(&PLURAL_CACHE, tag, fraction_digits, || {
        make_plural_rules(tag, fraction_digits)
    }) else {
        return fallback;
    };
    rules
        .call(&JsValue::from_f64(value))
        .map_or(fallback, |name| parse_plural_category(&name))
}

fn reduce_u64_for_plural(count: u64) -> f64 {
    if count <= MAX_SAFE_INT_U64 {
        count as f64
    } else {
        // Preserve n != 0, n >= 1_000_000, and exact remainders mod 10 / 100 / 1_000 / 1_000_000
        // (covering every CLDR cardinal integer rule, including French/Spanish/Italian millions)
        // within IEEE-754 `f64`'s exact integer range.
        (1_000_000 + (count % 1_000_000)) as f64
    }
}

fn reduce_int_str_for_plural(int_part: &str) -> f64 {
    if int_part.len() <= 15 {
        int_part.parse::<u64>().unwrap_or(0) as f64
    } else {
        let tail = &int_part[int_part.len() - 6..];
        (1_000_000 + tail.parse::<u64>().unwrap_or(0)) as f64
    }
}

fn reduce_int_str_for_plural_with_frac(int_part: &str, frac_part: &str) -> u64 {
    if int_part.len() <= 6 {
        int_part.parse::<u64>().unwrap_or(0)
    } else if frac_part.bytes().all(|b| b == b'0') {
        let tail = &int_part[int_part.len() - 6..];
        1_000_000 + tail.parse::<u64>().unwrap_or(0)
    } else {
        let tail = &int_part[int_part.len() - 3..];
        1_000 + tail.parse::<u64>().unwrap_or(0)
    }
}

pub(crate) fn plural(tag: &str, count: u64) -> PluralCategory {
    select_plural(tag, 0, reduce_u64_for_plural(count), count == 1)
}

pub(crate) fn plural_i64(tag: &str, count: i64) -> PluralCategory {
    plural(tag, count.unsigned_abs())
}

pub(crate) fn plural_decimal(tag: &str, count: &Decimal) -> PluralCategory {
    let unsigned = count.unsigned_str();
    let (int_part, frac_part) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let fraction_digits = count.fraction_digits().min(20) as u8;
    let fallback_is_one = count.fraction_digits() == 0 && int_part == "1";

    if frac_part.is_empty() {
        return select_plural(tag, 0, reduce_int_str_for_plural(int_part), fallback_is_one);
    }

    let value = if int_part.len() + frac_part.len() <= 15 {
        unsigned.parse::<f64>().unwrap_or(0.0)
    } else {
        let reduced_int = reduce_int_str_for_plural_with_frac(int_part, frac_part);
        let frac_keep = usize::from(fraction_digits).min(frac_part.len());
        let mut buf = String::with_capacity(16 + frac_keep);
        write!(buf, "{reduced_int}.{}", &frac_part[..frac_keep]).ok();
        buf.parse::<f64>().unwrap_or(reduced_int as f64)
    };
    select_plural(tag, fraction_digits, value, fallback_is_one)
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
    explicit_plus: bool,
) -> Option<JsValue> {
    let options = Object::new();
    set_u8_opt(&options, "minimumFractionDigits", scale)?;
    set_u8_opt(&options, "maximumFractionDigits", scale)?;
    if explicit_plus {
        set_str_opt(&options, "signDisplay", "always")?;
    }
    construct_intl(ctor, tag, &options)
}

fn make_number_format(tag: &str, kind: NumberFormatKind) -> Option<CachedMethod> {
    let ctor = intl_constructor("NumberFormat")?;
    let instance = match kind {
        NumberFormatKind::Integer => {
            let options = Object::new();
            set_u8_opt(&options, "maximumFractionDigits", 0)?;
            construct_intl(&ctor, tag, &options)?
        }
        NumberFormatKind::MaxFraction(max_fraction) => {
            let clamped = max_fraction.min(100);
            construct_max_fraction(&ctor, tag, clamped).or_else(|| {
                (clamped > 20)
                    .then(|| construct_max_fraction(&ctor, tag, 20))
                    .flatten()
            })?
        }
        NumberFormatKind::ExactFraction {
            scale,
            explicit_plus,
        } => {
            let clamped = scale.min(100);
            construct_exact_fraction(&ctor, tag, clamped, explicit_plus).or_else(|| {
                (clamped > 20)
                    .then(|| construct_exact_fraction(&ctor, tag, 20, explicit_plus))
                    .flatten()
            })?
        }
    };
    extract_method(instance, "format")
}

pub(crate) fn integer(tag: &str, n: i64) -> String {
    let Some(fmt) = cached_method(&NUMBER_CACHE, tag, NumberFormatKind::Integer, || {
        make_number_format(tag, NumberFormatKind::Integer)
    }) else {
        return n.to_string();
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
    fmt.call(&JsValue::from_str(&text)).unwrap_or(text)
}

pub(crate) fn decimal_to(tag: &str, n: f64, max_fraction: u8) -> String {
    if !n.is_finite() {
        return format!("{n}");
    }
    let kind = NumberFormatKind::MaxFraction(max_fraction);
    let Some(fmt) = cached_method(&NUMBER_CACHE, tag, kind, || make_number_format(tag, kind))
    else {
        return format!("{n}");
    };
    fmt.call(&JsValue::from_f64(n))
        .unwrap_or_else(|| format!("{n}"))
}

pub(crate) fn format_decimal(tag: &str, value: &Decimal) -> String {
    let kind = NumberFormatKind::ExactFraction {
        scale: value.fraction_digits().min(100) as u8,
        explicit_plus: value.as_str().starts_with('+'),
    };
    let Some(fmt) = cached_method(&NUMBER_CACHE, tag, kind, || make_number_format(tag, kind))
    else {
        return value.to_string();
    };
    let input = value.as_str().strip_prefix('+').unwrap_or(value.as_str());
    if let Some(out) = fmt.call(&JsValue::from_str(input)) {
        return out;
    }
    if let Ok(num) = input.parse::<f64>()
        && let Some(out) = fmt.call(&JsValue::from_f64(num))
    {
        return out;
    }
    value.to_string()
}

fn make_list_format(tag: &str, kind: ListKind) -> Option<CachedMethod> {
    let ctor = intl_constructor("ListFormat")?;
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
