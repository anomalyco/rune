//! Validated local civil time, date, and combined date-time values for
//! [`TimeField`](super::TimeField) and [`DateTimeField`](super::DateTimeField).
//!
//! These types represent wall-clock values with no time zone or UTC offset; applications
//! supply the time zone and decide how to resolve skipped or repeated local times around
//! daylight-saving transitions.

use std::fmt;
use std::str::FromStr;

/// Total seconds in a civil day (24 * 60 * 60).
pub(crate) const SECONDS_PER_DAY: u32 = 86_400;

/// Minimum supported civil year for [`DateValue`].
pub(crate) const MIN_YEAR: i32 = 1;
/// Maximum supported civil year for [`DateValue`].
pub(crate) const MAX_YEAR: i32 = 9999;

/// Clock display and entry cycle for [`TimeField`](super::TimeField) and
/// [`DateTimeField`](super::DateTimeField).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HourCycle {
    /// 24-hour clock (`00`-`23`, no AM/PM segment).
    #[default]
    H24,
    /// 12-hour clock (`01`-`12` with an AM/PM segment).
    H12,
}

/// Day of the week for civil calendar grids ([`DatePicker`](super::DatePicker)) and [`DateValue::weekday`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Weekday {
    #[default]
    Sunday,
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
}

impl Weekday {
    /// Zero-based index from Sunday (`Sunday = 0` .. `Saturday = 6`).
    pub const fn num_days_from_sunday(self) -> u8 {
        match self {
            Weekday::Sunday => 0,
            Weekday::Monday => 1,
            Weekday::Tuesday => 2,
            Weekday::Wednesday => 3,
            Weekday::Thursday => 4,
            Weekday::Friday => 5,
            Weekday::Saturday => 6,
        }
    }

    /// Zero-based index from Monday (`Monday = 0` .. `Sunday = 6`).
    pub const fn num_days_from_monday(self) -> u8 {
        (self.num_days_from_sunday() + 6) % 7
    }

    /// Resolves a Sunday-based day index modulo 7 (`0 = Sunday`, `1 = Monday`, ...).
    pub const fn from_sunday_index(index: u8) -> Weekday {
        match index % 7 {
            0 => Weekday::Sunday,
            1 => Weekday::Monday,
            2 => Weekday::Tuesday,
            3 => Weekday::Wednesday,
            4 => Weekday::Thursday,
            5 => Weekday::Friday,
            _ => Weekday::Saturday,
        }
    }

    /// The following day of the week.
    pub const fn next(self) -> Weekday {
        Self::from_sunday_index(self.num_days_from_sunday() + 1)
    }

    /// The preceding day of the week.
    pub const fn prev(self) -> Weekday {
        Self::from_sunday_index(self.num_days_from_sunday() + 6)
    }

    /// Two-letter English abbreviation for compact calendar column headers (`"Su"` .. `"Sa"`).
    pub const fn short_name(self) -> &'static str {
        match self {
            Weekday::Sunday => "Su",
            Weekday::Monday => "Mo",
            Weekday::Tuesday => "Tu",
            Weekday::Wednesday => "We",
            Weekday::Thursday => "Th",
            Weekday::Friday => "Fr",
            Weekday::Saturday => "Sa",
        }
    }

    /// Full English weekday name for screen-reader labels (`"Sunday"` .. `"Saturday"`).
    pub const fn full_name(self) -> &'static str {
        match self {
            Weekday::Sunday => "Sunday",
            Weekday::Monday => "Monday",
            Weekday::Tuesday => "Tuesday",
            Weekday::Wednesday => "Wednesday",
            Weekday::Thursday => "Thursday",
            Weekday::Friday => "Friday",
            Weekday::Saturday => "Saturday",
        }
    }
}

/// Segment order for [`DateField`](super::DateField) and the date portion of [`DateTimeField`](super::DateTimeField).
///
/// Defaults to [`DateOrder::Ymd`] (`YYYY-MM-DD`) to avoid `MM/DD` vs `DD/MM` ambiguity; call
/// [`DateOrder::from_locale`] to pick a locale-appropriate order from a BCP 47 tag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DateOrder {
    /// ISO order: `YYYY-MM-DD`.
    #[default]
    Ymd,
    /// Month-day-year order: `MM/DD/YYYY`.
    Mdy,
    /// Day-month-year order: `DD/MM/YYYY`.
    Dmy,
}

