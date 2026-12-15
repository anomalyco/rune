//! Validated local civil time, date, and combined date-time values for
//! [`TimeField`](super::TimeField) and [`DateTimeField`](super::DateTimeField).
//!
//! These types represent wall-clock values with no time zone or UTC offset; applications
//! supply the time zone and decide how to resolve skipped or repeated local times around
//! daylight-saving transitions.

mod date;

use std::fmt;
use std::str::FromStr;

pub use date::{DateFieldFormat, DateOrder, DateSep, DateValue, Weekday};
pub(crate) use date::{MAX_YEAR, MIN_YEAR, clamp_year};

/// Total seconds in a civil day (24 * 60 * 60).
pub(crate) const SECONDS_PER_DAY: u32 = 86_400;

pub use rune::HourCycle;

/// A validated local wall-clock time: hour (`0..=23`), minute (`0..=59`), and second (`0..=59`).
///
/// Carries no time zone. Ordered chronologically from `00:00:00` to `23:59:59`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimeValue {
    hour: u8,
    minute: u8,
    second: u8,
}

impl TimeValue {
    /// `00:00:00` (12:00:00 AM).
    pub const MIDNIGHT: TimeValue = TimeValue { hour: 0, minute: 0, second: 0 };
    /// `12:00:00` (12:00:00 PM).
    pub const NOON: TimeValue = TimeValue { hour: 12, minute: 0, second: 0 };
    /// `23:59:59` (11:59:59 PM).
    pub const MAX: TimeValue = TimeValue { hour: 23, minute: 59, second: 59 };

    /// Creates a validated `TimeValue`, returning `None` if `hour > 23`, `minute > 59`, or
    /// `second > 59`.
    pub const fn new(hour: u8, minute: u8, second: u8) -> Option<TimeValue> {
        if hour < 24 && minute < 60 && second < 60 {
            Some(TimeValue { hour, minute, second })
        } else {
            None
        }
    }

    /// Creates a validated `TimeValue` at minute precision (`second = 0`).
    pub const fn hm(hour: u8, minute: u8) -> Option<TimeValue> {
        Self::new(hour, minute, 0)
    }

    /// Creates a `TimeValue` from seconds since midnight (`0..86_400`).
    pub const fn from_seconds(total_seconds: u32) -> Option<TimeValue> {
        if total_seconds >= SECONDS_PER_DAY {
            return None;
        }
        let hour = (total_seconds / 3600) as u8;
        let minute = ((total_seconds % 3600) / 60) as u8;
        let second = (total_seconds % 60) as u8;
        Some(TimeValue { hour, minute, second })
    }

    /// Creates a `TimeValue` from seconds since midnight, wrapping modulo 24 hours.
    pub const fn from_seconds_wrapped(total_seconds: i64) -> TimeValue {
        let wrapped = total_seconds.rem_euclid(SECONDS_PER_DAY as i64) as u32;
        TimeValue {
            hour: (wrapped / 3600) as u8,
            minute: ((wrapped % 3600) / 60) as u8,
            second: (wrapped % 60) as u8,
        }
    }

    /// Hour on the 24-hour clock (`0..=23`).
    pub const fn hour(self) -> u8 {
        self.hour
    }

    /// Minute (`0..=59`).
    pub const fn minute(self) -> u8 {
        self.minute
    }

    /// Second (`0..=59`).
    pub const fn second(self) -> u8 {
        self.second
    }

    /// Hour on the 12-hour clock (`1..=12`) paired with `is_pm` (`false` for AM, `true` for PM).
    pub const fn hour12(self) -> (u8, bool) {
        let pm = self.hour >= 12;
        let h = match self.hour % 12 {
            0 => 12,
            n => n,
        };
        (h, pm)
    }

    /// Whether this time is in the PM half of the day (`hour >= 12`).
    pub const fn is_pm(self) -> bool {
        self.hour >= 12
    }

    /// Seconds elapsed since midnight (`0..86_400`).
    pub const fn to_seconds(self) -> u32 {
        (self.hour as u32) * 3600 + (self.minute as u32) * 60 + (self.second as u32)
    }

    /// Returns a copy with `hour` replaced (`0..=23`).
    pub const fn with_hour(self, hour: u8) -> Option<TimeValue> {
        Self::new(hour, self.minute, self.second)
    }

    /// Returns a copy with `minute` replaced (`0..=59`).
    pub const fn with_minute(self, minute: u8) -> Option<TimeValue> {
        Self::new(self.hour, minute, self.second)
    }

    /// Returns a copy with `second` replaced (`0..=59`).
    pub const fn with_second(self, second: u8) -> Option<TimeValue> {
        Self::new(self.hour, self.minute, second)
    }

