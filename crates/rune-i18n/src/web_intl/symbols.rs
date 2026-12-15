//! Browser `Intl.*` decimal, date-format, and hour-cycle metadata extraction for
//! `wasm32-unknown-unknown`, with bounded thread-local caching and `rune_core::locale` fallback.

use std::cell::RefCell;

use js_sys::{Array, Function, Object, Reflect};
use rune_core::hour_cycle::{self, HourCycle};
use rune_core::{DateFieldFormat, DateOrder, DecimalSymbols};
use wasm_bindgen::{JsCast, JsValue};

use super::{SmallCache, construct_intl, intl_ctor_for, set_str_opt};

/// UTC epoch milliseconds for `2026-03-09T12:00:00Z` (distinct single-digit month `3` and day `9`
/// so numeric vs. two-digit padding and `Mdy`/`Dmy`/`Ymd` order are unambiguous).
const PROBE_DATE_MS: f64 = 1_773_057_600_000.0;

thread_local! {
    static DECIMAL_SYMBOLS_CACHE: RefCell<SmallCache<Box<str>, DecimalSymbols>> =
        const { RefCell::new(SmallCache::new()) };
    static DATE_FORMAT_CACHE: RefCell<SmallCache<Box<str>, DateFieldFormat>> =
        const { RefCell::new(SmallCache::new()) };
    static HOUR_CYCLE_CACHE: RefCell<SmallCache<Box<str>, HourCycle>> =
        const { RefCell::new(SmallCache::new()) };
}

pub(crate) fn decimal_symbols(tag: &str) -> DecimalSymbols {
    if let Some(hit) = DECIMAL_SYMBOLS_CACHE.with_borrow(|c| c.get_by(|k| &**k == tag).copied()) {
        return hit;
    }
    let resolved = query_decimal_symbols(tag).unwrap_or_else(|| DecimalSymbols::from_locale(tag));
    DECIMAL_SYMBOLS_CACHE.with_borrow_mut(|c| c.insert(Box::from(tag), resolved));
    resolved
}

pub(crate) fn date_field_format(tag: &str) -> DateFieldFormat {
    if let Some(hit) = DATE_FORMAT_CACHE.with_borrow(|c| c.get_by(|k| &**k == tag).copied()) {
        return hit;
    }
    let resolved = query_date_field_format(tag).unwrap_or_else(|| DateFieldFormat::from_locale(tag));
    DATE_FORMAT_CACHE.with_borrow_mut(|c| c.insert(Box::from(tag), resolved));
    resolved
}

pub(crate) fn hour_cycle(tag: &str) -> HourCycle {
    if let Some(hit) = HOUR_CYCLE_CACHE.with_borrow(|c| c.get_by(|k| &**k == tag).copied()) {
        return hit;
    }
    let resolved = query_hour_cycle(tag)
        .or_else(|| hour_cycle::from_locale_tag(tag))
        .unwrap_or(HourCycle::H24);
    HOUR_CYCLE_CACHE.with_borrow_mut(|c| c.insert(Box::from(tag), resolved));
    resolved
}

fn query_decimal_symbols(tag: &str) -> Option<DecimalSymbols> {
    let ctor = intl_ctor_for("NumberFormat", tag)?;
    let instance = construct_intl(&ctor, tag, &Object::new())?;
    let parts = call_format_to_parts(&instance, &JsValue::from_f64(12_345.6))?;
    let mut decimal = None;
    let mut grouping = None;
    for i in 0..parts.length() {
        let item = parts.get(i);
        let Some((kind, val)) = part_pair(&item) else { continue };
        let mut chars = val.chars();
        let (Some(ch), None) = (chars.next(), chars.next()) else { continue };
        if kind == "decimal" && decimal.is_none() {
            decimal = Some(ch);
        } else if kind == "group" && grouping.is_none() {
            grouping = Some(ch);
        }
    }
    Some(DecimalSymbols::new(decimal?, grouping))
}