impl DateOrder {
    /// Chooses a conventional date segment order from a BCP 47 locale tag (such as `"en-US"`,
    /// `"en-GB"`, `"de-DE"`, or `"ja-JP"`). Unrecognized or empty tags fall back to
    /// [`DateOrder::Ymd`].
    pub fn from_locale(locale: &str) -> DateOrder {
        let trimmed = locale.trim();
        if trimmed.is_empty() {
            return DateOrder::Ymd;
        }
        let mut parts = trimmed.split(['-', '_']).filter(|p| !p.is_empty());
        let lang = parts.next().unwrap_or("");
        let region = parts.find(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_alphabetic()));

        if let Some(reg) = region {
            let b = reg.as_bytes();
            return match &[b[0].to_ascii_uppercase(), b[1].to_ascii_uppercase()] {
                b"US" | b"PH" | b"FM" | b"MH" | b"PW" => DateOrder::Mdy,
                b"CN" | b"JP" | b"KR" | b"TW" | b"HK" | b"SE" | b"HU" | b"LT" | b"CA" => {
                    DateOrder::Ymd
                }
                _ => DateOrder::Dmy,
            };
        }

        let b = lang.as_bytes();
        if b.len() == 2 {
            match &[b[0].to_ascii_lowercase(), b[1].to_ascii_lowercase()] {
                b"en" => DateOrder::Mdy,
                b"ja" | b"zh" | b"ko" | b"hu" | b"lt" | b"eu" | b"mn" | b"sv" => DateOrder::Ymd,
                b"fr" | b"de" | b"es" | b"it" | b"pt" | b"nl" | b"pl" | b"ru" | b"uk" | b"da"
                | b"nb" | b"no" | b"fi" | b"tr" | b"cs" | b"sk" | b"ro" | b"el" | b"he" | b"ar"
                | b"id" | b"vi" | b"th" => DateOrder::Dmy,
                _ => DateOrder::Ymd,
            }
        } else {
            DateOrder::Ymd
        }
    }

    /// The visual separator placed between date segments for this order.
    pub const fn separator(self) -> &'static str {
        match self {
            DateOrder::Ymd => "-",
            DateOrder::Mdy | DateOrder::Dmy => "/",
        }
    }
}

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

/// A validated proleptic Gregorian civil calendar date (`year` `1..=9999`, `month` `1..=12`,
/// `day` `1..=days_in_month(year, month)`).
///
/// Carries no time zone. Ordered chronologically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DateValue {
    year: i32,
    month: u8,
    day: u8,
}

impl DateValue {
    /// Returns `true` if `year` is a leap year in the proleptic Gregorian calendar.
    pub const fn is_leap_year(year: i32) -> bool {
        (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
    }

    /// Number of days in `month` (`1..=12`) of `year`, or `0` if `month` is outside `1..=12`.
    pub const fn days_in_month(year: i32, month: u8) -> u8 {
        match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 => {
                if Self::is_leap_year(year) {
                    29
                } else {
                    28
                }
            }
            _ => 0,
        }
    }

    /// Creates a validated `DateValue`, returning `None` if `year` is outside `1..=9999`,
    /// `month` is outside `1..=12`, or `day` is outside `1..=days_in_month(year, month)`.
    pub const fn new(year: i32, month: u8, day: u8) -> Option<DateValue> {
        if year < MIN_YEAR || year > MAX_YEAR {
            return None;
        }
        let max_day = Self::days_in_month(year, month);
        if max_day == 0 || day < 1 || day > max_day {
            return None;
        }
        Some(DateValue { year, month, day })
    }

    /// Calendar year (`1..=9999`).
    pub const fn year(self) -> i32 {
        self.year
    }

    /// Calendar month (`1..=12`).
    pub const fn month(self) -> u8 {
        self.month
    }

