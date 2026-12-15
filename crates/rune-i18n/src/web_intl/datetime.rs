//! Browser `Intl.DateTimeFormat` and `Intl.RelativeTimeFormat` backend for
//! `wasm32-unknown-unknown`, keeping `0 B` of embedded CLDR calendar tables on the web.

#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::cell::RefCell;

use js_sys::{Array, Function, Object, Reflect};
use rune_core::{DateLocaleData, LocalTime, NameWidth};
use wasm_bindgen::{JsCast, JsValue};

use super::{
    CachedMethod, SmallCache, construct_intl, extract_method, intl_ctor_for, set_bool_opt,
    set_str_opt,
};
use crate::format::{DateSkeleton, RelativeNumeric, RelativeUnit, TimeZone};

/// Maximum magnitude representable by ECMAScript `Date` (`±8.64e15` ms).
const MAX_JS_DATE_MS: f64 = 8.64e15;

/// UTC noon timestamps on the 15th of each month of 2026 (`Jan..Dec`).
const MONTH_PROBE_MS: [f64; 12] = [
    1_768_478_400_000.0, // 2026-01-15T12:00:00Z
    1_771_156_800_000.0, // 2026-02-15T12:00:00Z
    1_773_576_000_000.0, // 2026-03-15T12:00:00Z
    1_776_254_400_000.0, // 2026-04-15T12:00:00Z
    1_778_846_400_000.0, // 2026-05-15T12:00:00Z
    1_781_524_800_000.0, // 2026-06-15T12:00:00Z
    1_784_116_800_000.0, // 2026-07-15T12:00:00Z
    1_786_795_200_000.0, // 2026-08-15T12:00:00Z
    1_789_473_600_000.0, // 2026-09-15T12:00:00Z
    1_792_065_600_000.0, // 2026-10-15T12:00:00Z
    1_794_744_000_000.0, // 2026-11-15T12:00:00Z
    1_797_336_000_000.0, // 2026-12-15T12:00:00Z
];

/// UTC noon timestamp for Sunday 2026-01-04T12:00:00Z (`+ k * 86_400_000` yields Sun..Sat).
const SUNDAY_PROBE_MS: f64 = 1_767_528_000_000.0;
const DAY_MS: f64 = 86_400_000.0;
/// UTC timestamps for 2026-01-15 09:00Z (AM) and 15:00Z (PM).
const AM_PROBE_MS: f64 = 1_768_467_600_000.0;
const PM_PROBE_MS: f64 = 1_768_489_200_000.0;

#[derive(Clone, Copy, PartialEq, Eq)]
struct DateTimeKey {
    skeleton: DateSkeleton,
    utc: bool,
}

thread_local! {
    static DATETIME_CACHE: RefCell<SmallCache<(Box<str>, DateTimeKey), Option<CachedMethod>>> =
        const { RefCell::new(SmallCache::new()) };
    static RELATIVE_CACHE: RefCell<SmallCache<(Box<str>, RelativeNumeric), Option<CachedMethod>>> =
        const { RefCell::new(SmallCache::new()) };
    static MONTH_NAMES_CACHE: RefCell<SmallCache<(Box<str>, NameWidth), [Box<str>; 12]>> =
        const { RefCell::new(SmallCache::new()) };
    static WEEKDAY_NAMES_CACHE: RefCell<SmallCache<(Box<str>, NameWidth), [Box<str>; 7]>> =
        const { RefCell::new(SmallCache::new()) };
    static DAY_PERIODS_CACHE: RefCell<SmallCache<Box<str>, (Box<str>, Box<str>)>> =
        const { RefCell::new(SmallCache::new()) };
}

