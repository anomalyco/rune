//! Browser `Intl.DateTimeFormat` IANA time zone backend for `wasm32-unknown-unknown`.
//!
//! Caches 1-day constant-offset spans (binary-searching any UTC day containing a DST transition to
//! the exact transition second) and merges contiguous equal-offset spans so steady-state
//! conversions make zero JS calls and embed `0 B` of tzdata.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::sync::{Arc, Mutex};

use js_sys::{Array, Object, Reflect};
use rune_time::days_from_civil;
use wasm_bindgen::{JsCast, JsValue};

use crate::web_intl::{
    CachedMethod, SmallCache, construct_intl, extract_method, intl_constructor, set_str_opt,
};

use super::{MAX_OS_DATE_SECS, OffsetSpan, SpanCache, TimeZoneError};

const SECS_PER_DAY: i64 = 86_400;

thread_local! {
    static TZ_FMT_CACHE: RefCell<SmallCache<Box<str>, CachedMethod>> =
        const { RefCell::new(SmallCache::new()) };
}

#[derive(Clone)]
pub(super) struct WebTz {
    id: Arc<str>,
    cache: Arc<Mutex<SpanCache>>,
}

pub(super) fn open(id: &str) -> Result<WebTz, TimeZoneError> {
    let _ = get_formatter(id)?;
    Ok(WebTz {
        id: Arc::from(id),
        cache: Arc::new(Mutex::new(SpanCache::default())),
    })
}

fn get_formatter(id: &str) -> Result<CachedMethod, TimeZoneError> {
    if let Some(hit) = TZ_FMT_CACHE.with_borrow(|c| c.get_by(|k| &**k == id).cloned()) {
        return Ok(hit);
    }
    let ctor = intl_constructor("DateTimeFormat").ok_or(TimeZoneError::Unavailable)?;
    let opts = Object::new();
    set_str_opt(&opts, "timeZone", id).ok_or(TimeZoneError::Unavailable)?;
    set_str_opt(&opts, "calendar", "gregory").ok_or(TimeZoneError::Unavailable)?;
    set_str_opt(&opts, "numberingSystem", "latn").ok_or(TimeZoneError::Unavailable)?;
    set_str_opt(&opts, "era", "short").ok_or(TimeZoneError::Unavailable)?;
    set_str_opt(&opts, "year", "numeric").ok_or(TimeZoneError::Unavailable)?;
    set_str_opt(&opts, "month", "2-digit").ok_or(TimeZoneError::Unavailable)?;
    set_str_opt(&opts, "day", "2-digit").ok_or(TimeZoneError::Unavailable)?;
    set_str_opt(&opts, "hour", "2-digit").ok_or(TimeZoneError::Unavailable)?;
    set_str_opt(&opts, "minute", "2-digit").ok_or(TimeZoneError::Unavailable)?;
    set_str_opt(&opts, "second", "2-digit").ok_or(TimeZoneError::Unavailable)?;
    set_str_opt(&opts, "hourCycle", "h23").ok_or(TimeZoneError::Unavailable)?;
    let inst = construct_intl(&ctor, "en-US", &opts).ok_or(TimeZoneError::InvalidName)?;
    let method = extract_method(inst, "formatToParts").ok_or(TimeZoneError::Unavailable)?;
    TZ_FMT_CACHE.with_borrow_mut(|c| c.insert(Box::from(id), method.clone()));
    Ok(method)
}

