use std::fmt;
use std::str::FromStr;

pub use rune::{DateFieldFormat, DateOrder, DateSep, Weekday};

use super::{ParseDateTimeError, parse_u8_fixed};
use crate::date_time::DateLabels;

/// Minimum supported civil year for [`DateValue`].
pub(crate) const MIN_YEAR: i32 = 1;
/// Maximum supported civil year for [`DateValue`].
pub(crate) const MAX_YEAR: i32 = 9999;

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

    /// Human-readable full date label for assistive technology formatted with `labels`.
    pub fn full_label_with(self, labels: &DateLabels) -> String {
        labels.day_label(self)
    }

    /// Returns the signed number of whole calendar days from `self` to `other`
    /// (`other` minus `self`).
    pub const fn days_until(self, other: DateValue) -> i64 {
        days_from_civil(other.year, other.month, other.day)
            - days_from_civil(self.year, self.month, self.day)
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

    /// Formats according to `format` (segment order, gap separators, trailing literal, and
    /// month/day padding).
    pub fn format_with(self, format: &DateFieldFormat) -> String {
        format.format_ymd(self.year, self.month, self.day)
    }

    /// Parses a civil date using `format` (or ISO `YYYY-MM-DD` fallback), bounded to `<= 64`
    /// bytes and stripping Unicode BiDi marks.
    pub fn parse_with(s: &str, format: &DateFieldFormat) -> Option<DateValue> {
        let (y, m, d) = format.parse_ymd(s)?;
        Self::new(y, m, d)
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

pub(crate) const fn clamp_year(year: i32) -> i32 {
    if year < MIN_YEAR {
        MIN_YEAR
    } else if year > MAX_YEAR {
        MAX_YEAR
    } else {
        year
    }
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