pub(crate) fn format_date_time(
    tag: &str,
    epoch_ms: i64,
    skeleton: DateSkeleton,
    tz: TimeZone,
) -> String {
    let (ms_f64, utc) = match tz {
        TimeZone::Local => (epoch_ms as f64, false),
        TimeZone::Utc => (epoch_ms as f64, true),
        TimeZone::FixedOffset(secs) => {
            let shifted = i128::from(epoch_ms) + i128::from(secs) * 1000;
            (shifted as f64, true)
        }
    };
    if !ms_f64.is_finite() || ms_f64.abs() > MAX_JS_DATE_MS {
        return fallback_iso(epoch_ms, tz, skeleton);
    }
    let key = DateTimeKey { skeleton, utc };
    let fmt = get_datetime_method(tag, key);
    if let Some(fmt) = fmt
        && let Some(out) = fmt.call(&JsValue::from_f64(ms_f64))
    {
        return out;
    }
    fallback_iso(epoch_ms, tz, skeleton)
}

pub(crate) fn format_relative(
    tag: &str,
    value: i64,
    unit: RelativeUnit,
    numeric: RelativeNumeric,
) -> String {
    let hit = RELATIVE_CACHE
        .with_borrow(|c| c.get_by(|(t, n)| *n == numeric && &**t == tag).cloned());
    let fmt = match hit {
        Some(entry) => entry,
        None => {
            let created = make_relative_format(tag, numeric);
            RELATIVE_CACHE.with_borrow_mut(|c| c.insert((Box::from(tag), numeric), created.clone()));
            created
        }
    };
    if let Some(fmt) = fmt
        && let Ok(val) = fmt.method.call2(
            &fmt.instance,
            &JsValue::from_f64(value as f64),
            &JsValue::from_str(unit.intl_name()),
        )
        && let Some(out) = val.as_string()
    {
        return out;
    }
    let abs = value.unsigned_abs();
    if value < 0 {
        format!("{abs} {} ago", unit.intl_name())
    } else {
        format!("in {abs} {}", unit.intl_name())
    }
}

pub(crate) fn month_names(tag: &str, width: NameWidth) -> [String; 12] {
    if let Some(cached) = MONTH_NAMES_CACHE
        .with_borrow(|c| c.get_by(|(t, w)| *w == width && &**t == tag).cloned())
    {
        return cached.map(String::from);
    }
    let resolved = query_month_names(tag, width).unwrap_or_else(default_months);
    let boxed = resolved.clone().map(String::into_boxed_str);
    MONTH_NAMES_CACHE.with_borrow_mut(|c| c.insert((Box::from(tag), width), boxed));
    resolved
}

pub(crate) fn weekday_names(tag: &str, width: NameWidth) -> [String; 7] {
    if let Some(cached) = WEEKDAY_NAMES_CACHE
        .with_borrow(|c| c.get_by(|(t, w)| *w == width && &**t == tag).cloned())
    {
        return cached.map(String::from);
    }
    let resolved = query_weekday_names(tag, width).unwrap_or_else(default_weekdays);
    let boxed = resolved.clone().map(String::into_boxed_str);
    WEEKDAY_NAMES_CACHE.with_borrow_mut(|c| c.insert((Box::from(tag), width), boxed));
    resolved
}

pub(crate) fn day_periods(tag: &str) -> (String, String) {
    if let Some((am, pm)) =
        DAY_PERIODS_CACHE.with_borrow(|c| c.get_by(|t| &**t == tag).cloned())
    {
        return (String::from(am), String::from(pm));
    }
    let (am, pm) = query_day_periods(tag).unwrap_or_else(|| ("AM".to_owned(), "PM".to_owned()));
    DAY_PERIODS_CACHE.with_borrow_mut(|c| {
        c.insert(
            Box::from(tag),
            (am.clone().into_boxed_str(), pm.clone().into_boxed_str()),
        );
    });
    (am, pm)
}