fn query_date_field_format(tag: &str) -> Option<DateFieldFormat> {
    let ctor = intl_ctor_for("DateTimeFormat", tag)?;
    // Prefer `dateStyle: "short"` so locales like `de-DE` (`"09.03.26"`) and `ja-JP`
    // (`"2026/03/09"`) preserve their CLDR two-digit month/day padding; fall back to explicit
    // numeric fields on older hosts.
    let short_opts = Object::new();
    let short_instance = set_str_opt(&short_opts, "dateStyle", "short")
        .and_then(|()| set_str_opt(&short_opts, "timeZone", "UTC"))
        .and_then(|()| construct_intl(&ctor, tag, &short_opts));
    if let Some(instance) = short_instance
        && let Some(parts) = call_format_to_parts(&instance, &JsValue::from_f64(PROBE_DATE_MS))
        && let Some(fmt) = parse_date_parts(&parts)
    {
        return Some(fmt);
    }

    let num_opts = Object::new();
    set_str_opt(&num_opts, "year", "numeric")?;
    set_str_opt(&num_opts, "month", "numeric")?;
    set_str_opt(&num_opts, "day", "numeric")?;
    set_str_opt(&num_opts, "timeZone", "UTC")?;
    let instance = construct_intl(&ctor, tag, &num_opts)?;
    let parts = call_format_to_parts(&instance, &JsValue::from_f64(PROBE_DATE_MS))?;
    let parsed = parse_date_parts(&parts)?;
    let fallback = DateFieldFormat::from_locale(tag);
    Some(parsed.with_padding(
        parsed.pad_month() || fallback.pad_month(),
        parsed.pad_day() || fallback.pad_day(),
    ))
}

fn parse_date_parts(parts: &Array) -> Option<DateFieldFormat> {
    let mut fields = [0u8; 3];
    let mut count = 0usize;
    let mut seps = [String::new(), String::new(), String::new()];
    let mut pad_month = false;
    let mut pad_day = false;

    for i in 0..parts.length() {
        let item = parts.get(i);
        let Some((kind, raw_val)) = part_pair(&item) else { continue };
        let val = strip_bidi(&raw_val);
        match kind.as_str() {
            "year" | "month" | "day" if count < 3 => {
                let id = match kind.as_str() {
                    "year" => 1,
                    "month" => {
                        pad_month = val.chars().filter(char::is_ascii_digit).count() >= 2;
                        2
                    }
                    _ => {
                        pad_day = val.chars().filter(char::is_ascii_digit).count() >= 2;
                        3
                    }
                };
                fields[count] = id;
                count += 1;
            }
            "literal" if count > 0 && count <= 3 => {
                seps[count - 1].push_str(&val);
            }
            _ => {}
        }
    }

    if count != 3 {
        return None;
    }
    let order = match fields {
        [1, 2, 3] => DateOrder::Ymd,
        [2, 3, 1] => DateOrder::Mdy,
        [3, 2, 1] => DateOrder::Dmy,
        _ => return None,
    };
    Some(DateFieldFormat::custom(order, &seps[0], &seps[1], &seps[2], pad_month, pad_day))
}

fn query_hour_cycle(tag: &str) -> Option<HourCycle> {
    let ctor = intl_ctor_for("DateTimeFormat", tag)?;
    let options = Object::new();
    set_str_opt(&options, "hour", "numeric")?;
    let instance = construct_intl(&ctor, tag, &options)?;
    let resolved_fn = Reflect::get(&instance, &JsValue::from_str("resolvedOptions"))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    let resolved = resolved_fn.call0(&instance).ok()?;
    if let Ok(hc) = Reflect::get(&resolved, &JsValue::from_str("hourCycle"))
        && let Some(s) = hc.as_string()
        && let Some(cycle) = hour_cycle::from_intl_hour_cycle(&s)
    {
        return Some(cycle);
    }
    Reflect::get(&resolved, &JsValue::from_str("hour12"))
        .ok()?
        .as_bool()
        .map(hour_cycle::from_intl_hour12)
}

fn call_format_to_parts(instance: &JsValue, arg: &JsValue) -> Option<Array> {
    let method = Reflect::get(instance, &JsValue::from_str("formatToParts"))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    method.call1(instance, arg).ok()?.dyn_into::<Array>().ok()
}

fn part_pair(item: &JsValue) -> Option<(String, String)> {
    let kind = Reflect::get(item, &JsValue::from_str("type")).ok()?.as_string()?;
    let val = Reflect::get(item, &JsValue::from_str("value")).ok()?.as_string()?;
    Some((kind, val))
}

fn strip_bidi(s: &str) -> String {
    s.chars()
        .filter(|&c| {
            !matches!(
                c,
                '\u{061C}'
                    | '\u{200E}'
                    | '\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
            )
        })
        .collect()
}