fn query_offset(fmt: &CachedMethod, utc_secs: i64) -> Result<i32, TimeZoneError> {
    if utc_secs < -MAX_OS_DATE_SECS || utc_secs > MAX_OS_DATE_SECS {
        return Err(TimeZoneError::OutOfRange);
    }
    let parts = fmt
        .method
        .call1(
            &fmt.instance,
            &JsValue::from_f64((utc_secs as f64) * 1_000.0),
        )
        .ok()
        .and_then(|v| v.dyn_into::<Array>().ok())
        .ok_or(TimeZoneError::Unavailable)?;
    let type_key = JsValue::from_str("type");
    let val_key = JsValue::from_str("value");
    let (mut year, mut month, mut day) = (None, None, None);
    let (mut hour, mut minute, mut second) = (None, None, None);
    let mut is_bc = false;
    for i in 0..parts.length() {
        let part = parts.get(i);
        let Some(kind) = Reflect::get(&part, &type_key)
            .ok()
            .and_then(|v| v.as_string())
        else {
            continue;
        };
        let Some(val) = Reflect::get(&part, &val_key)
            .ok()
            .and_then(|v| v.as_string())
        else {
            continue;
        };
        match kind.as_str() {
            "era" => is_bc = val.starts_with('B'),
            "year" => year = val.parse::<i32>().ok(),
            "month" => month = val.parse::<u8>().ok(),
            "day" => day = val.parse::<u8>().ok(),
            "hour" => hour = val.parse::<u8>().ok(),
            "minute" => minute = val.parse::<u8>().ok(),
            "second" => second = val.parse::<u8>().ok(),
            _ => {}
        }
    }
    let raw_year = year.ok_or(TimeZoneError::Unavailable)?;
    let astro_year = if is_bc { 1 - raw_year } else { raw_year };
    let month = month.ok_or(TimeZoneError::Unavailable)?;
    let day = day.ok_or(TimeZoneError::Unavailable)?;
    let mut hour = hour.ok_or(TimeZoneError::Unavailable)?;
    if hour == 24 {
        hour = 0;
    }
    let minute = minute.ok_or(TimeZoneError::Unavailable)?;
    let second = second.ok_or(TimeZoneError::Unavailable)?;
    let days = i128::from(days_from_civil(astro_year, month, day));
    let local_secs = days * i128::from(SECS_PER_DAY)
        + i128::from(hour) * 3_600
        + i128::from(minute) * 60
        + i128::from(second);
    i32::try_from(local_secs - i128::from(utc_secs)).map_err(|_| TimeZoneError::OutOfRange)
}

impl WebTz {
    pub(super) fn span_at(&self, utc_secs: i64) -> Result<OffsetSpan, TimeZoneError> {
        if utc_secs < -MAX_OS_DATE_SECS || utc_secs > MAX_OS_DATE_SECS {
            return Err(TimeZoneError::OutOfRange);
        }
        if let Some(hit) = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(utc_secs)
        {
            return Ok(hit);
        }
        let fmt = get_formatter(&self.id)?;
        let day_start = utc_secs.div_euclid(SECS_PER_DAY) * SECS_PER_DAY;
        let day_start = day_start.max(-MAX_OS_DATE_SECS);
        let day_end = (day_start + SECS_PER_DAY).min(MAX_OS_DATE_SECS + 1);
        let last = day_end - 1;
        let off_start = query_offset(&fmt, day_start)?;
        let off_end = if last == day_start {
            off_start
        } else {
            query_offset(&fmt, last)?
        };
        if off_start == off_end {
            let span = OffsetSpan {
                start: Some(day_start),
                end: Some(day_end),
                offset_secs: off_start,
            };
            self.cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(span);
            return Ok(span);
        }
        // Binary search the first second `hi` in `(day_start, last]` whose offset differs.
        let (mut lo, mut hi) = (day_start, last);
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if query_offset(&fmt, mid)? == off_start {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let off_hi = if hi == last {
            off_end
        } else {
            query_offset(&fmt, hi)?
        };
        let first = OffsetSpan {
            start: Some(day_start),
            end: Some(hi),
            offset_secs: off_start,
        };
        let second = OffsetSpan {
            start: Some(hi),
            end: Some(day_end),
            offset_secs: off_hi,
        };
        {
            let mut cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.insert(first);
            cache.insert(second);
        }
        Ok(if utc_secs < hi { first } else { second })
    }
}