pub(crate) fn date_locale_data(tag: &str) -> DateLocaleData {
    let months = month_names(tag, NameWidth::Wide);
    let months_short = month_names(tag, NameWidth::Abbreviated);
    let weekdays_short = weekday_names(tag, NameWidth::Short);
    let weekdays_full = weekday_names(tag, NameWidth::Wide);
    let (am, pm) = day_periods(tag);
    let month_title_pattern =
        derive_pattern(tag, DateSkeleton::YMMMM).unwrap_or_else(|| "{month} {year}".to_owned());
    let day_label_pattern = derive_pattern(tag, DateSkeleton::YMMMMEEEEd)
        .unwrap_or_else(|| "{weekday}, {month} {day}, {year}".to_owned());
    let months_format = query_format_months(tag).filter(|fmt| fmt != &months);
    DateLocaleData {
        months: months.map(Cow::Owned),
        months_short: months_short.map(Cow::Owned),
        months_format: months_format.map(|arr| arr.map(Cow::Owned)),
        weekdays_short: weekdays_short.map(Cow::Owned),
        weekdays_full: weekdays_full.map(Cow::Owned),
        am: Cow::Owned(am),
        pm: Cow::Owned(pm),
        month_title_pattern: Cow::Owned(month_title_pattern),
        day_label_pattern: Cow::Owned(day_label_pattern),
    }
}

fn get_datetime_method(tag: &str, key: DateTimeKey) -> Option<CachedMethod> {
    let hit =
        DATETIME_CACHE.with_borrow(|c| c.get_by(|(t, k)| *k == key && &**t == tag).cloned());
    if let Some(entry) = hit {
        return entry;
    }
    let created = make_datetime_format(tag, key);
    DATETIME_CACHE.with_borrow_mut(|c| c.insert((Box::from(tag), key), created.clone()));
    created
}

fn make_datetime_format(tag: &str, key: DateTimeKey) -> Option<CachedMethod> {
    let ctor = intl_ctor_for("DateTimeFormat", tag)?;
    let options = build_skeleton_options(key.skeleton, key.utc)?;
    extract_method(construct_intl(&ctor, tag, &options)?, "format")
}

fn build_skeleton_options(skeleton: DateSkeleton, utc: bool) -> Option<Object> {
    let opts = Object::new();
    match skeleton {
        DateSkeleton::YMd => {
            set_str_opt(&opts, "year", "numeric")?;
            set_str_opt(&opts, "month", "numeric")?;
            set_str_opt(&opts, "day", "numeric")?;
        }
        DateSkeleton::YMMMd => {
            set_str_opt(&opts, "year", "numeric")?;
            set_str_opt(&opts, "month", "short")?;
            set_str_opt(&opts, "day", "numeric")?;
        }
        DateSkeleton::YMMMMd => {
            set_str_opt(&opts, "year", "numeric")?;
            set_str_opt(&opts, "month", "long")?;
            set_str_opt(&opts, "day", "numeric")?;
        }
        DateSkeleton::MMMEd => {
            set_str_opt(&opts, "weekday", "short")?;
            set_str_opt(&opts, "month", "short")?;
            set_str_opt(&opts, "day", "numeric")?;
        }
        DateSkeleton::YMMMMEEEEd => {
            set_str_opt(&opts, "weekday", "long")?;
            set_str_opt(&opts, "year", "numeric")?;
            set_str_opt(&opts, "month", "long")?;
            set_str_opt(&opts, "day", "numeric")?;
        }
        DateSkeleton::YMMMM => {
            set_str_opt(&opts, "year", "numeric")?;
            set_str_opt(&opts, "month", "long")?;
        }
        DateSkeleton::MMMd => {
            set_str_opt(&opts, "month", "short")?;
            set_str_opt(&opts, "day", "numeric")?;
        }
        DateSkeleton::EEEE => {
            set_str_opt(&opts, "weekday", "long")?;
        }
        DateSkeleton::Jm => {
            set_str_opt(&opts, "hour", "numeric")?;
            set_str_opt(&opts, "minute", "2-digit")?;
        }
        DateSkeleton::Jms => {
            set_str_opt(&opts, "hour", "numeric")?;
            set_str_opt(&opts, "minute", "2-digit")?;
            set_str_opt(&opts, "second", "2-digit")?;
        }
        DateSkeleton::Hm => {
            set_str_opt(&opts, "hour", "2-digit")?;
            set_str_opt(&opts, "minute", "2-digit")?;
            set_str_opt(&opts, "hourCycle", "h23")?;
        }
        DateSkeleton::Hms => {
            set_str_opt(&opts, "hour", "2-digit")?;
            set_str_opt(&opts, "minute", "2-digit")?;
            set_str_opt(&opts, "second", "2-digit")?;
            set_str_opt(&opts, "hourCycle", "h23")?;
        }
        DateSkeleton::MMMEdJm => {
            set_str_opt(&opts, "weekday", "short")?;
            set_str_opt(&opts, "month", "short")?;
            set_str_opt(&opts, "day", "numeric")?;
            set_str_opt(&opts, "hour", "numeric")?;
            set_str_opt(&opts, "minute", "2-digit")?;
        }
        DateSkeleton::YMMMdJm => {
            set_str_opt(&opts, "year", "numeric")?;
            set_str_opt(&opts, "month", "short")?;
            set_str_opt(&opts, "day", "numeric")?;
            set_str_opt(&opts, "hour", "numeric")?;
            set_str_opt(&opts, "minute", "2-digit")?;
        }
        DateSkeleton::YMdJm => {
            set_str_opt(&opts, "year", "numeric")?;
            set_str_opt(&opts, "month", "numeric")?;
            set_str_opt(&opts, "day", "numeric")?;
            set_str_opt(&opts, "hour", "numeric")?;
            set_str_opt(&opts, "minute", "2-digit")?;
        }
    }
    if utc {
        set_str_opt(&opts, "timeZone", "UTC")?;
    }
    Some(opts)
}