    /// Returns a copy with 12-hour `hour12` (`1..=12`) and AM/PM flag applied.
    pub const fn with_hour12(self, hour12: u8, pm: bool) -> Option<TimeValue> {
        if hour12 < 1 || hour12 > 12 {
            return None;
        }
        let hour = match (hour12, pm) {
            (12, false) => 0,
            (12, true) => 12,
            (h, false) => h,
            (h, true) => h + 12,
        };
        Self::new(hour, self.minute, self.second)
    }

    /// Returns a copy with AM/PM set to `pm`, keeping the 12-hour clock hour, minute, and second.
    pub const fn with_pm(self, pm: bool) -> TimeValue {
        let hour = match (self.hour >= 12, pm) {
            (false, true) => self.hour + 12,
            (true, false) => self.hour - 12,
            _ => self.hour,
        };
        TimeValue { hour, minute: self.minute, second: self.second }
    }

    /// Formats in 24-hour clock notation (`"09:30"` or `"09:30:05"`).
    pub fn format_24(self, show_seconds: bool) -> String {
        if show_seconds {
            format!("{:02}:{:02}:{:02}", self.hour, self.minute, self.second)
        } else {
            format!("{:02}:{:02}", self.hour, self.minute)
        }
    }

    /// Formats in 12-hour clock notation (`"09:30 AM"` or `"09:30:05 PM"`).
    pub fn format_12(self, show_seconds: bool) -> String {
        let (h, pm) = self.hour12();
        let period = if pm { "PM" } else { "AM" };
        if show_seconds {
            format!("{h:02}:{:02}:{:02} {period}", self.minute, self.second)
        } else {
            format!("{h:02}:{:02} {period}", self.minute)
        }
    }

    /// Formats according to `cycle` and `show_seconds`.
    pub fn format(self, cycle: HourCycle, show_seconds: bool) -> String {
        match cycle {
            HourCycle::H24 => self.format_24(show_seconds),
            HourCycle::H12 => self.format_12(show_seconds),
        }
    }

    /// Parses `"HH:MM"` or `"HH:MM:SS"` in 24-hour notation.
    pub fn parse(s: &str) -> Option<TimeValue> {
        let s = s.trim();
        let mut parts = s.split(':');
        let h = parse_u8_fixed(parts.next()?, 1..=2)?;
        let m = parse_u8_fixed(parts.next()?, 2..=2)?;
        let sec = match parts.next() {
            Some(raw) => parse_u8_fixed(raw, 2..=2)?,
            None => 0,
        };
        if parts.next().is_some() {
            return None;
        }
        Self::new(h, m, sec)
    }

    /// Parses 24-hour (`"14:30"`, `"9:05:12"`) or 12-hour AM/PM (`"2:30 PM"`, `"12:00 a.m."`)
    /// clipboard text, bounded to `<= 64` bytes and stripping Unicode BiDi marks.
    pub(crate) fn parse_flexible(raw: &str) -> Option<TimeValue> {
        let mut buf = [0u8; 64];
        let s = strip_bidi_bounded(raw, &mut buf)?;
        if let Some(t) = Self::parse(s) {
            return Some(t);
        }
        let (time_part, pm) = strip_meridiem_suffix(s)?;
        let mut parts = time_part.trim_end().split(':');
        let h12 = parse_u8_fixed(parts.next()?, 1..=2)?;
        let m = parse_u8_fixed(parts.next()?, 2..=2)?;
        let sec = match parts.next() {
            Some(raw) => parse_u8_fixed(raw, 2..=2)?,
            None => 0,
        };
        if parts.next().is_some() || !(1..=12).contains(&h12) {
            return None;
        }
        let h24 = match (h12, pm) {
            (12, false) => 0,
            (12, true) => 12,
            (h, false) => h,
            (h, true) => h + 12,
        };
        Self::new(h24, m, sec)
    }
}

impl fmt::Display for TimeValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}:{:02}", self.hour, self.minute, self.second)
    }
}

/// Error returned when parsing a [`TimeValue`], [`DateValue`], or [`DateTimeValue`] fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseDateTimeError;

impl fmt::Display for ParseDateTimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid date or time format")
    }
}

impl std::error::Error for ParseDateTimeError {}

impl FromStr for TimeValue {
    type Err = ParseDateTimeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        TimeValue::parse(s).ok_or(ParseDateTimeError)
    }
}

/// A validated local civil date and time with no time zone.
///
/// Pairs [`DateValue`] and [`TimeValue`]; ordered chronologically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateTimeValue {
    date: DateValue,
    time: TimeValue,
}