    /// Day of month (`1..=31`).
    pub const fn day(self) -> u8 {
        self.day
    }

    /// Returns a copy with `year` replaced, returning `None` if the date is invalid (for example
    /// Feb 29 on a non-leap year).
    pub const fn with_year(self, year: i32) -> Option<DateValue> {
        Self::new(year, self.month, self.day)
    }

    /// Returns a copy with `year` replaced (clamped to `1..=9999`), clamping `day` to the last
    /// day of the month when needed (for example `2024-02-29` -> `2025-02-28`).
    pub const fn with_year_clamped(self, year: i32) -> DateValue {
        let year = clamp_year(year);
        let max_day = Self::days_in_month(year, self.month);
        let day = if self.day > max_day { max_day } else { self.day };
        DateValue { year, month: self.month, day }
    }

    /// Returns a copy with `month` replaced (`1..=12`), returning `None` if `day` exceeds the
    /// target month's length.
    pub const fn with_month(self, month: u8) -> Option<DateValue> {
        Self::new(self.year, month, self.day)
    }

    /// Returns a copy with `month` replaced (clamped to `1..=12`), clamping `day` to the target
    /// month's length (for example `2024-01-31` -> `2024-02-29`).
    pub const fn with_month_clamped(self, month: u8) -> DateValue {
        let month = if month < 1 {
            1
        } else if month > 12 {
            12
        } else {
            month
        };
        let max_day = Self::days_in_month(self.year, month);
        let day = if self.day > max_day { max_day } else { self.day };
        DateValue { year: self.year, month, day }
    }

    /// Returns a copy with `day` replaced (`1..=days_in_month`).
    pub const fn with_day(self, day: u8) -> Option<DateValue> {
        Self::new(self.year, self.month, day)
    }

    /// Day of the week for this civil date in the proleptic Gregorian calendar.
    pub const fn weekday(self) -> Weekday {
        // 1970-01-01 was a Thursday (index 4 from Sunday).
        let serial = days_from_civil(self.year, self.month, self.day);
        Weekday::from_sunday_index((serial + 4).rem_euclid(7) as u8)
    }

    /// First day of this date's calendar month (`day = 1`).
    pub const fn first_of_month(self) -> DateValue {
        DateValue { year: self.year, month: self.month, day: 1 }
    }

    /// Last day of this date's calendar month (`28..=31`).
    pub const fn last_of_month(self) -> DateValue {
        DateValue { year: self.year, month: self.month, day: Self::days_in_month(self.year, self.month) }
    }