fn make_relative_format(tag: &str, numeric: RelativeNumeric) -> Option<CachedMethod> {
    let ctor = intl_ctor_for("RelativeTimeFormat", tag)?;
    let opts = Object::new();
    set_str_opt(
        &opts,
        "numeric",
        match numeric {
            RelativeNumeric::Auto => "auto",
            RelativeNumeric::Always => "always",
        },
    )?;
    extract_method(construct_intl(&ctor, tag, &opts)?, "format")
}

fn width_to_intl(width: NameWidth) -> &'static str {
    match width {
        NameWidth::Wide => "long",
        NameWidth::Abbreviated | NameWidth::Short => "short",
        NameWidth::Narrow => "narrow",
    }
}

fn query_month_names(tag: &str, width: NameWidth) -> Option<[String; 12]> {
    let ctor = intl_ctor_for("DateTimeFormat", tag)?;
    let opts = Object::new();
    set_str_opt(&opts, "month", width_to_intl(width))?;
    set_str_opt(&opts, "timeZone", "UTC")?;
    let fmt = extract_method(construct_intl(&ctor, tag, &opts)?, "format")?;
    let mut out = default_months();
    for (slot, &ms) in out.iter_mut().zip(&MONTH_PROBE_MS) {
        *slot = fmt.call(&JsValue::from_f64(ms))?;
    }
    Some(out)
}

fn query_format_months(tag: &str) -> Option<[String; 12]> {
    let ctor = intl_ctor_for("DateTimeFormat", tag)?;
    let opts = Object::new();
    set_str_opt(&opts, "month", "long")?;
    set_str_opt(&opts, "day", "numeric")?;
    set_str_opt(&opts, "timeZone", "UTC")?;
    let instance = construct_intl(&ctor, tag, &opts)?;
    let mut out = default_months();
    for (slot, &ms) in out.iter_mut().zip(&MONTH_PROBE_MS) {
        let parts = call_format_to_parts(&instance, &JsValue::from_f64(ms))?;
        let mut found = None;
        for i in 0..parts.length() {
            let item = parts.get(i);
            if let Some((kind, val)) = part_pair(&item)
                && kind == "month"
            {
                found = Some(val);
                break;
            }
        }
        *slot = found?;
    }
    Some(out)
}