impl DateTimeValue {
    /// Combines a validated `date` and `time`.
    pub const fn new(date: DateValue, time: TimeValue) -> DateTimeValue {
        DateTimeValue { date, time }
    }

    /// The date component.
    pub const fn date(self) -> DateValue {
        self.date
    }

    /// The time component.
    pub const fn time(self) -> TimeValue {
        self.time
    }

    /// Returns a copy with `date` replaced.
    pub const fn with_date(self, date: DateValue) -> DateTimeValue {
        DateTimeValue { date, time: self.time }
    }

    /// Returns a copy with `time` replaced.
    pub const fn with_time(self, time: TimeValue) -> DateTimeValue {
        DateTimeValue { date: self.date, time }
    }

    /// Formats using `order`, `cycle`, and `show_seconds`.
    pub fn format(self, order: DateOrder, cycle: HourCycle, show_seconds: bool) -> String {
        format!("{} {}", self.date.format(order), self.time.format(cycle, show_seconds))
    }

    /// Formats using `format`, `cycle`, and `show_seconds`.
    pub fn format_with(
        self,
        format: &DateFieldFormat,
        cycle: HourCycle,
        show_seconds: bool,
    ) -> String {
        format!("{} {}", self.date.format_with(format), self.time.format(cycle, show_seconds))
    }

    /// Parses `"YYYY-MM-DDTHH:MM"`, `"YYYY-MM-DDTHH:MM:SS"`, or space-separated variants.
    pub fn parse(s: &str) -> Option<DateTimeValue> {
        let s = s.trim();
        let (date_str, time_str) = s.split_once('T').or_else(|| s.split_once(' '))?;
        Some(DateTimeValue::new(DateValue::parse(date_str)?, TimeValue::parse(time_str)?))
    }

    /// Parses a combined date-time string using `format` (or ISO fallback) for the date and
    /// 24-hour or 12-hour AM/PM notation for the time, bounded to `<= 64` bytes.
    pub fn parse_with(raw: &str, format: &DateFieldFormat) -> Option<DateTimeValue> {
        let mut buf = [0u8; 64];
        let s = strip_bidi_bounded(raw, &mut buf)?;
        if let Some((d, t)) = s.split_once(['T', 't'])
            && let (Some(date), Some(time)) =
                (DateValue::parse_with(d, format), TimeValue::parse_flexible(t))
        {
            return Some(DateTimeValue::new(date, time));
        }
        for (idx, ch) in s.char_indices() {
            if !ch.is_whitespace() && ch != ',' {
                continue;
            }
            let date_part = s[..idx].trim_end_matches(',').trim();
            let time_part = s[idx + ch.len_utf8()..].trim();
            if date_part.is_empty() || time_part.is_empty() {
                continue;
            }
            if let (Some(date), Some(time)) =
                (DateValue::parse_with(date_part, format), TimeValue::parse_flexible(time_part))
            {
                return Some(DateTimeValue::new(date, time));
            }
        }
        None
    }
}

impl fmt::Display for DateTimeValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}T{}", self.date, self.time)
    }
}

impl FromStr for DateTimeValue {
    type Err = ParseDateTimeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        DateTimeValue::parse(s).ok_or(ParseDateTimeError)
    }
}

fn parse_u8_fixed(raw: &str, len_range: std::ops::RangeInclusive<usize>) -> Option<u8> {
    if !len_range.contains(&raw.len()) || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u8>().ok()
}

fn strip_bidi_bounded<'a>(raw: &str, buf: &'a mut [u8; 64]) -> Option<&'a str> {
    if raw.len() > buf.len() {
        return None;
    }
    let mut len = 0usize;
    for ch in raw.chars() {
        if matches!(
            ch,
            '\u{061C}'
                | '\u{200E}'
                | '\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        ) {
            continue;
        }
        let mut enc = [0u8; 4];
        let s = ch.encode_utf8(&mut enc);
        if len + s.len() > buf.len() {
            return None;
        }
        buf[len..len + s.len()].copy_from_slice(s.as_bytes());
        len += s.len();
    }
    let cleaned = core::str::from_utf8(&buf[..len]).ok()?.trim();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn strip_meridiem_suffix(s: &str) -> Option<(&str, bool)> {
    for (suffix, pm) in [("a.m.", false), ("p.m.", true), ("am", false), ("pm", true)] {
        if s.len() >= suffix.len() {
            let split = s.len() - suffix.len();
            if s.is_char_boundary(split) && s[split..].eq_ignore_ascii_case(suffix) {
                return Some((&s[..split], pm));
            }
        }
    }
    None
}