    /// Full English month name for `month` (`1..=12`), or `""` if out of range.
    pub const fn month_name(month: u8) -> &'static str {
        match month {
            1 => "January",
            2 => "February",
            3 => "March",
            4 => "April",
            5 => "May",
            6 => "June",
            7 => "July",
            8 => "August",
            9 => "September",
            10 => "October",
            11 => "November",
            12 => "December",
            _ => "",
        }
    }

    /// Abbreviated English month name for `month` (`1..=12`), or `""` if out of range.
    pub const fn month_short_name(month: u8) -> &'static str {
        match month {
            1 => "Jan",
            2 => "Feb",
            3 => "Mar",
            4 => "Apr",
            5 => "May",
            6 => "Jun",
            7 => "Jul",
            8 => "Aug",
            9 => "Sep",
            10 => "Oct",
            11 => "Nov",
            12 => "Dec",
            _ => "",
        }
    }

    /// Human-readable full date label for assistive technology (e.g. `"Wednesday, April 15, 2026"`).
    pub fn full_label(self) -> String {
        format!(
            "{}, {} {}, {:04}",
            self.weekday().full_name(),
            Self::month_name(self.month),
            self.day,
            self.year,
        )
    }

    /// Adds signed `days` to this civil date, returning `None` if the result falls outside
    /// `0001-01-01..=9999-12-31`.
    pub const fn add_days(self, days: i32) -> Option<DateValue> {
        let serial = days_from_civil(self.year, self.month, self.day);
        let Some(next) = serial.checked_add(days as i64) else {
            return None;
        };
        let (y, m, d) = civil_from_days(next);
        Self::new(y, m, d)
    }

    /// Adds signed `months` to this civil date, clamping `day` to the target month's length
    /// (for example `2024-01-31 + 1 month -> 2024-02-29`, `2100-01-31 + 1 month -> 2100-02-28`).
    /// Returns `None` if the resulting year falls outside `1..=9999`.
    pub const fn add_months(self, months: i32) -> Option<DateValue> {
        let total = (self.year as i64) * 12 + (self.month as i64 - 1) + (months as i64);
        let next_year = total.div_euclid(12);
        if next_year < MIN_YEAR as i64 || next_year > MAX_YEAR as i64 {
            return None;
        }
        let y = next_year as i32;
        let m = (total.rem_euclid(12) + 1) as u8;
        let max_d = Self::days_in_month(y, m);
        let d = if self.day > max_d { max_d } else { self.day };
        Some(DateValue { year: y, month: m, day: d })
    }

    /// Adds signed `years` to this civil date, clamping Feb 29 to Feb 28 in non-leap years.
    /// Returns `None` if the resulting year falls outside `1..=9999`.
    pub const fn add_years(self, years: i32) -> Option<DateValue> {
        let next_year = (self.year as i64) + (years as i64);
        if next_year < MIN_YEAR as i64 || next_year > MAX_YEAR as i64 {
            return None;
        }
        let y = next_year as i32;
        let max_d = Self::days_in_month(y, self.month);
        let d = if self.day > max_d { max_d } else { self.day };
        Some(DateValue { year: y, month: self.month, day: d })
    }

    /// Formats using `order` (`"2026-04-15"`, `"04/15/2026"`, or `"15/04/2026"`).
    pub fn format(self, order: DateOrder) -> String {
        match order {
            DateOrder::Ymd => format!("{:04}-{:02}-{:02}", self.year, self.month, self.day),
            DateOrder::Mdy => format!("{:02}/{:02}/{:04}", self.month, self.day, self.year),
            DateOrder::Dmy => format!("{:02}/{:02}/{:04}", self.day, self.month, self.year),
        }
    }

    /// Parses ISO 8601 `"YYYY-MM-DD"`.
    pub fn parse(s: &str) -> Option<DateValue> {
        let s = s.trim();
        let mut parts = s.split('-');
        let y_str = parts.next()?;
        if y_str.len() != 4 || !y_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let year = y_str.parse::<i32>().ok()?;
        let month = parse_u8_fixed(parts.next()?, 2..=2)?;
        let day = parse_u8_fixed(parts.next()?, 2..=2)?;
        if parts.next().is_some() {
            return None;
        }
        Self::new(year, month, day)
    }
}

impl fmt::Display for DateValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

impl FromStr for DateValue {
    type Err = ParseDateTimeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        DateValue::parse(s).ok_or(ParseDateTimeError)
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

    /// Parses `"YYYY-MM-DDTHH:MM"`, `"YYYY-MM-DDTHH:MM:SS"`, or space-separated variants.
    pub fn parse(s: &str) -> Option<DateTimeValue> {
        let s = s.trim();
        let (date_str, time_str) = s.split_once('T').or_else(|| s.split_once(' '))?;
        Some(DateTimeValue::new(DateValue::parse(date_str)?, TimeValue::parse(time_str)?))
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

pub(crate) const fn clamp_year(year: i32) -> i32 {
    if year < MIN_YEAR {
        MIN_YEAR
    } else if year > MAX_YEAR {
        MAX_YEAR
    } else {
        year
    }
}

fn parse_u8_fixed(raw: &str, len_range: std::ops::RangeInclusive<usize>) -> Option<u8> {
    if !len_range.contains(&raw.len()) || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u8>().ok()
}

/// Howard Hinnant's proleptic Gregorian days-since-1970-01-01 conversion.
const fn days_from_civil(year: i32, month: u8, day: u8) -> i64 {
    let m = month as i64;
    let y = (year as i64) - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + (day as i64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of [`days_from_civil`].
const fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year as i32, m as u8, d as u8)
}