fn query_weekday_names(tag: &str, width: NameWidth) -> Option<[String; 7]> {
    let ctor = intl_ctor_for("DateTimeFormat", tag)?;
    let opts = Object::new();
    set_str_opt(&opts, "weekday", width_to_intl(width))?;
    set_str_opt(&opts, "timeZone", "UTC")?;
    let fmt = extract_method(construct_intl(&ctor, tag, &opts)?, "format")?;
    let mut out = default_weekdays();
    for (idx, slot) in out.iter_mut().enumerate() {
        let ms = SUNDAY_PROBE_MS + (idx as f64) * DAY_MS;
        *slot = fmt.call(&JsValue::from_f64(ms))?;
    }
    Some(out)
}

fn query_day_periods(tag: &str) -> Option<(String, String)> {
    let ctor = intl_ctor_for("DateTimeFormat", tag)?;
    let opts = Object::new();
    set_str_opt(&opts, "hour", "numeric")?;
    set_bool_opt(&opts, "hour12", true)?;
    set_str_opt(&opts, "timeZone", "UTC")?;
    let instance = construct_intl(&ctor, tag, &opts)?;
    let extract = |ms: f64| -> Option<String> {
        let parts = call_format_to_parts(&instance, &JsValue::from_f64(ms))?;
        for i in 0..parts.length() {
            let item = parts.get(i);
            if let Some((kind, val)) = part_pair(&item)
                && kind == "dayPeriod"
            {
                return Some(val);
            }
        }
        None
    };
    Some((extract(AM_PROBE_MS)?, extract(PM_PROBE_MS)?))
}

fn derive_pattern(tag: &str, skeleton: DateSkeleton) -> Option<String> {
    let ctor = intl_ctor_for("DateTimeFormat", tag)?;
    let opts = build_skeleton_options(skeleton, true)?;
    let instance = construct_intl(&ctor, tag, &opts)?;
    let parts = call_format_to_parts(&instance, &JsValue::from_f64(MONTH_PROBE_MS[3]))?;
    let mut out = String::new();
    for i in 0..parts.length() {
        let item = parts.get(i);
        let Some((kind, val)) = part_pair(&item) else { continue };
        match kind.as_str() {
            "year" => out.push_str("{year}"),
            "month" => out.push_str("{month}"),
            "day" => out.push_str("{day}"),
            "weekday" => out.push_str("{weekday}"),
            _ => out.push_str(&val),
        }
    }
    (!out.is_empty()).then_some(out)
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

fn fallback_iso(epoch_ms: i64, tz: TimeZone, skeleton: DateSkeleton) -> String {
    let lt = match tz {
        TimeZone::Local => LocalTime::at(epoch_ms),
        TimeZone::Utc => LocalTime::at_offset(epoch_ms, 0),
        TimeZone::FixedOffset(secs) => LocalTime::at_offset(epoch_ms, secs),
    };
    match skeleton {
        DateSkeleton::Jm | DateSkeleton::Hm => format!("{:02}:{:02}", lt.hour, lt.minute),
        DateSkeleton::Jms | DateSkeleton::Hms => {
            format!("{:02}:{:02}:{:02}", lt.hour, lt.minute, lt.second)
        }
        DateSkeleton::YMMMM => format!("{:04}-{:02}", lt.year, lt.month),
        DateSkeleton::MMMd | DateSkeleton::MMMEd => format!("{:02}-{:02}", lt.month, lt.day),
        DateSkeleton::EEEE => {
            let secs = epoch_ms.div_euclid(1000).saturating_add(i64::from(lt.offset));
            let dow = ((secs.div_euclid(86_400).rem_euclid(7) + 4) % 7) as usize;
            default_weekdays()[dow].clone()
        }
        DateSkeleton::MMMEdJm | DateSkeleton::YMMMdJm | DateSkeleton::YMdJm => {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                lt.year, lt.month, lt.day, lt.hour, lt.minute
            )
        }
        _ => format!("{:04}-{:02}-{:02}", lt.year, lt.month, lt.day),
    }
}

fn default_months() -> [String; 12] {
    [
        "January", "February", "March", "April", "May", "June",
        "July", "August", "September", "October", "November", "December",
    ]
    .map(str::to_owned)
}

fn default_weekdays() -> [String; 7] {
    ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"]
        .map(str::to_owned)
}